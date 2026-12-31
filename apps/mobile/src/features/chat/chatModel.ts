// One chat pane as the phone holds it, and the pure rules that keep it in step
// with the host (docs/design/chat-plan.md §4, "As built by stream A", and
// the comments on `ChatEvent` and `ChatResponse.revision` in chat.proto).
// Nothing here talks to a connection; `ChatClient` does that.

import {
  ChatCommandKind,
  ChatConnection,
  ChatItemKind,
  ChatTurnState,
  type ChatCatalog,
  type ChatCommand,
  type ChatEvent,
  type ChatItem,
  type ChatModel,
  type ChatState,
} from "../../protocol/gen/chat_pb";

/** A file sent with a message: where it is on the host, and on this phone when it came from here. */
export interface OutgoingAttachment {
  /** Absolute, in the host's upload folder. */
  path: string;
  name: string;
  /** An image type such as "image/png"; "" for any other file. */
  mediaType: string;
  sizeBytes: number;
  /** The file on the phone, for a thumbnail while the message is on its way. */
  localUri?: string;
}

/** A message this phone sent that the host has not shown back yet. */
export interface OutgoingMessage {
  /** The `client_message_id`, which becomes the USER item's id. */
  id: string;
  text: string;
  /** The files it carries, already on the host. Absent when there are none. */
  attachments?: readonly OutgoingAttachment[];
  /** The host accepted the send; the next snapshot is the truth about it. */
  acked: boolean;
  /**
   * The SEND's answer was lost (the connection went or the host did not
   * answer). After the next snapshot, one still missing from the timeline is
   * sent again with the same id, which the host refuses as a duplicate if the
   * first one arrived.
   */
  unsure?: boolean;
}

/** A LOAD_OLDER page held back until the pane's revision reaches the page's. */
export interface OlderPage {
  snapshotSeq: number;
  /** The cursor the page was asked for. */
  cursor: string;
  revision: bigint;
  older: ChatItem[];
  olderCursor: string;
}

export interface ChatPane {
  paneId: string;
  /** The tmux server the pane was opened on; pane ids are local to one. */
  serverIdentity: string;
  /**
   * `opening` until the first snapshot; `open` while following it; `gone`
   * once its pane left the topology; `error` when the host refused to open it.
   */
  status: "opening" | "open" | "gone" | "error";
  error: string;
  generation: string;
  /** Undefined until a snapshot arrives. */
  revision: bigint | undefined;
  /** Counts snapshots, so a page asked for before the current one is dropped. */
  snapshotSeq: number;
  /** A change was lost: events are ignored until the fresh snapshot. */
  resyncing: boolean;
  state: ChatState | undefined;
  catalog: ChatCatalog | undefined;
  /** Oldest first. */
  items: ChatItem[];
  /** Empty when nothing older can be loaded. */
  olderCursor: string;
  loadingOlder: boolean;
  pendingPage: OlderPage | undefined;
  /**
   * The newest revision at which an `updated` or a `delta` named an item this
   * phone did not hold, so a page read before it is missing that change.
   */
  ignoredUnheldAt: bigint;
  outgoing: OutgoingMessage[];
  /**
   * The host showed back a message this phone sent before it said the turn
   * started: the agent is about to work on it (desktop `awaiting_turn`).
   */
  awaitingTurn: boolean;
  /** Thoughts this phone watched stream, by item id (desktop `thoughts`). */
  thoughts: Readonly<Record<string, ThoughtTime>>;
}

/** A thought watched from its start: when it started, then how long it took, in milliseconds. */
export type ThoughtTime = { since: number } | { took: number };

const NO_THOUGHTS: Readonly<Record<string, ThoughtTime>> = {};

export function newChatPane(paneId: string, serverIdentity: string): ChatPane {
  return {
    paneId,
    serverIdentity,
    status: "opening",
    error: "",
    generation: "",
    revision: undefined,
    snapshotSeq: 0,
    resyncing: false,
    state: undefined,
    catalog: undefined,
    items: [],
    olderCursor: "",
    loadingOlder: false,
    pendingPage: undefined,
    ignoredUnheldAt: 0n,
    outgoing: [],
    awaitingTurn: false,
    thoughts: NO_THOUGHTS,
  };
}

export interface EventOutcome {
  pane: ChatPane;
  /** A change was lost, or a truncate named an item this phone does not hold: send OPEN again. */
  reopen: boolean;
  /** A held-back page became current; the client applies it. */
  page?: OlderPage | undefined;
}

/**
 * A snapshot replaces everything or updates its exact base. A live event
 * applies only at exactly the next revision, is ignored at or below the
 * current one, and is a lost change above it.
 */
export function applyChatEvent(pane: ChatPane, event: ChatEvent, now: number = Date.now()): EventOutcome {
  const change = event.change;
  if (change.case === "snapshot") {
    const snapshot = change.value;
    const base = snapshot.baseRevision;
    const partial = base !== undefined;
    if (partial && (!pane.generation || pane.generation !== snapshot.generation ||
      base !== pane.revision || snapshot.revision < base)) {
      return { pane: { ...pane, generation: "", resyncing: true }, reopen: true };
    }
    // A patch has at most one whole replacement per changed id, then the
    // newly appended rows. Map.set preserves the position of existing keys.
    let items = snapshot.items;
    if (partial && snapshot.items.length === 0) items = pane.items;
    else if (partial) {
      const held = new Map(pane.items.map((item) => [item.id, item]));
      for (const item of snapshot.items) held.set(item.id, item);
      items = [...held.values()];
    }
    return {
      pane: followSends(pane, {
        ...pane,
        status: "open",
        error: "",
        revision: snapshot.revision,
        generation: snapshot.generation,
        snapshotSeq: pane.snapshotSeq + 1,
        resyncing: false,
        state: snapshot.state,
        catalog: snapshot.catalog ?? (partial ? pane.catalog : undefined),
        items,
        olderCursor: snapshot.olderCursor,
        loadingOlder: false,
        pendingPage: undefined,
        ignoredUnheldAt: 0n,
        // The snapshot is the truth for everything the host already accepted.
        outgoing: pane.outgoing.filter((message) => !message.acked && !items.some((item) => item.id === message.id)),
        // Not watched from their start.
        thoughts: NO_THOUGHTS,
      }, "snapshot"),
      reopen: false,
    };
  }
  if (pane.revision === undefined || pane.resyncing || pane.status !== "open") return { pane, reopen: false };
  if (event.revision <= pane.revision) return { pane, reopen: false };
  if (event.revision !== pane.revision + 1n) return { pane: { ...pane, resyncing: true }, reopen: true };

  let next: ChatPane = { ...pane, revision: event.revision };
  switch (change.case) {
    case "item": {
      const item = change.value;
      next.items = [...pane.items.filter((held) => held.id !== item.id), item];
      next.outgoing = pane.outgoing.filter((message) => message.id !== item.id);
      if (item.kind === ChatItemKind.REASONING && item.streaming) next.thoughts = { ...pane.thoughts, [item.id]: { since: now } };
      break;
    }
    case "updated": {
      const item = change.value;
      const index = pane.items.findIndex((held) => held.id === item.id);
      if (index < 0) {
        next.ignoredUnheldAt = event.revision;
        break;
      }
      next.items = pane.items.map((held, at) => (at === index ? item : held));
      const watched = pane.thoughts[item.id];
      if (item.kind === ChatItemKind.REASONING && !item.streaming && watched && "since" in watched) {
        next.thoughts = { ...pane.thoughts, [item.id]: { took: Math.max(0, now - watched.since) } };
      }
      break;
    }
    case "delta": {
      const delta = change.value;
      const index = pane.items.findIndex((held) => held.id === delta.itemId);
      if (index < 0) {
        next.ignoredUnheldAt = event.revision;
        break;
      }
      const held = pane.items[index]!;
      next.items = pane.items.map((other, at) => (at === index ? { ...held, text: held.text + delta.textAppend } : other));
      break;
    }
    case "state":
      next.state = change.value;
      break;
    case "catalog":
      next.catalog = change.value;
      break;
    case "truncate": {
      const after = change.value.afterItemId;
      if (after === "") {
        // Rewinding the first message drops everything, loaded or not.
        next = { ...next, items: [], olderCursor: "", pendingPage: undefined, thoughts: NO_THOUGHTS };
        break;
      }
      const index = pane.items.findIndex((held) => held.id === after);
      if (index < 0) return { pane: { ...pane, resyncing: true }, reopen: true };
      next.items = pane.items.slice(0, index + 1);
      const kept = new Set(next.items.map((item) => item.id));
      next.thoughts = Object.fromEntries(Object.entries(pane.thoughts).filter(([id]) => kept.has(id)));
      break;
    }
    default:
      break;
  }
  next = followSends(pane, next, change.case);
  const page = next.pendingPage;
  if (page && next.revision !== undefined && next.revision >= page.revision) {
    next.pendingPage = undefined;
    return { pane: next, reopen: false, page };
  }
  return { pane: next, reopen: false };
}

/**
 * Whether a message on its way still waits for its turn, after an event
 * took `before` to `next` (desktop pane.rs `changed`). It does from when the
 * host shows it back, while the agent starts or is ready and idle, until the
 * turn starts or ends, or the conversation is rewound. During startup Codex
 * shows a held message again in a snapshot, then says it is ready before its
 * turn starts; a snapshot of a ready agent already says the current turn.
 */
function followSends(before: ChatPane, next: ChatPane, change: ChatEvent["change"]["case"]): ChatPane {
  const connection = next.state?.connection;
  const beforeTurn = turnOf(next) === ChatTurnState.IDLE
    && (next.state?.turnsEnded ?? 0n) === (before.state?.turnsEnded ?? 0n)
    && change !== "truncate"
    && (connection === ChatConnection.CONNECTING || (connection === ChatConnection.READY && change !== "snapshot"));
  // A host command such as /rename shows back a notice, and has no turn.
  const echoed = before.outgoing.some((message) => !next.outgoing.some((left) => left.id === message.id)
    && next.items.some((item) => item.id === message.id && item.kind === ChatItemKind.USER));
  const awaitingTurn = beforeTurn && (before.awaitingTurn || echoed);
  return awaitingTurn === next.awaitingTurn ? next : { ...next, awaitingTurn };
}

export type PageOutcome =
  | { kind: "applied"; pane: ChatPane }
  | { kind: "held"; pane: ChatPane }
  | { kind: "dropped"; pane: ChatPane }
  | { kind: "refetch"; pane: ChatPane };

/**
 * One LOAD_OLDER page. It is dropped when it answers a request made before
 * the current snapshot or for a cursor the pane no longer has, held back while
 * the pane's revision is behind the page's, and asked for again when a change
 * to an item the phone did not hold was ignored after the page was read.
 */
export function applyOlderPage(pane: ChatPane, page: OlderPage): PageOutcome {
  if (page.snapshotSeq !== pane.snapshotSeq || page.cursor !== pane.olderCursor || pane.status !== "open") {
    return { kind: "dropped", pane: { ...pane, loadingOlder: false } };
  }
  if (pane.revision === undefined || pane.revision < page.revision) {
    return { kind: "held", pane: { ...pane, pendingPage: page } };
  }
  if (pane.ignoredUnheldAt > page.revision) return { kind: "refetch", pane: { ...pane, pendingPage: undefined } };
  const held = new Set(pane.items.map((item) => item.id));
  return {
    kind: "applied",
    pane: {
      ...pane,
      items: [...page.older.filter((item) => !held.has(item.id)), ...pane.items],
      olderCursor: page.olderCursor,
      loadingOlder: false,
      pendingPage: undefined,
    },
  };
}

// ---- what the screen reads ---------------------------------------------------

/** The pane is showing the current subscription's timeline. */
export function hasCurrentSnapshot(pane: ChatPane | undefined): boolean {
  return pane?.status === "open" && !pane.resyncing;
}

export function turnOf(pane: ChatPane | undefined): ChatTurnState {
  return pane?.state?.turn ?? ChatTurnState.UNSPECIFIED;
}

/**
 * Stop shows (desktop composer.rs `stoppable`): the turn works and the agent
 * can be told to stop, so the phone is connected, the chat open and the
 * agent ready. While it starts, the host could not pass a stop on.
 */
export function canStop(pane: ChatPane | undefined, connected: boolean): boolean {
  return connected && pane?.status === "open" && turnOf(pane) === ChatTurnState.WORKING && pane.state?.connection === ChatConnection.READY;
}

/** Why an edit cannot be sent now: it rewinds first, which waits for a ready agent (desktop pane.rs `agent_refusal`). */
export const EDIT_STARTING = "The agent is still starting.";

/** A Stop the host has not answered, with the turn still working, is Stop again after this long. */
export const STOP_WAIT_MS = 10_000;
/** After Send now, Stop stays off this long once the message is read: a double tap does not stop the turn. */
export const SEND_NOW_SETTLE_MS = 1_000;

/**
 * What Stop does, as the desktop's Escape: nothing more once Stop was
 * pressed; while a message waits behind the turn, has it answered now,
 * ending nothing the agent runs; otherwise stops the agent.
 */
export function stopAction(pane: ChatPane | undefined, stopping: boolean): "none" | "sendNow" | "interrupt" {
  if (stopping) return "none";
  // OpenCode cannot expedite a follow-up without cancelling the step.
  if (pane?.state?.adapterId === "opencode") return "interrupt";
  return pane?.items.some((item) => item.queued) ? "sendNow" : "interrupt";
}

export function currentModel(pane: ChatPane | undefined): ChatModel | undefined {
  const id = pane?.state?.options?.model;
  return id ? pane?.catalog?.models.find((model) => model.id === id) : undefined;
}

/** "Opus 5.5" for a listed model; the raw id for one the catalog does not list. */
export function modelLabel(pane: ChatPane | undefined): string {
  return currentModel(pane)?.label ?? pane?.state?.options?.model ?? "";
}

/** "High" from "high", "Xhigh" from "xhigh". */
export function effortLabel(effort: string): string {
  return effort ? effort.charAt(0).toUpperCase() + effort.slice(1) : "";
}

/** "209k / 1M"; "209k" when the window is unknown; empty with no usage. */
export function usageLabel(pane: ChatPane | undefined): string {
  const usage = pane?.state?.usage;
  if (!usage || usage.usedTokens === 0n) return "";
  const used = compactTokens(usage.usedTokens);
  return usage.windowTokens > 0n ? `${used} / ${compactTokens(usage.windowTokens)}` : used;
}

/** 0..1 of the context window, or undefined when the window is unknown. */
export function usageFraction(pane: ChatPane | undefined): number | undefined {
  const usage = pane?.state?.usage;
  if (!usage || usage.windowTokens === 0n) return undefined;
  return Math.min(1, Number(usage.usedTokens) / Number(usage.windowTokens));
}

export function compactTokens(tokens: bigint): string {
  const value = Number(tokens);
  if (value >= 1_000_000) return `${trimDecimal(value / 1_000_000)}M`;
  if (value >= 1_000) return `${Math.round(value / 1_000)}k`;
  return String(value);
}

function trimDecimal(value: number): string {
  return Number.isInteger(value) ? String(value) : value.toFixed(1).replace(/\.0$/, "");
}

/** The id the user item for `text` will carry, and what the screen shows meanwhile. */
export function newClientMessageId(): string {
  const crypto = globalThis.crypto as { randomUUID?: () => string } | undefined;
  if (crypto?.randomUUID) return crypto.randomUUID();
  return `m-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 12)}`;
}

/** The host's agent mode as Settings shows it. */
export function agentModeLabel(mode: "terminal" | "chat" | "unknown"): string {
  return mode === "chat" ? "Chat (experimental)" : mode === "terminal" ? "Terminal" : "Unknown";
}

// ---- the slash list ------------------------------------------------------------

export interface CommandGroup {
  title: string;
  /** What its entries are named with: `$` for skills asked for with one. */
  sigil: "/" | "$";
  commands: ChatCommand[];
}

const GROUPS: { kind: ChatCommandKind; title: string }[] = [
  { kind: ChatCommandKind.MUXFLOW, title: "Muxflow" },
  { kind: ChatCommandKind.COMMAND, title: "Commands" },
  { kind: ChatCommandKind.SKILL, title: "Skills" },
];

/** At most this many entries show at once; typing narrows the rest. */
export const SLASH_LIST_LIMIT = 30;

/** A skill being named with `$` in the draft's last word. */
const SKILL_WORD = /(?:^|\s)\$(\S*)$/;

/**
 * The shortest query looked for in descriptions too, which must also start
 * with a letter and not be all capitals: a shorter one, a price or a shell
 * variable (`$USER`) is in too many of them.
 */
const MIN_DESCRIBED_QUERY = 3;

/** How `command` matches what was typed, best first: name prefix, inside the name, then description. */
function matchRank(command: ChatCommand, typed: string): number | null {
  const query = typed.toLowerCase();
  const at = command.name.toLowerCase().indexOf(query);
  if (at >= 0) return at === 0 ? 0 : 1;
  const described =
    query.length >= MIN_DESCRIBED_QUERY &&
    /^\p{L}/u.test(query) &&
    /\p{Ll}/u.test(typed) &&
    command.description.toLowerCase().includes(query);
  return described ? 2 : null;
}

/**
 * The composer's list for `draft`. A slash followed by a name and nothing
 * after it lists the commands and skills; a `$` in the last word, anywhere in
 * the message, lists the skills. Prefix matches rank before matches inside
 * the name, and those before matches in the description. Muxflow's entries
 * need a provider that can fork. Without `dollarSkills` (a terminal's agent
 * that has no `$` of its own) a `$` lists nothing.
 */
export function slashMatches(catalog: ChatCatalog | undefined, draft: string, dollarSkills = true): CommandGroup[] {
  if (!catalog) return [];
  const slash = /^\/(\S*)$/.exec(draft);
  const skill = slash || !dollarSkills ? null : SKILL_WORD.exec(draft);
  const match = slash ?? skill;
  if (!match) return [];
  const sigil = skill ? "$" : "/";
  const typed = match[1]!;
  const canFork = catalog.capabilities?.fork === true;
  // An agent that has not said yet which of its commands are skills is asked
  // for any of them.
  const marked = catalog.commands.some((command) => command.kind === ChatCommandKind.SKILL);
  const offered = (command: ChatCommand) => {
    if (command.kind === ChatCommandKind.MUXFLOW) return !skill && canFork;
    return !skill || command.kind === ChatCommandKind.SKILL || !marked;
  };
  const ranked = catalog.commands
    .filter(offered)
    .map((command) => ({ command, rank: matchRank(command, typed) }))
    .filter((entry): entry is { command: ChatCommand; rank: number } => entry.rank !== null)
    .sort((a, b) => a.rank - b.rank || a.command.name.localeCompare(b.command.name))
    .slice(0, SLASH_LIST_LIMIT)
    .map((entry) => entry.command);
  const groups: CommandGroup[] = [];
  for (const { kind, title } of GROUPS) {
    const commands = ranked.filter((command) => command.kind === kind);
    if (commands.length > 0) groups.push({ title, sigil, commands });
  }
  const other = ranked.filter((command) => !GROUPS.some((group) => group.kind === command.kind));
  if (other.length > 0) groups.push({ title: "Commands", sigil, commands: other });
  return groups;
}

/** The draft once `command` is taken from the list: the name it was being typed as, finished. */
export function withPickedCommand(draft: string, command: ChatCommand): string {
  const skill = /^\/\S*$/.test(draft) ? null : SKILL_WORD.exec(draft);
  if (!skill) return `/${command.name} `;
  return `${draft.slice(0, draft.length - skill[1]!.length - 1)}$${command.name} `;
}

/** A dictation's message: what was typed, then what was said after it. */
export function withDictation(draft: string, spoken: string): string {
  return [draft.trim(), spoken.trim()].filter((part) => part !== "").join(" ");
}

/**
 * `/btw why?` and `/side why?` are Muxflow's own: a side question in a fork.
 * Answers the question, or undefined when the draft is anything else or the
 * provider cannot fork.
 */
export function sideQuestion(catalog: ChatCatalog | undefined, draft: string): string | undefined {
  if (catalog?.capabilities?.fork !== true) return undefined;
  const match = /^\/(\S+)\s+([\s\S]*\S[\s\S]*)$/.exec(draft.trim());
  if (!match) return undefined;
  const name = match[1]!;
  const muxflow = catalog.commands.some((command) => command.kind === ChatCommandKind.MUXFLOW && command.name === name);
  return muxflow ? match[2]!.trim() : undefined;
}

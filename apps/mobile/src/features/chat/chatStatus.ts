// What the status line above the reply field says while a turn works, by the
// desktop's rules and in its words (apps/desktop-gpui/src/chat/timeline.rs,
// `doing`, `running`; pane.rs, `follow_turn`). Pure: the component that draws
// it is ui/StatusLine.tsx.

import { ChatConnection, ChatItemKind, ChatToolKind, ChatToolStatus, ChatTurnState, type ChatItem, type ChatTool } from "../../protocol/gen/chat_pb";
import { turnOf, type ChatPane } from "./chatModel";
import { isRunningSubagent, stepsLabel, stepsSoFar, trailingRunStart } from "./steps";

/** What the status line says the agent does now. */
export interface Doing {
  label: string;
  /** The latest sentence of the thinking that streams, shown under it. */
  preview?: string | undefined;
}

/**
 * What the agent does now, from the newest steps: thinking that streams, else
 * a tool that runs, else the subagents it waits on, else that it works.
 */
export function doing(items: readonly ChatItem[]): Doing {
  for (let index = items.length - 1, start = trailingRunStart(items); index >= start; index -= 1) {
    const item = items[index]!;
    if (!item.tool) {
      if (item.streaming) return { label: "Thinking…", preview: latestSentence(item.text) };
      continue;
    }
    // A subagent is counted below instead.
    if (item.tool.status === ChatToolStatus.RUNNING && item.tool.kind !== ChatToolKind.SUBAGENT && !item.tool.background) {
      return { label: running(item.tool) };
    }
  }
  const subagents = items.filter(isRunningSubagent).length;
  if (subagents === 0) return { label: "Working…" };
  return { label: subagents === 1 ? "Waiting on 1 subagent…" : `Waiting on ${subagents} subagents…` };
}

/**
 * The last whole sentence of the last line of `text`, or that line as far as
 * it has got when it holds none yet; undefined for no text (desktop
 * `latest_sentence`). A sentence ends at ".", "!" or "?" followed by a space
 * or the end of the line.
 */
export function latestSentence(text: string): string | undefined {
  const lines = text.trimEnd().split("\n");
  const line = lines[lines.length - 1]!.trim();
  if (line === "") return undefined;
  const ends: number[] = [];
  for (let at = 0; at < line.length; at += 1) {
    const mark = line[at];
    if ((mark === "." || mark === "!" || mark === "?") && (at + 1 === line.length || /\s/.test(line[at + 1]!))) ends.push(at + 1);
  }
  if (ends.length === 0) return line;
  const end = ends[ends.length - 1]!;
  const start = ends.length > 1 ? ends[ends.length - 2]! : 0;
  return line.slice(start, end).trim();
}

/** "Running cargo test…": a running tool's verb and what it acts on. */
export function running(tool: ChatTool): string {
  const detail = tool.detail || tool.path;
  const verb = runningVerb(tool);
  // A tool the chat has no verb for is said by what it does.
  if (verb === undefined) return detail ? `${detail}…` : "Working…";
  return detail ? `${verb} ${detail}…` : `${verb}…`;
}

function runningVerb(tool: ChatTool): string | undefined {
  switch (tool.kind) {
    case ChatToolKind.COMMAND:
      return "Running";
    case ChatToolKind.READ:
      return "Reading";
    case ChatToolKind.EDIT:
      return "Editing";
    case ChatToolKind.SEARCH:
      return "Searching";
    case ChatToolKind.WEB:
      return tool.title === "search" ? "Searching" : "Fetching";
    case ChatToolKind.MCP:
      return "Calling";
    default:
      return undefined;
  }
}

/** When what the status line times began, by this phone's clock. */
export interface TurnClock {
  /** The snapshot the times were last worked out for. */
  snapshotSeq: number;
  /** Unix milliseconds; undefined while no turn is in progress. */
  turnStarted: number | undefined;
  /** Unix milliseconds; undefined while the agent is not compacting. */
  compactingSince: number | undefined;
}

export function newTurnClock(): TurnClock {
  return { snapshotSeq: 0, turnStarted: undefined, compactingSince: undefined };
}

/**
 * The clock after the pane changed. A turn is timed from when this phone saw
 * it start; after a snapshot, from the user's newest message, never later than
 * now and never earlier than a start already known. Compacting is timed from
 * when it was first seen. Answers `clock` itself when nothing changed.
 */
export function followTurn(clock: TurnClock, pane: ChatPane | undefined, now: number): TurnClock {
  const snapshotSeq = pane?.snapshotSeq ?? 0;
  const turn = turnOf(pane);
  const busy = turn === ChatTurnState.WORKING || turn === ChatTurnState.WAITING;
  let turnStarted: number | undefined;
  if (!busy) {
    turnStarted = undefined;
  } else if (snapshotSeq === clock.snapshotSeq) {
    turnStarted = clock.turnStarted ?? now;
  } else {
    const since = Math.min(now, sentAt(pane?.items ?? []) ?? now);
    turnStarted = clock.turnStarted === undefined ? since : Math.max(clock.turnStarted, since);
  }
  const compactingSince = pane?.state?.compacting === true ? (clock.compactingSince ?? now) : undefined;
  if (snapshotSeq === clock.snapshotSeq && turnStarted === clock.turnStarted && compactingSince === clock.compactingSince) return clock;
  return { snapshotSeq, turnStarted, compactingSince };
}

/** When the user's newest message was sent, if the host said. */
function sentAt(items: readonly ChatItem[]): number | undefined {
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index]!;
    if (item.kind !== ChatItemKind.USER) continue;
    return item.atUnixMillis > 0n ? Number(item.atUnixMillis) : undefined;
  }
  return undefined;
}

/** What the status line shows. */
export interface ChatStatus {
  label: string;
  /** The latest sentence of the thinking that streams, on a line under the label; undefined shows none. */
  preview?: string | undefined;
  /** Unix milliseconds the time counts from; undefined shows no time. */
  since: number | undefined;
  /** "7 steps so far"; empty shows nothing. */
  steps: string;
}

/**
 * Whether the status line shows (desktop pane.rs `working`): the turn works,
 * or the agent compacts, whatever the turn says, or a message is on its way
 * to an idle agent, whose turn the host reports a round trip later. Not while
 * the turn waits on the user, whose request card says that.
 */
export function isWorking(pane: ChatPane): boolean {
  const turn = turnOf(pane);
  if (turn === ChatTurnState.WORKING || pane.state?.compacting === true) return true;
  const connection = pane.state?.connection;
  return turn === ChatTurnState.IDLE
    && (connection === ChatConnection.CONNECTING || connection === ChatConnection.READY)
    && (pane.awaitingTurn || pane.outgoing.length > 0);
}

/**
 * The status line for `pane`, or undefined when there is none (`isWorking`).
 * `stopping`: Stop was pressed and the turn has not stopped yet. The time
 * shows once the host says the agent works.
 */
export function chatStatus(pane: ChatPane | undefined, clock: TurnClock, stopping: boolean): ChatStatus | undefined {
  if (!pane || !isWorking(pane)) return undefined;
  const working = turnOf(pane) === ChatTurnState.WORKING;
  const compacting = pane.state?.compacting === true;
  // "Stopping…" stands alone, with no time.
  if (stopping && working) return { label: "Stopping…", since: undefined, steps: "" };
  const count = working ? stepsSoFar(pane.items, ChatTurnState.WORKING) : 0;
  const steps = count > 0 ? stepsLabel(count, true) : "";
  // Compacting is said whatever else the turn is doing.
  if (compacting) return { label: "Compacting context…", since: clock.compactingSince, steps };
  const now = doing(pane.items);
  return { label: now.label, preview: now.preview, since: clock.turnStarted, steps };
}

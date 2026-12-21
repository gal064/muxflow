// Follows the chats this phone has on screen (docs/design/chat-plan.md §4).
// A screen `acquire`s a pane; the first holder sends OPEN and the last one to
// let go sends CLOSE. OPEN is sent again on a lost change, after every
// reconnect (a RESYNC_REQUIRED reconnects the phone too), and when the host
// could not queue the snapshot. The store holds what the screens draw. A
// chat let go is kept for a while, unsubscribed, so opening it again shows
// what the phone had until the fresh snapshot replaces it.

import { createStore, type StoreApi } from "zustand/vanilla";
import type { MessageInitShape } from "@bufbuild/protobuf";
import type { ChatAnswerSchema, ChatEvent, ChatItem, ChatOptionsSchema } from "../../protocol/gen/chat_pb";
import type { Request, Response } from "../../protocol/gen/envelope_pb";
import { HostError } from "../../protocol/HostConnection";
import {
  chatAnswer,
  chatClose,
  chatFork,
  chatInterrupt,
  chatLoadOlder,
  chatOpen,
  chatToolDetails,
  chatRewind,
  chatSend,
  chatSendNow,
  chatSetOptions,
  chatSideFork,
  chatStopTask,
  type ChatTarget,
} from "../../protocol/requests";
import { applyChatEvent, applyOlderPage, hasCurrentSnapshot, newChatPane, newClientMessageId, type ChatPane, type OlderPage, type OutgoingAttachment, type OutgoingMessage } from "./chatModel";

export interface ChatStoreState {
  panes: Record<string, ChatPane>;
  /** Panes whose screen has voice mode on. Kept while the app runs. */
  voiceMode: Record<string, boolean>;
}

export type ChatStore = StoreApi<ChatStoreState>;

export function createChatStore(): ChatStore {
  return createStore<ChatStoreState>(() => ({ panes: {}, voiceMode: {} }));
}

/** What the client needs from a connection. `HostConnection` is one. */
export interface ChatConnection {
  readonly state: string;
  request(request: Request): Promise<Response>;
}

export interface ChatClientOptions {
  store: ChatStore;
  getConnection: () => ChatConnection | null;
  /** The tmux server the phone is following now. */
  serverIdentity: () => string;
  /** The pane's chat adapter in the latest topology, or "" for a terminal. */
  chatAdapterId?: (paneId: string) => string;
  /** The agent session the phone knows in `paneId` now, or "" when it knows none. */
  nativeSessionId?: (paneId: string) => string;
  log?: (line: string) => void;
  /**
   * A message whose SEND answer was lost left the screen unconfirmed: refused
   * when sent again (`error`), or its chat closed before it could be.
   */
  onUnconfirmed?: (paneId: string, text: string, error?: unknown) => void;
  /** The pause before an OPEN refused with `chat_queue_full` is sent again. */
  retryDelayMs?: number;
  setTimer?: (delayMs: number, run: () => void) => unknown;
}

/** An OPEN the host could not queue is tried this many times before the screen says so. */
export const OPEN_ATTEMPTS = 5;

/** How many chats let go are kept to show at once when opened again. */
export const KEPT_CHATS = 5;
/** One snapshot's maximum item count, even if the screen loaded older pages. */
const KEPT_ITEMS = 200;
/** At most 1 MiB of UTF-16 in the message and tool payloads the host's timeline limit counts. */
const KEPT_TEXT_UNITS = 512 * 1024;

function keptItems(items: ChatItem[]): ChatItem[] {
  let start = items.length;
  let units = 0;
  while (start > 0 && items.length - start < KEPT_ITEMS) {
    const item = items[start - 1]!;
    units += item.text.length + (item.tool?.detail.length ?? 0) + (item.tool?.outputPreview.length ?? 0);
    if (units > KEPT_TEXT_UNITS && start < items.length) break;
    start--;
  }
  return items.slice(start);
}

export class ChatClient {
  private readonly holders = new Map<string, number>();
  /** The OPEN on its way per pane; a newer one replaces it, so an older answer does not clear it. */
  private readonly opening = new Map<string, symbol>();
  /** Panes that asked for a fresh snapshot while an OPEN was on its way; it goes when that one is answered. */
  private readonly reopenWanted = new Set<string>();
  /** One token per hold of a pane, from its first holder to its last. */
  private readonly holds = new Map<string, symbol>();
  /** A previous visit's CLOSE must be answered before another OPEN. A lost answer can be retried. */
  private readonly closing = new Map<string, Promise<Response> | undefined>();
  private readonly retries = new Map<string, number>();
  /**
   * Messages that left `outgoing` without reaching the host: refused when sent
   * again, or dropped by `reset`. Kept until `confirmed` reads them.
   */
  private readonly lost = new Set<string>();
  /**
   * Chats no screen holds, least recently let go first, shaped as after a
   * reconnect. They are not in the store and not subscribed: the host was
   * sent CLOSE, and their events are ignored.
   */
  private readonly kept = new Map<string, ChatPane>();

  constructor(private readonly options: ChatClientOptions) {}

  get store(): ChatStore {
    return this.options.store;
  }

  pane(paneId: string): ChatPane | undefined {
    return this.options.store.getState().panes[paneId];
  }

  /** A screen shows `paneId`. Returns its release. */
  acquire(paneId: string): () => void {
    const count = this.holders.get(paneId) ?? 0;
    this.holders.set(paneId, count + 1);
    // A screen still showing a pane of a replaced tmux server holds the same
    // id; the new pane behind it is another chat, followed afresh.
    const held = this.pane(paneId);
    const server = this.options.serverIdentity();
    const stale = count > 0 && held?.status === "gone" && server !== "" && held.serverIdentity !== server;
    if (count === 0 || stale) {
      this.holds.set(paneId, Symbol(paneId));
      const pane = this.preview(paneId) ?? newChatPane(paneId, server);
      this.kept.delete(paneId);
      this.put(pane);
      this.open(paneId);
    }
    let released = false;
    return () => {
      if (released) return;
      released = true;
      this.release(paneId);
    };
  }

  private release(paneId: string): void {
    const count = (this.holders.get(paneId) ?? 1) - 1;
    if (count > 0) {
      this.holders.set(paneId, count);
      return;
    }
    this.holders.delete(paneId);
    this.holds.delete(paneId);
    this.dropUnsure(paneId);
    this.retries.delete(paneId);
    this.reopenWanted.delete(paneId);
    // A screen that comes back before this OPEN is answered needs its own OPEN after the CLOSE.
    this.opening.delete(paneId);
    const pane = this.pane(paneId);
    this.remove(paneId);
    if (!pane || pane.status === "gone") return;
    this.close(pane);
    if (pane.status === "open" && this.sameConversation(pane)) this.keep(pane);
  }

  /**
   * Keeps what a chat let go showed, as a reconnect leaves a held one: on
   * screen until the fresh snapshot, with no message of its own on its way.
   * Unconfirmed messages were already told about by `dropUnsure`.
   */
  private keep(pane: ChatPane): void {
    this.kept.delete(pane.paneId);
    this.kept.set(pane.paneId, {
      ...pane,
      items: keptItems(pane.items),
      olderCursor: "", // The fresh snapshot supplies the cursor for paging.
      resyncing: true,
      loadingOlder: false,
      pendingPage: undefined,
      outgoing: [],
      awaitingTurn: false,
    });
    for (const paneId of this.kept.keys()) {
      if (this.kept.size <= KEPT_CHATS) break;
      this.kept.delete(paneId);
    }
  }

  /**
   * The kept chat for `paneId`, when it is certainly the same conversation:
   * the same pane on the same tmux server (a server never reuses a pane id),
   * and no other agent session known in it now.
   */
  preview(paneId: string): ChatPane | undefined {
    const pane = this.kept.get(paneId);
    const server = this.options.serverIdentity();
    if (!pane || server === "" || pane.serverIdentity !== server) return undefined;
    return this.sameConversation(pane) ? pane : undefined;
  }

  private sameConversation(pane: ChatPane): boolean {
    if (this.options.chatAdapterId && this.options.chatAdapterId(pane.paneId) !== pane.state?.adapterId) return false;
    const known = this.options.nativeSessionId?.(pane.paneId) ?? "";
    const held = pane.state?.nativeSessionId ?? "";
    return known === "" || held === "" || known === held;
  }

  /** Forgets kept chats on another tmux server than `serverIdentity`, or whose pane is not in `livePaneIds`. */
  private dropKept(serverIdentity: string, livePaneIds?: ReadonlySet<string>): void {
    for (const [paneId, pane] of this.kept) {
      if (pane.serverIdentity !== serverIdentity || (livePaneIds && !livePaneIds.has(paneId)) || !this.sameConversation(pane)) this.kept.delete(paneId);
    }
  }

  private close(pane: ChatPane): void {
    const id = pane.paneId;
    const connection = this.live();
    if (!connection || this.closing.get(id)) return;
    const closing = connection.request(chatClose(this.target(pane)));
    this.closing.set(id, closing);
    closing.then(
      () => {
        if (this.closing.get(id) !== closing) return;
        this.closing.delete(id);
        this.open(id);
      },
      (error: unknown) => {
        if (this.closing.get(id) !== closing) return;
        this.log(`chat.close.failed pane=${id}`);
        // Without an answer we cannot tell which visit a delayed snapshot belongs to.
        this.closing.set(id, undefined);
        this.onOpenRefused(id, error);
      },
    );
  }

  /** Sends OPEN unless one is already on its way; the snapshot arrives as an event. */
  open(paneId: string): void {
    if (!this.holders.has(paneId)) return;
    if (this.opening.has(paneId)) {
      // Its snapshot may already be applied (it comes before the answer): ask again once answered.
      this.reopenWanted.add(paneId);
      return;
    }
    const pane = this.pane(paneId);
    if (!pane || pane.status === "gone") return;
    if (this.closing.has(paneId)) {
      this.close(pane);
      return;
    }
    const connection = this.live();
    // Not connected: `onConnected` opens every held pane.
    if (!connection) return;
    const token = Symbol(paneId);
    this.opening.set(paneId, token);
    this.log(`chat.open pane=${paneId} reason=${pane.revision === undefined ? "first" : "again"}`);
    if (pane.loadingOlder || pane.pendingPage) {
      // A page for the previous first item cannot extend a patch in flight.
      this.put({ ...pane, loadingOlder: false, pendingPage: undefined, snapshotSeq: pane.snapshotSeq + 1 });
    }
    const resume = pane.generation && pane.revision !== undefined && this.sameConversation(pane)
      ? { generation: pane.generation, revision: pane.revision, firstItemId: pane.items[0]?.id ?? "" }
      : undefined;
    connection.request(chatOpen(this.target(pane), resume)).then(
      () => {
        if (this.opening.get(paneId) !== token) return;
        this.opening.delete(paneId);
        this.retries.delete(paneId);
        if (this.reopenWanted.delete(paneId)) this.open(paneId);
      },
      (error: unknown) => {
        if (this.opening.get(paneId) !== token) return;
        this.opening.delete(paneId);
        this.reopenWanted.delete(paneId);
        this.onOpenRefused(paneId, error);
      },
    );
  }

  /** The screen's Retry after a refused OPEN. */
  retry(paneId: string): void {
    const pane = this.pane(paneId);
    if (!pane || pane.status !== "error") return;
    this.retries.delete(paneId);
    this.put({ ...pane, status: "opening", error: "" });
    this.open(paneId);
  }

  private onOpenRefused(paneId: string, error: unknown): void {
    if (!this.holders.has(paneId)) return;
    if (!(error instanceof HostError)) {
      this.log(`chat.open.failed pane=${paneId} ${error instanceof Error ? error.name : "error"}`);
      // The connection went: the reconnect opens it again. The host did not
      // answer on a live connection: the screen offers Retry.
      if (this.live()) this.update(paneId, (pane) => ({ ...pane, status: "error", resyncing: false, error: "The host didn't answer." }));
      return;
    }
    if (error.code === "chat_server_changed") {
      this.update(paneId, (pane) => ({ ...pane, status: "gone" }));
      return;
    }
    if (error.code === "chat_queue_full") {
      const attempt = (this.retries.get(paneId) ?? 0) + 1;
      this.retries.set(paneId, attempt);
      if (attempt < OPEN_ATTEMPTS) {
        const delay = (this.options.retryDelayMs ?? 500) * attempt;
        (this.options.setTimer ?? ((ms, run) => setTimeout(run, ms)))(delay, () => this.open(paneId));
        return;
      }
    }
    this.log(`chat.open.refused pane=${paneId} code=${error.code}`);
    this.update(paneId, (pane) => ({ ...pane, status: "error", error: error.message || "This chat can't be opened." }));
  }

  onEvent(event: ChatEvent): void {
    // This includes full history replacements the host sent before it processed CLOSE.
    if (this.closing.has(event.paneId)) return;
    const pane = this.pane(event.paneId);
    if (!pane || !this.holders.has(event.paneId) || pane.status === "gone") return;
    const outcome = applyChatEvent(pane, event);
    this.put(outcome.pane);
    if (event.change.case === "snapshot" && !outcome.reopen) this.resendUnsure(event.paneId);
    if (outcome.reopen) {
      this.log(`chat.resync pane=${event.paneId} held=${pane.revision ?? "none"} got=${event.revision} change=${event.change.case ?? "none"}`);
      this.open(event.paneId);
    }
    if (outcome.page) this.takePage(event.paneId, outcome.page);
  }

  /** Every reconnect is a new connection: subscriptions are per connection. */
  onConnected(): void {
    this.opening.clear();
    this.closing.clear();
    this.reopenWanted.clear();
    const current = this.options.serverIdentity();
    if (current) this.dropKept(current);
    for (const paneId of this.holders.keys()) {
      const pane = this.pane(paneId);
      if (!pane || pane.status === "gone") continue;
      // Another tmux server (a restart, or another host): the same pane id names another pane.
      if (pane.serverIdentity && current && pane.serverIdentity !== current) {
        this.put({ ...pane, status: "gone", resyncing: false, loadingOlder: false });
        continue;
      }
      // What the phone holds stays on screen until the snapshot replaces it.
      this.put({ ...pane, resyncing: true, loadingOlder: false, pendingPage: undefined, status: pane.status === "error" ? "opening" : pane.status, serverIdentity: current || pane.serverIdentity });
      this.open(paneId);
    }
  }

  /**
   * A topology snapshot: a held chat whose pane is gone has ended. CLOSE lets
   * the host forget it. A kept chat whose pane is gone is forgotten. An empty
   * set is a transient snapshot, not every pane closing.
   */
  reconcilePanes(serverIdentity: string, livePaneIds: ReadonlySet<string>): void {
    if (livePaneIds.size === 0) return;
    this.dropKept(serverIdentity, livePaneIds);
    for (const paneId of this.holders.keys()) {
      const pane = this.pane(paneId);
      if (!pane || pane.status === "gone" || pane.serverIdentity !== serverIdentity || livePaneIds.has(paneId)) continue;
      this.fireAndForget(chatClose(this.target(pane)), "close", paneId);
      this.update(paneId, (held) => ({ ...held, status: "gone" }));
    }
  }

  /** The tmux server behind the connection was replaced: pane ids now name other panes. */
  onServerChanged(serverIdentity: string): void {
    this.dropKept(serverIdentity);
    for (const paneId of this.holders.keys()) {
      this.update(paneId, (pane) => (pane.serverIdentity === serverIdentity ? pane : { ...pane, status: "gone" }));
    }
  }

  /**
   * The connection is going and the phone forgets the host. Screens still
   * mounted show nothing to follow. Each pane keeps the server it was on, so
   * the next connection reopens it only on that server.
   */
  reset(): void {
    this.opening.clear();
    this.closing.clear();
    this.reopenWanted.clear();
    this.kept.clear();
    for (const paneId of Object.keys(this.options.store.getState().panes)) this.dropUnsure(paneId);
    for (const pane of Object.values(this.options.store.getState().panes)) {
      for (const message of pane.outgoing) if (!message.acked) this.lost.add(message.id);
    }
    this.retries.clear();
    this.options.store.setState((state) => ({
      ...state,
      panes: Object.fromEntries(Object.entries(state.panes).map(([paneId, pane]) => [paneId, newChatPane(paneId, pane.serverIdentity)])),
    }));
  }

  // ---- commands ----------------------------------------------------------------

  /** Sends `text`; it shows at once and is replaced by the host's own item. */
  /**
   * Sends `text`; it shows at once and is replaced by the host's own item. A
   * refusal throws and takes it off screen. A lost answer does not throw: the
   * message stays and is sent again, with the same id, after the next snapshot.
   * `attachments` are files already in the host's upload folder; with any,
   * `text` may be empty.
   */
  async send(paneId: string, text: string, attachments: readonly OutgoingAttachment[] = []): Promise<void> {
    await this.post(paneId, text, attachments);
  }

  /**
   * Sends `text` and settles once the host has it: true then, false when its
   * chat went first. A SEND whose answer was lost waits for the snapshot that
   * settles it. The caller holds the pane (`acquire`) until this settles.
   */
  async sendConfirmed(paneId: string, text: string): Promise<boolean> {
    const id = await this.post(paneId, text, []);
    return this.confirmed(paneId, id);
  }

  private async post(paneId: string, text: string, attachments: readonly OutgoingAttachment[]): Promise<string> {
    const pane = this.requirePane(paneId);
    if (!this.live()) throw new Error("Not connected.");
    const id = newClientMessageId();
    const message: OutgoingMessage = { id, text, acked: false, ...(attachments.length > 0 ? { attachments } : {}) };
    this.update(paneId, (held) => ({ ...held, outgoing: [...held.outgoing, message] }));
    await this.deliver(pane, id, text, true, attachments);
    return id;
  }

  /**
   * True once the host answered message `id`, or a snapshot replaced it; false
   * when its pane went first, a reset dropped it, or the host refused it when
   * it was sent again.
   * A SEND sent again after a snapshot is waited for too.
   */
  private confirmed(paneId: string, id: string): Promise<boolean> {
    const settled = (): boolean | undefined => {
      if (this.lost.delete(id)) return false;
      const pane = this.pane(paneId);
      if (!pane || pane.status === "gone") return false;
      const message = pane.outgoing.find((entry) => entry.id === id);
      return !message || message.acked ? true : undefined;
    };
    const now = settled();
    if (now !== undefined) return Promise.resolve(now);
    return new Promise((resolve) => {
      const unsubscribe = this.options.store.subscribe(() => {
        const result = settled();
        if (result === undefined) return;
        unsubscribe();
        resolve(result);
      });
    });
  }

  /** One SEND of an outgoing message. */
  private async deliver(pane: ChatPane, id: string, text: string, first: boolean, attachments: readonly OutgoingAttachment[] = []): Promise<void> {
    const paneId = pane.paneId;
    const mark = (change: (message: OutgoingMessage) => OutgoingMessage | undefined) =>
      this.update(paneId, (held) => ({ ...held, outgoing: held.outgoing.flatMap((message) => (message.id === id ? (change(message) ?? []) : [message])) }));
    try {
      await this.request(chatSend(this.target(pane), text, id, attachments));
    } catch (error) {
      if (error instanceof HostError && error.code === "chat_message_duplicate") {
        // The first send of this id arrived; the answer to it was lost. Sent
        // again after a snapshot that lacks it, the item is older than the
        // snapshot's window and no event will replace the placeholder.
        if (!first) {
          mark(() => undefined);
          return;
        }
      } else if (error instanceof HostError) {
        // Before the message goes, which is what a `confirmed` waiting on it sees.
        if (!first) this.lost.add(id);
        mark(() => undefined);
        if (first) throw error;
        this.options.onUnconfirmed?.(paneId, text, error);
        return;
      } else {
        this.log(`chat.send.unsure pane=${paneId} ${error instanceof Error ? error.name : "error"}`);
        mark((message) => ({ ...message, unsure: true }));
        // Unanswered on a live connection: a fresh snapshot settles it. A
        // dropped connection reopens on its own. Only the first try asks, so
        // a host that keeps not answering is not asked in a loop.
        if (first && this.live()) this.open(paneId);
        return;
      }
    }
    mark((message) => ({ ...message, acked: true, unsure: false }));
  }

  /** Tells the user about messages still unconfirmed when the pane leaves the screen. */
  private dropUnsure(paneId: string): void {
    for (const message of this.pane(paneId)?.outgoing ?? []) {
      if (message.unsure) this.options.onUnconfirmed?.(paneId, message.text);
    }
  }

  /** After a snapshot: messages whose SEND answer was lost and that the timeline lacks go again. */
  private resendUnsure(paneId: string): void {
    const pane = this.pane(paneId);
    if (!pane) return;
    for (const message of pane.outgoing) {
      if (!message.unsure) continue;
      this.update(paneId, (held) => ({ ...held, outgoing: held.outgoing.map((entry) => (entry.id === message.id ? { ...entry, unsure: false } : entry)) }));
      this.log(`chat.send.again pane=${paneId}`);
      void this.deliver(pane, message.id, message.text, false, message.attachments);
    }
  }

  /** Edit-and-resend: drop the user message `itemId` and what follows, then send `text` in its place, with `attachments`. */
  async rewindAndSend(paneId: string, itemId: string, text: string, attachments: readonly OutgoingAttachment[], onReplacementRefused: () => void): Promise<void> {
    const pane = this.requirePane(paneId);
    if (!hasCurrentSnapshot(pane)) throw new Error("Wait for the chat to catch up before editing a message.");
    await this.request(chatRewind(this.target(pane), itemId));
    try {
      await this.send(paneId, text, attachments);
    } catch (error) {
      // A retry needs only SEND: the host has already removed the target.
      onReplacementRefused();
      throw error;
    }
  }

  async interrupt(paneId: string): Promise<void> {
    const pane = this.requirePane(paneId);
    if (!hasCurrentSnapshot(pane)) throw new Error("Wait for the chat to catch up before stopping the agent.");
    await this.request(chatInterrupt(this.target(pane)));
  }

  /** Has the messages queued behind the running turn answered now, ending nothing the agent runs: the turn goes on, taking them in. */
  async sendNow(paneId: string): Promise<void> {
    const pane = this.requirePane(paneId);
    if (!hasCurrentSnapshot(pane)) throw new Error("Wait for the chat to catch up before sending the message now.");
    await this.request(chatSendNow(this.target(pane)));
  }

  async answer(paneId: string, requestId: string, answer: MessageInitShape<typeof ChatAnswerSchema>): Promise<void> {
    await this.request(chatAnswer(this.target(this.requirePane(paneId)), requestId, answer));
  }

  async setOptions(paneId: string, options: MessageInitShape<typeof ChatOptionsSchema>): Promise<void> {
    await this.request(chatSetOptions(this.target(this.requirePane(paneId)), options));
  }

  /** `/btw` and `/side`: answers the pane the fork opened in. */
  async sideFork(paneId: string, question: string): Promise<string> {
    const response = await this.request(chatSideFork(this.target(this.requirePane(paneId)), question));
    return response.chat?.forkedPaneId ?? "";
  }

  /**
   * Fork from here: the conversation through the end of the turn `itemId` is
   * in, as a new chat. Answers the pane the fork opened in; a refusal throws.
   */
  async fork(paneId: string, itemId: string): Promise<string> {
    const response = await this.request(chatFork(this.target(this.requirePane(paneId)), itemId));
    return response.chat?.forkedPaneId ?? "";
  }

  /** Stops one of the pane's background tasks (`ChatState.background`). It leaves the list by a later state event. */
  async stopTask(paneId: string, taskId: string): Promise<void> {
    await this.request(chatStopTask(this.target(this.requirePane(paneId)), taskId));
  }

  /** Keep the result on the exact row that asked. A replacement invalidates it. */
  async loadTool(paneId: string, item: ChatItem): Promise<void> {
    const pane = this.requirePane(paneId);
    const key = item.tool?.detailsKey;
    if (!key || !hasCurrentSnapshot(pane) || !pane.items.includes(item)) return;
    const hold = this.holds.get(paneId);
    const response = await this.request(chatToolDetails(this.target(pane), item.id, key));
    const tool = response.chat?.tool;
    if (!tool) throw new Error("Tool details unavailable.");
    if (hold !== this.holds.get(paneId)) return;
    this.update(paneId, (held) => ({
      ...held,
      items: held.items.map((row) => row === item ? { ...row, tool } : row),
    }));
  }

  /** The page before what the pane holds. */
  async loadOlder(paneId: string): Promise<void> {
    const pane = this.pane(paneId);
    if (!pane || !hasCurrentSnapshot(pane) || pane.loadingOlder || pane.olderCursor === "") return;
    const snapshotSeq = pane.snapshotSeq;
    const cursor = pane.olderCursor;
    const hold = this.holds.get(paneId);
    this.update(paneId, (held) => ({ ...held, loadingOlder: true }));
    let response: Response;
    try {
      response = await this.request(chatLoadOlder(this.target(pane), cursor));
    } catch (error) {
      if (this.holds.get(paneId) !== hold) return;
      this.update(paneId, (held) => ({ ...held, loadingOlder: false }));
      // The cursor is from before a rewind or a trim: a fresh snapshot has the current one.
      if (error instanceof HostError && error.code === "chat_cursor_invalid") this.open(paneId);
      else throw error;
      return;
    }
    // The screen let go and came back: this page answers the earlier hold.
    if (this.holds.get(paneId) !== hold) return;
    const chat = response.chat;
    this.takePage(paneId, { snapshotSeq, cursor, revision: chat?.revision ?? 0n, older: chat?.older ?? [], olderCursor: chat?.olderCursor ?? "" });
  }

  private takePage(paneId: string, page: OlderPage): void {
    const pane = this.pane(paneId);
    if (!pane) return;
    const outcome = applyOlderPage(pane, page);
    this.put(outcome.pane);
    if (outcome.kind === "refetch") {
      this.update(paneId, (held) => ({ ...held, loadingOlder: false }));
      void this.loadOlder(paneId).catch(() => undefined);
    }
  }

  // ---- helpers -------------------------------------------------------------------

  private target(pane: ChatPane): ChatTarget {
    return { paneId: pane.paneId, expectedServerIdentity: pane.serverIdentity || this.options.serverIdentity() };
  }

  private requirePane(paneId: string): ChatPane {
    const pane = this.pane(paneId);
    if (!pane) throw new Error("This chat is not open.");
    return pane;
  }

  private live(): ChatConnection | null {
    const connection = this.options.getConnection();
    return connection && connection.state === "connected" ? connection : null;
  }

  private request(request: Request): Promise<Response> {
    const connection = this.live();
    if (!connection) return Promise.reject(new Error("Not connected."));
    return connection.request(request);
  }

  private fireAndForget(request: Request, what: string, paneId: string): void {
    const connection = this.live();
    if (!connection) return;
    connection.request(request).catch((error: unknown) => {
      this.log(`chat.${what}.failed pane=${paneId} ${error instanceof HostError ? error.code : error instanceof Error ? error.name : "error"}`);
    });
  }

  private put(pane: ChatPane): void {
    this.options.store.setState((state) => ({ ...state, panes: { ...state.panes, [pane.paneId]: pane } }));
  }

  private update(paneId: string, change: (pane: ChatPane) => ChatPane): void {
    const pane = this.pane(paneId);
    if (pane) this.put(change(pane));
  }

  private remove(paneId: string): void {
    this.options.store.setState((state) => {
      const panes = { ...state.panes };
      delete panes[paneId];
      return { ...state, panes };
    });
  }

  private log(line: string): void {
    this.options.log?.(`[muxflow] ${line}`);
  }
}

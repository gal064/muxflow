import { ChatTurnState } from "../../protocol/gen/chat_pb";
import type { VoiceController } from "../voice/VoiceController";
import type { ChatStore, ChatStoreState } from "./ChatClient";
import { hasCurrentSnapshot, turnOf } from "./chatModel";
import { newestReplyEnd } from "./messageRules";
import { isBusy } from "./steps";

/** Observe the same snapshot and optimistic sends as the timeline, including updates between React renders. */
export function followChatReplies(store: ChatStore, paneId: string, controller: VoiceController, isConnected: () => boolean): () => void {
  // A refused send, rewind or short-lived idle snapshot can expose the preceding reply again.
  // Once the next turn starts, that answer stays dismissed.
  let lastCompleted: string | undefined;
  // Returning with voice already on can expose a reply that finished off screen.
  // Keep its player available. Explicitly enabling voice still picks up a keyboard reply.
  let returningInVoice = store.getState().voiceMode[paneId] === true;
  let manualReply: string | undefined;
  const sync = (state: ChatStoreState, previous?: ChatStoreState) => {
    const pane = state.panes[paneId];
    const before = previous?.panes[paneId];
    const enabled = state.voiceMode[paneId] === true;
    if (previous && pane === before && enabled === (previous.voiceMode[paneId] === true)) return;
    let retire: string | undefined;
    // A truncate keeps a prefix of the old timeline. Its exposed answer is history,
    // even if the pane stays busy until a later state event.
    if (pane && before && pane.items.length < before.items.length && pane.items.at(-1)?.id === before.items[pane.items.length - 1]?.id) {
      const retained = newestReplyEnd(pane.items, ChatTurnState.IDLE, false);
      if (retained && retained.id !== lastCompleted) {
        lastCompleted = retained.id;
        retire = retained.id;
      }
    }
    if (pane && (pane.outgoing.length > 0 || pane.state?.turn === ChatTurnState.WORKING)) retire = lastCompleted;
    const current = hasCurrentSnapshot(pane);
    const reply = current && pane?.state?.turn === ChatTurnState.IDLE
      ? newestReplyEnd(pane.items, pane.state.turn, pane.outgoing.length > 0)
      : undefined;
    if (!enabled) returningInVoice = false;
    // A restarted provider can send an empty idle snapshot before it restores history.
    if (returningInVoice && pane && current && isConnected() && (reply || isBusy(turnOf(pane)) || pane.outgoing.length > 0)) {
      manualReply = reply?.id;
      returningInVoice = false;
    }
    if (reply) lastCompleted = reply.id;
    if (!reply || !reply.text.trim() || retire) {
      controller.dismissChatReply(retire);
      return;
    }
    void controller.syncChatReply(enabled, reply.id, reply.text, Number(reply.atUnixMillis), returningInVoice || reply.id === manualReply);
  };
  sync(store.getState());
  return store.subscribe(sync);
}

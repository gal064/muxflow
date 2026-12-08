import { ChatTurnState } from "../../protocol/gen/chat_pb";
import type { VoiceController } from "../voice/VoiceController";
import type { ChatStore, ChatStoreState } from "./ChatClient";
import { newestReplyEnd } from "./messageRules";

/** Observe the same snapshot and optimistic sends as the timeline, including updates between React renders. */
export function followChatReplies(store: ChatStore, paneId: string, controller: VoiceController): () => void {
  // A refused send, rewind or short-lived idle snapshot can expose the preceding reply again.
  // Once the next turn starts, that answer stays dismissed.
  let lastRequested: string | undefined;
  let dismissed: string | undefined;
  const sync = (state: ChatStoreState, previous?: ChatStoreState) => {
    const pane = state.panes[paneId];
    const enabled = state.voiceMode[paneId] === true;
    if (previous && pane === previous.panes[paneId] && enabled === (previous.voiceMode[paneId] === true)) return;
    if (pane && (pane.outgoing.length > 0 || pane.state?.turn === ChatTurnState.WORKING)) dismissed = lastRequested;
    const reply = enabled && pane?.status === "open" && !pane.resyncing && pane.state?.turn === ChatTurnState.IDLE
      ? newestReplyEnd(pane.items, pane.state.turn, pane.outgoing.length > 0)
      : undefined;
    if (!reply || !reply.text.trim() || reply.id === dismissed) {
      controller.dismissChatReply();
      return;
    }
    lastRequested = reply.id;
    void controller.speakReply(reply.id, reply.text, Number(reply.atUnixMillis));
  };
  sync(store.getState());
  return store.subscribe(sync);
}

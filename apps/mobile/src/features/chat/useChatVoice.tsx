// Voice in a chat: the shared voice mode (../voice/useVoiceMode), with a
// chat's routing. Each finished reply is read aloud with VOICE_SPEAK, so the
// controller registers nothing with the host and no reply is pushed twice.

import { useLayoutEffect, useMemo } from "react";
import { useStore } from "zustand";

import { ChatConnection, ChatTurnState } from "../../protocol/gen/chat_pb";
import { useVoiceMode, type TypeIntoPane, type VoiceModeParts, type VoiceRouting } from "../voice/useVoiceMode";
import { sessionStore } from "../../store/sessionStore";
import { canStop, hasCurrentSnapshot, turnOf, withDictation, type ChatPane } from "./chatModel";
import { chatClient, chatStore } from "./chatRuntime";
import { talkingWith, talkStore } from "../talk/talkRuntime";
import { followChatReplies } from "./followChatReplies";
import { readDraft, writeDraft } from "./drafts";

export type ChatVoiceParts = VoiceModeParts;

export function useChatVoice({ paneId, sessionId, serverIdentity, pane, focused, voiceMode, connected, stopping, sendsNow, onStop, onKeyboard, dictate, park }: {
  paneId: string;
  sessionId: string;
  serverIdentity: string;
  pane: ChatPane | undefined;
  focused: boolean;
  voiceMode: boolean;
  connected: boolean;
  /** Stop was pressed and the turn has not stopped yet. */
  stopping: boolean;
  /** A message waits behind the turn: Stop is Send now. */
  sendsNow: boolean;
  onStop: () => void;
  /** Leaves voice mode for the reply field. */
  onKeyboard: () => void;
  /** Sends a dictated transcript as Send would. */
  dictate: (text: string) => Promise<void>;
  /** Puts a voice message that was not sent at the end of the reply field. */
  park: (text: string) => void;
}): ChatVoiceParts | undefined {
  const routing = useMemo((): VoiceRouting => ({
    chat: true,
    inVoiceMode: () => chatStore.getState().voiceMode[paneId] === true,
    // Voice mode sends what was said; a dictation goes with the reply field's draft and files.
    send: (text) => chatClient.sendConfirmed(paneId, text),
    // The chat was left before its dictation came back: it goes with the
    // chat's kept draft, which leaves the field as Send takes it, and comes
    // back if the message did not go. Leaving dropped the files.
    orphan: async (text) => {
      const draft = readDraft(serverIdentity, paneId);
      writeDraft(serverIdentity, paneId, "");
      let sent = false;
      try {
        sent = await chatClient.sendConfirmed(paneId, withDictation(draft, text));
        return sent;
      } finally {
        if (!sent && readDraft(serverIdentity, paneId) === "") writeDraft(serverIdentity, paneId, draft);
      }
    },
    // The take holds the chat, so leaving its screen does not close it; only the pane going does.
    canSubmit: (target) => {
      const status = chatClient.pane(target)?.status;
      return status !== undefined && status !== "gone";
    },
    hold: () => chatClient.acquire(paneId),
    park: (text) => writeDraft(serverIdentity, paneId, withDictation(readDraft(serverIdentity, paneId), text)),
  }), [paneId, serverIdentity]);
  const dictateText = useMemo(() => (text: string, _typeIntoPane: TypeIntoPane) => dictate(text), [dictate]);
  const { parts, controller } = useVoiceMode({
    paneId,
    sessionId,
    serverIdentity,
    voiceMode,
    connected,
    gone: pane?.status === "gone",
    screenHint: chatHint(pane),
    working: canStop(pane, connected),
    waiting: turnOf(pane) === ChatTurnState.WAITING,
    stopping: stopping || !connected || !hasCurrentSnapshot(pane),
    sendsNow,
    onStop,
    onKeyboard,
    dictate: dictateText,
    park,
    routing,
  });

  // A talk with this chat follows its replies itself, with or without this screen.
  const talking = useStore(talkStore, (s) => talkingWith(s.active, serverIdentity, paneId));
  // Settle ownership before focus can autoplay a cached reply.
  useLayoutEffect(() => {
    if (!focused || talking || !controller || controller.isDisposed) return;
    return followChatReplies(chatStore, paneId, controller, () => sessionStore.getState().connection.state === "connected");
  }, [controller, focused, paneId, talking]);

  return parts;
}

/** Why a chat that is still on screen takes no message now; empty when it does. */
function chatHint(pane: ChatPane | undefined): string {
  if (pane?.state?.connection === ChatConnection.ENDED || pane?.state?.connection === ChatConnection.FAILED) return "The agent has stopped";
  if (!hasCurrentSnapshot(pane)) return "Waiting for the chat…";
  return "";
}

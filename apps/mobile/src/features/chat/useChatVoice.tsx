// Voice in a chat: the shared voice mode (../voice/useVoiceMode), with a
// chat's routing. Each finished reply is read aloud with VOICE_SPEAK, so the
// controller registers nothing with the host and no reply is pushed twice.

import { useLayoutEffect, useMemo } from "react";

import { ChatConnection, ChatTurnState } from "../../protocol/gen/chat_pb";
import { toast } from "../../session/connectionManager";
import { useVoiceMode, type TypeIntoPane, type VoiceModeParts, type VoiceRouting } from "../voice/useVoiceMode";
import { sessionStore } from "../../store/sessionStore";
import { hasCurrentSnapshot, turnOf, withDictation, type ChatPane } from "./chatModel";
import { chatClient, chatStore } from "./chatRuntime";
import { followChatReplies } from "./followChatReplies";
import { readDraft, writeDraft } from "./drafts";

export type ChatVoiceParts = VoiceModeParts;

export function useChatVoice({ paneId, sessionId, serverIdentity, pane, focused, voiceMode, connected, stopping, sendsNow, onStop, onKeyboard, dictate }: {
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
}): ChatVoiceParts | undefined {
  const routing = useMemo((): VoiceRouting => ({
    chat: true,
    inVoiceMode: () => chatStore.getState().voiceMode[paneId] === true,
    // Voice mode sends what was said; a dictation goes with the reply field's draft and files.
    send: (text) => chatClient.send(paneId, text),
    // The chat was left before its dictation came back: it waits in the
    // chat's reply field, after what was typed there, rather than going
    // without it.
    orphan: async (text) => {
      writeDraft(serverIdentity, paneId, withDictation(readDraft(serverIdentity, paneId), text));
      toast("Your dictation is in the chat's reply field.");
    },
    canSubmit: (target) => chatClient.pane(target)?.status === "open",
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
    working: turnOf(pane) === ChatTurnState.WORKING,
    stopping: stopping || !connected || !hasCurrentSnapshot(pane),
    sendsNow,
    onStop,
    onKeyboard,
    dictate: dictateText,
    routing,
  });

  // Settle ownership before focus can autoplay a cached reply.
  useLayoutEffect(() => {
    if (!focused || !controller || controller.isDisposed) return;
    return followChatReplies(chatStore, paneId, controller, () => sessionStore.getState().connection.state === "connected");
  }, [controller, focused, paneId]);

  return parts;
}

/** Why a chat that is still on screen takes no message now; empty when it does. */
function chatHint(pane: ChatPane | undefined): string {
  if (pane?.state?.connection === ChatConnection.ENDED || pane?.state?.connection === ChatConnection.FAILED) return "The agent has stopped";
  if (!hasCurrentSnapshot(pane)) return "Waiting for the chat…";
  return "";
}

// A talk: hands-free voice with one agent, for as long as the user wants it.
// Like a call it belongs to the app, not to a screen: it goes on when the
// agent's screen is left, another app is in front or the phone is locked, and
// ends only when it is hung up (the Talk switch, End in the bar or the
// notification, leaving voice mode) or the agent goes.
//
// It adds no way of its own to reach the agent: the pane's `VoiceController`
// transcribes, sends and reads replies aloud as it does for hold-to-talk, and
// a chat's message is expedited with the chat's own Send now.

import { AppState } from "react-native";

import { backgroundTimer } from "../../session/backgroundTimer";
import { toast } from "../../session/connectionManager";
import { log } from "../../session/log";
import { sessionStore } from "../../store/sessionStore";
import { agentForPane } from "../agents/agentViews";
import { canStop, SEND_NOW_SETTLE_MS, STOP_WAIT_MS, stopAction } from "../chat/chatModel";
import { chatClient, chatStore } from "../chat/chatRuntime";
import { followChatReplies } from "../chat/followChatReplies";
import type { VoiceController } from "../voice/VoiceController";
import { voiceRegistry } from "../voice/voiceRegistry";
import { voiceStore } from "../voice/voiceStore";
import { talkNative } from "./native";
import { talkPhase, type TalkPhase } from "./talkDriver";
import { onTalkAction, talkDriver, talkLiveStore, talkStore, type ActiveTalk } from "./talkRuntime";
import { createTalkSendNow } from "./talkSendNow";

export interface TalkStart {
  paneId: string;
  sessionId: string;
  serverIdentity: string;
  title: string;
  /** The pane's voice session. */
  controller: VoiceController;
  /** Whether the pane is in voice mode now, with or without its screen (`VoiceRouting.inVoiceMode`). */
  inVoiceMode: () => boolean;
}

interface Running {
  owner: symbol;
  controller: VoiceController;
  inVoiceMode: () => boolean;
  cleanups: Array<() => void>;
}

let running: Running | undefined;

/** Starts a talk with an agent. One that is on with another agent ends first. */
export function startTalk(start: TalkStart): void {
  const engine = talkNative();
  const { controller, paneId } = start;
  if (!engine || controller.isDisposed) return;
  endTalk();
  const owner = Symbol("talk");
  const chat = controller.forChat;
  const active: ActiveTalk = { paneId, sessionId: start.sessionId, serverIdentity: start.serverIdentity, title: start.title, chat };
  const cleanups: Array<() => void> = [];
  running = { owner, controller, inVoiceMode: start.inVoiceMode, cleanups };
  // From here the engine has the microphone and the player (`sharedAudio` hands both over on this change).
  talkStore.setState({ active });

  const connected = (): boolean => sessionStore.getState().connection.state === "connected";
  let sendNow: ReturnType<typeof createTalkSendNow> | undefined;
  if (chat) {
    // The chat stays open and its replies are read aloud whatever screen is in front.
    cleanups.push(chatClient.acquire(paneId));
    cleanups.push(followChatReplies(chatStore, paneId, controller, connected));
    sendNow = createTalkSendNow({
      action: () => stopAction(chatClient.pane(paneId), false),
      working: () => canStop(chatClient.pane(paneId), connected()),
      subscribe: (listener) => chatStore.subscribe(listener),
      sendNow: () => chatClient.sendNow(paneId),
      timer: backgroundTimer,
      watchMs: STOP_WAIT_MS,
      answerMs: STOP_WAIT_MS,
      settleMs: SEND_NOW_SETTLE_MS,
      log,
    });
    cleanups.push(() => sendNow?.dispose());
  }

  talkDriver.attach(owner, {
    transcribe: (audio, durationMs) => controller.transcribeClip(audio, durationMs),
    submit: async (text) => {
      const sent = await controller.submitTalkText(text);
      if (sent) sendNow?.sent();
      return sent;
    },
    replyText: () => controller.latestReplySpeech,
    pauseReply: () => controller.pause(),
    resumeReply: () => controller.resume(),
    stopReply: () => controller.stop(),
  });
  // After the driver has it: a reply that waits unplayed is then held for the microphone, not read before it.
  controller.setTalking(true);

  // The notification keeps the talk alive off screen and says what it is doing. It starts once the
  // microphone runs: its service is of the microphone type, which Android refuses before the permission.
  const title = `Talking with ${start.title}`;
  let shown: { body: string; muted: boolean } | undefined;
  let refused = false;
  const sync = (): void => {
    if (running?.owner !== owner) return;
    if (controller.isDisposed) {
      endTalk();
      return;
    }
    const error = talkLiveStore.getState().error;
    if (error) {
      toast(error);
      endTalk();
      return;
    }
    const next = notificationLine(active);
    if (shown === undefined) {
      if (!talkLiveStore.getState().running) return;
      // Refused because the app was off screen at that moment: asked again once it is in front.
      if (refused && AppState.currentState !== "active") return;
      try {
        engine.showSession(title, next.body, next.muted);
        shown = next;
        refused = false;
      } catch (error) {
        // Android refused the service: the talk still works while the app is in front.
        refused = true;
        log(`talk notification refused: ${error instanceof Error ? error.name : typeof error}`);
      }
      return;
    }
    if (next.body === shown.body && next.muted === shown.muted) return;
    shown = next;
    engine.updateSession(title, next.body, next.muted);
  };
  cleanups.push(talkLiveStore.subscribe(sync));
  // The controller is disposed with its session entry (the agent's pane went, the host was left).
  cleanups.push(voiceStore.subscribe(sync));
  // The agent's state, and the connection's.
  if (chat) cleanups.push(chatStore.subscribe(sync));
  cleanups.push(sessionStore.subscribe(sync));
  log(`talk started chat=${chat}`);
}

/** Hangs up. A no-op when no talk is on. */
export function endTalk(): void {
  const ending = running;
  if (!ending) return;
  running = undefined;
  for (const cleanup of ending.cleanups.reverse()) cleanup();
  talkDriver.detach(ending.owner);
  // The microphone and the player are the app's again.
  talkStore.setState({ active: undefined });
  ending.controller.setTalking(false);
  // A terminal's replies are pushed by the host only in voice mode: a talk that outlived it lets go now.
  if (!ending.inVoiceMode()) void voiceRegistry.release(ending.controller);
  // Whatever voice screen is in front readies its own microphone again.
  voiceRegistry.rearm();
  try {
    talkNative()?.hideSession();
  } catch {
    // The service was never up.
  }
  log("talk ended");
}

export function setTalkMuted(muted: boolean): void {
  talkDriver.setMuted(muted);
}

onTalkAction((action) => {
  if (action === "end") endTalk();
  else setTalkMuted(!talkLiveStore.getState().muted);
});

/** The agent is working on something, as its screen's working line would say. */
export function talkAgentWorking(active: ActiveTalk): boolean {
  if (active.chat) return canStop(chatClient.pane(active.paneId), sessionStore.getState().connection.state === "connected");
  return agentForPane(sessionStore.getState(), active.paneId)?.lifecycle === "working";
}

/** What the bar and the notification say: as the surface, a lost connection comes first. */
export function talkStatus(active: ActiveTalk, phase: TalkPhase): string {
  if (phase !== "muted" && sessionStore.getState().connection.state !== "connected") return "Not connected";
  return talkStatusWord(phase, talkAgentWorking(active));
}

/** What the talk is doing, in the words the bar and the notification use. */
export function talkStatusWord(phase: TalkPhase, working: boolean): string {
  switch (phase) {
    case "off":
    case "starting":
      return "Starting";
    case "muted":
      return "Microphone off";
    case "hearing":
      return "Hearing you";
    case "transcribing":
    case "sending":
      return "Sending";
    case "speaking":
      return "Agent is talking";
    case "listening":
      return working ? "Working" : "Listening";
  }
}

function notificationLine(active: ActiveTalk): { body: string; muted: boolean } {
  const live = talkLiveStore.getState();
  return { body: talkStatus(active, talkPhase(live)), muted: live.muted };
}

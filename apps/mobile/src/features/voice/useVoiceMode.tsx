// Voice in an agent's screen, the chat's or the terminal's
// (mobile-voice-mock.html). The reply field's mic does two things: a hold
// dictates one message, sent as Send would send it with what is typed and
// attached; a tap turns voice mode on, where the talk pane takes the reply
// field's place and each finished reply is read aloud. One `VoiceController`
// per pane does the recording, transcription and playback for both.
//
// A chat reads its own replies aloud with VOICE_SPEAK and registers nothing
// with the host. A terminal's agent has its replies pushed by the host, which
// it registers for while in voice mode.
//
// The microphone is only made ready while it can be used: in voice mode, or
// from the moment a finger is on the mic until its take is sent. Readying it
// takes the audio session (other apps duck, a headset moves to its call
// profile) and asks for the permission the first time, which opening a screen
// must not do.
//
// Voice mode's Talk switch starts a talk with the agent (features/talk):
// hands-free, and the app's rather than this screen's. While one is on, the
// talk pane shows its surface in the hold surface's place.

import { useFocusEffect, useIsFocused } from "expo-router";
import { activateKeepAwakeAsync, deactivateKeepAwake, useKeepAwake } from "expo-keep-awake";
import { useCallback, useEffect, useState, type ReactNode } from "react";
import { AppState, BackHandler, Platform, View } from "react-native";
import { useStore } from "zustand";

import { androidConnectionServices } from "../../session/AndroidConnectionServices";
import { backgroundTimer } from "../../session/backgroundTimer";
import { getConnection, toast } from "../../session/connectionManager";
import { log } from "../../session/log";
import { muxflowSsh } from "../../ssh/MuxflowSsh";
import { prefsStore } from "../../store/prefsStore";
import { sessionStore } from "../../store/sessionStore";
import { agentForPane, agentTitle } from "../agents/agentViews";
import { ChatReplyRow, ChatVoicePane } from "../chat/ui/ChatVoiceParts";
import type { ComposerDictation } from "../chat/ui/ComposerMic";
import { talkNative } from "../talk/native";
import { talkingWith, talkStore } from "../talk/talkRuntime";
import { endTalk, startTalk } from "../talk/talkSession";
import { sharedAudio } from "./sharedAudio";
import type { VoiceController } from "./VoiceController";
import { VoiceFullScreen } from "./VoiceFullScreen";
import { useVoice } from "./voiceHooks";
import { voiceHint } from "./voiceHint";
import { voiceRegistry } from "./voiceRegistry";
import { VoiceStatusCard } from "./VoiceStatusCard";
import { latestReply } from "./voiceStore";

export interface VoiceModeParts {
  /** Voice mode: the setup card, until voice is ready on the host. */
  status: ReactNode;
  /** Voice mode: the newest reply's player. */
  reply: ReactNode;
  replyItemId?: string | undefined;
  /** Voice mode: the talk pane, in the reply field's place once `ready`. */
  pane: ReactNode;
  /** Voice is set up on the host. */
  ready: boolean;
  /** The reply field's hold to dictate. */
  dictation: ComposerDictation;
}

/**
 * Types a transcript into the pane and submits it, as a terminal agent is
 * talked to. False when the agent left before the Enter, which is then not sent.
 */
export type TypeIntoPane = (text: string) => Promise<boolean>;

/**
 * Where a transcript goes. These outlive the screen, as the registry's
 * controller does, so they are the pane's, not the screen's.
 */
export interface VoiceRouting {
  /** A chat's controller: it reads its own replies aloud and registers nothing with the host. */
  chat: boolean;
  /** Whether the pane is in voice mode now, with or without its screen. */
  inVoiceMode: () => boolean;
  /** Voice mode's transcript. */
  send: (text: string, typeIntoPane: TypeIntoPane) => Promise<boolean | void>;
  /** A dictation that came back after its screen was left. */
  orphan: (text: string, typeIntoPane: TypeIntoPane) => Promise<boolean | void>;
  /** Rechecked after transcription and before Enter. */
  canSubmit: (paneId: string) => boolean;
  /** Taken at release and let go once the take has landed or failed, so leaving the screen does not close what it goes to. */
  hold?: () => () => void;
  /** Keeps a transcript that was not sent, when its screen is not there to take it. */
  park?: (text: string) => void;
}

/** Its own tag, so a take ending does not release voice mode's lock. */
const TAKE_WAKE_TAG = "muxflow-voice-take";

/**
 * What the screen on display does with a transcript, per pane: a dictation is
 * sent with the draft and the files, and one that was not sent goes back to
 * the reply field. Kept here rather than in the controller's options because
 * the registry's controller outlives the screen that made it.
 */
interface ScreenRoute {
  dictate: (text: string, typeIntoPane: TypeIntoPane) => Promise<boolean | void>;
  park?: (text: string) => void;
}
const screenRoutes = new Map<string, ScreenRoute>();

export function useVoiceMode({ paneId, sessionId, serverIdentity, voiceMode, connected, gone, screenHint, working, waiting, stopping, sendsNow = false, onStop, onKeyboard, dictate, park, routing }: {
  paneId: string;
  sessionId: string;
  serverIdentity: string;
  voiceMode: boolean;
  connected: boolean;
  /** The agent has left: nothing can be said to it. */
  gone: boolean;
  /** Why the screen takes no message now, when it is not one `voiceHint` knows; empty when it does. */
  screenHint: string;
  working: boolean;
  /** The agent waits for the user (a question or a permission), which full screen covers. */
  waiting: boolean;
  /** Stop was pressed and the turn has not stopped yet. */
  stopping: boolean;
  /** A message waits behind the turn: Stop is Send now. */
  sendsNow?: boolean;
  onStop: () => void;
  /** Leaves voice mode for the reply field. */
  onKeyboard: () => void;
  /** Sends a dictated transcript as Send would. */
  dictate: (text: string, typeIntoPane: TypeIntoPane) => Promise<boolean | void>;
  /** Puts a transcript that was not sent back in the reply field. */
  park?: (text: string) => void;
  routing: VoiceRouting;
}): { parts: VoiceModeParts | undefined; controller: VoiceController | undefined } {
  useEffect(() => {
    const screen: ScreenRoute = { dictate, park };
    screenRoutes.set(paneId, screen);
    return () => {
      if (screenRoutes.get(paneId) === screen) screenRoutes.delete(paneId);
    };
  }, [dictate, paneId, park]);

  const { chat, inVoiceMode, send, orphan, canSubmit, hold, park: parkOffScreen } = routing;
  const open = useCallback((): VoiceController => {
    // A pane that changed between chat and terminal keeps no controller of the other kind.
    const existing = voiceRegistry.get(paneId);
    if (existing && existing.forChat !== chat) void voiceRegistry.end(paneId);
    return voiceRegistry.open({
      serverIdentity,
      paneId,
      sessionId,
      getConnection,
      ...sharedAudio(),
      appInForeground: () => AppState.currentState === "active",
      appInBackground: () => AppState.currentState === "background",
      canPlayScreenOff: () => Platform.OS === "android" && prefsStore.getState().voicePlayScreenOff && androidConnectionServices().isScreenOffOrLocked(),
      backgroundTimer: backgroundTimer(),
      canSubmit,
      keepAlive: () => muxflowSsh().keepAlive(),
      playbackRate: prefsStore.getState().voicePlaybackRate,
      // Set from voice mode and the preference below; a dictation plays nothing.
      autoPlay: false,
      // Asked at release: a take said in voice mode is voice mode's even if it is left before the take lands.
      route: () => {
        const voice = inVoiceMode();
        return {
          submit: (text, typeIntoPane) => {
            if (voice) return send(text, typeIntoPane);
            const screen = screenRoutes.get(paneId);
            return screen ? screen.dictate(text, typeIntoPane) : orphan(text, typeIntoPane);
          },
          park: (text) => {
            const keep = screenRoutes.get(paneId)?.park ?? parkOffScreen;
            keep?.(text);
            return keep !== undefined;
          },
          end: hold?.(),
        };
      },
      registerWithHost: !chat,
      toast,
      log,
    });
  }, [canSubmit, chat, hold, inVoiceMode, orphan, paneId, parkOffScreen, send, serverIdentity, sessionId]);
  // The registry keeps one controller per pane. It outlives a reconnect, so
  // a brief drop does not cancel a take or stop a reply; one disposed
  // meanwhile (host forgotten, server replaced) is replaced once connected.
  const [controller, setController] = useState<VoiceController | undefined>(undefined);
  useEffect(() => {
    if ((!controller || controller.isDisposed) && connected) setController(open());
  }, [connected, controller, open]);
  const playbackRate = useStore(prefsStore, (s) => s.voicePlaybackRate);
  const autoPlay = useStore(prefsStore, (s) => s.voiceAutoPlay);
  const tipDone = useStore(prefsStore, (s) => s.chatMicTipDone);
  const keepAwake = useStore(prefsStore, (s) => s.voiceKeepAwake);

  const sessionKey = controller?.sessionKey ?? "";
  const phase = useVoice((s) => s.sessions[sessionKey]?.phase ?? "idle");
  const reply = useVoice((s) => latestReply(s.sessions[sessionKey]));
  const readiness = useVoice((s) => s.hostStatus.readiness);
  const recorderError = useVoice((s) => s.recorderError);
  const [pressing, setPressing] = useState(false);
  // The screen stays on only while this screen is the one in front.
  const focused = useIsFocused();

  // Full screen (mobile-driving-voice-mock.html) is this screen's: leaving
  // voice mode or the screen ends it, and it shows only with the talk pane,
  // which a screen whose pane went no longer draws.
  const [fullScreenOn, setFullScreen] = useState(false);
  const fullScreen = fullScreenOn && voiceMode && readiness === "ready" && !gone;
  useEffect(() => {
    if (!voiceMode) setFullScreen(false);
  }, [voiceMode]);
  // Android's Back minimizes it rather than leaving the agent.
  useEffect(() => {
    if (!fullScreen || !focused) return undefined;
    const subscription = BackHandler.addEventListener("hardwareBackPress", () => {
      setFullScreen(false);
      return true;
    });
    return () => subscription.remove();
  }, [focused, fullScreen]);
  // Full screen hides the screen's own working line, so it times the turn itself, from when this phone saw it start.
  const [workingSince, setWorkingSince] = useState<number | undefined>(undefined);
  useEffect(() => setWorkingSince(working ? Date.now() : undefined), [working]);
  // The pane's height in its place, kept while it is full screen, so the terminal or the conversation under it is not resized.
  const [paneHeight, setPaneHeight] = useState(0);

  // A take on keeps the screen on whatever the preference says: the screen
  // going off takes the app out of the foreground, which cancels the take.
  // The preference is for voice mode's wait between takes.
  const taking = focused && phase !== "idle";
  useEffect(() => {
    if (!taking) return undefined;
    void activateKeepAwakeAsync(TAKE_WAKE_TAG).catch(() => undefined);
    return () => void deactivateKeepAwake(TAKE_WAKE_TAG).catch(() => undefined);
  }, [taking]);

  // A talk with this agent, or with another one. The other's has the microphone
  // and the player: here nothing is recorded and no reply starts by itself.
  const talking = useStore(talkStore, (s) => talkingWith(s.active, serverIdentity, paneId));
  const talkElsewhere = useStore(talkStore, (s) => (s.active !== undefined && !talkingWith(s.active, serverIdentity, paneId) ? s.active.title : undefined));
  // Leaving voice mode hangs up, however it was left.
  useEffect(() => {
    if (talking && !voiceMode) endTalk();
  }, [talking, voiceMode]);

  useEffect(() => controller?.setPlaybackRate(playbackRate), [controller, playbackRate]);
  // Before the focus below, which plays a reply that waits when autoplay is on.
  useEffect(() => controller?.setAutoPlay(voiceMode && autoPlay && talkElsewhere === undefined), [autoPlay, controller, talkElsewhere, voiceMode]);
  useEffect(() => controller?.setTalkElsewhere(talkElsewhere !== undefined), [controller, talkElsewhere]);

  // Outside voice mode the host is asked whether voice is set up, without
  // warming it, so a hold can say why it records nothing.
  useEffect(() => {
    if (controller && !controller.isDisposed && connected && readiness === "unknown") void controller.refreshStatus(false, true);
  }, [connected, controller, readiness]);

  // A terminal's replies are pushed by the host only in voice mode: a
  // dictation registers nothing, and leaving voice mode or the screen ends it.
  useEffect(() => {
    if (!voiceMode || !controller || controller.isDisposed) return undefined;
    const live = controller;
    return () => void voiceRegistry.release(live);
  }, [controller, voiceMode]);

  const active = voiceMode || pressing || phase !== "idle";
  useFocusEffect(useCallback(() => {
    if (!controller || controller.isDisposed || !active) return undefined;
    const live = controller;
    live.focus(voiceMode);
    const subscription = AppState.addEventListener("change", (next) => {
      if (next === "active") live.onAppActive();
      else live.onAppInactive();
      if (next === "background") live.onAppBackground();
    });
    return () => {
      subscription.remove();
      live.blur();
      // A press the screen lost without its release (navigation) is over.
      setPressing(false);
    };
  }, [active, controller, voiceMode]));

  if (!controller) return { parts: undefined, controller };
  const blocked = (connected && !gone ? screenHint : "") || voiceHint({ connected, gone, readiness, recorderError });
  const hint = blocked || (talkElsewhere !== undefined ? `Talk is on with ${talkElsewhere}` : "");
  const live = controller;
  const toggleTalk = (): void => {
    if (talking) {
      endTalk();
      return;
    }
    const state = sessionStore.getState();
    const agent = agentForPane(state, paneId);
    startTalk({ paneId, sessionId, serverIdentity, title: agent ? agentTitle(state, agent) : state.windows[state.panes[paneId]?.windowId ?? ""]?.name || "the agent", controller: live, inVoiceMode });
  };
  const replyRow = reply ? <ChatReplyRow controller={controller} message={reply} /> : null;
  const talk = (
    <ChatVoicePane
      controller={controller}
      fullScreen={fullScreen}
      hint={hint}
      onFullScreen={() => setFullScreen(!fullScreen)}
      onKeyboard={onKeyboard}
      onStop={onStop}
      onTipDone={() => prefsStore.getState().setChatMicTipDone()}
      phase={phase}
      sendsNow={sendsNow}
      stopping={stopping}
      // Starting one needs an agent that takes a message; ending one needs nothing.
      talk={talkNative() === null ? undefined : { on: talking, disabled: !talking && blocked !== "", onToggle: toggleTalk }}
      tip={!tipDone}
      working={working}
    />
  );
  return {
    controller,
    parts: {
      status: <VoiceStatusCard connected={connected} controller={controller} />,
      replyItemId: reply?.chatItemId,
      reply: replyRow,
      pane: (
        <>
          {/* A talk too, while its agent's screen is in front: it is watched, not held. Locking the phone does not end it. */}
          {(keepAwake || fullScreen || talking) && focused ? <VoiceWakeLock /> : null}
          {fullScreen ? (
            <>
              <View style={{ height: paneHeight }} />
              <VoiceFullScreen reply={replyRow} waiting={waiting} working={working} workingSince={workingSince}>{talk}</VoiceFullScreen>
            </>
          ) : (
            <View onLayout={(event) => setPaneHeight(event.nativeEvent.layout.height)}>{talk}</View>
          )}
        </>
      ),
      ready: readiness === "ready",
      dictation: {
        phase,
        refusal: hint,
        taught: tipDone,
        onPressIn: () => setPressing(true),
        onRelease: () => setPressing(false),
        onBegin: () => {
          prefsStore.getState().setChatMicTipDone();
          live.beginUtterance();
        },
        onSubmit: () => void live.endUtterance(),
        onLock: () => live.lockUtterance(),
        onCancel: () => void live.cancelUtterance(),
        onRefused: (refused) => {
          toast(refused);
          // A check that failed quietly on opening is tried again.
          if (readiness === "unknown" && connected) void live.refreshStatus(false, true);
        },
      },
    },
  };
}

/** Keeps the screen on while the talk pane shows, when the preference asks for it, and always in full screen. */
function VoiceWakeLock() {
  useKeepAwake("muxflow-voice-mode", { suppressDeactivateWarnings: true });
  return null;
}

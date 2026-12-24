// The one recorder, player, file and haptics adapter for the app, created when
// the first voice surface renders (§2c: nothing audio-related loads before
// that). The Voice screen and a chat in voice mode share it.

import { AppState, Platform } from "react-native";

import { log } from "../../session/log";
import { talkNative } from "../talk/native";
import { switchingPlayer, switchingRecorder, switchingTones } from "../talk/talkPorts";
import { talkActive, talkDriver, talkStore } from "../talk/talkRuntime";
import { watchPlayer } from "./audioDiag";
import { createAudioHold, type AudioHoldDriver } from "./audioHold";
import { createExpoFiles } from "./files";
import { createExpoHaptics } from "./haptics";
import { createExpoPlayer } from "./player";
import { createExpoRecorder } from "./recorder";
import { createExpoTones, type VoiceTones } from "./tones";

/** Long enough for the longest tone (165 ms) to finish before other audio comes back. */
const RELEASE_GRACE_MS = 400;
/**
 * iOS: expo-audio turns the session off 100 ms after a player is removed when
 * no other player keeps it, which lets other audio resume while a replaced
 * reply's player goes mid voice mode. The hold takes it back after that.
 */
const REFRESH_AFTER_PLAYER_RELEASE_MS = 250;

let audio: ReturnType<typeof createAudio> | undefined;

export function sharedAudio() {
  audio ??= createAudio();
  return audio;
}

function createAudio() {
  const focus = nativeAudioFocus();
  log(`diag build=${DIAGNOSTIC_BUILD} platform=${Platform.OS} | ${audioSnapshot()}`);
  // Not during a talk, for any voice screen: its engine pauses other apps turn by turn, and a
  // whole-screen pause on top of that would keep music off and pause the talk's own replies.
  const audioHold = createAudioHold({ activate: () => (talkActive() ? undefined : focus.activate()), deactivate: () => focus.deactivate() }, {
    graceMs: () => (AppState.currentState === "active" ? RELEASE_GRACE_MS : 0),
    log,
  });
  AppState.addEventListener("change", (next) => {
    if (next !== "active") audioHold.flush();
  });
  const player = watchPlayer(createExpoPlayer(), { log, snapshot: audioSnapshot });
  const heldPlayer: typeof player = {
    ...player,
    release: () => {
      player.release();
      if (!audioHold.held) return;
      // EXPERIMENT (diagnostic build): iOS only. On Android the hold never goes when a player
      // does, and asking for it again takes the audio from a reply that has already started:
      // Android pauses that reply and it never resumes, while the screen still shows it playing.
      if (Platform.OS === "ios") setTimeout(() => audioHold.refresh(), REFRESH_AFTER_PLAYER_RELEASE_MS);
      else log("diag hold not re-requested after the player was released (experiment)");
    },
  };
  const tones = createExpoTones();
  // A tone after voice mode was left (a take that landed late) would pause other audio again for a moment.
  const heldTones: VoiceTones = {
    sent: () => {
      if (audioHold.held) tones.sent();
    },
    working: () => {
      if (audioHold.held) tones.working();
    },
    failed: () => {
      if (audioHold.held) tones.failed();
    },
  };
  const recorder = createExpoRecorder(log);
  // A talk (features/talk) has the microphone and plays the replies on its own engine. Starting or
  // ending one hands both over: the side being left lets go at once, and the ports below follow.
  let talking = talkActive();
  talkStore.subscribe(() => {
    const next = talkActive();
    if (next === talking) return;
    talking = next;
    if (next) {
      recorder.release();
      player.release();
      // Given back before the engine asks for its own, so the music's app hears that it may play.
      void focus.deactivate();
    } else {
      talkDriver.player.release();
      // A voice screen in front pauses other audio for itself again.
      audioHold.refresh();
    }
  });
  return {
    recorder: switchingRecorder(recorder, talkActive),
    player: switchingPlayer(heldPlayer, talkDriver.player, talkActive),
    files: createExpoFiles(),
    haptics: createExpoHaptics(),
    tones: switchingTones(heldTones, (name) => talkNative()?.playTone(name), talkActive),
    audioHold,
  };
}

interface NativeVoiceAudioFocus {
  /** Synchronous on Android, so the pause is taken before a reply that starts right after it. */
  holdVoiceAudioFocus(): boolean | Promise<boolean>;
  releaseVoiceAudioFocus(): void | Promise<void>;
  // DIAGNOSTIC BUILD, Android only.
  voiceAudioSnapshot?(): string;
  addListener?(event: "onVoiceAudioFocus", listener: (event: { state: string }) => void): { remove(): void };
}

/** Says which build a pasted log came from. */
const DIAGNOSTIC_BUILD = "0.1.59-rc.2 talk-audio diagnostics";

function nativeVoiceAudio(): NativeVoiceAudioFocus {
  return require("../../../modules/muxflow-ssh").default as NativeVoiceAudioFocus;
}

/** DIAGNOSTIC BUILD: where the phone's audio is going, in one line. Empty on iOS. */
function audioSnapshot(): string {
  if (Platform.OS !== "android") return "";
  try {
    return nativeVoiceAudio().voiceAudioSnapshot?.() ?? "";
  } catch {
    return "snapshot failed";
  }
}

/**
 * The pause itself is native (`muxflow-ssh`): iOS holds the app's audio
 * session active, Android holds transient audio focus. expo-audio gives the
 * pause back after every reply and takes none for the recorder on Android.
 */
function nativeAudioFocus(): AudioHoldDriver {
  const native = nativeVoiceAudio();
  const granted = (held: boolean): void => {
    if (!held) throw new Error("refused by the OS");
  };
  if (Platform.OS === "android") {
    // DIAGNOSTIC BUILD: Android took the hold away, or gave it back.
    native.addListener?.("onVoiceAudioFocus", (event) => log(`diag hold ${event.state} | ${audioSnapshot()}`));
  }
  return {
    activate: () => {
      if (Platform.OS === "android") log(`diag hold requested | before: ${audioSnapshot()}`);
      const held = native.holdVoiceAudioFocus();
      return typeof held === "boolean" ? granted(held) : held.then(granted);
    },
    deactivate: () => {
      if (Platform.OS === "android") log(`diag hold given back | before: ${audioSnapshot()}`);
      return native.releaseVoiceAudioFocus();
    },
  };
}

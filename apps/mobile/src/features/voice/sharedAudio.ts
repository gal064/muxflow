// The one recorder, player, file and haptics adapter for the app, created when
// the first voice surface renders (§2c: nothing audio-related loads before
// that). The Voice screen and a chat in voice mode share it.

import { AppState } from "react-native";

import { log } from "../../session/log";
import { talkNative } from "../talk/native";
import { switchingPlayer, switchingRecorder, switchingTones } from "../talk/talkPorts";
import { talkActive, talkDriver, talkStore } from "../talk/talkRuntime";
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
  // Not during a talk, for any voice screen: its engine pauses other apps turn by turn, and a
  // whole-screen pause on top of that would keep music off and pause the talk's own replies.
  const audioHold = createAudioHold({ activate: () => (talkActive() ? undefined : focus.activate()), deactivate: () => focus.deactivate() }, {
    graceMs: () => (AppState.currentState === "active" ? RELEASE_GRACE_MS : 0),
    log,
  });
  AppState.addEventListener("change", (next) => {
    if (next !== "active") audioHold.flush();
  });
  const player = createExpoPlayer();
  const heldPlayer: typeof player = {
    ...player,
    release: () => {
      player.release();
      if (audioHold.held) setTimeout(() => audioHold.refresh(), REFRESH_AFTER_PLAYER_RELEASE_MS);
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
}

/**
 * The pause itself is native (`muxflow-ssh`): iOS holds the app's audio
 * session active, Android holds transient audio focus. expo-audio gives the
 * pause back after every reply and takes none for the recorder on Android.
 */
function nativeAudioFocus(): AudioHoldDriver {
  const native = require("../../../modules/muxflow-ssh").default as NativeVoiceAudioFocus;
  const granted = (held: boolean): void => {
    if (!held) throw new Error("refused by the OS");
  };
  return {
    activate: () => {
      const held = native.holdVoiceAudioFocus();
      return typeof held === "boolean" ? granted(held) : held.then(granted);
    },
    deactivate: () => native.releaseVoiceAudioFocus(),
  };
}

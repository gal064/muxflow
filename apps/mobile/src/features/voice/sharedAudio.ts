// The one recorder, player, file and haptics adapter for the app, created when
// the first voice surface renders (§2c: nothing audio-related loads before
// that). The Voice screen and a chat in voice mode share it.

import { AppState, Platform } from "react-native";

import { log } from "../../session/log";
import { talkNative, type NativeTalkModule } from "../talk/native";
import { carAwarePlayer, switchingRecorder } from "../talk/talkPorts";
import { talkActive, talkDriver, talkStore } from "../talk/talkRuntime";
import { createAudioHold, type AudioHoldDriver } from "./audioHold";
import { createExpoFiles } from "./files";
import { createExpoHaptics } from "./haptics";
import { createExpoPlayer } from "./player";
import { createExpoRecorder } from "./recorder";
import { createExpoTones, type VoiceTones } from "./tones";

/**
 * Long enough for the longest tone (165 ms) to finish before other audio comes
 * back. Android pauses other audio for each take (`audioHoldPerTake`), and a
 * Bluetooth headset is given a second to leave call mode after a recording:
 * music that came back sooner would play at call quality.
 */
const RELEASE_GRACE_MS = Platform.OS === "android" ? 1_000 : 400;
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
  // Android: talk mode's engine plays the tones, with or without a talk. Its tones take no pause of
  // their own, so one that sounds after a take's pause was given back does not stop the music
  // again, and in a car they play as assistant audio, which is heard there (`carAwarePlayer`).
  const engine = talkNative();
  const tones = engine ? engineTones(engine) : heldTones(createExpoTones(), audioHold);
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
    player: carAwarePlayer(heldPlayer, talkDriver.player, talkActive, () => engine?.carAudio() === true),
    files: createExpoFiles(),
    haptics: createExpoHaptics(),
    tones,
    audioHold,
    // iOS keeps other audio paused for as long as voice mode is in use: its recorder takes the audio session when it arms.
    audioHoldPerTake: Platform.OS === "android",
  };
}

function engineTones(engine: NativeTalkModule): VoiceTones {
  return { sent: () => engine.playTone("sent"), working: () => engine.playTone("working"), failed: () => engine.playTone("failed") };
}

/** iOS: a tone after voice mode was left (a take that landed late) would pause other audio again for a moment. */
function heldTones(tones: VoiceTones, audioHold: { readonly held: boolean }): VoiceTones {
  return {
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
}

interface NativeVoiceAudioFocus {
  /** Synchronous on Android, so the pause is taken before a reply that starts right after it. */
  holdVoiceAudioFocus(): boolean | Promise<boolean>;
  releaseVoiceAudioFocus(): void | Promise<void>;
}

/**
 * The pause itself is native (`muxflow-ssh`): iOS holds the app's audio
 * session active for as long as voice mode is in use; Android holds transient
 * audio focus for each take, since expo-audio takes none for the recorder
 * there. A reply pauses other audio itself while it plays.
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

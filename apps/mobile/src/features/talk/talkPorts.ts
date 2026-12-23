// Voice mode's audio ports while a talk is on: each hands to the app's own
// implementation (expo-audio) when no talk is on and to talk mode's engine
// when one is, so a controller made before the talk follows it.

import type { VoicePlayer, VoiceRecorder } from "../voice/audioPorts";
import type { VoiceTones } from "../voice/tones";

export function switchingPlayer(app: VoicePlayer, talk: VoicePlayer, talkOn: () => boolean): VoicePlayer {
  const now = (): VoicePlayer => (talkOn() ? talk : app);
  return {
    load: (uri) => now().load(uri),
    play: () => now().play(),
    pause: () => now().pause(),
    stop: () => now().stop(),
    seek: (positionMs) => now().seek(positionMs),
    // Both keep the speed, so whichever plays next has it.
    setRate: (rate) => {
      app.setRate(rate);
      talk.setRate(rate);
    },
    // Each reports only while it plays.
    onStatus: (listener) => {
      const offApp = app.onStatus(listener);
      const offTalk = talk.onStatus(listener);
      return () => {
        offApp();
        offTalk();
      };
    },
    release: () => now().release(),
  };
}

/**
 * During a talk the engine has the microphone, so hold-to-talk's recorder
 * does nothing: preparing it would take the microphone back and set the
 * phone's audio mode under the engine.
 */
export function switchingRecorder(app: VoiceRecorder, talkOn: () => boolean): VoiceRecorder {
  return {
    prepare: () => (talkOn() ? Promise.resolve() : app.prepare()),
    record: () => {
      if (talkOn()) throw new Error("Talk is on: there is no hold to talk.");
      app.record();
    },
    stop: () => (talkOn() ? Promise.resolve({ uri: null, durationMs: 0 }) : app.stop()),
    // A prepare that was under way when the talk began lands after it: that one is still let go.
    release: () => {
      if (!talkOn() || app.state?.() !== "unprepared") app.release();
    },
    state: () => (talkOn() ? "unprepared" : app.state?.() ?? "unprepared"),
  };
}

/** During a talk the tones play on the engine's audio path. */
export function switchingTones(app: VoiceTones, talk: (name: keyof VoiceTones) => void, talkOn: () => boolean): VoiceTones {
  const play = (name: keyof VoiceTones) => () => {
    if (talkOn()) talk(name);
    else app[name]();
  };
  return { sent: play("sent"), working: play("working"), failed: play("failed") };
}

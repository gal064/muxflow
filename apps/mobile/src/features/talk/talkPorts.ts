// Voice mode's audio ports while a talk is on: each hands to the app's own
// implementation (expo-audio) when no talk is on and to talk mode's engine
// when one is, so a controller made before the talk follows it. In a car the
// engine plays voice mode's replies with no talk on as well.

import type { VoicePlayer, VoiceRecorder } from "../voice/audioPorts";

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
 * As `switchingPlayer`, and with no talk on a reply loaded while `car()` also
 * plays on the engine. Android Auto's music channel stays silent for a few
 * seconds after music stops, and a reply's start is what stops the music, so
 * the app's player (media audio) is not heard there; the engine plays a car's
 * replies as assistant audio. Decided as each reply is loaded, so a reply
 * stays on the player it began on.
 */
export function carAwarePlayer(app: VoicePlayer, talk: VoicePlayer, talkOn: () => boolean, car: () => boolean): VoicePlayer {
  let carReply = false;
  const routed = switchingPlayer(app, talk, () => talkOn() || carReply);
  return {
    ...routed,
    load: (uri) => {
      const next = !talkOn() && car();
      if (next !== carReply) {
        // The reply the other player holds is over. A talk's player is the talk's to let go.
        if (!talkOn()) routed.release();
        carReply = next;
      }
      routed.load(uri);
    },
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

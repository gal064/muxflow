// DIAGNOSTIC BUILD ONLY (branch diag/talk-audio). Logs what the walkie-talkie
// reply player really does, next to what the app asked of it, so a reply that
// shows as playing but is not heard can be told apart: paused by Android
// (another request took the audio), playing but not advancing, or playing and
// advancing with the sound going somewhere unexpected. No audio, no words.

import type { PlayerStatus, VoicePlayer } from "./audioPorts";

/** A pause this soon after the app asked for one is the app's own. */
const OWN_CALL_WINDOW_MS = 500;
const TICK_EVERY_MS = 2_000;
/** Playing, yet the position has not moved for this long. */
const STALLED_AFTER_MS = 1_500;

export interface AudioDiagDeps {
  log(line: string): void;
  /** One line on where the phone's audio is going; empty where there is none (iOS). */
  snapshot(): string;
  now?: () => number;
}

export function watchPlayer(player: VoicePlayer, deps: AudioDiagDeps): VoicePlayer {
  const now = deps.now ?? Date.now;
  /** The last call that stops sound by itself (pause, stop, release, load), and when. */
  let lastStop = "";
  let lastStopAt = Number.NEGATIVE_INFINITY;
  let playing = false;
  let lastTickAt = 0;
  let movedAt = 0;
  let lastPosition = -1;
  let stalled = false;
  const note = (line: string, withSnapshot = false): void => {
    const snapshot = withSnapshot ? deps.snapshot() : "";
    deps.log(`diag player ${line}${snapshot ? ` | ${snapshot}` : ""}`);
  };
  const called = (name: string, withSnapshot = false): void => {
    if (name !== "play") {
      lastStop = name;
      lastStopAt = now();
    }
    note(`app:${name}`, withSnapshot);
  };
  const at = (status: PlayerStatus): string => `at ${status.positionMs}ms of ${status.durationMs}ms`;
  player.onStatus((status) => {
    const time = now();
    if (status.playing && !playing) {
      playing = true;
      // Only what the app asks from here on can explain this playback stopping.
      lastStopAt = Number.NEGATIVE_INFINITY;
      lastTickAt = time;
      movedAt = time;
      lastPosition = status.positionMs;
      stalled = false;
      note(`PLAYING ${at(status)}`, true);
      return;
    }
    if (!status.playing && playing) {
      playing = false;
      if (status.finished) {
        note(`finished ${at(status)}`, true);
        return;
      }
      const own = time - lastStopAt <= OWN_CALL_WINDOW_MS;
      note(own ? `stopped playing ${at(status)} (the app asked: ${lastStop})` : `PAUSED BY ANDROID, not by the app, ${at(status)}`, true);
      return;
    }
    if (!playing) {
      if (status.finished) note(`finished ${at(status)}`);
      return;
    }
    if (status.positionMs !== lastPosition) {
      lastPosition = status.positionMs;
      movedAt = time;
      if (stalled) {
        stalled = false;
        note(`moving again ${at(status)}`, true);
      }
    } else if (!stalled && time - movedAt >= STALLED_AFTER_MS) {
      stalled = true;
      note(`PLAYING BUT NOT ADVANCING ${at(status)}`, true);
    }
    if (time - lastTickAt >= TICK_EVERY_MS) {
      lastTickAt = time;
      note(`still playing ${at(status)}`, true);
    }
  });
  return {
    ...player,
    load: (uri) => {
      called("load");
      // Whatever was playing is replaced.
      playing = false;
      player.load(uri);
    },
    play: () => {
      called("play", true);
      player.play();
    },
    pause: () => {
      called("pause");
      player.pause();
    },
    stop: () => {
      called("stop");
      player.stop();
    },
    release: () => {
      called("release");
      // A released player reports nothing more.
      playing = false;
      player.release();
    },
  };
}

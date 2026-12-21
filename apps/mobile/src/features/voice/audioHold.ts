// The counted hold behind `VoiceAudioHold` (audioPorts.ts), without expo: the
// platform side (`sharedAudio.ts`) only says how to take and give back the
// pause. The Voice screen and a chat in voice mode share one, so the pause is
// taken by the first holder and given back after the last.

import type { VoiceAudioHold } from "./audioPorts";

export interface AudioHoldDriver {
  /** Other apps' audio pauses. */
  activate(): Promise<void> | void;
  /** Other apps' audio may resume. */
  deactivate(): Promise<void> | void;
}

export interface AudioHoldOptions {
  /**
   * How long a release waits before the pause is given back. A short wait lets
   * a closing tone finish and absorbs a release followed at once by an acquire
   * (a screen re-focusing); in the background it must be 0, because JS timers
   * stop there and other audio would stay paused.
   */
  graceMs?: () => number;
  log?: (line: string) => void;
}

export interface CountedAudioHold extends VoiceAudioHold {
  /** The app left the foreground: a release still waiting out its grace is applied now. */
  flush(): void;
  /** Takes the pause again while held, after something else may have given it back. */
  refresh(): void;
}

export function createAudioHold(driver: AudioHoldDriver, options: AudioHoldOptions = {}): CountedAudioHold {
  let holders = 0;
  /** What the driver was last told: true after `activate`. */
  let applied = false;
  let grace: ReturnType<typeof setTimeout> | undefined;
  /**
   * A driver call still running. The next waits for it, so a quick release and
   * acquire cannot land reversed; otherwise calls are made at once, so on
   * Android the pause is taken before a reply that starts right after it.
   */
  let busy = false;
  const settle = (): void => {
    if (busy) return;
    const want = holders > 0;
    if (want === applied) return;
    applied = want;
    const done = (failure: unknown, failed: boolean): void => {
      if (!failed) {
        options.log?.(`voice.audio ${want ? "held" : "released"}`);
        return;
      }
      options.log?.(`voice.audio.${want ? "hold" : "release"}.failed ${failure instanceof Error ? failure.message : String(failure)}`);
      // A refused pause (a phone call is on) is asked for again at the next acquire, not in a loop.
      if (want) applied = false;
    };
    let pending: Promise<void> | void;
    try {
      pending = want ? driver.activate() : driver.deactivate();
    } catch (error) {
      done(error, true);
      return;
    }
    if (!pending) {
      done(undefined, false);
      return;
    }
    busy = true;
    let failed = false;
    pending
      .then(() => done(undefined, false), (error: unknown) => {
        failed = true;
        done(error, true);
      })
      .finally(() => {
        busy = false;
        if (!failed || !want) settle();
      });
  };
  const clearGrace = (): void => {
    if (grace !== undefined) clearTimeout(grace);
    grace = undefined;
  };
  return {
    acquire() {
      holders += 1;
      clearGrace();
      settle();
    },
    release() {
      if (holders === 0) return;
      holders -= 1;
      if (holders > 0) return;
      clearGrace();
      const wait = options.graceMs?.() ?? 0;
      if (wait <= 0) {
        settle();
        return;
      }
      grace = setTimeout(() => {
        grace = undefined;
        settle();
      }, wait);
    },
    flush() {
      if (grace === undefined) return;
      clearGrace();
      settle();
    },
    refresh() {
      if (holders === 0 || !applied || busy) return;
      applied = false;
      settle();
    },
    get held() {
      return holders > 0;
    },
  };
}

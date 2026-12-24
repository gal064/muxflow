import { describe, expect, it } from "vitest";

import { watchPlayer } from "./audioDiag";
import type { PlayerStatus, VoicePlayer } from "./audioPorts";

function rig() {
  const lines: string[] = [];
  let listener: (status: PlayerStatus) => void = () => undefined;
  let time = 0;
  const inner: VoicePlayer = {
    load: () => undefined,
    play: () => undefined,
    pause: () => undefined,
    stop: () => undefined,
    seek: () => undefined,
    setRate: () => undefined,
    onStatus: (next) => {
      listener = next;
      return () => undefined;
    },
    release: () => undefined,
  };
  const player = watchPlayer(inner, { log: (line) => lines.push(line), snapshot: () => "snap", now: () => time });
  const status = (playing: boolean, positionMs: number, finished = false): void => listener({ playing, positionMs, durationMs: 9000, finished });
  return { lines, player, status, advance: (ms: number) => (time += ms) };
}

describe("the diagnostic reply-player watcher", () => {
  it("says Android paused a reply the app did not pause, even right after play", () => {
    const { lines, player, status, advance } = rig();
    player.load("a");
    player.play();
    advance(80);
    status(true, 0);
    advance(170);
    status(false, 120);
    expect(lines.at(-1)).toBe("diag player PAUSED BY ANDROID, not by the app, at 120ms of 9000ms | snap");
  });

  it("tells the app's own pause, a finished reply and a stall apart", () => {
    const { lines, player, status, advance } = rig();
    player.play();
    status(true, 0);
    player.pause();
    advance(50);
    status(false, 300);
    expect(lines.at(-1)).toContain("(the app asked: pause)");
    player.play();
    status(true, 300);
    advance(1600);
    status(true, 300);
    expect(lines.at(-1)).toContain("PLAYING BUT NOT ADVANCING");
    advance(100);
    status(false, 9000, true);
    expect(lines.at(-1)).toContain("finished at 9000ms");
  });
});

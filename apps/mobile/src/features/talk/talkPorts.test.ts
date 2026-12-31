import { describe, expect, it } from "vitest";

import type { PlayerStatus, VoicePlayer } from "../voice/audioPorts";
import { carAwarePlayer } from "./talkPorts";

class FakePlayer implements VoicePlayer {
  readonly calls: string[] = [];
  load(uri: string) { this.calls.push(`load ${uri}`); }
  play() { this.calls.push("play"); }
  pause() { this.calls.push("pause"); }
  stop() { this.calls.push("stop"); }
  seek(positionMs: number) { this.calls.push(`seek ${positionMs}`); }
  setRate(rate: number) { this.calls.push(`rate ${rate}`); }
  onStatus(_listener: (status: PlayerStatus) => void) { return () => undefined; }
  release() { this.calls.push("release"); }
}

function players() {
  const app = new FakePlayer();
  const engine = new FakePlayer();
  const state = { talk: false, car: false };
  const player = carAwarePlayer(app, engine, () => state.talk, () => state.car);
  return { app, engine, state, player };
}

describe("carAwarePlayer", () => {
  it("plays on the app's player away from a car, and on the engine during a talk", () => {
    const h = players();
    h.player.load("a");
    h.player.play();
    expect(h.app.calls).toEqual(["load a", "play"]);
    expect(h.engine.calls).toEqual([]);

    h.state.talk = true;
    h.player.load("b");
    h.player.play();
    expect(h.engine.calls).toEqual(["load b", "play"]);
    expect(h.app.calls).toEqual(["load a", "play"]);
  });

  it("plays a reply loaded in a car on the engine with no talk on, and lets the app's reply go", () => {
    const h = players();
    h.player.load("a");
    h.state.car = true;
    h.player.load("b");
    h.player.play();
    h.player.pause();
    expect(h.app.calls).toEqual(["load a", "release"]);
    expect(h.engine.calls).toEqual(["load b", "play", "pause"]);
  });

  it("keeps a reply on the player it was loaded on when the car connects or leaves under it", () => {
    const h = players();
    h.player.load("a");
    h.state.car = true;
    h.player.play();
    expect(h.app.calls).toEqual(["load a", "play"]);
    expect(h.engine.calls).toEqual([]);

    h.player.load("b");
    h.state.car = false;
    h.player.play();
    expect(h.engine.calls).toEqual(["load b", "play"]);
    // The next reply is back on the app's player, and the engine's is let go.
    h.player.load("c");
    expect(h.engine.calls).toEqual(["load b", "play", "release"]);
    expect(h.app.calls).toEqual(["load a", "play", "release", "load c"]);
  });

  it("does not let go of a talk's reply when one is loaded during a talk after a car reply", () => {
    const h = players();
    h.state.car = true;
    h.player.load("a");
    h.state.talk = true;
    h.player.load("b");
    // The engine's player, now the talk's, is not let go under it.
    expect(h.engine.calls).toEqual(["load a", "load b"]);
  });
});

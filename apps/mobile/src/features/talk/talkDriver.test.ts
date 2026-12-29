import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { PlayerStatus } from "../voice/audioPorts";
import { jsBackgroundTimer } from "../../protocol/backgroundTimer";
import { talkConfig, type NativeTalkModule, type TalkConfig, type TalkEvent } from "./native";
import { createTalkLiveStore, MERGE_WINDOW_MS, TalkDriver, talkPhase, type TalkTarget } from "./talkDriver";

/** The engine as the driver sees it: calls are recorded, events are fed by the test. */
function fakeEngine() {
  const calls: string[] = [];
  let listener: ((event: TalkEvent) => void) | undefined;
  const record = (name: string) => (...args: unknown[]): void => {
    calls.push(args.length > 0 && typeof args[0] !== "object" ? `${name}:${String(args[0])}` : name);
  };
  const engine: NativeTalkModule = {
    start: record("start") as (config: TalkConfig) => void,
    update: record("update") as (config: TalkConfig) => void,
    stop: record("stop"),
    setMuted: record("setMuted"),
    showSession: record("showSession"),
    updateSession: record("updateSession"),
    hideSession: record("hideSession"),
    load: record("load"),
    play: record("play"),
    pause: record("pause"),
    stopPlayback: record("stopPlayback"),
    seek: record("seek"),
    setRate: record("setRate"),
    release: record("release"),
    playTone: record("playTone"),
    carAudio: () => false,
    setDeviceKind: record("setDeviceKind"),
    forgetDevices: record("forgetDevices"),
    addListener: (_event, next) => {
      listener = next;
      return { remove: () => { listener = undefined; } };
    },
  };
  return { engine, calls, emit: (event: TalkEvent) => listener?.(event) };
}

const REPLY_SAYS = "All forty two tests pass now. Do you want me to open a pull request, or should I clean up the old helper first?";

function fakeTarget(transcripts: (string | Error)[]) {
  const calls: string[] = [];
  const sent: string[] = [];
  const target: TalkTarget = {
    replyText: () => REPLY_SAYS,
    transcribe: async () => {
      const next = transcripts.shift();
      if (next instanceof Error) throw next;
      return next === undefined ? "" : next;
    },
    submit: async (text) => {
      sent.push(text);
      return true;
    },
    pauseReply: () => calls.push("pause"),
    resumeReply: () => calls.push("resume"),
    stopReply: () => calls.push("stop"),
  };
  return { target, calls, sent };
}

function setup(transcripts: (string | Error)[] = []) {
  const native = fakeEngine();
  const live = createTalkLiveStore();
  const deleted: string[] = [];
  const actions: string[] = [];
  const driver = new TalkDriver({
    engine: () => native.engine,
    config: () => talkConfig("auto", "medium"),
    live,
    timer: () => jsBackgroundTimer,
    readClip: async () => new Uint8Array([1, 2, 3]),
    deleteClip: (uri) => deleted.push(uri),
    micPermission: async () => true,
    onAction: (action) => actions.push(action),
  });
  const voice = fakeTarget(transcripts);
  const owner = Symbol("test");
  return { ...native, live, driver, voice, owner, deleted, actions };
}

const status = (running: boolean, error: string | null = null): TalkEvent => ({
  type: "status", running, error, mode: "normal", music: "playing", inputDevice: "phone mic", otherAudio: false, phoneSpeaker: true, car: false, bluetooth: "none", replyAs: "media", link: "off", voiceInterrupt: true,
});
// One utterance at a time unless a test numbers them itself.
const speechStart = (duringPlayback = false, id = 1): TalkEvent => ({ type: "speechStart", id, duringPlayback });
const speechEnd = (uri: string, duringPlayback = false, id = 1): TalkEvent => ({ type: "speechEnd", id, uri, durationMs: 2000, speechMs: 1500, duringPlayback, peak: 0.9, mean: 0.8, levelDb: -30, openDb: -28, backgroundDb: -50 });
const playback = (state: "playing" | "paused" | "stopped" | "finished", source = "file:///reply.mp3"): TalkEvent => ({ type: "playback", state, source, positionMs: 500, durationMs: 4000, message: null });

/** Lets the driver's clip chain and its awaits run. */
async function settle(): Promise<void> {
  for (let turn = 0; turn < 12; turn += 1) await Promise.resolve();
}

describe("TalkDriver", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  async function attached(transcripts: (string | Error)[] = []) {
    const made = setup(transcripts);
    made.driver.attach(made.owner, made.voice.target);
    await settle();
    made.emit(status(true));
    return made;
  }

  it("starts the engine once the microphone is allowed", async () => {
    const made = await attached();
    // Unmuted first: a mute from the last session does not carry into this one.
    expect(made.calls.slice(0, 2)).toEqual(["setMuted:false", "start"]);
    expect(talkPhase(made.live.getState())).toBe("listening");
  });

  it("says why when the microphone is refused, and starts nothing", async () => {
    const native = fakeEngine();
    const live = createTalkLiveStore();
    const driver = new TalkDriver({ engine: () => native.engine, config: () => talkConfig("auto", "medium"), live, timer: () => jsBackgroundTimer, readClip: async () => new Uint8Array(), deleteClip: () => undefined, micPermission: async () => false });
    driver.attach(Symbol("refused"), fakeTarget([]).target);
    await settle();
    expect(native.calls).not.toContain("start");
    expect(live.getState().error).toBe("Talk needs the microphone permission.");
  });

  it("sends an utterance after the merge window", async () => {
    const made = await attached(["Run the tests."]);
    made.emit(speechStart());
    made.emit(speechEnd("file:///a.m4a"));
    await settle();
    expect(made.voice.sent).toEqual([]);
    vi.advanceTimersByTime(MERGE_WINDOW_MS);
    await settle();
    expect(made.voice.sent).toEqual(["Run the tests."]);
    expect(made.deleted).toEqual(["file:///a.m4a"]);
  });

  it("joins speech that resumes inside the merge window into one message", async () => {
    const made = await attached(["Fix the parser test.", "Then open a pull request."]);
    made.emit(speechStart());
    made.emit(speechEnd("file:///a.m4a"));
    await settle();
    vi.advanceTimersByTime(300);
    // The user goes on before the window closes.
    made.emit(speechStart());
    vi.advanceTimersByTime(2000);
    await settle();
    expect(made.voice.sent).toEqual([]);
    made.emit(speechEnd("file:///b.m4a"));
    await settle();
    vi.advanceTimersByTime(MERGE_WINDOW_MS);
    await settle();
    expect(made.voice.sent).toEqual(["Fix the parser test. Then open a pull request."]);
  });

  it("resumes a reply paused for speech in which nothing was said", async () => {
    const made = await attached([""]);
    made.emit(playback("playing"));
    made.emit(speechStart(true));
    made.emit({ type: "bargeIn", afterMs: 1800 });
    made.emit(playback("paused"));
    expect(made.voice.calls).toEqual(["pause"]);
    made.emit(speechEnd("file:///cough.m4a", true));
    await settle();
    expect(made.voice.calls).toEqual(["pause", "resume"]);
    expect(made.voice.sent).toEqual([]);
  });

  it("resumes a reply after a listening noise, and after a sound too short to be speech", async () => {
    const made = await attached(["Uh-huh."]);
    made.emit(speechStart(true));
    made.emit({ type: "bargeIn", afterMs: 1500 });
    made.emit(speechEnd("file:///uhhuh.m4a", true));
    await settle();
    expect(made.voice.calls).toEqual(["pause", "resume"]);

    made.emit(speechStart(true));
    made.emit({ type: "bargeIn", afterMs: 2500 });
    made.emit({ type: "speechDiscarded", id: 1, speechMs: 120, duringPlayback: true, dropped: false, peak: 0.7, mean: 0.8, levelDb: -30, openDb: -28, backgroundDb: -50 });
    await settle();
    expect(made.voice.calls).toEqual(["pause", "resume", "pause", "resume"]);
    expect(made.voice.sent).toEqual([]);
  });

  it("drops the reply and sends the words on a real interruption", async () => {
    const made = await attached(["No, use the other branch."]);
    made.emit(speechStart(true));
    made.emit({ type: "bargeIn", afterMs: 3000 });
    made.emit(speechEnd("file:///no.m4a", true));
    await settle();
    vi.advanceTimersByTime(MERGE_WINDOW_MS);
    await settle();
    expect(made.voice.calls).toEqual(["pause", "stop"]);
    expect(made.voice.sent).toEqual(["No, use the other branch."]);
  });

  it("answers a question the reply ended on instead of treating yes as a listening noise", async () => {
    const made = await attached(["Yes."]);
    made.emit(speechStart(true));
    made.emit({ type: "bargeIn", afterMs: 9000 });
    made.emit(speechEnd("file:///yes.m4a", true));
    await settle();
    vi.advanceTimersByTime(MERGE_WINDOW_MS);
    await settle();
    expect(made.voice.sent).toEqual(["Yes."]);
  });

  it("resumes a reply that heard itself, and never sends its words to the agent", async () => {
    const made = await attached(["Do you want me to open a pull request or should I clean up"]);
    made.emit(speechStart(true));
    made.emit({ type: "bargeIn", afterMs: 4000 });
    made.emit(speechEnd("file:///echo.m4a", true));
    await settle();
    vi.advanceTimersByTime(MERGE_WINDOW_MS);
    await settle();
    expect(made.voice.calls).toEqual(["pause", "resume"]);
    expect(made.voice.sent).toEqual([]);
  });

  it("holds a reply until the microphone session is up, then plays it", async () => {
    const made = setup();
    made.driver.attach(made.owner, made.voice.target);
    made.driver.player.load("file:///reply.mp3");
    made.driver.player.play();
    await settle();
    expect(made.calls).not.toContain("play");
    made.emit(status(true));
    expect(made.calls).toContain("play");
  });

  it("plays a held reply anyway when the microphone fails", async () => {
    const made = setup();
    made.driver.attach(made.owner, made.voice.target);
    made.driver.player.load("file:///reply.mp3");
    made.driver.player.play();
    await settle();
    made.emit(status(false, "The microphone could not be opened."));
    expect(made.calls).toContain("play");
  });

  it("silences the reply on a stop word and sends nothing", async () => {
    const made = await attached(["Stop."]);
    made.emit(speechStart(true));
    made.emit({ type: "bargeIn", afterMs: 2000 });
    made.emit(speechEnd("file:///stop.m4a", true));
    await settle();
    vi.advanceTimersByTime(MERGE_WINDOW_MS);
    await settle();
    expect(made.voice.calls).toEqual(["pause", "stop"]);
    expect(made.voice.sent).toEqual([]);
  });

  it("sends a stop word said away from a reply: it is for the agent", async () => {
    const made = await attached(["Stop."]);
    made.emit(speechStart());
    made.emit(speechEnd("file:///stop.m4a"));
    await settle();
    vi.advanceTimersByTime(MERGE_WINDOW_MS);
    await settle();
    expect(made.voice.sent).toEqual(["Stop."]);
  });

  it("does not resume while the user is still talking after a false alarm", async () => {
    const made = await attached(["", "Actually, wait for the build."]);
    made.emit(speechStart(true));
    made.emit({ type: "bargeIn", afterMs: 1200 });
    made.emit(speechEnd("file:///first.m4a", true));
    // The second utterance begins before the first one's transcript is back.
    made.emit(speechStart());
    await settle();
    expect(made.voice.calls).toEqual(["pause"]);
    made.emit(speechEnd("file:///second.m4a"));
    await settle();
    vi.advanceTimersByTime(MERGE_WINDOW_MS);
    await settle();
    // The words were real: the paused reply is dropped, not resumed over them.
    expect(made.voice.calls).toEqual(["pause", "stop"]);
    expect(made.voice.sent).toEqual(["Actually, wait for the build."]);
  });

  it("holds a reply that arrives mid-utterance until the user finishes", async () => {
    const made = await attached([""]);
    made.emit(speechStart());
    made.driver.player.load("file:///reply.mp3");
    made.driver.player.play();
    expect(made.calls).not.toContain("play");
    // A cough: nothing was said, so the reply is heard.
    made.emit(speechEnd("file:///cough.m4a"));
    await settle();
    expect(made.calls).toContain("play");
  });

  it("does not send a short sound the detector was never sure of, and resumes the reply it paused", async () => {
    const made = await attached(["Because they are nice."]);
    made.driver.player.load("file:///reply.mp3");
    made.driver.player.play();
    made.emit(playback("playing"));
    made.emit(speechStart(true));
    made.emit({ type: "bargeIn", afterMs: 1500 });
    made.emit({ type: "speechEnd", id: 1, uri: "file:///bump.m4a", durationMs: 900, speechMs: 350, duringPlayback: true, peak: 0.7, mean: 0.8, levelDb: -30, openDb: -28, backgroundDb: -50 });
    await settle();
    vi.advanceTimersByTime(MERGE_WINDOW_MS);
    await settle();
    expect(made.voice.sent).toEqual([]);
    expect(made.voice.calls).toEqual(["pause", "resume"]);
    expect(made.deleted).toContain("file:///bump.m4a");
  });

  it("sends a short word said clearly", async () => {
    const made = await attached(["Yes."]);
    made.emit(speechStart());
    made.emit({ type: "speechEnd", id: 1, uri: "file:///yes.m4a", durationMs: 700, speechMs: 350, duringPlayback: false, peak: 0.97, mean: 0.8, levelDb: -30, openDb: -28, backgroundDb: -50 });
    await settle();
    vi.advanceTimersByTime(MERGE_WINDOW_MS);
    await settle();
    expect(made.voice.sent).toEqual(["Yes."]);
  });

  it("drops a reply that arrived while a message was being said, and does not start it only to cut it", async () => {
    const made = await attached(["Also update the docs."]);
    made.emit(speechStart());
    made.driver.player.load("file:///reply.mp3");
    made.driver.player.play();
    made.emit(speechEnd("file:///also.m4a"));
    await settle();
    vi.advanceTimersByTime(MERGE_WINDOW_MS);
    await settle();
    expect(made.calls).not.toContain("play");
    expect(made.voice.calls).toEqual(["stop"]);
    expect(made.voice.sent).toEqual(["Also update the docs."]);
  });

  it("plays at once when nobody is talking, and reports the engine's playback to voice mode", async () => {
    const made = await attached();
    const seen: PlayerStatus[] = [];
    made.driver.player.onStatus((next) => seen.push(next));
    made.driver.player.setRate(1.5);
    made.driver.player.load("file:///reply.mp3");
    made.driver.player.play();
    expect(made.calls.slice(-3)).toEqual(["load:file:///reply.mp3", "setRate:1.5", "play"]);
    made.emit(playback("playing"));
    made.emit(playback("finished"));
    expect(seen.map((next) => [next.playing, next.finished])).toEqual([[true, false], [false, true]]);
  });

  it("resumes the reply when transcription fails, and sends nothing", async () => {
    const made = await attached([new Error("host busy")]);
    made.emit(speechStart(true));
    made.emit({ type: "bargeIn", afterMs: 900 });
    made.emit(speechEnd("file:///failed.m4a", true));
    await settle();
    expect(made.voice.calls).toEqual(["pause", "resume"]);
    expect(made.voice.sent).toEqual([]);
    expect(made.deleted).toEqual(["file:///failed.m4a"]);
    // The words are lost, and that is said aloud.
    expect(made.calls).toContain("playTone:failed");
  });

  it("does not take a late end of one utterance for the end of the next", async () => {
    const made = await attached(["Fix the parser test.", "Then open a pull request."]);
    made.emit(speechStart(false, 1));
    // The second utterance begins while the first one's clip is still being encoded.
    made.emit(speechStart(false, 2));
    made.emit(speechEnd("file:///a.m4a", false, 1));
    await settle();
    vi.advanceTimersByTime(5000);
    await settle();
    // Still talking: nothing is sent, and a reply would be held.
    expect(made.voice.sent).toEqual([]);
    expect(talkPhase(made.live.getState())).toBe("hearing");
    made.emit(speechEnd("file:///b.m4a", false, 2));
    await settle();
    vi.advanceTimersByTime(MERGE_WINDOW_MS);
    await settle();
    expect(made.voice.sent).toEqual(["Fix the parser test. Then open a pull request."]);
  });

  it("stops hearing when a mute or a restart drops the utterance, and resumes the reply it paused", async () => {
    const made = await attached();
    made.emit(playback("playing"));
    made.emit(speechStart(true, 7));
    made.emit({ type: "bargeIn", afterMs: 1500 });
    made.driver.setMuted(true);
    made.emit({ type: "speechDiscarded", id: 7, speechMs: 900, duringPlayback: true, dropped: true, peak: 0.9, mean: 0.8, levelDb: -30, openDb: -28, backgroundDb: -50 });
    await settle();
    expect(made.voice.calls).toEqual(["pause", "resume"]);
    // Nothing is held any more: the next reply plays at once.
    made.driver.player.load("file:///next.mp3");
    made.driver.player.play();
    expect(made.calls.at(-1)).toBe("play");
  });

  it("keeps a reply's pause when the player's last progress report crosses the interruption", async () => {
    const made = await attached([""]);
    made.emit(playback("playing"));
    made.emit(speechStart(true));
    made.emit({ type: "bargeIn", afterMs: 1800 });
    // Sent by the player just before it was paused, delivered just after.
    made.emit(playback("playing"));
    made.emit(playback("paused"));
    made.emit(speechEnd("file:///cough.m4a", true));
    await settle();
    expect(made.voice.calls).toEqual(["pause", "resume"]);
  });

  it("deletes a clip that arrives after the microphone was let go", async () => {
    const made = await attached();
    made.emit(speechStart());
    made.driver.detach(made.owner);
    made.emit(speechEnd("file:///orphan.m4a"));
    await settle();
    expect(made.deleted).toEqual(["file:///orphan.m4a"]);
    expect(made.voice.sent).toEqual([]);
  });

  it("stops the reply on a tap", async () => {
    const made = await attached();
    made.emit(playback("playing"));
    made.driver.interrupt();
    expect(made.voice.calls).toEqual(["stop"]);
  });

  it("stops the engine on detach and drops what was still on its way", async () => {
    const made = await attached(["Late words."]);
    made.emit(speechStart());
    made.emit(speechEnd("file:///late.m4a"));
    made.driver.detach(made.owner);
    await settle();
    vi.advanceTimersByTime(5000);
    await settle();
    expect(made.calls).toContain("stop");
    expect(made.voice.sent).toEqual([]);
    expect(made.deleted).toEqual(["file:///late.m4a"]);
    expect(talkPhase(made.live.getState())).toBe("off");
  });

  it("ignores a detach from a screen that no longer has the microphone", async () => {
    const made = await attached();
    made.driver.detach(Symbol("someone else"));
    expect(made.calls).not.toContain("stop");
    expect(made.driver.attached).toBe(true);
  });

  it("passes a changed audio preference to the engine while a target is attached, running or still starting", async () => {
    const made = setup();
    made.driver.configChanged();
    expect(made.calls).toEqual([]);
    made.driver.attach(made.owner, made.voice.target);
    await settle();
    // The microphone has not said it runs yet (it is starting, or restarting for the changed audio path).
    made.driver.configChanged();
    expect(made.calls.at(-1)).toBe("update");
  });

  it("says why the microphone failed", async () => {
    const made = await attached();
    made.emit(status(false, "The microphone could not be opened."));
    expect(made.live.getState()).toMatchObject({ running: false, error: "The microphone could not be opened." });
  });

  it("drops a lone filler said away from a reply instead of sending it", async () => {
    const made = await attached(["Um."]);
    made.emit(speechStart());
    made.emit(speechEnd("file:///um.m4a"));
    await settle();
    vi.advanceTimersByTime(MERGE_WINDOW_MS);
    await settle();
    expect(made.voice.sent).toEqual([]);
  });

  it("resumes a reply that heard a misheard piece of itself", async () => {
    // The reply says "clean up the old helper first"; the host heard the echo wrong.
    const made = await attached(["Clean up the old helpers."]);
    made.emit(speechStart(true));
    made.emit({ type: "bargeIn", afterMs: 4000 });
    made.emit(speechEnd("file:///echo.m4a", true));
    await settle();
    vi.advanceTimersByTime(MERGE_WINDOW_MS);
    await settle();
    expect(made.voice.calls).toEqual(["pause", "resume"]);
    expect(made.voice.sent).toEqual([]);
  });

  it("shows what was sent, and says so while it is on its way", async () => {
    const made = await attached(["Run the tests."]);
    made.emit(speechStart());
    made.emit(speechEnd("file:///a.m4a"));
    await settle();
    vi.advanceTimersByTime(MERGE_WINDOW_MS);
    await settle();
    expect(made.live.getState()).toMatchObject({ lastSent: "Run the tests.", busy: "idle" });
  });

  it("hands the notification's buttons on", async () => {
    const made = await attached();
    made.emit({ type: "action", action: "mute" });
    made.emit({ type: "action", action: "end" });
    expect(made.actions).toEqual(["mute", "end"]);
  });

  it("mutes only while a talk is on", async () => {
    const made = setup();
    made.driver.setMuted(true);
    expect(made.calls).toEqual([]);
    made.driver.attach(made.owner, made.voice.target);
    await settle();
    made.emit(status(true));
    made.driver.setMuted(true);
    expect(made.calls.at(-1)).toBe("setMuted:true");
    expect(talkPhase(made.live.getState())).toBe("muted");
  });
});

describe("talkConfig", () => {
  it("maps the Talk audio setting to the engine's audio path", () => {
    expect(talkConfig("auto", "medium").call).toBe(false);
    expect(talkConfig("call", "medium").call).toBe(true);
  });

  it("asks for surer, longer and louder speech at each threshold level", () => {
    const levels = (["low", "medium", "high", "extra"] as const).map((level) => talkConfig("auto", level));
    expect(levels.map((config) => [config.threshold, config.startMs, config.bargeMinMs, config.overDb])).toEqual([
      [0.5, 200, 350, 0],
      // What talks listened with before there was a setting.
      [0.6, 250, 400, 0],
      [0.7, 350, 500, 6],
      [0.8, 450, 600, 12],
    ]);
  });
});

describe("TalkDriver's log of what it heard", () => {
  function logged() {
    const made = fakeEngine();
    const lines: string[] = [];
    let config = talkConfig("auto", "medium");
    const driver = new TalkDriver({ engine: () => made.engine, config: () => config, live: createTalkLiveStore(), timer: () => jsBackgroundTimer, readClip: async () => new Uint8Array(), deleteClip: () => undefined, micPermission: async () => true, log: (line) => lines.push(line) });
    return { ...made, lines, driver, set: (next: typeof config) => (config = next) };
  }

  it("says the settings a talk listens with, and again when one changes", async () => {
    const made = logged();
    made.driver.attach(Symbol("owner"), fakeTarget([]).target);
    await settle();
    made.set(talkConfig("auto", "extra"));
    made.driver.configChanged();
    expect(made.lines).toEqual(["talk listening call=false threshold=0.6 startMs=250 overDb=0", "talk settings call=false threshold=0.8 startMs=450 overDb=12"]);
    expect(made.calls.at(-1)).toBe("update");
  });

  it("gives each utterance's numbers and none of its words", async () => {
    const made = logged();
    made.driver.attach(Symbol("owner"), fakeTarget(["Run the tests again."]).target);
    await settle();
    made.emit(status(true));
    made.emit(speechStart());
    made.emit({ type: "speechEnd", id: 1, uri: "file:///a.m4a", durationMs: 2000, speechMs: 1504, duringPlayback: false, peak: 0.97, mean: 0.826, levelDb: -31.4, openDb: -28.6, backgroundDb: -52.7 });
    await settle();
    made.emit(speechStart(false, 2));
    made.emit({ type: "speechDiscarded", id: 2, speechMs: 128, duringPlayback: false, dropped: false, peak: 0.7, mean: 0.66, levelDb: -40, openDb: -41, backgroundDb: null });
    await settle();
    expect(made.lines).toContain("talk heard 2 s: message: speech=1504 ms score=0.83/0.97 level=-31 dB opening=-29 dB background=-53 dB overReply=false");
    expect(made.lines).toContain("talk too short to be speech: speech=128 ms score=0.66/0.70 level=-40 dB opening=-41 dB background=? overReply=false");
    expect(made.lines.join("\n")).not.toContain("tests");
  });
});

describe("TalkDriver's log of the audio path", () => {
  it("says the path when it changes", () => {
    const made = fakeEngine();
    const lines: string[] = [];
    const driver = new TalkDriver({ engine: () => made.engine, config: () => talkConfig("auto", "medium"), live: createTalkLiveStore(), timer: () => jsBackgroundTimer, readClip: async () => new Uint8Array(), deleteClip: () => undefined, micPermission: async () => true, log: (line) => lines.push(line) });
    driver.attach(Symbol("owner"), fakeTarget([]).target);
    const car = { ...status(true), car: true, replyAs: "call", link: "up", voiceInterrupt: true, inputDevice: "Bluetooth call" } as TalkEvent;
    made.emit(car);
    made.emit(car);
    const audio = lines.filter((line) => line.startsWith("talk audio "));
    expect(audio).toEqual(["talk audio car=true bluetooth=none replyAs=call link=up voiceInterrupt=true mic=Bluetooth call out=phone mode=normal"]);
  });

  it("passes on what the user said a Bluetooth device is, and logs the kind only", () => {
    const made = fakeEngine();
    const lines: string[] = [];
    const driver = new TalkDriver({ engine: () => made.engine, config: () => talkConfig("auto", "medium"), live: createTalkLiveStore(), timer: () => jsBackgroundTimer, readClip: async () => new Uint8Array(), deleteClip: () => undefined, micPermission: async () => true, log: (line) => lines.push(line) });
    // No talk is on: there is no device to say it of.
    driver.setDeviceKind("speaker");
    expect(made.calls).not.toContain("setDeviceKind:speaker");
    driver.attach(Symbol("owner"), fakeTarget([]).target);
    made.emit({ ...status(true), phoneSpeaker: false, bluetooth: "unknown" } as TalkEvent);
    driver.setDeviceKind("speaker");
    expect(made.calls).toContain("setDeviceKind:speaker");
    made.emit({ ...status(true), phoneSpeaker: false, bluetooth: "speaker", voiceInterrupt: false } as TalkEvent);
    expect(lines.filter((line) => line.includes("bluetooth"))).toEqual([
      "talk audio car=false bluetooth=unknown replyAs=media link=off voiceInterrupt=true mic=phone mic out=other mode=normal",
      "talk bluetooth device said to be a speaker",
      "talk audio car=false bluetooth=speaker replyAs=media link=off voiceInterrupt=false mic=phone mic out=other mode=normal",
    ]);
  });
});

describe("TalkDriver's player with no talk on", () => {
  it("reports a reply that could not play as over, not as still playing", () => {
    const made = fakeEngine();
    const driver = new TalkDriver({ engine: () => made.engine, config: () => talkConfig("auto", "medium"), live: createTalkLiveStore(), timer: () => jsBackgroundTimer, readClip: async () => new Uint8Array(), deleteClip: () => undefined, micPermission: async () => true });
    const heard: Array<[boolean, boolean]> = [];
    driver.player.onStatus((state) => heard.push([state.playing, state.finished]));
    driver.player.load("file:///reply.mp3");
    driver.player.play();
    made.emit({ type: "playback", state: "failed", source: "file:///reply.mp3", positionMs: 0, durationMs: 0, message: "the phone's audio is in use" });
    expect(heard).toEqual([[false, true]]);
  });

  it("reports a reply's progress, so voice mode can play a car's replies on the engine", () => {
    const made = fakeEngine();
    const live = createTalkLiveStore();
    const driver = new TalkDriver({ engine: () => made.engine, config: () => talkConfig("auto", "medium"), live, timer: () => jsBackgroundTimer, readClip: async () => new Uint8Array(), deleteClip: () => undefined, micPermission: async () => true });
    const heard: boolean[] = [];
    driver.player.onStatus((status) => heard.push(status.finished));
    driver.player.load("file:///reply.mp3");
    driver.player.play();
    expect(made.calls).toEqual(["load:file:///reply.mp3", "setRate:1", "play"]);
    made.emit({ type: "playback", state: "finished", source: "file:///reply.mp3", positionMs: 900, durationMs: 900, message: null });
    expect(heard).toEqual([true]);
  });
});

import { create } from "@bufbuild/protobuf";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { BackgroundTimer } from "../../protocol/backgroundTimer";
import { ConnectionClosedError, HostError } from "../../protocol/HostConnection";
import { Operation, ResponseSchema, VoiceReadiness, VoiceResponseSchema, VoiceSpeechSchema, type VoiceSpeech } from "../../protocol/gen/envelope_pb";
import type { VoiceAudioHold } from "./audioPorts";
import type { VoiceHaptics } from "./haptics";
import type { VoiceTones } from "./tones";
import { VoiceRecorderCoordinator } from "./recorderCoordinator";
import { FakeConnection, FakeFiles, FakePlayer, FakeRecorder, speechResponse, statusResponse, transcriptResponse } from "./testing";
import { MAX_UTTERANCE_MS, MIN_UTTERANCE_MS, SCREEN_OFF_CHECK_MS, SESSION_REFRESH_MS, TRANSCRIBE_RECONNECT_WAIT_MS, TAKE_DEADLINE_MS, VoiceController, type TakeRoute, type VoiceControllerOptions } from "./VoiceController";
import { createVoiceStore, latestReply } from "./voiceStore";

const settle = () => vi.advanceTimersByTimeAsync(0);
const MP3 = new TextEncoder().encode("mp3-bytes");

class FakeHaptics implements VoiceHaptics {
  readonly calls: string[] = [];
  listening() { this.calls.push("listening"); }
  sent() { this.calls.push("sent"); }
  working() { this.calls.push("working"); }
  failed() { this.calls.push("failed"); }
}

class FakeTones implements VoiceTones {
  readonly calls: string[] = [];
  sent() { this.calls.push("sent"); }
  working() { this.calls.push("working"); }
  failed() { this.calls.push("failed"); }
}

class FakeAudioHold implements VoiceAudioHold {
  readonly calls: string[] = [];
  private holders = 0;
  /** Appended to each call, to see what else was true at that moment. */
  probe: () => string = () => "";
  get held() { return this.holders > 0; }
  acquire() { this.holders += 1; this.calls.push(`acquire${this.probe()}`); }
  release() { this.holders -= 1; this.calls.push(`release${this.probe()}`); }
}

function harness(agentId = "agent-a", paneId = "%3", submitDelayMs = 0, tailHoldMs = 0, backgroundTimer?: BackgroundTimer, audioHoldPerTake = false) {
  const haptics = new FakeHaptics();
  const tones = new FakeTones();
  const store = createVoiceStore();
  const connection = new FakeConnection();
  connection.answer(Operation.VOICE_STATUS, () => statusResponse(VoiceReadiness.READY));
  connection.answer(Operation.VOICE_TRANSCRIBE, () => transcriptResponse("list the files in this directory"));
  const recorder = new FakeRecorder();
  const recorderCoordinator = new VoiceRecorderCoordinator();
  const player = new FakePlayer();
  const files = new FakeFiles();
  const audioHold = new FakeAudioHold();
  let foreground = true;
  let inBackground = false;
  let canSubmit = true;
  let autoPlay = true;
  let screenOff = false;
  const toasts: string[] = [];
  const logs: string[] = [];
  const keepAlive = { begun: 0, ended: 0 };
  const controller = new VoiceController({
    serverIdentity: "server-a",
    tailHoldMs,
    submitDelayMs,
    sessionKey: agentId,
    paneId,
    sessionId: "$1",
    store,
    getConnection: () => connection.asHostConnection(),
    recorder,
    recorderCoordinator,
    player,
    files,
    appInForeground: () => foreground,
    appInBackground: () => inBackground,
    canPlayScreenOff: () => screenOff,
    backgroundTimer,
    autoPlay,
    canSubmit: () => canSubmit,
    keepAlive: () => {
      keepAlive.begun += 1;
      return () => { keepAlive.ended += 1; };
    },
    haptics,
    tones,
    audioHold,
    audioHoldPerTake,
    toast: (message) => toasts.push(message),
    log: (line) => logs.push(line),
    now: () => Date.now(),
  });
  return {
    store,
    connection,
    recorder,
    recorderCoordinator,
    player,
    files,
    haptics,
    tones,
    audioHold,
    controller,
    toasts,
    logs,
    keepAlive,
    setForeground: (value: boolean) => { foreground = value; },
    setBackground: (value: boolean) => { inBackground = value; foreground = !value; },
    setScreenOff: (value: boolean) => { screenOff = value; },
    setCanSubmit: (value: boolean) => { canSubmit = value; },
    setAutoPlay: (value: boolean) => { autoPlay = value; controller.setAutoPlay(value); },
  };
}

let nextReplyAt = 1_700_000_000_000n;

function reply(paneId: string, displayMarkdown: string, audio: Uint8Array = MP3, generation = 0n, speechText = displayMarkdown): VoiceSpeech {
  nextReplyAt += 1n;
  return create(VoiceSpeechSchema, { paneId, displayMarkdown, speechText, audio, audioMime: "audio/mpeg", stateGeneration: generation, replyAtUnixMillis: nextReplyAt });
}


describe("VoiceController", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("drives a full session: status, registration, utterance, input bytes, pushed replies, background, focus, End", async () => {
    const h = harness();
    // Open the screen: STATUS with warm, SESSION register, recorder prepared.
    h.controller.focus();
    await settle();
    const status = h.connection.of(Operation.VOICE_STATUS);
    expect(status).toHaveLength(1);
    expect(status[0]!.voice?.warm).toBe(true);
    expect(h.store.getState().hostStatus.readiness).toBe("ready");
    expect(h.connection.of(Operation.VOICE_SESSION).map((r) => r.voice?.paneId)).toEqual(["%3"]);
    expect(h.recorder.prepared).toBe(1);

    // Hold / release → transcript → TERMINAL_INPUT of utf8(text) as a paste, then a CR keystroke.
    h.controller.beginUtterance();
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("recording");
    await settle();
    expect(h.recorder.recording).toBe(true);
    await h.controller.endUtterance();
    const transcribe = h.connection.of(Operation.VOICE_TRANSCRIBE);
    expect(transcribe).toHaveLength(1);
    expect(transcribe[0]!.voice?.audioMime).toBe("audio/mp4");
    expect(new TextDecoder().decode(transcribe[0]!.voice?.audio)).toBe("aac-bytes");
    const input = h.connection.of(Operation.TERMINAL_INPUT);
    expect(input).toHaveLength(2);
    expect(input.map((r) => r.scope)).toEqual(["%3", "%3"]);
    expect(new TextDecoder().decode(input[0]!.data)).toBe("list the files in this directory");
    expect(input[0]!.terminalInputPaste).toBe(true);
    expect(input.map((request) => request.terminalInputVoice)).toEqual([true, true]);
    expect(input.map((request) => request.terminalInputExpectedServerIdentity)).toEqual(["server-a", "server-a"]);
    expect(Array.from(input[1]!.data)).toEqual([0x0d]);
    expect(input[1]!.terminalInputPaste).toBe(false);
    const session = h.store.getState().sessions["agent-a"]!;
    expect(session.phase).toBe("idle");
    expect(session.messages.map((m) => [m.kind, m.displayText])).toEqual([["you", "list the files in this directory"]]);
    // The recording was consumed and the recorder re-armed for the next press.
    expect(h.files.deleted).toContain("file:///cache/rec-1.m4a");
    expect(h.recorder.prepared).toBe(2);

    // A pushed reply while focused and in the foreground: written, appended, auto-played once, marked played.
    h.controller.onVoiceReply(reply("agent-a", "Here are the files."));
    let latest = latestReply(h.store.getState().sessions["agent-a"])!;
    expect(latest.displayText).toBe("Here are the files.");
    expect(latest.fileUri).toBe("file:///cache/voice/agent-a.mp3");
    expect(latest.played).toBe(true);
    expect(h.player.loaded).toBe("file:///cache/voice/agent-a.mp3");
    expect(h.player.calls.filter((c) => c === "play")).toHaveLength(1);
    expect(h.store.getState().playback).toMatchObject({ messageId: latest.id, state: "playing" });
    const diagnostics = h.logs.join("\n");
    expect(diagnostics).toContain("voice pane=%3 session=$1 recorder.started actual=recording");
    expect(diagnostics).toContain("submission.ack message=agent-a:");
    expect(diagnostics).toContain("reply message=agent-a:");
    expect(diagnostics).not.toContain("list the files in this directory");
    expect(diagnostics).not.toContain("Here are the files.");
    expect(diagnostics).not.toContain("aac-bytes");
    expect(diagnostics).not.toContain("mp3-bytes");

    // Background: the second reply replaces the first file, stops its playback, and stays unplayed.
    h.setForeground(false);
    h.controller.onVoiceReply(reply("agent-a", "Second answer."));
    expect(h.files.deleted).toContain("file:///cache/voice/agent-a.mp3");
    expect(h.player.calls.at(-1)).toBe("release");
    latest = latestReply(h.store.getState().sessions["agent-a"])!;
    expect(latest.displayText).toBe("Second answer.");
    expect(latest.played).toBe(false);
    expect(latest.fileUri).toBe("file:///cache/voice/agent-a.mp3");
    expect(h.store.getState().playback).toBeUndefined();
    const first = h.store.getState().sessions["agent-a"]!.messages[1]!;
    expect(first.fileUri).toBeUndefined(); // older reply stays as text

    // Foreground again with the screen still on top: the unplayed reply plays.
    h.setForeground(true);
    h.controller.onAppActive();
    expect(h.player.loaded).toBe("file:///cache/voice/agent-a.mp3");
    expect(latestReply(h.store.getState().sessions["agent-a"])!.played).toBe(true);

    // End session: host registration cleared with "", file deleted, session forgotten.
    await h.controller.endSession();
    expect(h.connection.of(Operation.VOICE_SESSION).map((r) => r.voice?.paneId)).toEqual(["%3", ""]);
    expect(h.files.deleted).toContain("file:///cache/voice/agent-a.mp3");
    expect(h.store.getState().sessions["agent-a"]).toBeUndefined();
    expect(h.store.getState().playback).toBeUndefined();
  });

  it("does not submit a transcript after the agent is confirmed gone", async () => {
    const h = harness();
    let answer: ((response: ReturnType<typeof transcriptResponse>) => void) | undefined;
    h.connection.answer(Operation.VOICE_TRANSCRIBE, () => new Promise((resolve) => { answer = resolve; }));
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    const utterance = h.controller.endUtterance();
    await settle();

    h.setCanSubmit(false);
    answer!(transcriptResponse("do not send this"));
    await utterance;

    expect(h.connection.of(Operation.TERMINAL_INPUT)).toHaveLength(0);
    expect(h.store.getState().sessions["agent-a"]?.messages).toEqual([]);
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");
  });

  it("does not press Enter when the agent departs after the transcript paste", async () => {
    const h = harness("agent-a", "%3", 100);
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    const utterance = h.controller.endUtterance();
    await settle();
    expect(h.connection.of(Operation.TERMINAL_INPUT)).toHaveLength(1);

    h.setCanSubmit(false);
    await vi.advanceTimersByTimeAsync(100);
    await utterance;

    expect(h.connection.of(Operation.TERMINAL_INPUT)).toHaveLength(1);
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");
  });

  it("sends nothing for an empty transcript and toasts", async () => {
    const h = harness();
    h.connection.answer(Operation.VOICE_TRANSCRIBE, () => transcriptResponse("   "));
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle(); // the record() runs once the recorder is armed
    await h.controller.endUtterance();
    expect(h.connection.of(Operation.TERMINAL_INPUT)).toHaveLength(0);
    expect(h.toasts).toContain("Didn't catch that.");
    expect(h.store.getState().sessions["agent-a"]?.messages).toEqual([]);
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");
  });

  it("discards a release shorter than the minimum utterance without asking the host", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.recorder.nextDurationMs = MIN_UTTERANCE_MS - 1;
    h.controller.beginUtterance();
    await settle(); // the record() runs once the recorder is armed
    await h.controller.endUtterance();
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(0);
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");
  });

  it("keeps a left-swiped utterance recording until the next tap sends it", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    h.controller.lockUtterance();
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("recordingLocked");
    expect(h.recorder.recording).toBe(true);

    await h.controller.endUtterance();
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(1);
    expect(h.connection.of(Operation.TERMINAL_INPUT)).toHaveLength(2);
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");
  });

  it("sends a take still recording at the maximum length once, and the late release sends nothing", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();

    await vi.advanceTimersByTimeAsync(MAX_UTTERANCE_MS - 1);
    expect(h.recorder.recording).toBe(true);
    await vi.advanceTimersByTimeAsync(1);
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(1);
    expect(h.connection.of(Operation.TERMINAL_INPUT)).toHaveLength(2);
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");

    await h.controller.endUtterance();
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(1);
  });

  it("a press whose recorder never started does not end a later take early", async () => {
    const h = harness();
    h.controller.beginUtterance(); // not focused: the recorder is not armed
    await settle();
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");

    await vi.advanceTimersByTimeAsync(100_000);
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    await vi.advanceTimersByTimeAsync(20_000);
    expect(h.recorder.recording).toBe(true);
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(0);
  });

  it("a take released or canceled before the maximum length is not sent again", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    await h.controller.endUtterance();
    h.controller.beginUtterance();
    await settle();
    await h.controller.cancelUtterance();

    await vi.advanceTimersByTimeAsync(MAX_UTTERANCE_MS);
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(1);
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");
  });

  it("discards a right-swiped utterance without transcription or terminal input", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();

    await h.controller.cancelUtterance();
    expect(h.recorder.recording).toBe(false);
    expect(h.files.deleted).toContain("file:///cache/rec-1.m4a");
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(0);
    expect(h.connection.of(Operation.TERMINAL_INPUT)).toHaveLength(0);
    expect(h.store.getState().sessions["agent-a"]?.messages).toEqual([]);
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");
  });

  it("does not accept a new hold until a canceled recorder has stopped", async () => {
    const h = harness();
    let finishStop!: () => void;
    const stop = h.recorder.stop.bind(h.recorder);
    h.recorder.stop = async () => {
      await new Promise<void>((resolve) => { finishStop = resolve; });
      return stop();
    };
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();

    const canceling = h.controller.cancelUtterance();
    await settle();
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("canceling");
    h.controller.beginUtterance();
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("canceling");

    finishStop();
    await canceling;
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");
    h.controller.beginUtterance();
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("recording");
  });

  it("does not put recorder stop rejection details in copied diagnostics while canceling", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    h.recorder.stop = async () => {
      const error = new Error("private transcript and token sk-proj-abcdefghijklmnop");
      error.name = "sk-proj-qrstuvwxyzabcdef";
      throw error;
    };

    await h.controller.cancelUtterance();

    const diagnostics = h.logs.join("\n");
    expect(diagnostics).toContain("recorder.stop.failed type=Error messageChars=");
    expect(diagnostics).not.toContain("private transcript");
    expect(diagnostics).not.toContain("sk-proj-");
  });

  it("cancels and releases a held recording on blur", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();

    h.controller.blur();
    await settle();

    expect(h.recorder.recording).toBe(false);
    expect(h.recorder.released).toBe(1);
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(0);
  });

  it("sends a locked recording on blur and still releases the microphone", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    h.controller.lockUtterance();

    h.controller.blur();
    await settle();

    expect(h.recorder.recording).toBe(false);
    expect(h.recorder.released).toBe(1);
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(1);
  });

  it.each([false, true])("cancels and releases an active recording in the background (locked=%s)", async (locked) => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    if (locked) h.controller.lockUtterance();

    h.setForeground(false);
    h.controller.onAppInactive();
    await settle();

    expect(h.recorder.recording).toBe(false);
    expect(h.recorder.released).toBe(1);
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(0);
  });

  it("keeps a reply that arrives while listening manual-play only", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    h.controller.lockUtterance();
    h.controller.onVoiceReply(reply("agent-a", "Reply during recording."));
    const message = latestReply(h.store.getState().sessions["agent-a"])!;
    expect(message.played).toBe(false);
    expect(h.player.calls).not.toContain("play");

    await h.controller.endUtterance();
    h.controller.onAppActive();
    h.controller.blur();
    h.controller.focus();
    expect(h.player.calls).not.toContain("play");
    h.controller.play(message.id);
    expect(h.player.calls).toContain("play");
  });

  it("suppresses autoplay until recorder.stop settles after a normal release", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    const ending = h.controller.endUtterance();
    h.controller.onVoiceReply(reply("agent-a", "Reply during recorder stop."));
    const message = latestReply(h.store.getState().sessions["agent-a"])!;
    await ending;
    h.controller.onAppActive();
    expect(message.played).toBe(false);
    expect(h.player.calls).not.toContain("play");
  });

  it("a reply while the screen is unfocused is stored unplayed and plays on focus", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.blur();
    h.controller.onVoiceReply(reply("agent-a", "While you were away."));
    expect(latestReply(h.store.getState().sessions["agent-a"])!.played).toBe(false);
    expect(h.player.calls).not.toContain("play");
    h.controller.focus();
    await settle();
    expect(h.player.calls).toContain("play");
    expect(latestReply(h.store.getState().sessions["agent-a"])!.played).toBe(true);
  });

  it("auto-play off keeps the reply unplayed until tapped", async () => {
    const h = harness();
    h.setAutoPlay(false);
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("agent-a", "Quiet."));
    const message = latestReply(h.store.getState().sessions["agent-a"])!;
    expect(message.played).toBe(false);
    h.controller.play(message.id);
    expect(h.player.playing).toBe(true);
    expect(latestReply(h.store.getState().sessions["agent-a"])!.played).toBe(true);
  });

  it("enabling auto-play starts the newest unplayed reply", async () => {
    const h = harness();
    h.setAutoPlay(false);
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("agent-a", "Waiting."));
    expect(h.player.playing).toBe(false);
    h.setAutoPlay(true);
    expect(h.player.playing).toBe(true);
  });

  it("two sessions receive their own replies and share the one player", async () => {
    const a = harness("agent-a", "%3");
    const b = new VoiceController({
      serverIdentity: "server-a",
    tailHoldMs: 0,
    submitDelayMs: 0,
      sessionKey: "agent-b",
      paneId: "%4",
      sessionId: "$1",
      store: a.store,
      getConnection: () => a.connection.asHostConnection(),
      recorder: a.recorder,
      recorderCoordinator: a.recorderCoordinator,
      player: a.player,
      files: a.files,
      appInForeground: () => true,
    });
    a.controller.focus();
    await settle();
    a.controller.onVoiceReply(reply("agent-a", "For A."));
    b.onVoiceReply(reply("agent-b", "For B."));
    expect(a.store.getState().sessions["agent-a"]!.messages.map((m) => m.displayText)).toEqual(["For A."]);
    expect(a.store.getState().sessions["agent-b"]!.messages.map((m) => m.displayText)).toEqual(["For B."]);
    // Only the focused one auto-played; B's stays unplayed with its own file.
    expect(latestReply(a.store.getState().sessions["agent-a"])!.played).toBe(true);
    expect(latestReply(a.store.getState().sessions["agent-b"])!.played).toBe(false);
    expect(latestReply(a.store.getState().sessions["agent-b"])!.fileUri).toBe("file:///cache/voice/agent-b.mp3");
    // B's screen taking over takes the playback slot; A's controls stop applying.
    a.controller.blur();
    b.focus();
    await settle();
    expect(a.player.loaded).toBe("file:///cache/voice/agent-b.mp3");
    a.controller.pause();
    expect(a.store.getState().playback?.state).toBe("playing");
    b.pause();
    expect(a.store.getState().playback?.state).toBe("paused");
    b.dispose();
  });

  it("keeps the session refresh, the tail hold and the Enter on the background clock", async () => {
    const pending: { delayMs: number; fn: () => void }[] = [];
    const timer: BackgroundTimer = {
      set(delayMs, fn) {
        pending.push({ delayMs, fn });
        return { token: String(pending.length) };
      },
      clear() {},
    };
    const fire = (delayMs: number): void => {
      const index = pending.findIndex((entry) => entry.delayMs === delayMs);
      pending.splice(index, 1)[0]!.fn();
    };
    const { controller, connection } = harness("agent-a", "%3", 25, 40, timer);
    controller.focus();
    await settle();
    expect(connection.of(Operation.VOICE_SESSION)).toHaveLength(1);

    fire(SESSION_REFRESH_MS);
    await settle();
    expect(connection.of(Operation.VOICE_SESSION)).toHaveLength(2);
    expect(pending.filter((entry) => entry.delayMs === SESSION_REFRESH_MS)).toHaveLength(1);

    controller.beginUtterance();
    await settle();
    await vi.advanceTimersByTimeAsync(MIN_UTTERANCE_MS);
    const sent = controller.endUtterance();
    await settle();
    fire(40);
    await settle();
    expect(pending.some((entry) => entry.delayMs === 25)).toBe(true);
    fire(25);
    await sent;
    controller.dispose();
  });

  it("re-sends the registration every refresh interval and after a reconnect; only End clears it", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    expect(h.connection.of(Operation.VOICE_SESSION)).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(SESSION_REFRESH_MS);
    expect(h.connection.of(Operation.VOICE_SESSION)).toHaveLength(2);
    h.controller.blur(); // leaving the screen keeps the session
    h.controller.onConnected();
    await settle();
    expect(h.connection.of(Operation.VOICE_SESSION)).toHaveLength(3);
    expect(h.connection.of(Operation.VOICE_SESSION).every((r) => r.voice?.paneId === "%3")).toBe(true);
    await vi.advanceTimersByTimeAsync(SESSION_REFRESH_MS);
    expect(h.connection.of(Operation.VOICE_SESSION)).toHaveLength(4);
    await h.controller.endSession();
    expect(h.connection.of(Operation.VOICE_SESSION).at(-1)?.voice?.paneId).toBe("");
    await vi.advanceTimersByTimeAsync(SESSION_REFRESH_MS * 2);
    expect(h.connection.of(Operation.VOICE_SESSION)).toHaveLength(5);
  });

  it("a new utterance stops playback; pause, resume, seek and status ticks update playback", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("agent-a", "Long answer."));
    const id = latestReply(h.store.getState().sessions["agent-a"])!.id;
    h.player.emit({ positionMs: 1_000, durationMs: 4_000, playing: true });
    expect(h.store.getState().playback).toEqual({ messageId: id, state: "playing", positionMs: 1_000, durationMs: 4_000 });
    h.controller.pause();
    expect(h.store.getState().playback?.state).toBe("paused");
    h.player.emit({ positionMs: 1_000, playing: false });
    expect(h.store.getState().playback?.state).toBe("paused");
    h.controller.seek(2_500);
    expect(h.player.positionMs).toBe(2_500);
    expect(h.store.getState().playback?.positionMs).toBe(2_500);
    h.controller.seek(9_000);
    expect(h.store.getState().playback?.positionMs).toBe(4_000);
    h.controller.resume();
    expect(h.store.getState().playback?.state).toBe("playing");
    h.player.emit({ positionMs: 4_000, finished: true });
    expect(h.store.getState().playback).toMatchObject({ state: "stopped", positionMs: 0 });
    h.controller.resume();
    expect(h.store.getState().playback?.state).toBe("playing");
    h.controller.beginUtterance();
    expect(h.player.playing).toBe(false);
    expect(h.store.getState().playback?.state).toBe("stopped");
  });

  it("a reply with empty audio keeps the text with an error; Retry speaks it and plays", async () => {
    const h = harness();
    h.connection.answer(Operation.VOICE_SPEAK, () => speechResponse(MP3, "Spoken."));
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("agent-a", "## Spoken\n\n- one\n- two", new Uint8Array(0), 0n, "Spoken. one. two"), "edge-tts: network unreachable");
    const message = latestReply(h.store.getState().sessions["agent-a"])!;
    expect(message.displayText).toBe("## Spoken\n\n- one\n- two");
    expect(message.speechText).toBe("Spoken. one. two");
    expect(message.fileUri).toBeUndefined();
    expect(message.audioError).toBe("edge-tts: network unreachable");
    expect(message.played).toBe(false);
    expect(h.player.calls).toEqual([]);
    await h.controller.retrySpeak(message.id);
    expect(h.connection.of(Operation.VOICE_SPEAK)[0]!.voice?.text).toBe("Spoken. one. two");
    const retried = latestReply(h.store.getState().sessions["agent-a"])!;
    expect(retried.fileUri).toBe("file:///cache/voice/agent-a.mp3");
    expect(retried.audioError).toBeUndefined();
    expect(retried.played).toBe(true);
    expect(h.player.playing).toBe(true);
  });

  it("a duplicate push (same non-zero generation) is ignored", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("agent-a", "Once.", MP3, 7n));
    h.controller.onVoiceReply(reply("agent-a", "Once.", MP3, 7n));
    expect(h.store.getState().sessions["agent-a"]!.messages).toHaveLength(1);
  });

  describe("a transcription that loses the connection", () => {
    /** Records a take whose first VOICE_TRANSCRIBE is cut by a dropped connection. */
    async function dropDuringTranscription() {
      const h = harness();
      let calls = 0;
      h.connection.answer(Operation.VOICE_TRANSCRIBE, () => {
        calls += 1;
        if (calls === 1) {
          h.connection.state = "reconnecting";
          throw new ConnectionClosedError("networkLost");
        }
        return transcriptResponse("the long message");
      });
      h.controller.focus();
      await settle();
      h.controller.beginUtterance();
      await settle();
      const utterance = h.controller.endUtterance();
      await settle();
      return { h, utterance };
    }

    it("transcribes the same take again after the reconnect and sends it once", async () => {
      const { h, utterance } = await dropDuringTranscription();
      expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(1);
      expect(h.store.getState().sessions["agent-a"]?.phase).toBe("transcribing");
      expect(h.toasts).toEqual([]);

      h.controller.blur(); // switching agents while it waits does not drop it
      h.connection.state = "connected";
      h.controller.onConnected();
      await utterance;

      const transcribes = h.connection.of(Operation.VOICE_TRANSCRIBE);
      expect(transcribes).toHaveLength(2);
      expect(transcribes[1]?.voice?.audio).toEqual(transcribes[0]?.voice?.audio);
      expect(transcribes[1]?.voice?.operationId).not.toBe(transcribes[0]?.voice?.operationId);
      const input = h.connection.of(Operation.TERMINAL_INPUT).map((r) => new TextDecoder().decode(r.data));
      expect(input).toEqual(["the long message", "\r"]);
      expect(h.store.getState().sessions["agent-a"]?.messages.map((m) => m.displayText)).toEqual(["the long message"]);
      expect(h.toasts).toEqual([]);
      expect(h.keepAlive).toEqual({ begun: 1, ended: 1 });
    });

    it("waits for a connection when the take ends while already disconnected", async () => {
      const h = harness();
      h.controller.focus();
      await settle();
      h.controller.beginUtterance();
      await settle();
      h.connection.state = "reconnecting";
      const utterance = h.controller.endUtterance();
      await settle();
      expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(0);

      h.connection.state = "connected";
      h.controller.onConnected();
      await utterance;
      expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(1);
      expect(h.connection.of(Operation.TERMINAL_INPUT)).toHaveLength(2);
    });

    it("keeps waiting past one reconnect wait, and gives up at the take's deadline", async () => {
      const { h, utterance } = await dropDuringTranscription();
      await vi.advanceTimersByTimeAsync(TRANSCRIBE_RECONNECT_WAIT_MS);
      expect(h.toasts).toEqual([]);
      await vi.advanceTimersByTimeAsync(TAKE_DEADLINE_MS - TRANSCRIBE_RECONNECT_WAIT_MS);
      await utterance;
      expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(1);
      expect(h.connection.of(Operation.TERMINAL_INPUT)).toHaveLength(0);
      expect(h.toasts).toEqual(["Your voice message wasn't sent."]);
      expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");
      // A connection that comes back later transcribes nothing.
      h.connection.state = "connected";
      h.controller.onConnected();
      await settle();
      expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(1);
    });

    it("transcribes again after each drop, and sends once", async () => {
      const { h, utterance } = await dropDuringTranscription();
      let calls = 0;
      h.connection.answer(Operation.VOICE_TRANSCRIBE, () => {
        calls += 1;
        if (calls === 1) {
          h.connection.state = "reconnecting";
          throw new ConnectionClosedError("networkLost");
        }
        return transcriptResponse("the long message");
      });
      h.connection.state = "connected";
      h.controller.onConnected();
      await settle();
      h.connection.state = "connected";
      h.controller.onConnected();
      await utterance;
      expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(3);
      const input = h.connection.of(Operation.TERMINAL_INPUT).map((r) => new TextDecoder().decode(r.data));
      expect(input).toEqual(["the long message", "\r"]);
      expect(h.toasts).toEqual([]);
    });

    it("stops waiting when the session ends", async () => {
      const { h, utterance } = await dropDuringTranscription();
      h.controller.dispose();
      await utterance;
      h.connection.state = "connected";
      h.controller.onConnected();
      await settle();
      expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(1);
      expect(h.connection.of(Operation.TERMINAL_INPUT)).toHaveLength(0);
      expect(h.toasts).toEqual([]);
    });

    it.each([
      ["a host refusal", new HostError("voice_sidecar_failed", "boom", create(VoiceResponseSchema, { operationId: "x", retryable: true })), "The voice engine failed: boom"],
      ["a timeout on a live connection", new Error("request timed out"), "request timed out"],
    ])("does not retry %s", async (_name, error, toast) => {
      const h = harness();
      h.connection.answer(Operation.VOICE_TRANSCRIBE, () => { throw error; });
      h.controller.focus();
      await settle();
      h.controller.beginUtterance();
      await settle();
      await h.controller.endUtterance();
      expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(1);
      expect(h.toasts).toEqual([toast]);
    });
  });

  it("maps host refusals to toasts and re-probes status after a readiness-changing code", async () => {
    const h = harness();
    h.connection.answer(Operation.VOICE_TRANSCRIBE, () => {
      throw new HostError("voice_model_missing", "model missing", create(VoiceResponseSchema, { operationId: "x", retryable: false }));
    });
    h.controller.focus();
    await settle();
    h.connection.answer(Operation.VOICE_STATUS, () => statusResponse(VoiceReadiness.MODEL_MISSING));
    h.controller.beginUtterance();
    await settle(); // the record() runs once the recorder is armed
    await h.controller.endUtterance();
    await settle();
    expect(h.toasts).toContain("Voice isn't set up on this host.");
    expect(h.connection.of(Operation.VOICE_STATUS)).toHaveLength(2);
    expect(h.store.getState().hostStatus.readiness).toBe("modelMissing");
    expect(h.connection.of(Operation.TERMINAL_INPUT)).toHaveLength(0);
  });

  it("provision sends consent, shows an optimistic phase, and takes the READY status from the answer", async () => {
    const h = harness();
    let resolve: ((value: ReturnType<typeof statusResponse>) => void) | undefined;
    h.connection.answer(Operation.VOICE_PROVISION, () => new Promise((r) => { resolve = r; }));
    const pending = h.controller.provision();
    expect(h.connection.of(Operation.VOICE_PROVISION)[0]!.voice?.confirmed).toBe(true);
    expect(h.store.getState().hostStatus.readiness).toBe("provisioning");
    h.store.getState().applyProvisionProgress({ phase: "downloading", transferredBytes: 100, totalBytes: 1000, error: "" });
    expect(h.store.getState().hostStatus.provision).toMatchObject({ phase: "downloading", transferredBytes: 100 });
    resolve!(statusResponse(VoiceReadiness.READY));
    await pending;
    expect(h.store.getState().hostStatus.readiness).toBe("ready");
    expect(h.store.getState().hostStatus.provision).toBeUndefined();
  });
});

describe("VoiceController against a host that is not set up (review round 1)", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  const refuse = (code: string, message: string) => () => {
    throw new HostError(code, message, create(VoiceResponseSchema, { operationId: "x", retryable: false }));
  };

  it("a voice_model_missing refusal of STATUS and SESSION becomes the card's readiness, with no toast and no refresh loop", async () => {
    const h = harness();
    h.connection.answer(Operation.VOICE_STATUS, refuse("voice_model_missing", "model not provisioned"));
    h.connection.answer(Operation.VOICE_SESSION, refuse("voice_model_missing", "model not provisioned"));
    h.controller.focus();
    await settle();
    expect(h.store.getState().hostStatus).toMatchObject({ readiness: "modelMissing", detail: "model not provisioned" });
    expect(h.toasts).toEqual([]);
    expect(h.logs.join("\n")).toContain("session.refused type=HostError code=voice_model_missing");
    expect(h.logs.join("\n")).not.toContain("model not provisioned");
    await vi.advanceTimersByTimeAsync(SESSION_REFRESH_MS * 2);
    expect(h.connection.of(Operation.VOICE_SESSION)).toHaveLength(1);
    expect(h.toasts).toEqual([]);
    // uv missing maps too, and a reconnect does not toast either.
    h.connection.answer(Operation.VOICE_STATUS, refuse("voice_uv_missing", "install uv: curl ..."));
    h.connection.answer(Operation.VOICE_SESSION, refuse("voice_uv_missing", "install uv: curl ..."));
    h.controller.onConnected();
    await settle();
    expect(h.store.getState().hostStatus).toMatchObject({ readiness: "uvMissing", detail: "install uv: curl ..." });
    expect(h.toasts).toEqual([]);
    expect(h.logs.join("\n")).not.toContain("install uv: curl");
    // End on a never-registered session sends no clear.
    await h.controller.endSession();
    expect(h.connection.of(Operation.VOICE_SESSION).every((r) => r.voice?.paneId === "%3")).toBe(true);
  });

  it("registers as soon as a later STATUS reports ready, then keeps the refresh loop", async () => {
    const h = harness();
    h.connection.answer(Operation.VOICE_STATUS, refuse("voice_model_missing", "missing"));
    h.connection.answer(Operation.VOICE_SESSION, refuse("voice_model_missing", "missing"));
    h.controller.focus();
    await settle();
    h.connection.answer(Operation.VOICE_STATUS, () => statusResponse(VoiceReadiness.READY));
    h.connection.answer(Operation.VOICE_SESSION, () => create(ResponseSchema, { ok: true }));
    await h.controller.refreshStatus();
    await settle();
    expect(h.connection.of(Operation.VOICE_SESSION)).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(SESSION_REFRESH_MS);
    expect(h.connection.of(Operation.VOICE_SESSION)).toHaveLength(3);
  });

  it("a denied microphone permission disables recording with a phone-side state instead of a toast per press", async () => {
    const h = harness();
    const denied = new Error("Microphone permission was denied.");
    denied.name = "RecordingPermissionDenied";
    h.recorder.prepare = async () => { throw denied; };
    h.controller.focus();
    await settle();
    expect(h.store.getState().recorderError).toBe("Microphone permission was denied.");
    h.controller.beginUtterance();
    await settle();
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");
    expect(h.recorder.recording).toBe(false);
    expect(h.toasts).toEqual([]);
  });

  it("a press that lands while the recorder is still re-arming waits for it", async () => {
    const h = harness();
    let armed: (() => void) | undefined;
    h.recorder.prepare = () => new Promise((resolve) => { armed = () => { h.recorder.prepared += 1; resolve(); }; });
    h.controller.focus();
    h.controller.beginUtterance();
    await settle();
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("recording");
    expect(h.recorder.recording).toBe(false);
    armed!();
    await settle();
    expect(h.recorder.recording).toBe(true);
    expect(h.toasts).toEqual([]);
  });

  it("talking stops another session's playback; ending a session leaves another's playback alone", async () => {
    const a = harness("agent-a", "%3");
    const b = new VoiceController({
      serverIdentity: "server-a",
    tailHoldMs: 0,
    submitDelayMs: 0,
      sessionKey: "agent-b",
      paneId: "%4",
      sessionId: "$1",
      store: a.store,
      getConnection: () => a.connection.asHostConnection(),
      recorder: a.recorder,
      recorderCoordinator: a.recorderCoordinator,
      player: a.player,
      files: a.files,
      appInForeground: () => true,
    });
    a.controller.focus();
    b.focus();
    await settle();
    b.onVoiceReply(reply("agent-b", "For B."));
    expect(a.player.playing).toBe(true);
    a.controller.beginUtterance();
    expect(a.player.playing).toBe(false);
    expect(a.store.getState().playback?.state).toBe("stopped");
    await a.controller.endUtterance();
    b.resume();
    expect(a.player.playing).toBe(true);
    await a.controller.endSession();
    expect(a.player.playing).toBe(true);
    expect(a.store.getState().playback?.state).toBe("playing");
    b.dispose();
    expect(a.player.playing).toBe(false);
    expect(a.store.getState().playback).toBeUndefined();
  });
});

describe("VoiceController shared resources and lifecycle (review round 2)", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  function pair() {
    const a = harness("agent-a", "%3");
    const b = new VoiceController({
      serverIdentity: "server-a",
    tailHoldMs: 0,
    submitDelayMs: 0,
      sessionKey: "agent-b",
      paneId: "%4",
      sessionId: "$1",
      store: a.store,
      getConnection: () => a.connection.asHostConnection(),
      recorder: a.recorder,
      recorderCoordinator: a.recorderCoordinator,
      player: a.player,
      files: a.files,
      appInForeground: () => true,
    });
    return { ...a, b };
  }

  it("a new reply for A does not stop B's playback when B took the player after A", async () => {
    const h = pair();
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("agent-a", "A one."));
    h.controller.blur();
    h.b.focus();
    await settle();
    h.b.onVoiceReply(reply("agent-b", "B one."));
    expect(h.player.loaded).toBe("file:///cache/voice/agent-b.mp3");
    h.controller.onVoiceReply(reply("agent-a", "A two."));
    expect(h.player.playing).toBe(true);
    expect(h.store.getState().playback?.state).toBe("playing");
    expect(h.files.deleted).toContain("file:///cache/voice/agent-a.mp3");
    h.b.dispose();
  });

  it("leaving the screen ends the reply, and it does not restart on return", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("agent-a", "Long reply."));
    expect(h.player.playing).toBe(true);

    h.controller.blur();
    expect(h.player.calls).toContain("release");
    expect(h.player.playing).toBe(false);
    expect(h.store.getState().playback).toBeUndefined();

    h.player.calls.length = 0;
    h.controller.focus();
    await settle();
    expect(h.player.calls).not.toContain("play");
  });

  it("backgrounding ends the reply; a transient inactive state does not", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("agent-a", "Long reply."));

    h.controller.onAppInactive();
    expect(h.player.playing).toBe(true);

    h.controller.onAppBackground();
    expect(h.player.calls).toContain("release");
    expect(h.player.playing).toBe(false);
    expect(h.store.getState().playback).toBeUndefined();
  });

  it("a session that left does not touch the reply another screen is playing", async () => {
    const h = pair();
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("agent-a", "A one."));
    h.b.focus();
    await settle();
    h.b.onVoiceReply(reply("agent-b", "B one."));
    expect(h.player.loaded).toBe("file:///cache/voice/agent-b.mp3");

    h.controller.blur();
    expect(h.player.playing).toBe(true);
    expect(h.store.getState().playback?.state).toBe("playing");
    h.b.dispose();
  });

  it("a reply arriving on another screen waits and autoplays on its own screen", async () => {
    const h = pair();
    h.controller.focus();
    await settle();
    h.b.onVoiceReply(reply("agent-b", "B one."));
    expect(h.player.playing).toBe(false);
    expect(latestReply(h.store.getState().sessions["agent-b"])!.played).toBe(false);

    h.controller.blur();
    h.b.focus();
    await settle();
    expect(h.player.loaded).toBe("file:///cache/voice/agent-b.mp3");
    expect(h.player.playing).toBe(true);
    expect(latestReply(h.store.getState().sessions["agent-b"])!.played).toBe(true);
    h.b.dispose();
  });

  it("a Retry that finishes after leaving stays unplayed and autoplays on return", async () => {
    const h = harness();
    h.connection.answer(Operation.VOICE_SPEAK, () => speechResponse(MP3, "Spoken."));
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("agent-a", "Spoken.", new Uint8Array(0)), "edge-tts: network unreachable");
    const message = latestReply(h.store.getState().sessions["agent-a"])!;

    const retry = h.controller.retrySpeak(message.id);
    h.controller.blur();
    await retry;
    expect(h.player.calls).not.toContain("play");
    expect(latestReply(h.store.getState().sessions["agent-a"])!.played).toBe(false);

    h.controller.focus();
    await settle();
    expect(h.player.playing).toBe(true);
    expect(latestReply(h.store.getState().sessions["agent-a"])!.played).toBe(true);
  });

  function background(h: ReturnType<typeof harness>, screenOff: boolean): void {
    h.setForeground(false);
    h.setScreenOff(screenOff);
    h.controller.onAppInactive();
    h.controller.onAppBackground();
  }

  it("turning the phone off on the screen keeps the reply going and plays the next one", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("agent-a", "First."));

    background(h, true);
    expect(h.player.playing).toBe(true);
    expect(h.player.calls).not.toContain("release");

    h.controller.onVoiceReply(reply("agent-a", "Second."));
    expect(h.player.playing).toBe(true);
    expect(latestReply(h.store.getState().sessions["agent-a"])!.played).toBe(true);
  });

  it("switching apps still stops the reply and keeps the next one for the return", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("agent-a", "First."));

    background(h, false);
    expect(h.player.playing).toBe(false);

    h.controller.onVoiceReply(reply("agent-a", "Second."));
    expect(h.player.playing).toBe(false);
    expect(latestReply(h.store.getState().sessions["agent-a"])!.played).toBe(false);
  });

  it("turning the phone off away from the Voice screen plays nothing", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.blur();

    background(h, true);
    h.controller.onVoiceReply(reply("agent-a", "First."));
    expect(h.player.playing).toBe(false);
    expect(latestReply(h.store.getState().sessions["agent-a"])!.played).toBe(false);
  });

  it("unlocking into another app ends a reply that was playing with the screen off", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("agent-a", "First."));
    background(h, true);

    h.setScreenOff(false);
    await vi.advanceTimersByTimeAsync(SCREEN_OFF_CHECK_MS);
    expect(h.player.calls).toContain("release");
    expect(h.player.playing).toBe(false);
    expect(h.store.getState().playback).toBeUndefined();

    h.controller.onVoiceReply(reply("agent-a", "Second."));
    expect(h.player.playing).toBe(false);
  });

  it("unlocking into another app with nothing playing ends it too, even after locking again", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    background(h, true);

    h.setScreenOff(false);
    await vi.advanceTimersByTimeAsync(SCREEN_OFF_CHECK_MS);
    h.setScreenOff(true);

    h.controller.onVoiceReply(reply("agent-a", "First."));
    expect(h.player.playing).toBe(false);
    expect(latestReply(h.store.getState().sessions["agent-a"])!.played).toBe(false);
  });

  it("the phone staying off keeps it going past any number of checks", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    background(h, true);

    await vi.advanceTimersByTimeAsync(SCREEN_OFF_CHECK_MS * 5);
    h.controller.onVoiceReply(reply("agent-a", "First."));
    expect(h.player.playing).toBe(true);
  });

  it("unlocking back onto the screen keeps the reply going", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("agent-a", "First."));
    background(h, true);

    h.setScreenOff(false);
    h.setForeground(true);
    h.controller.onAppActive();
    await vi.advanceTimersByTimeAsync(SCREEN_OFF_CHECK_MS);
    expect(h.player.playing).toBe(true);
    expect(h.player.calls).not.toContain("release");
  });

  it("nothing plays into a live microphone, by tap or by resume", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("agent-a", "A reply."));
    const message = latestReply(h.store.getState().sessions["agent-a"])!;
    h.controller.pause();
    h.controller.beginUtterance();
    await settle();
    h.controller.lockUtterance();
    h.player.calls.length = 0;

    h.controller.resume();
    h.controller.play(message.id);
    expect(h.player.calls).not.toContain("play");
    expect(h.player.playing).toBe(false);
  });

  it("a release before the recorder ever started is discarded without a host round trip", async () => {
    const h = harness();
    let armed: (() => void) | undefined;
    h.recorder.prepare = () => new Promise((resolve) => { armed = () => { h.recorder.prepared += 1; resolve(); }; });
    h.controller.focus();
    h.controller.beginUtterance();
    const released = h.controller.endUtterance();
    await settle();
    armed!();
    await released;
    expect(h.recorder.recording).toBe(false);
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(0);
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");
    expect(h.toasts).toEqual([]);
  });

  it("a re-register that lands while one is in flight runs after it instead of being dropped", async () => {
    const h = harness();
    let release: (() => void) | undefined;
    h.connection.answer(Operation.VOICE_SESSION, () => new Promise((resolve) => { release = () => resolve(create(ResponseSchema, { ok: true })); }));
    h.controller.focus();
    await settle();
    expect(h.connection.of(Operation.VOICE_SESSION)).toHaveLength(1);
    h.controller.reregister(); // e.g. another session's End cleared the connection
    expect(h.connection.of(Operation.VOICE_SESSION)).toHaveLength(1);
    release!();
    await settle();
    expect(h.connection.of(Operation.VOICE_SESSION)).toHaveLength(2);
  });

  it("End clears a registration that is still in flight; a refresh failure behind another screen only logs", async () => {
    const h = harness();
    // The first registration never answers; the clear that End sends does.
    let calls = 0;
    h.connection.answer(Operation.VOICE_SESSION, () => (calls++ === 0 ? new Promise(() => undefined) : create(ResponseSchema, { ok: true })));
    h.controller.focus();
    await settle();
    await h.controller.endSession();
    expect(h.connection.of(Operation.VOICE_SESSION).map((r) => r.voice?.paneId)).toEqual(["%3", ""]);

    const g = harness();
    g.controller.focus();
    await settle();
    g.controller.blur();
    g.connection.answer(Operation.VOICE_SESSION, () => { throw new Error("connection closed"); });
    await vi.advanceTimersByTimeAsync(SESSION_REFRESH_MS);
    expect(g.toasts).toEqual([]);
    g.controller.focus();
    await settle();
    expect(g.toasts).toEqual(["connection closed"]);
  });

  it("retarget types the next transcript into the agent's new pane; a multi-line transcript is single-lined", async () => {
    const h = harness();
    h.connection.answer(Operation.VOICE_TRANSCRIBE, () => transcriptResponse("first line\nsecond line\r\n"));
    h.controller.focus();
    await settle();
    h.controller.retarget("%9", "$2");
    expect(h.store.getState().sessions["agent-a"]).toMatchObject({ paneId: "%9", sessionId: "$2" });
    h.controller.beginUtterance();
    await settle(); // the record() runs once the recorder is armed
    await h.controller.endUtterance();
    const input = h.connection.of(Operation.TERMINAL_INPUT);
    expect(input.map((r) => r.scope)).toEqual(["%9", "%9"]);
    expect(new TextDecoder().decode(input[0]!.data)).toBe("first line second line");
    expect(Array.from(input[1]!.data)).toEqual([0x0d]);
  });
});

describe("VoiceController recorder edges (review round 3)", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("reads the recording before re-arming the recorder", async () => {
    const h = harness();
    const order: string[] = [];
    const prepare = h.recorder.prepare.bind(h.recorder);
    h.recorder.prepare = async () => { order.push("prepare"); await prepare(); };
    const read = h.files.read.bind(h.files);
    h.files.read = async (uri) => { order.push("read"); return read(uri); };
    h.controller.focus();
    await settle();
    order.length = 0;
    h.controller.beginUtterance();
    await settle();
    await h.controller.endUtterance();
    expect(order).toEqual(["read", "prepare"]);
  });

  it("a transient prepare failure toasts once and does not disable the mic; a denied permission does", async () => {
    const h = harness();
    let attempts = 0;
    const prepare = h.recorder.prepare.bind(h.recorder);
    h.recorder.prepare = async () => {
      attempts += 1;
      if (attempts === 1) throw new Error("AudioRecorderPrepareException: busy");
      await prepare();
    };
    h.controller.focus();
    await settle();
    expect(h.toasts).toEqual(["AudioRecorderPrepareException: busy"]);
    expect(h.store.getState().recorderError).toBeUndefined();
    h.controller.blur();
    h.controller.focus();
    await settle();
    expect(h.recorder.prepared).toBe(1);
    const denied = new Error("Microphone permission was denied.");
    denied.name = "RecordingPermissionDenied";
    h.recorder.prepare = async () => { throw denied; };
    h.controller.beginUtterance();
    await settle();
    await h.controller.endUtterance();
    await settle();
    expect(h.store.getState().recorderError).toBe("Microphone permission was denied.");
    expect(h.toasts).toHaveLength(1);
  });
});

describe("VoiceController recording hygiene (integration QA)", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("deletes the recording after a refused transcription and after a read that fails", async () => {
    const h = harness();
    h.connection.answer(Operation.VOICE_TRANSCRIBE, () => {
      throw new HostError("voice_audio_undecodable", "bad audio", create(VoiceResponseSchema, { operationId: "x", retryable: false }));
    });
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    await h.controller.endUtterance();
    expect(h.files.deleted).toEqual(["file:///cache/rec-1.m4a"]);
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");

    h.recorder.nextUri = "file:///cache/rec-2.m4a"; // not in the fake store: read throws
    h.controller.beginUtterance();
    await settle();
    await h.controller.endUtterance();
    expect(h.files.deleted).toEqual(["file:///cache/rec-1.m4a", "file:///cache/rec-2.m4a"]);
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(1);
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("idle");
  });

  it("leaving the screen releases idle and active recorders; the next focus arms again; End releases too", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    expect(h.recorder.prepared).toBe(1);
    h.controller.blur();
    await settle();
    expect(h.recorder.released).toBe(1);
    h.controller.focus();
    await settle();
    expect(h.recorder.prepared).toBe(1);
    // If the control unmounts without a press-out, blur cancels the take.
    h.controller.beginUtterance();
    await settle();
    h.controller.blur();
    await settle();
    expect(h.recorder.released).toBe(2);
    await h.controller.endUtterance();
    await settle();
    expect(h.recorder.released).toBe(2);
    h.controller.focus();
    await settle();
    await h.controller.endSession();
    await settle();
    expect(h.recorder.released).toBe(3);
  });
});

describe("VoiceController recorder release races (QA fix review)", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("a session disposed mid-hold stops the live recording, deletes it and releases the recorder", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    expect(h.recorder.recording).toBe(true);
    h.controller.dispose();
    await settle();
    expect(h.recorder.recording).toBe(false);
    expect(h.recorder.released).toBe(1);
    expect(h.files.deleted).toContain("file:///cache/rec-1.m4a");
    await h.controller.endUtterance(); // the lift after End is a no-op
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(0);
  });

  it("disposal during the tail hold stops A before B can claim the shared recorder", async () => {
    const h = harness("agent-a", "%3", 0, 350);
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    const ending = h.controller.endUtterance();
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("transcribing");
    expect(h.recorder.recording).toBe(true);

    h.controller.dispose();
    await settle();
    expect(h.recorder.recording).toBe(false);
    expect(h.recorder.released).toBe(1);
    const b = new VoiceController({
      serverIdentity: "server-a",
      tailHoldMs: 0,
      submitDelayMs: 0,
      sessionKey: "agent-b",
      paneId: "%4",
      sessionId: "$1",
      store: h.store,
      getConnection: () => h.connection.asHostConnection(),
      recorder: h.recorder,
      recorderCoordinator: h.recorderCoordinator,
      player: h.player,
      files: h.files,
      appInForeground: () => true,
    });
    b.focus();
    await settle();
    b.beginUtterance();
    await settle();
    expect(h.recorder.recording).toBe(true);

    await vi.advanceTimersByTimeAsync(350);
    await ending;
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(0);
    b.dispose();
    await settle();
  });

  it("leaving during transcription releases the re-armed recorder while the captured utterance finishes", async () => {
    const h = harness();
    let answer: ((response: ReturnType<typeof transcriptResponse>) => void) | undefined;
    h.connection.answer(Operation.VOICE_TRANSCRIBE, () => new Promise((resolve) => { answer = resolve; }));
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    const released = h.controller.endUtterance();
    await settle();
    expect(h.store.getState().sessions["agent-a"]?.phase).toBe("transcribing");
    expect(h.recorder.prepared).toBe(2); // re-armed while still focused
    h.controller.blur();
    await settle();
    expect(h.recorder.released).toBe(1);
    expect(h.recorder.prepared).toBe(0);
    answer!(transcriptResponse("hello"));
    await released;
    await settle();
    expect(h.recorder.released).toBe(1);
    expect(h.recorder.prepared).toBe(0);
  });
});

describe("VoiceController pending submission", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  async function hold(h: ReturnType<typeof harness>) {
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
  }

  it("is pending and held awake from release until the message lands", async () => {
    const h = harness();
    let answer: ((response: ReturnType<typeof transcriptResponse>) => void) | undefined;
    h.connection.answer(Operation.VOICE_TRANSCRIBE, () => new Promise((resolve) => { answer = resolve; }));
    await hold(h);
    expect(h.controller.pendingSubmission).toBeUndefined();

    const released = h.controller.endUtterance();
    await settle();
    expect(h.controller.pendingSubmission).toBeDefined();
    expect(h.keepAlive).toEqual({ begun: 1, ended: 0 });

    answer!(transcriptResponse("hello"));
    await released;
    await settle();
    expect(h.controller.pendingSubmission).toBeUndefined();
    expect(h.keepAlive).toEqual({ begun: 1, ended: 1 });
    expect(h.connection.of(Operation.TERMINAL_INPUT)).toHaveLength(2);
  });

  it("ends the hold when the message fails", async () => {
    const h = harness();
    h.connection.answer(Operation.VOICE_TRANSCRIBE, () => Promise.reject(new Error("gone")));
    await hold(h);
    await h.controller.endUtterance();
    await settle();
    expect(h.controller.pendingSubmission).toBeUndefined();
    expect(h.keepAlive).toEqual({ begun: 1, ended: 1 });
  });

  it("holds nothing for a release with no take", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    await h.controller.endUtterance();
    expect(h.keepAlive).toEqual({ begun: 0, ended: 0 });
  });
});

describe("VoiceController pushed replies", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  const messages = (h: ReturnType<typeof harness>) => h.store.getState().sessions["agent-a"]!.messages;

  it("shows the text and plays the audio of a reply at once", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("%1", "Done."));
    expect(messages(h)).toHaveLength(1);
    expect(messages(h)[0]).toMatchObject({ displayText: "Done.", audioError: undefined, played: true });
    expect(messages(h)[0]!.fileUri).toBeDefined();
    expect(h.store.getState().playback?.state).toBe("playing");
  });

  it("keeps the text and offers Retry when synthesis fails", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("%1", "Done.", new Uint8Array()), "voice failed");
    expect(messages(h)).toHaveLength(1);
    expect(messages(h)[0]).toMatchObject({ displayText: "Done.", fileUri: undefined, audioError: "voice failed" });
    expect(h.store.getState().playback).toBeUndefined();
  });

  it("does not repeat a turn when the same generation comes again", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("%1", "Done.", MP3, 7n));
    h.controller.onVoiceReply(reply("%1", "Done.", MP3, 7n));
    expect(messages(h)).toHaveLength(1);
  });

  it("keeps audio that lands mid-take for a manual play", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    h.controller.onVoiceReply(reply("%1", "Done."));
    expect(messages(h)[0]!.fileUri).toBeDefined();
    expect(messages(h)[0]!.played).toBe(false);
    await h.controller.endUtterance();
    await settle();
    expect(h.store.getState().playback).toBeUndefined();
  });
});

describe("VoiceController acknowledgements and playback speed", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  async function speak(h: ReturnType<typeof harness>) {
    h.controller.beginUtterance();
    await settle();
    await h.controller.endUtterance();
  }

  it("buzzes when recording starts and again when the host accepts the transcript", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    await speak(h);
    expect(h.haptics.calls).toEqual(["listening", "sent"]);
    // The tone follows the same steps, except the press: a sound there would be recorded.
    expect(h.tones.calls).toEqual(["sent"]);
  });

  it("gives the error pattern when the input is refused, and the empty transcript no pattern at all", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.connection.answer(Operation.TERMINAL_INPUT, () => {
      throw new HostError("pane_not_found", "pane gone", create(VoiceResponseSchema, { operationId: "x", retryable: false }));
    });
    await speak(h);
    expect(h.haptics.calls).toEqual(["listening", "failed"]);
    expect(h.tones.calls).toEqual(["failed"]);

    h.haptics.calls.length = 0;
    h.files.files.set("file:///cache/rec-1.m4a", new TextEncoder().encode("aac-bytes")); // the first read consumed it
    h.connection.answer(Operation.TERMINAL_INPUT, () => create(ResponseSchema, { ok: true }));
    h.connection.answer(Operation.VOICE_TRANSCRIBE, () => transcriptResponse("   "));
    await speak(h);
    expect(h.haptics.calls).toEqual(["listening"]);
  });

  it("acknowledges the agent picking the utterance up exactly once, on the edge into working", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    // The screen reports the lifecycle it opened on: no buzz for an agent already mid-turn.
    h.controller.onAgentLifecycle("working");
    expect(h.haptics.calls).toEqual([]);
    h.controller.onAgentLifecycle("idle");
    await speak(h);
    h.haptics.calls.length = 0;
    h.controller.onAgentLifecycle("working");
    h.controller.onAgentLifecycle("working");
    expect(h.haptics.calls).toEqual(["working"]);
    expect(h.tones.calls).toEqual(["sent", "working"]);
    // Idle and back to working without a new utterance: the reply is what is awaited, not another pickup.
    h.controller.onAgentLifecycle("idle");
    h.controller.onAgentLifecycle("working");
    expect(h.haptics.calls).toEqual(["working"]);
    // A reply lands: the next turn is the agent's, so a later working edge is not for us.
    h.controller.onVoiceReply(reply("agent-a", "Done."));
    h.controller.onAgentLifecycle("idle");
    h.controller.onAgentLifecycle("working");
    expect(h.haptics.calls).toEqual(["working"]);
  });

  it("no pickup buzz when the agent was already working as the utterance went out", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.onAgentLifecycle("idle");
    h.controller.onAgentLifecycle("working");
    await speak(h);
    h.haptics.calls.length = 0;
    h.controller.onAgentLifecycle("working");
    expect(h.haptics.calls).toEqual([]);
    // It finishes the earlier turn and starts ours.
    h.controller.onAgentLifecycle("idle");
    h.controller.onAgentLifecycle("working");
    expect(h.haptics.calls).toEqual(["working"]);
  });

  it("re-baselines the lifecycle on blur so a re-opened screen does not acknowledge a stale edge", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.onAgentLifecycle("idle");
    await speak(h);
    h.haptics.calls.length = 0;
    h.controller.blur();
    // While the Terminal screen was up the agent went working for its own reasons; the Voice screen reopens onto it.
    h.controller.focus();
    await settle();
    h.controller.onAgentLifecycle("working");
    expect(h.haptics.calls).toEqual([]);
    // A fresh edge seen by this mount still counts.
    h.controller.onAgentLifecycle("idle");
    h.controller.onAgentLifecycle("working");
    expect(h.haptics.calls).toEqual(["working"]);
  });

  it("gives the error pattern when the recorder fails to stop", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.recorder.stop = async () => {
      throw new Error("MediaRecorder stop failed");
    };
    await speak(h);
    expect(h.haptics.calls).toEqual(["listening", "failed"]);
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(0);
  });

  it("applies the playback speed to each loaded reply and live to the one playing", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.setPlaybackRate(1.5);
    h.controller.onVoiceReply(reply("agent-a", "First."));
    expect(h.player.calls.filter((call) => call.startsWith("rate"))).toEqual(["rate 1.5"]);
    expect(h.player.rate).toBe(1.5);
    h.controller.setPlaybackRate(2);
    expect(h.player.rate).toBe(2);
    // The same speed again is not re-applied.
    h.controller.setPlaybackRate(2);
    expect(h.player.calls.filter((call) => call.startsWith("rate"))).toEqual(["rate 1.5", "rate 2"]);
    h.controller.onVoiceReply(reply("agent-a", "Second.", MP3, 2n));
    expect(h.player.calls.filter((call) => call.startsWith("rate"))).toEqual(["rate 1.5", "rate 2", "rate 2"]);
  });
});

describe("VoiceController on a terminal's screen (voice mode and dictation)", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  function terminal(submit?: TakeRoute["submit"]) {
    const h = harness();
    const haptics = new FakeHaptics();
    const controller = new VoiceController({
      serverIdentity: "server-a",
      sessionKey: "agent-t",
      paneId: "%3",
      sessionId: "$1",
      store: h.store,
      getConnection: () => h.connection.asHostConnection(),
      recorder: h.recorder,
      recorderCoordinator: h.recorderCoordinator,
      player: h.player,
      files: h.files,
      appInForeground: () => true,
      submitDelayMs: 0,
      tailHoldMs: 0,
      canSubmit: () => present,
      haptics,
      ...(submit ? { route: () => ({ submit }) } : {}),
    });
    let present = true;
    return { ...h, controller, haptics, leave: () => { present = false; } };
  }

  it("registers for pushed replies only when focused for voice mode, and release clears it", async () => {
    const t = terminal();
    t.controller.focus(false);
    await settle();
    expect(t.connection.of(Operation.VOICE_SESSION)).toHaveLength(0);
    t.controller.focus(true);
    await settle();
    expect(t.connection.of(Operation.VOICE_SESSION).map((r) => r.voice?.paneId)).toEqual(["%3"]);
    await t.controller.release();
    expect(t.connection.of(Operation.VOICE_SESSION).map((r) => r.voice?.paneId)).toEqual(["%3", ""]);
    // Nothing refreshes or re-registers it after: a reconnect does not either.
    await vi.advanceTimersByTimeAsync(SESSION_REFRESH_MS * 2);
    t.controller.reregister();
    await settle();
    expect(t.connection.of(Operation.VOICE_SESSION)).toHaveLength(2);
  });

  it("types a dictation with what the screen adds, and says nothing was sent when the agent left before the Enter", async () => {
    const t = terminal((text, typeIntoPane) => typeIntoPane(`draft ${text}`));
    t.controller.focus(false);
    await settle();
    t.controller.beginUtterance();
    await settle();
    await t.controller.endUtterance();
    const typed = t.connection.of(Operation.TERMINAL_INPUT).map((r) => new TextDecoder().decode(r.data));
    expect(typed).toEqual(["draft list the files in this directory", "\r"]);
    expect(t.haptics.calls).toEqual(["listening", "sent"]);

    t.haptics.calls.length = 0;
    const t2 = terminal(async (text, typeIntoPane) => {
      t2.leave();
      return typeIntoPane(text);
    });
    t2.controller.focus(false);
    await settle();
    t2.controller.beginUtterance();
    await settle();
    await t2.controller.endUtterance();
    // The paste went, the Enter did not: no "sent" is played for it, and the user is told.
    expect(t2.connection.of(Operation.TERMINAL_INPUT)).toHaveLength(1);
    expect(t2.haptics.calls).toEqual(["listening", "failed"]);
  });
});

describe("VoiceController after release, whatever the user does next", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  function released(route: () => TakeRoute) {
    const h = harness();
    const haptics = new FakeHaptics();
    const toasts: string[] = [];
    const controller = new VoiceController({
      serverIdentity: "server-a",
      sessionKey: "agent-r",
      paneId: "%4",
      sessionId: "$1",
      store: h.store,
      getConnection: () => h.connection.asHostConnection(),
      recorder: h.recorder,
      recorderCoordinator: h.recorderCoordinator,
      player: h.player,
      files: h.files,
      appInForeground: () => true,
      submitDelayMs: 0,
      tailHoldMs: 0,
      haptics,
      toast: (message) => toasts.push(message),
      route,
    });
    /** Records a take and releases it; resolves to the release's promise, which settles when the take has landed or failed. */
    const take = async () => {
      controller.focus(false);
      await settle();
      controller.beginUtterance();
      await settle();
      return { landed: controller.endUtterance() };
    };
    return { ...h, controller, haptics, toasts, take };
  }

  it("settles the route at release and lets go of what it holds once the take has landed", async () => {
    const calls: string[] = [];
    const t = released(() => {
      calls.push("route");
      return { submit: async (said) => { calls.push(`submit ${said}`); }, end: () => calls.push("end") };
    });
    t.connection.answer(Operation.VOICE_TRANSCRIBE, () => {
      calls.push("transcribe");
      return transcriptResponse("ship it");
    });
    await (await t.take()).landed;
    expect(calls).toEqual(["route", "transcribe", "submit ship it", "end"]);
    expect(t.haptics.calls).toEqual(["listening", "sent"]);
  });

  it("waits for a connection lost after the transcript, past one reconnect wait, then sends", async () => {
    const sent: string[] = [];
    const t = released(() => ({ submit: async (said) => { sent.push(said); } }));
    t.connection.answer(Operation.VOICE_TRANSCRIBE, () => {
      t.connection.state = "reconnecting";
      return transcriptResponse("ship it");
    });
    const { landed } = await t.take();
    // Longer than one TRANSCRIBE_RECONNECT_WAIT_MS, still inside the deadline.
    await vi.advanceTimersByTimeAsync(TRANSCRIBE_RECONNECT_WAIT_MS + 30_000);
    expect(sent).toEqual([]);
    t.connection.state = "connected";
    t.controller.onConnected();
    await landed;
    expect(sent).toEqual(["ship it"]);
    expect(t.toasts).toEqual([]);
  });

  it("fails after the deadline, keeps the transcript in the reply field, and sends nothing late", async () => {
    const sent: string[] = [];
    const parked: string[] = [];
    let ended = 0;
    const t = released(() => ({
      submit: async (said) => { sent.push(said); },
      park: (said) => { parked.push(said); return true; },
      end: () => { ended += 1; },
    }));
    // A slow transcript, then the connection is lost until well after the deadline.
    t.connection.answer(Operation.VOICE_TRANSCRIBE, () => new Promise((resolve) => setTimeout(() => {
      t.connection.state = "reconnecting";
      resolve(transcriptResponse("ship it"));
    }, TAKE_DEADLINE_MS - 30_000)));
    const { landed } = await t.take();
    await vi.advanceTimersByTimeAsync(TAKE_DEADLINE_MS);
    await landed;
    expect(parked).toEqual(["ship it"]);
    expect(t.toasts).toEqual(["Your voice message wasn't sent. It's in the reply field."]);
    expect(t.haptics.calls).toEqual(["listening", "failed"]);
    expect(ended).toBe(1);
    expect(t.store.getState().sessions["agent-r"]?.phase).toBe("idle");
    // The connection comes back: the expired take stays unsent.
    t.connection.state = "connected";
    t.controller.onConnected();
    await vi.advanceTimersByTimeAsync(TRANSCRIBE_RECONNECT_WAIT_MS);
    expect(sent).toEqual([]);
  });

  it("puts a voice message the host never confirmed in the reply field, without the sent haptic", async () => {
    const parked: string[] = [];
    const t = released(() => ({ submit: async () => false, park: (said) => { parked.push(said); return true; } }));
    await (await t.take()).landed;
    expect(parked).toEqual(["list the files in this directory"]);
    expect(t.toasts).toEqual(["Couldn't confirm your voice message was sent. It's in the reply field."]);
    expect(t.haptics.calls).toEqual(["listening", "failed"]);
  });

  it("says a take whose transcription never answered was not sent", async () => {
    const t = released(() => ({ submit: async () => undefined, park: () => true }));
    t.connection.answer(Operation.VOICE_TRANSCRIBE, () => new Promise(() => undefined));
    const { landed } = await t.take();
    await vi.advanceTimersByTimeAsync(TAKE_DEADLINE_MS);
    await landed;
    expect(t.toasts).toEqual(["Your voice message wasn't sent."]);
  });

  it("puts a refused voice message in the reply field, and says when the agent left before it went", async () => {
    const parked: string[] = [];
    const t = released(() => ({ submit: async () => { throw new HostError("chat_turn_busy", "The agent is busy."); }, park: (said) => { parked.push(said); return true; } }));
    await (await t.take()).landed;
    expect(parked).toEqual(["list the files in this directory"]);
    expect(t.toasts).toHaveLength(1);

    const h = harness();
    const left = new VoiceController({
      serverIdentity: "server-a", sessionKey: "agent-l", paneId: "%5", sessionId: "$1", store: h.store,
      getConnection: () => h.connection.asHostConnection(), recorder: h.recorder, recorderCoordinator: h.recorderCoordinator,
      player: h.player, files: h.files, appInForeground: () => true, submitDelayMs: 0, tailHoldMs: 0,
      canSubmit: () => false, toast: (message) => h.toasts.push(message),
    });
    left.focus(false);
    await settle();
    left.beginUtterance();
    await settle();
    await left.endUtterance();
    expect(h.toasts).toEqual(["The agent has left. Your voice message wasn't sent."]);
    expect(h.connection.of(Operation.TERMINAL_INPUT)).toHaveLength(0);
  });
});

describe("VoiceController pausing other audio", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("holds from focus through a take and a reply, and gives it back on blur", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    expect(h.audioHold.calls).toEqual(["acquire"]);

    h.controller.beginUtterance();
    await settle();
    await h.controller.endUtterance();
    h.controller.onVoiceReply(reply("agent-a", "Done."));
    expect(h.player.playing).toBe(true);
    h.player.emit({ positionMs: 0, durationMs: 1_000, playing: false, finished: true });
    expect(h.audioHold.calls).toEqual(["acquire"]);

    h.controller.blur();
    await settle();
    expect(h.audioHold.calls).toEqual(["acquire", "release"]);
  });

  it("per take (Android): leaves other audio alone on focus, and holds from the press until the take has landed", async () => {
    const h = harness("agent-a", "%3", 0, 0, undefined, true);
    h.controller.focus();
    await settle();
    expect(h.audioHold.calls).toEqual([]);

    h.audioHold.probe = () => ` recording=${h.recorder.recording}`;
    h.controller.beginUtterance();
    // Taken at the press, before the microphone opens.
    expect(h.audioHold.calls).toEqual(["acquire recording=false"]);
    await settle();
    h.audioHold.probe = () => ` tones=${h.tones.calls.join(",")}`;
    await h.controller.endUtterance();
    // Given back once the transcript was sent and its tone asked for, not when the recorder stopped.
    expect(h.audioHold.calls).toEqual(["acquire recording=false", "release tones=sent"]);

    // A reply pauses other audio itself while it plays: the hold is not taken for it, or kept for the screen.
    h.controller.onVoiceReply(reply("agent-a", "Done."));
    expect(h.player.playing).toBe(true);
    h.controller.blur();
    await settle();
    expect(h.audioHold.calls).toHaveLength(2);
  });

  it("per take (Android): a take still on its way does not keep it once the screen is left", async () => {
    const h = harness("agent-a", "%3", 0, 0, undefined, true);
    let answer: (() => void) | undefined;
    h.connection.answer(Operation.VOICE_TRANSCRIBE, () => new Promise((resolve) => { answer = () => resolve(transcriptResponse("list the files")); }));
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    const landing = h.controller.endUtterance();
    await settle();
    expect(h.audioHold.calls).toEqual(["acquire"]);

    h.controller.blur();
    expect(h.audioHold.calls).toEqual(["acquire", "release"]);
    answer?.();
    await landing;
    expect(h.audioHold.calls).toEqual(["acquire", "release"]);
  });

  it("per take (Android): a canceled take gives it back", async () => {
    const h = harness("agent-a", "%3", 0, 0, undefined, true);
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    expect(h.audioHold.calls).toEqual(["acquire"]);
    await h.controller.cancelUtterance();
    expect(h.audioHold.calls).toEqual(["acquire", "release"]);
  });

  it("keeps it through iOS inactive, gives it back in the background, and holds again on return", async () => {
    const h = harness();
    h.controller.focus();
    await settle();

    h.setForeground(false);
    h.controller.onAppInactive();
    expect(h.audioHold.calls).toEqual(["acquire"]);
    h.setBackground(true);
    h.controller.onAppBackground();
    expect(h.audioHold.calls).toEqual(["acquire", "release"]);

    h.setBackground(false);
    h.controller.onAppActive();
    expect(h.audioHold.calls).toEqual(["acquire", "release", "acquire"]);
  });

  it("keeps it while replies play with the phone off, until the phone is used elsewhere", async () => {
    const h = harness();
    h.controller.focus();
    await settle();

    h.setBackground(true);
    h.setScreenOff(true);
    h.controller.onAppInactive();
    h.controller.onAppBackground();
    expect(h.audioHold.calls).toEqual(["acquire"]);

    h.setScreenOff(false);
    await vi.advanceTimersByTimeAsync(SCREEN_OFF_CHECK_MS);
    expect(h.audioHold.calls).toEqual(["acquire", "release"]);
  });

  it("keeps it until a locked take left on blur has stopped recording", async () => {
    const h = harness();
    h.audioHold.probe = () => ` recording=${h.recorder.recording}`;
    h.controller.focus();
    await settle();
    h.controller.beginUtterance();
    await settle();
    h.controller.lockUtterance();

    h.controller.blur();
    await settle();
    expect(h.audioHold.calls).toEqual(["acquire recording=false", "release recording=false"]);
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)).toHaveLength(1);
  });

  it("holds on the next focus after a screen that was left while the app was in the background", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.setBackground(true);
    h.controller.onAppBackground();
    // The screen goes while backgrounded (a take landed), so no `onAppActive` reaches it on return.
    h.controller.blur();
    h.setBackground(false);

    h.controller.focus();
    await settle();
    expect(h.audioHold.calls).toEqual(["acquire", "release", "acquire"]);
  });

  it("keeps it until a recorder prepare still running at blur has settled", async () => {
    const h = harness();
    h.controller.focus();
    h.controller.blur();
    expect(h.audioHold.calls).toEqual(["acquire"]);

    await settle();
    expect(h.audioHold.calls).toEqual(["acquire", "release"]);
  });

  it("gives it back when the session ends, and never holds outside a focused screen", async () => {
    const h = harness();
    h.controller.onAppActive();
    expect(h.audioHold.calls).toEqual([]);

    h.controller.focus();
    await settle();
    h.controller.dispose();
    expect(h.audioHold.calls).toEqual(["acquire", "release"]);
  });
});

describe("VoiceController in a talk", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  /** A session whose screen opened voice mode, then a talk began on it. */
  async function talking() {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.setTalking(true);
    await settle();
    return h;
  }

  it("gives the microphone and the pause on other apps to talk mode", async () => {
    const h = await talking();
    // The recorder that voice mode had prepared is let go, and not prepared again while the talk is on.
    expect(h.recorder.released).toBe(1);
    expect(h.audioHold.held).toBe(false);
    h.controller.onAppActive();
    h.controller.blur();
    h.controller.focus();
    await settle();
    expect(h.recorder.prepared).toBe(0);
    expect(h.audioHold.held).toBe(false);
  });

  it("plays a reply with the screen left, the app in the background and autoplay off", async () => {
    const h = await talking();
    h.setAutoPlay(false);
    h.controller.blur();
    h.setBackground(true);
    h.controller.onAppInactive();
    h.controller.onAppBackground();
    h.controller.onVoiceReply(reply("agent-a", "Still here."));
    expect(h.player.playing).toBe(true);
    expect(latestReply(h.store.getState().sessions["agent-a"])!.played).toBe(true);
  });

  it("does not stop a reply when its screen or the app is left", async () => {
    const h = await talking();
    h.controller.onVoiceReply(reply("agent-a", "A long answer."));
    expect(h.player.playing).toBe(true);
    h.controller.blur();
    h.setBackground(true);
    h.controller.onAppBackground();
    expect(h.player.playing).toBe(true);
    expect(h.player.calls).not.toContain("release");
  });

  it("forgets the reply loaded in the player it leaves, at both ends of the talk", async () => {
    const h = harness();
    h.controller.focus();
    await settle();
    h.controller.onVoiceReply(reply("agent-a", "Before the talk."));
    expect(h.player.playing).toBe(true);
    h.controller.setTalking(true);
    expect(h.player.calls.at(-1)).toBe("release");
    expect(h.store.getState().playback).toBeUndefined();
    h.controller.onVoiceReply(reply("agent-a", "During the talk.", MP3, 1n));
    expect(h.player.playing).toBe(true);
    h.controller.setTalking(false);
    expect(h.player.playing).toBe(false);
    expect(h.store.getState().playback).toBeUndefined();
  });

  it("keeps the host pushing replies when voice mode's screen goes, and lets go when the talk ends", async () => {
    const h = await talking();
    h.controller.blur();
    // The screen's own release (voice mode left, or the screen unmounted) waits for the talk.
    expect(await h.controller.release()).toBe(false);
    expect(h.connection.of(Operation.VOICE_SESSION).map((r) => r.voice?.paneId)).toEqual(["%3"]);
    h.controller.setTalking(false);
    expect(await h.controller.release()).toBe(true);
    expect(h.connection.of(Operation.VOICE_SESSION).map((r) => r.voice?.paneId)).toEqual(["%3", ""]);
  });

  it("registers a session that was only dictated into before", async () => {
    const h = harness();
    h.controller.focus(false);
    await settle();
    expect(h.connection.of(Operation.VOICE_SESSION)).toHaveLength(0);
    h.controller.setTalking(true);
    await settle();
    expect(h.connection.of(Operation.VOICE_SESSION).map((r) => r.voice?.paneId)).toEqual(["%3"]);
  });

  it("readies the recorder again for the screen in front when the talk ends", async () => {
    const h = await talking();
    h.controller.setTalking(false);
    h.controller.onAppActive();
    await settle();
    expect(h.recorder.prepared).toBe(1);
    expect(h.audioHold.held).toBe(true);
  });

  it("lets everything go when a talk that outlived its screen ends", async () => {
    const h = await talking();
    h.controller.blur();
    h.controller.onVoiceReply(reply("agent-a", "Cut short."));
    h.controller.setTalking(false);
    await settle();
    expect(h.player.playing).toBe(false);
    expect(h.recorder.prepared).toBe(0);
    expect(h.audioHold.held).toBe(false);
  });

  it("transcribes a clip talk mode cut, as one line", async () => {
    const h = await talking();
    h.connection.answer(Operation.VOICE_TRANSCRIBE, () => transcriptResponse("run the tests\nthen push"));
    expect(await h.controller.transcribeClip(new Uint8Array([1, 2, 3]), 1_500)).toBe("run the tests then push");
    expect(h.connection.of(Operation.VOICE_TRANSCRIBE)[0]!.voice?.audioMime).toBe("audio/mp4");
  });

  it("sends what was said as a released take is sent, and says whether it went", async () => {
    const h = await talking();
    expect(await h.controller.submitTalkText("run the tests")).toBe(true);
    const input = h.connection.of(Operation.TERMINAL_INPUT);
    expect(new TextDecoder().decode(input[0]!.data)).toBe("run the tests");
    expect(Array.from(input[1]!.data)).toEqual([0x0d]);
    expect(h.tones.calls).toEqual(["sent"]);
    expect(h.keepAlive).toEqual({ begun: 1, ended: 1 });
    expect(h.controller.pendingSubmission).toBeUndefined();

    h.setCanSubmit(false);
    expect(await h.controller.submitTalkText("and push")).toBe(false);
    expect(h.toasts.at(-1)).toBe("The agent has left. Your voice message wasn't sent.");
  });

  it("gives up on a message that cannot reach the host in time", async () => {
    const h = await talking();
    h.connection.state = "reconnecting";
    const sent = h.controller.submitTalkText("run the tests");
    await vi.advanceTimersByTimeAsync(TAKE_DEADLINE_MS);
    expect(await sent).toBe(false);
    expect(h.toasts.at(-1)).toBe("Your voice message wasn't sent.");
    expect(h.connection.of(Operation.TERMINAL_INPUT)).toHaveLength(0);
  });

  it("says what the newest reply says, to tell its echo from the user", async () => {
    const h = await talking();
    expect(h.controller.latestReplySpeech).toBe("");
    h.controller.onVoiceReply(reply("agent-a", "## Done", MP3, 0n, "Done."));
    expect(h.controller.latestReplySpeech).toBe("Done.");
  });
});

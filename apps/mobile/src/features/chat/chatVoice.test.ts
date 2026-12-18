// Voice mode inside a chat drives the Voice screen's controller with two
// differences: a transcript is sent as a chat message, and replies are read
// aloud with VOICE_SPEAK instead of being pushed by the host.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { create } from "@bufbuild/protobuf";

import { ChatAction, ChatItemKind, ChatTurnState } from "../../protocol/gen/chat_pb";
import { ChatClient, createChatStore } from "./ChatClient";
import { applyChatEvent } from "./chatModel";
import { followChatReplies } from "./followChatReplies";
import { chatItems, PANE, paneFrom, snapshotEvent, state, text, truncateEvent } from "./testing";
import { HostError } from "../../protocol/HostConnection";
import { Operation, ResponseSchema, VoiceReadiness, type Response } from "../../protocol/gen/envelope_pb";
import { VoiceRecorderCoordinator } from "../voice/recorderCoordinator";
import { FakeConnection, FakeFiles, FakePlayer, FakeRecorder, speechResponse, statusResponse, transcriptResponse } from "../voice/testing";
import { VoiceController } from "../voice/VoiceController";
import { createVoiceStore, latestReply } from "../voice/voiceStore";

function harness() {
  const connection = new FakeConnection();
  connection.answer(Operation.VOICE_STATUS, () => statusResponse(VoiceReadiness.READY));
  connection.answer(Operation.VOICE_TRANSCRIBE, () => transcriptResponse("add the fixture and run the tests"));
  connection.answer(Operation.VOICE_SPEAK, (request) => speechResponse(new TextEncoder().encode("mp3"), request.voice!.text));
  const store = createVoiceStore();
  const player = new FakePlayer();
  const files = new FakeFiles();
  const sent: string[] = [];
  const toasts: string[] = [];
  const controller = new VoiceController({
    serverIdentity: "server-a",
    sessionKey: "%7",
    paneId: "%7",
    sessionId: "$1",
    store,
    getConnection: () => connection.asHostConnection(),
    recorder: new FakeRecorder(),
    recorderCoordinator: new VoiceRecorderCoordinator(),
    player,
    files,
    appInForeground: () => true,
    tailHoldMs: 0,
    route: () => ({ submit: async (text) => { sent.push(text); } }),
    registerWithHost: false,
    toast: (message) => toasts.push(message),
  });
  return { connection, store, player, files, sent, toasts, controller };
}

describe("voice mode inside a chat", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it("registers nothing with the host and sends a transcript as a chat message", async () => {
    const { connection, controller, sent } = harness();
    // The shared voice mode replaces a terminal's controller for a pane that became a chat.
    expect(controller.forChat).toBe(true);
    controller.focus();
    await vi.advanceTimersByTimeAsync(0);
    expect(connection.of(Operation.VOICE_SESSION)).toHaveLength(0);
    controller.beginUtterance();
    await vi.advanceTimersByTimeAsync(0);
    await controller.endUtterance();
    expect(sent).toEqual(["add the fixture and run the tests"]);
    expect(connection.of(Operation.TERMINAL_INPUT)).toHaveLength(0);
    // A reconnect does not register it either.
    controller.onConnected();
    await vi.advanceTimersByTimeAsync(0);
    expect(connection.of(Operation.VOICE_SESSION)).toHaveLength(0);
    controller.dispose();
  });

  it("a status check nobody asked for fails quietly, where one on screen says so", async () => {
    const { connection, controller, toasts } = harness();
    connection.answer(Operation.VOICE_STATUS, () => { throw new HostError("internal", "The host could not check voice."); });
    await controller.refreshStatus(false, true);
    expect(toasts).toEqual([]);
    await controller.refreshStatus(false);
    expect(toasts).toHaveLength(1);
    controller.dispose();
  });

  it("reads a finished reply aloud, and offers Retry when synthesis fails", async () => {
    const { connection, controller, store, player } = harness();
    controller.focus();
    await vi.advanceTimersByTimeAsync(0);
    await controller.syncChatReply(true, "a1", "All **fourteen** link tests pass.", 1_767_225_660_000);
    expect(connection.of(Operation.VOICE_SPEAK)[0]!.voice!.text).toBe("All **fourteen** link tests pass.");
    let reply = latestReply(store.getState().sessions["%7"]);
    expect(reply).toMatchObject({ displayText: "All **fourteen** link tests pass.", at: 1_767_225_660_000 });
    expect(reply?.fileUri).toBeDefined();
    expect(player.calls).toContain("play");

    connection.answer(Operation.VOICE_SPEAK, () => { throw new HostError("voice_model_missing", "Voice isn't set up on this host."); });
    await controller.syncChatReply(true, "a2", "Not pushed.", 1_767_225_720_000);
    reply = latestReply(store.getState().sessions["%7"]);
    expect(reply).toMatchObject({ displayText: "Not pushed.", audioError: expect.any(String) });
    controller.dispose();
  });
});

describe("reply audio follows the chat timeline", () => {
  const first = text("a1", ChatItemKind.ASSISTANT, "First answer.");
  const question = text("u2", ChatItemKind.USER, "Second question?");
  const second = text("a2", ChatItemKind.ASSISTANT, "Second answer.", { atUnixMillis: first.atUnixMillis });
  const audio = (value: string) => speechResponse(new TextEncoder().encode(value), value);

  function chat() {
    const h = harness();
    const chat = createChatStore();
    h.controller.focus();
    const follow = () => followChatReplies(chat, PANE, h.controller, () => h.connection.state === "connected");
    let unfollow = follow();
    const show = (items: typeof first[], turn = ChatTurnState.IDLE, sending = false) => {
      const pane = paneFrom([snapshotEvent(1n, items, { state: state({ turn }) })]);
      if (sending) pane.outgoing.push({ id: "u2", text: "Second question?", acked: false });
      chat.setState({ panes: { [PANE]: pane } });
    };
    const voice = (enabled: boolean) => chat.setState({ voiceMode: { [PANE]: enabled } });
    const reply = () => latestReply(h.store.getState().sessions[PANE]);
    const reopen = (covered = false) => {
      unfollow();
      if (!covered) chat.setState({ panes: {} });
      unfollow = follow();
    };
    const end = () => { unfollow(); h.controller.dispose(); };
    return { ...h, chat, show, voice, reply, reopen, end };
  }

  it.each(["reopen", "return offline"])("leaves a reply that finished off screen ready for manual play on %s", async (visit) => {
    const h = chat();
    h.voice(true);
    h.show([first, question], ChatTurnState.WORKING);
    const working = h.chat.getState().panes[PANE]!;
    if (visit === "return offline") h.connection.state = "reconnecting";
    h.reopen(visit === "return offline");
    h.chat.setState({ panes: { [PANE]: { ...working, resyncing: true } } });
    h.chat.setState({ panes: { [PANE]: { ...working, status: "error" } } });
    h.connection.state = "connected";
    h.show([]); // A restarted provider sends an empty snapshot before it restores history.
    h.show([first, question, second]);
    await Promise.resolve();
    const missed = h.reply()!;
    expect(missed).toMatchObject({ chatItemId: second.id, played: false });
    expect(missed.fileUri).toBeDefined();
    expect(h.player.calls).not.toContain("play");
    h.controller.play(missed.id);
    expect(h.player.playing).toBe(true);

    // A subsequent turn seen working during this visit still autoplays across a resync.
    h.show([question], ChatTurnState.WORKING);
    h.chat.setState({ panes: { [PANE]: { ...working, resyncing: true } } });
    h.show([question, text("fresh", ChatItemKind.ASSISTANT, "Fresh reply.")]);
    await Promise.resolve();
    expect(h.reply()).toMatchObject({ chatItemId: "fresh", played: true });
    h.end();
  });

  it("dismisses a playing answer on the optimistic send and waits for final text even if idle arrived first", async () => {
    const h = chat();
    h.voice(true);
    h.show([first]);
    await Promise.resolve();
    const old = h.reply()!;
    expect(h.player.playing).toBe(true);
    h.show([first], ChatTurnState.IDLE, true);
    expect(h.reply()).toBeUndefined();
    expect(h.player.loaded).toBeUndefined();
    expect(h.files.deleted).toContain(old.fileUri);
    h.controller.play(old.id);
    h.show([first]); // A transient snapshot still has only the previous turn.
    expect(h.reply()).toBeUndefined();
    h.show([first, question], ChatTurnState.WORKING);
    h.show([first, question, { ...second, streaming: true }]);
    expect(h.connection.of(Operation.VOICE_SPEAK)).toHaveLength(1);
    h.show([first, question, second]);
    h.show([first, question, { ...second }]);
    await Promise.resolve();
    expect(h.reply()).toMatchObject({ chatItemId: second.id, played: true });
    expect(h.connection.of(Operation.VOICE_SPEAK).map((r) => r.voice?.text)).toEqual([first.text, second.text]);
    h.end();
  });

  it.each(["late audio", "late error", "late retry"])("%s from the first answer cannot replace, play or report over the second", async (timing) => {
    const h = chat();
    const late = Promise.withResolvers<ReturnType<typeof audio>>();
    h.connection.answer(Operation.VOICE_SPEAK, () => timing === "late retry" ? audio("") : late.promise);
    h.voice(true);
    h.show([first]);
    await Promise.resolve();
    if (timing === "late retry") {
      const id = h.reply()!.id;
      h.connection.answer(Operation.VOICE_SPEAK, () => late.promise);
      void h.controller.retrySpeak(id);
      void h.controller.retrySpeak(id);
      expect(h.connection.of(Operation.VOICE_SPEAK)).toHaveLength(2);
    }
    h.show([first, question], ChatTurnState.WORKING);
    h.connection.answer(Operation.VOICE_SPEAK, () => audio("second MP3"));
    h.show([first, question, second]);
    await Promise.resolve();
    const current = h.reply()!;
    expect(current.chatItemId).toBe(second.id);
    if (timing === "late error") late.reject(new Error("First answer failed"));
    else late.resolve(audio("first MP3"));
    await Promise.resolve();
    expect(h.reply()).toEqual(current);
    expect(h.files.files.get(current.fileUri!)).toEqual(new TextEncoder().encode("second MP3"));
    expect(h.player.calls.filter((call) => call === "play")).toHaveLength(1);
    expect(h.toasts).toEqual([]);
    h.end();
  });

  it("resyncing the same heard answer restores manual playback without autoplaying twice", async () => {
    const h = chat();
    h.voice(true);
    h.show([first]);
    await Promise.resolve();
    expect(h.reply()?.played).toBe(true);
    const pane = h.chat.getState().panes[PANE]!;
    h.chat.setState({ panes: { [PANE]: { ...pane, resyncing: true } } });
    expect(h.player.loaded).toBeUndefined();
    h.show([{ ...first }]);
    await Promise.resolve();
    expect(h.reply()?.fileUri).toBeDefined();
    expect(h.player.calls.filter((call) => call === "play")).toHaveLength(1);
    h.end();
  });

  it("a rewind from another client stops current audio and leaves the earlier answer silent", async () => {
    const h = chat();
    h.voice(true);
    h.show([first, question, second]);
    await Promise.resolve();
    expect(h.player.playing).toBe(true);

    const pane = h.chat.getState().panes[PANE]!;
    const rewound = applyChatEvent(pane, truncateEvent(2n, first.id)).pane;
    h.chat.setState({ panes: { [PANE]: rewound } });
    expect(h.reply()).toBeUndefined();
    expect(h.player.loaded).toBeUndefined();
    h.voice(false);
    h.voice(true);
    expect(h.connection.of(Operation.VOICE_SPEAK)).toHaveLength(1);

    const replacement = text("a3", ChatItemKind.ASSISTANT, "Replacement answer.");
    h.show([first, question, replacement]);
    await Promise.resolve();
    expect(h.reply()).toMatchObject({ chatItemId: replacement.id, played: true });
    h.end();
  });

  it("keeps a keyboard reply dismissed if the next send is refused before voice mode opens", async () => {
    const h = chat();
    h.show([first]);
    h.show([first], ChatTurnState.IDLE, true);
    h.show([first]);
    h.reopen();
    h.show([first]);
    h.voice(true);
    expect(h.reply()).toBeUndefined();
    expect(h.connection.of(Operation.VOICE_SPEAK)).toHaveLength(0);
    h.show([first, question, second]);
    await Promise.resolve();
    expect(h.reply()).toMatchObject({ chatItemId: second.id, played: true });
    h.end();
  });

  it("keeps a completed reply for immediate replay when switching modes without sending", async () => {
    const h = chat();
    h.voice(true);
    h.show([first]);
    await Promise.resolve();
    const heard = h.reply()!;
    h.voice(false);
    expect(h.player.playing).toBe(false);
    h.connection.state = "reconnecting";
    h.voice(true);
    expect(h.reply()).toEqual(heard);
    expect(h.files.deleted).not.toContain(heard.fileUri);
    h.controller.play(heard.id);
    expect(h.player.loaded).toBe(heard.fileUri);
    expect(h.player.playing).toBe(true);
    expect(h.connection.of(Operation.VOICE_SPEAK)).toHaveLength(1);
    h.end();
  });

  it("switching to the keyboard drops in-flight speech and enabling voice picks up the current keyboard reply", async () => {
    const h = chat();
    const late = Promise.withResolvers<ReturnType<typeof audio>>();
    h.connection.answer(Operation.VOICE_SPEAK, () => late.promise);
    h.voice(true);
    h.show([first]);
    h.voice(false);
    h.show([first, question, second]);
    late.resolve(audio("first MP3"));
    await Promise.resolve();
    expect(h.player.loaded).toBeUndefined();
    expect(h.reply()).toBeUndefined();
    expect(h.connection.of(Operation.VOICE_SPEAK)).toHaveLength(1);
    h.controller.setAutoPlay(false);
    h.connection.answer(Operation.VOICE_SPEAK, () => audio("second MP3"));
    h.voice(true);
    await Promise.resolve();
    expect(h.reply()).toMatchObject({ chatItemId: second.id, played: false });
    expect(h.player.playing).toBe(false);
    h.controller.play(h.reply()!.id);
    expect(h.files.files.get(h.player.loaded!)).toEqual(new TextEncoder().encode("second MP3"));
    h.end();
  });
});

describe("a released take in a chat whose screen was left", () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  // The chat's routing as useChatVoice gives it: the take holds the chat from release.
  function leftChat() {
    const connection = new FakeConnection();
    connection.answer(Operation.VOICE_STATUS, () => statusResponse(VoiceReadiness.READY));
    let finishTranscript: (response: Response) => void = () => undefined;
    connection.answer(Operation.VOICE_TRANSCRIBE, () => new Promise<Response>((resolve) => { finishTranscript = resolve; }));
    const chats = createChatStore();
    const client = new ChatClient({ store: chats, getConnection: () => connection, serverIdentity: () => "server-a" });
    connection.answer(Operation.CHAT, (request) => {
      const chat = request.chat!;
      if (chat.action === ChatAction.OPEN) client.onEvent({ ...snapshotEvent(10n, chatItems()), paneId: chat.paneId });
      return create(ResponseSchema, { ok: true });
    });
    const toasts: string[] = [];
    const controller = new VoiceController({
      serverIdentity: "server-a",
      sessionKey: PANE,
      paneId: PANE,
      sessionId: "$1",
      store: createVoiceStore(),
      getConnection: () => connection.asHostConnection(),
      recorder: new FakeRecorder(),
      recorderCoordinator: new VoiceRecorderCoordinator(),
      player: new FakePlayer(),
      files: new FakeFiles(),
      appInForeground: () => true,
      tailHoldMs: 0,
      registerWithHost: false,
      toast: (message) => toasts.push(message),
      canSubmit: (paneId) => {
        const status = client.pane(paneId)?.status;
        return status !== undefined && status !== "gone";
      },
      route: () => ({ submit: (said) => client.sendConfirmed(PANE, said), end: client.acquire(PANE) }),
    });
    const actions = () => connection.of(Operation.CHAT).map((request) => request.chat!.action);
    return { connection, client, controller, toasts, actions, finishTranscript: (said: string) => finishTranscript(transcriptResponse(said)) };
  }

  it("is sent after the screen let go of the chat, which closes only once it has gone", async () => {
    const t = leftChat();
    const screen = t.client.acquire(PANE);
    t.controller.focus();
    await vi.advanceTimersByTimeAsync(0);
    t.controller.beginUtterance();
    await vi.advanceTimersByTimeAsync(0);
    const take = t.controller.endUtterance();
    await vi.advanceTimersByTimeAsync(0);
    // Back: the screen lets go while the take is transcribing.
    t.controller.blur();
    screen();
    expect(t.actions()).toEqual([ChatAction.OPEN]);
    t.finishTranscript("run the migration");
    await take;
    const sends = t.connection.of(Operation.CHAT).filter((request) => request.chat!.action === ChatAction.SEND);
    expect(sends.map((request) => request.chat!.text)).toEqual(["run the migration"]);
    expect(t.actions()).toEqual([ChatAction.OPEN, ChatAction.SEND, ChatAction.CLOSE]);
    expect(t.toasts).toEqual([]);
    t.controller.dispose();
  });
});

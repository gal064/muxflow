// Talk mode's turn-taking, without React or native imports: it listens to the
// engine's events (utterances cut on the phone, interruptions of a reply) and
// decides what each one means. The engine pauses a reply the moment speech
// interrupts it; this decides, once the host has transcribed that speech,
// whether the reply resumes (nothing was said, or only "uh-huh", or the
// microphone heard the reply itself) or is dropped and the words are sent.
//
// One target at a time: the agent the talk is with (`talkSession.ts`).

import { createStore, type StoreApi } from "zustand/vanilla";

import type { BackgroundTimer, BackgroundTimerHandle } from "../../protocol/backgroundTimer";
import type { PlayerStatus, VoicePlayer } from "../voice/audioPorts";
import type { NativeTalkModule, TalkConfig, TalkDeviceKind, TalkEvent, TalkMeasures, TalkStatus } from "./native";
import { classifyTranscript, joinUtterances, replyAround, type TranscriptVerdict } from "./talkTurns";

export interface TalkTarget {
  /** The clip's transcript; empty when nothing was heard. */
  transcribe(audio: Uint8Array, durationMs: number): Promise<string>;
  /** Sends what was said to the agent. False when it did not go. */
  submit(text: string): Promise<boolean>;
  /** What the reply playing now, or last played, says: to tell its echo from the user's words. */
  replyText(): string;
  /** The engine paused the reply for an interruption: the reply's owner records it. */
  pauseReply(): void;
  resumeReply(): void;
  /** The reply is dropped: it was interrupted for real, or the user tapped. */
  stopReply(): void;
}

export interface TalkLive {
  /** A target is attached and the engine was asked to run. */
  attached: boolean;
  /** The microphone is open. */
  running: boolean;
  /** Why the microphone could not be used. The talk ends on it. */
  error: string | undefined;
  status: TalkStatus | undefined;
  /** The detector's last answer, 0 to 1, while the app is in front. */
  level: number;
  hearing: boolean;
  playing: boolean;
  muted: boolean;
  busy: "idle" | "transcribing" | "sending";
  /** The last message sent in this talk, so a wrong transcript is seen. */
  lastSent: string;
}

export type TalkLiveStore = StoreApi<TalkLive>;

const IDLE: TalkLive = { attached: false, running: false, error: undefined, status: undefined, level: 0, hearing: false, playing: false, muted: false, busy: "idle", lastSent: "" };

export function createTalkLiveStore(): TalkLiveStore {
  return createStore<TalkLive>(() => ({ ...IDLE }));
}

export type TalkPhase = "off" | "starting" | "muted" | "hearing" | "transcribing" | "sending" | "speaking" | "listening";

/** The one word for what the talk is doing now. */
export function talkPhase(live: Pick<TalkLive, "attached" | "running" | "muted" | "hearing" | "playing" | "busy">): TalkPhase {
  if (!live.attached) return "off";
  if (!live.running) return "starting";
  if (live.muted) return "muted";
  if (live.hearing) return "hearing";
  if (live.playing) return "speaking";
  if (live.busy !== "idle") return live.busy;
  return "listening";
}

/** Utterances said within this long of each other are sent as one message. */
export const MERGE_WINDOW_MS = 600;
/** A clip with less speech than this is sent only if the detector was sure of it at some point (a clear "yes" is; a bump or a cough is not). */
export const SHORT_CLIP_MS = 800;
export const SHORT_CLIP_SURE = 0.85;

export interface TalkDriverDeps {
  engine: () => NativeTalkModule | null;
  config: () => TalkConfig;
  live: TalkLiveStore;
  /** The merge window must elapse with the app in the background too, where JavaScript timers are frozen. */
  timer: () => BackgroundTimer;
  readClip(uri: string): Promise<Uint8Array>;
  deleteClip(uri: string): void;
  /** Asks for the microphone if it was never granted. */
  micPermission(): Promise<boolean>;
  /** A button of the talk's notification. */
  onAction?(action: "mute" | "end"): void;
  /** Never given what was said: the app's log can leave the phone in a diagnostics bundle. */
  log?(line: string): void;
}

export class TalkDriver {
  private owner: symbol | undefined;
  private target: TalkTarget | undefined;
  /** Bumped on every attach and detach, so work begun for an earlier target is dropped when it lands. */
  private generation = 0;
  private subscription: { remove(): void } | undefined;
  /** Clips are handled one at a time, in the order they were said. */
  private chain: Promise<void> = Promise.resolve();
  private sending: Promise<void> = Promise.resolve();
  private pendingClips = 0;
  private hearing = false;
  /** The utterance being heard: an earlier one's end, arriving late, does not end this one. */
  private hearingId = -1;
  /** Transcripts waiting out the merge window. */
  private parts: string[] = [];
  private flushTimer: BackgroundTimerHandle | undefined;
  /** The engine paused the reply for speech whose transcript is not in yet. */
  private replyPaused = false;
  /** A reply asked to play while the user was mid-utterance; it starts when they finish. */
  private pendingPlay = false;
  /** Where the reply is, for telling its echo: only what it said just before an interruption can be heard back. */
  private replyAt = { positionMs: 0, durationMs: 0 };
  private rate = 1;
  /** The audio set-up last logged, so the log says when it changes. */
  private audioLine = "";
  private readonly playerListeners = new Set<(status: PlayerStatus) => void>();

  constructor(private readonly deps: TalkDriverDeps) {}

  /** `owner` now has the microphone: the engine starts. */
  attach(owner: symbol, target: TalkTarget): void {
    this.owner = owner;
    this.target = target;
    this.generation += 1;
    this.resetTurn();
    this.audioLine = "";
    this.listen();
    this.deps.live.setState({ ...IDLE, attached: true });
    void this.startEngine(this.generation);
  }

  /** A no-op unless `owner` is the one attached. */
  detach(owner: symbol): void {
    if (this.owner !== owner) return;
    this.owner = undefined;
    this.target = undefined;
    this.generation += 1;
    this.resetTurn();
    this.deps.engine()?.stop();
    this.deps.live.setState({ ...IDLE });
    this.note("stopped");
  }

  get attached(): boolean {
    return this.owner !== undefined;
  }

  /** A Talk setting changed: a changed audio path restarts the microphone, a threshold applies at once. */
  configChanged(): void {
    // Also while the microphone is still starting: the engine keeps what it is given for when it runs.
    if (this.owner === undefined) return;
    const config = this.deps.config();
    this.deps.engine()?.update(config);
    this.note(`settings ${settingsLine(config)}`);
  }

  setMuted(muted: boolean): void {
    if (this.owner === undefined) return;
    this.deps.engine()?.setMuted(muted);
    this.deps.live.setState({ muted });
    this.note(muted ? "muted" : "unmuted");
  }

  /** The user said what the Bluetooth device in use is. */
  setDeviceKind(kind: TalkDeviceKind): void {
    if (this.owner === undefined) return;
    this.deps.engine()?.setDeviceKind(kind);
    this.note(`bluetooth device said to be a ${kind}`);
  }

  /** A tap on the talk surface while a reply plays, or is paused for an interruption: the reply stops. */
  interrupt(): void {
    this.replyPaused = false;
    this.pendingPlay = false;
    this.target?.stopReply();
    this.note("reply stopped by tap");
  }

  /**
   * The reply player voice mode uses while a talk is on: the engine's, so a
   * reply plays on the talk's audio path and speech can interrupt it. Voice
   * mode also plays a car's replies on it with no talk on (`sharedAudio.ts`).
   */
  readonly player: VoicePlayer = {
    load: (uri) => {
      this.pendingPlay = false;
      this.replyPaused = false;
      // Without a talk nothing else has asked for the engine's events yet.
      this.listen();
      this.deps.engine()?.load(uri);
    },
    play: () => {
      // Never over the user: a reply that lands mid-utterance waits for them to finish.
      // Nor before the microphone session is up: the reply belongs on its audio path from the first word.
      if (this.hearing || this.starting) {
        this.pendingPlay = true;
        this.note(this.hearing ? "reply held until the user finishes" : "reply held until the microphone is ready");
        return;
      }
      this.playNow();
    },
    pause: () => {
      this.pendingPlay = false;
      this.deps.engine()?.pause();
    },
    stop: () => {
      this.pendingPlay = false;
      this.deps.engine()?.stopPlayback();
    },
    seek: (positionMs) => this.deps.engine()?.seek(positionMs),
    setRate: (rate) => {
      this.rate = rate;
      this.deps.engine()?.setRate(rate);
    },
    onStatus: (listener) => {
      this.playerListeners.add(listener);
      return () => this.playerListeners.delete(listener);
    },
    release: () => {
      this.pendingPlay = false;
      this.replyPaused = false;
      this.deps.engine()?.release();
    },
  };

  // ---- engine ---------------------------------------------------------------------

  /** A target is attached and the engine has not said it is running, or that it failed. */
  private get starting(): boolean {
    const live = this.deps.live.getState();
    return this.owner !== undefined && !live.running && !live.error;
  }

  private playNow(): void {
    const engine = this.deps.engine();
    engine?.setRate(this.rate);
    engine?.play();
  }

  private listen(): void {
    if (this.subscription) return;
    this.subscription = this.deps.engine()?.addListener("onTalkEvent", (event) => this.onEvent(event));
  }

  private async startEngine(generation: number): Promise<void> {
    const engine = this.deps.engine();
    if (!engine) {
      this.deps.live.setState({ error: "Talk is not available on this phone." });
      return;
    }
    let granted = false;
    try {
      granted = await this.deps.micPermission();
    } catch {
      granted = false;
    }
    if (generation !== this.generation) return;
    if (!granted) {
      this.deps.live.setState({ error: "Talk needs the microphone permission." });
      return;
    }
    // A mute belongs to the talk it was tapped in.
    const config = this.deps.config();
    try {
      engine.setMuted(false);
      engine.start(config);
    } catch (error) {
      this.note(`start failed ${errorName(error)}`);
      this.deps.live.setState({ error: "Talk could not start." });
      return;
    }
    this.note(`listening ${settingsLine(config)}`);
  }

  /** Public for tests, which feed it the engine's events. */
  onEvent(event: TalkEvent): void {
    const live = this.deps.live;
    switch (event.type) {
      case "status":
        // After a detach the engine still says it stopped; that is nobody's error.
        if (this.owner === undefined) return;
        live.setState({ status: event, running: event.running, error: event.error ?? live.getState().error });
        if (event.error) this.note("microphone failed");
        this.noteAudio(event);
        // Running: a reply held for the start waits no longer.
        this.playHeld();
        return;
      case "level":
        // In twentieths, so subscribers repaint only when a meter would move.
        live.setState({ level: Math.round(event.probability * 20) / 20 });
        return;
      case "playback":
        this.onPlayback(event);
        return;
      case "action":
        this.deps.onAction?.(event.action);
        return;
      default:
        break;
    }
    if (this.owner === undefined) {
      // Said to a target that has gone: nobody is to hear it.
      if (event.type === "speechEnd") this.deps.deleteClip(event.uri);
      return;
    }
    switch (event.type) {
      case "speechStart":
        this.hearing = true;
        this.hearingId = event.id;
        this.clearFlush();
        live.setState({ hearing: true });
        return;
      case "bargeIn":
        this.replyPaused = true;
        this.target?.pauseReply();
        this.note(`reply paused: speech ${Math.round(event.afterMs)} ms into it`);
        return;
      case "speechDiscarded":
      case "speechFailed": {
        this.heardEnd(event.id);
        this.note(event.type === "speechFailed" ? "clip failed" : `${event.dropped ? "utterance dropped" : "too short to be speech"}: ${measuresLine(event)}`);
        // Through the chain, so it is settled after the clips said before it.
        this.enqueue(async () => this.afterUtterance());
        return;
      }
      case "speechEnd": {
        this.heardEnd(event.id);
        // A short sound the detector was never sure of is a noise, and hosts make phrases nobody said out of those.
        if (event.speechMs < SHORT_CLIP_MS && event.peak < SHORT_CLIP_SURE) {
          this.deps.deleteClip(event.uri);
          this.note(`too faint to be speech: ${measuresLine(event)}`);
          this.enqueue(async () => this.afterUtterance());
          return;
        }
        this.pendingClips += 1;
        const generation = this.generation;
        this.enqueue(() => this.handleClip(event.uri, event.durationMs, generation, measuresLine(event)));
        return;
      }
    }
  }

  /** Utterance `id` is over. One that ended earlier and reports late does not end the one being heard now. */
  private heardEnd(id: number): void {
    if (id !== this.hearingId) return;
    this.hearing = false;
    this.deps.live.setState({ hearing: false });
  }

  private onPlayback(event: Extract<TalkEvent, { type: "playback" }>): void {
    this.deps.live.setState({ playing: event.state === "playing" });
    // Not on "playing": the player's last progress report can cross the interruption that paused it.
    if (event.state === "stopped" || event.state === "finished" || event.state === "failed") this.replyPaused = false;
    if (event.state === "failed") this.note("playback failed");
    this.replyAt = { positionMs: event.positionMs, durationMs: event.durationMs };
    const status: PlayerStatus = {
      positionMs: Math.round(event.positionMs),
      durationMs: Math.round(event.durationMs),
      playing: event.state === "playing",
      // One that could not play is over too: its owner must not go on showing it as playing.
      finished: event.state === "finished" || event.state === "failed",
    };
    for (const listener of this.playerListeners) listener(status);
  }

  // ---- utterances -------------------------------------------------------------------

  private enqueue(work: () => Promise<void>): void {
    this.chain = this.chain.then(work).catch((error: unknown) => this.note(`error ${errorName(error)}`));
  }

  private async handleClip(uri: string, durationMs: number, generation: number, measured: string): Promise<void> {
    const live = this.deps.live;
    try {
      const target = this.target;
      if (!target || generation !== this.generation) return;
      live.setState({ busy: "transcribing" });
      let text = "";
      let failed = false;
      try {
        const audio = await this.deps.readClip(uri);
        text = await target.transcribe(audio, durationMs);
      } catch (error) {
        failed = true;
        this.note(`transcription failed ${errorName(error)}: ${measured}`);
      }
      if (generation !== this.generation) return;
      if (failed) {
        // The words are lost: said aloud, since nobody is looking. A reply it paused resumes below.
        this.deps.engine()?.playTone("failed");
        return;
      }
      const verdict = classifyTranscript(text, {
        overReply: this.replyPaused,
        replyText: replyAround(target.replyText(), this.replyAt.positionMs, this.replyAt.durationMs),
      });
      this.note(`heard ${Math.round(durationMs / 100) / 10} s: ${verdict}: ${measured}`);
      this.settle(verdict, text);
    } finally {
      this.deps.deleteClip(uri);
      this.pendingClips -= 1;
      if (live.getState().busy === "transcribing") live.setState({ busy: "idle" });
      if (generation === this.generation) this.afterUtterance();
    }
  }

  private settle(verdict: TranscriptVerdict, text: string): void {
    switch (verdict) {
      case "message":
        // A reply held while this was said is dropped too: started now, the send would cut it a moment in.
        if (this.replyPaused || this.pendingPlay) {
          this.replyPaused = false;
          this.pendingPlay = false;
          this.target?.stopReply();
          this.note("reply dropped: interrupted");
        }
        this.parts.push(text);
        return;
      case "stop":
        this.replyPaused = false;
        this.pendingPlay = false;
        this.target?.stopReply();
        this.note("reply silenced, nothing sent");
        return;
      default:
        // Nothing was said, a listening noise, or the reply heard itself: the reply resumes in `afterUtterance`.
        return;
    }
  }

  /** Starts a reply that was held, once nothing holds it. */
  private playHeld(): void {
    if (!this.pendingPlay || this.hearing || this.starting) return;
    this.pendingPlay = false;
    this.playNow();
  }

  /** An utterance is settled. Once nobody is speaking and nothing is being transcribed, the reply and the send go on. */
  private afterUtterance(): void {
    const quiet = !this.hearing && this.pendingClips === 0;
    if (quiet && this.replyPaused) {
      this.replyPaused = false;
      this.target?.resumeReply();
      this.note("reply resumed: nothing was said");
    }
    if (quiet) this.playHeld();
    if (this.parts.length > 0) this.scheduleFlush();
  }

  private scheduleFlush(): void {
    this.clearFlush();
    this.flushTimer = this.deps.timer().set(MERGE_WINDOW_MS, () => {
      this.flushTimer = undefined;
      this.flush();
    });
  }

  private clearFlush(): void {
    if (this.flushTimer !== undefined) this.deps.timer().clear(this.flushTimer);
    this.flushTimer = undefined;
  }

  private flush(): void {
    // Still talking, or a clip is still with the host: `afterUtterance` comes back here.
    if (this.hearing || this.pendingClips > 0) return;
    const text = joinUtterances(this.parts);
    this.parts = [];
    const target = this.target;
    if (!text || !target) return;
    const generation = this.generation;
    const live = this.deps.live;
    this.sending = this.sending
      .then(async () => {
        if (generation !== this.generation) return;
        live.setState({ busy: "sending" });
        if ((await target.submit(text)) && generation === this.generation) live.setState({ lastSent: text });
      })
      .catch((error: unknown) => this.note(`send failed ${errorName(error)}`))
      .finally(() => {
        if (live.getState().busy === "sending") live.setState({ busy: "idle" });
      });
  }

  private resetTurn(): void {
    this.clearFlush();
    this.parts = [];
    this.hearing = false;
    this.replyPaused = false;
    this.pendingPlay = false;
  }

  /** Where the talk's audio goes, logged when it changes: a pasted log then says which path a reply took. */
  private noteAudio(status: TalkStatus): void {
    const mic = status.inputDevice || "?";
    const line = `audio car=${status.car} bluetooth=${status.bluetooth} replyAs=${status.replyAs} link=${status.link} voiceInterrupt=${status.voiceInterrupt} mic=${mic} out=${status.phoneSpeaker ? "phone" : "other"} mode=${status.mode}`;
    if (!status.running || line === this.audioLine) return;
    this.audioLine = line;
    this.note(line);
  }

  private note(line: string): void {
    this.deps.log?.(`talk ${line}`);
  }
}

/** The settings a talk listens with, for the log: a pasted log then says what each utterance was judged by. */
function settingsLine(config: TalkConfig): string {
  return `call=${config.call} threshold=${config.threshold} startMs=${config.startMs} overDb=${config.overDb}`;
}

/** An utterance's numbers, for the log: how long and how sure the detector was, and how loud against the sound before it. */
function measuresLine(event: TalkMeasures & { duringPlayback: boolean }): string {
  const background = event.backgroundDb === null ? "?" : `${Math.round(event.backgroundDb)} dB`;
  return `speech=${Math.round(event.speechMs)} ms score=${event.mean.toFixed(2)}/${event.peak.toFixed(2)} level=${Math.round(event.levelDb)} dB opening=${Math.round(event.openDb)} dB background=${background} overReply=${event.duringPlayback}`;
}

/** Errors carry what the host or the file system said, which can quote what was heard: only their kind is logged. */
function errorName(error: unknown): string {
  return error instanceof Error ? error.name : typeof error;
}

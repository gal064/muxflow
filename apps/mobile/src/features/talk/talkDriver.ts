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
import type { NativeTalkModule, TalkConfig, TalkEvent, TalkStatus } from "./native";
import { classifyTranscript, echoNumbers, joinUtterances, replyAround, type TranscriptVerdict } from "./talkTurns";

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
  // DIAGNOSTIC BUILD: what is counted and last logged, so the log says what changed and a talk ends with its totals.
  private stats = newStats();
  private lastAudioLine = "";
  private lastPlayback = "";
  private readonly playerListeners = new Set<(status: PlayerStatus) => void>();

  constructor(private readonly deps: TalkDriverDeps) {}

  /** `owner` now has the microphone: the engine starts. */
  attach(owner: symbol, target: TalkTarget): void {
    this.owner = owner;
    this.target = target;
    this.generation += 1;
    this.resetTurn();
    this.stats = newStats();
    this.lastAudioLine = "";
    this.lastPlayback = "";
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
    this.note(`summary ${summary(this.stats)}`);
    this.note("stopped");
  }

  get attached(): boolean {
    return this.owner !== undefined;
  }

  /** The audio preference changed: a changed audio path restarts the microphone. */
  configChanged(): void {
    // Also while the microphone is still starting: the engine keeps what it is given for when it runs.
    if (this.owner === undefined) return;
    this.deps.engine()?.update(this.deps.config());
  }

  setMuted(muted: boolean): void {
    if (this.owner === undefined) return;
    this.deps.engine()?.setMuted(muted);
    this.deps.live.setState({ muted });
    this.note(muted ? "muted" : "unmuted");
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
   * reply plays on the talk's audio path and speech can interrupt it.
   */
  readonly player: VoicePlayer = {
    load: (uri) => {
      this.pendingPlay = false;
      this.replyPaused = false;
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
    try {
      engine.setMuted(false);
      engine.start(this.deps.config());
    } catch (error) {
      this.note(`start failed ${errorName(error)}`);
      this.deps.live.setState({ error: "Talk could not start." });
      return;
    }
    this.note(`listening call=${this.deps.config().call}`);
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
      case "meter":
        this.note(
          `meter ${event.playingMs > 0 ? `reply playing${event.replyForMs >= 0 ? ` ${ms(event.replyForMs)} in` : ""}` : event.sinceReplyMs >= 0 && event.sinceReplyMs < 60_000 ? `${ms(event.sinceReplyMs)} after reply` : "no reply"}` +
            ` window=${ms(event.windowMs)} detector=${event.peak.toFixed(2)} overThreshold=${ms(event.overMs)} mic=${Math.round(event.levelDb)}dB loudest=${Math.round(event.loudestDb)}dB`,
        );
        return;
      case "ignored":
        if (event.screened) {
          this.stats.screened += 1;
          this.note(`speech-like sound under the music screen, music not touched (mic=${event.levelDb === undefined ? "?" : Math.round(event.levelDb)}dB)`);
          return;
        }
        this.stats.guarded += 1;
        this.note(`speech-like sound held back by the guard ${when(event)}${event.duringPlayback && live.getState().status?.voiceInterrupt === false ? " (car speakers: a voice cannot interrupt)" : ""}`);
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
        this.stats.utterances += 1;
        this.note(`utterance #${event.id} began ${when(event)}${event.openDb === undefined ? "" : ` mic=${Math.round(event.openDb)}dB`}${event.overMusic ? " over the car's music: checked once it stops" : ""}`);
        return;
      case "bargeIn":
        this.stats.interruptions += 1;
        this.replyPaused = true;
        this.target?.pauseReply();
        this.note(`reply paused: speech ${Math.round(event.afterMs)} ms into it`);
        return;
      case "speechDiscarded":
      case "speechFailed": {
        this.heardEnd(event.id);
        const withMusic = event.type === "speechDiscarded" && event.music === true;
        if (withMusic) this.stats.stoppedWithMusic += 1;
        else if (event.type === "speechDiscarded" && !event.dropped) this.stats.tooShort += 1;
        this.note(
          event.type === "speechFailed"
            ? "clip failed"
            : withMusic
              ? `dropped: it stopped when the music did (${event.speechMs} ms of speech, ${Math.round(event.afterPauseMs ?? 0)} ms after the pause)`
              : event.dropped
                ? "utterance dropped"
                : `too short to be speech (${event.speechMs} ms)`,
        );
        // Through the chain, so it is settled after the clips said before it.
        this.enqueue(async () => this.afterUtterance());
        return;
      }
      case "speechEnd": {
        this.heardEnd(event.id);
        this.note(`utterance #${event.id} ended speech=${ms(event.speechMs)} clip=${ms(event.durationMs)} detector=${event.peak.toFixed(2)} mic=${event.levelDb === undefined ? "?" : Math.round(event.levelDb)}dB overReply=${event.duringPlayback}`);
        // A short sound the detector was never sure of is a noise, and hosts make phrases nobody said out of those.
        if (event.speechMs < SHORT_CLIP_MS && event.peak < SHORT_CLIP_SURE) {
          this.deps.deleteClip(event.uri);
          this.stats.tooFaint += 1;
          this.note(`too faint to be speech (${Math.round(event.speechMs)} ms)`);
          this.enqueue(async () => this.afterUtterance());
          return;
        }
        this.pendingClips += 1;
        const generation = this.generation;
        this.enqueue(() => this.handleClip(event.uri, event.durationMs, generation));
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
    const playback = `${event.state} out=${event.outputDevice || "?"}`;
    if (playback !== this.lastPlayback) {
      this.lastPlayback = playback;
      this.note(`reply ${event.state} at ${ms(event.positionMs)} of ${ms(event.durationMs)} out=${event.outputDevice || "?"}`);
    }
    this.replyAt = { positionMs: event.positionMs, durationMs: event.durationMs };
    const status: PlayerStatus = {
      positionMs: Math.round(event.positionMs),
      durationMs: Math.round(event.durationMs),
      playing: event.state === "playing",
      finished: event.state === "finished",
    };
    for (const listener of this.playerListeners) listener(status);
  }

  // ---- utterances -------------------------------------------------------------------

  private enqueue(work: () => Promise<void>): void {
    this.chain = this.chain.then(work).catch((error: unknown) => this.note(`error ${errorName(error)}`));
  }

  private async handleClip(uri: string, durationMs: number, generation: number): Promise<void> {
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
        this.note(`transcription failed ${errorName(error)}`);
      }
      if (generation !== this.generation) return;
      if (failed) {
        // The words are lost: said aloud, since nobody is looking. A reply it paused resumes below.
        this.deps.engine()?.playTone("failed");
        return;
      }
      const overReply = this.replyPaused;
      const reply = target.replyText();
      const nearby = replyAround(reply, this.replyAt.positionMs, this.replyAt.durationMs);
      const verdict = classifyTranscript(text, { overReply, replyText: nearby });
      // Numbers only: how many words were heard and how many of them are not the reply's own.
      const near = echoNumbers(text, nearby);
      const whole = echoNumbers(text, reply);
      const tally = overReply ? this.stats.overReply : this.stats.clear;
      tally[verdict] = (tally[verdict] ?? 0) + 1;
      if (!overReply && verdict === "message" && whole.words >= 2 && whole.wrong * 3 <= whole.words) this.stats.sentLooksLikeReply += 1;
      this.note(
        `heard ${Math.round(durationMs / 100) / 10} s: ${verdict} overReply=${overReply} words=${near.words}` +
          ` notInReplyNearby=${near.wrong}/${near.words} (of ${near.replyWords} reply words) notInWholeReply=${whole.wrong}/${whole.words} (of ${whole.replyWords}) replyAt=${ms(this.replyAt.positionMs)}/${ms(this.replyAt.durationMs)}`,
      );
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

  private note(line: string): void {
    this.deps.log?.(`talk ${line}`);
  }

  /** DIAGNOSTIC BUILD: the audio set-up, logged when any of it changes. */
  private noteAudio(status: TalkStatus): void {
    const effect = (name: "echoCanceler" | "noiseSuppressor" | "autoGain"): string => {
      const one = status.effects[name];
      return !one ? "?" : !one.available ? "absent" : !one.attached ? "not attached" : one.enabled ? "on" : "off";
    };
    const line =
      `audio running=${status.running} setting=${this.deps.config().call ? "phone call" : "standard"} mode=${status.mode} mic=${status.inputDevice || "?"}` +
      ` stream=[${status.recording ?? "?"}] echoCanceler=${effect("echoCanceler")} noiseSuppressor=${effect("noiseSuppressor")} autoGain=${effect("autoGain")}` +
      ` replyTo=${status.route ?? "?"} connected=${status.outputs ?? "?"} callDevice=${status.communicationDevice || "none"} phoneSpeaker=${status.phoneSpeaker}` +
      ` music=${status.music} focus=${status.focus} otherAudio=${status.otherAudio}` +
      ` car=${status.car ?? "?"} replyAs=${status.replyAs ?? "?"} callLink=${status.link ?? "?"} voiceInterrupt=${status.voiceInterrupt ?? "?"}`;
    if (line === this.lastAudioLine) return;
    this.lastAudioLine = line;
    this.note(line);
  }
}

interface TalkStats {
  utterances: number;
  /** Utterances that paused a reply. */
  interruptions: number;
  guarded: number;
  /** Too quiet to be the user over the car's music: nothing was paused for them. */
  screened: number;
  /** Opened over the car's music and stopped when it did. */
  stoppedWithMusic: number;
  tooShort: number;
  tooFaint: number;
  /** Verdicts of the utterances that paused a reply, and of the others. */
  overReply: Partial<Record<TranscriptVerdict, number>>;
  clear: Partial<Record<TranscriptVerdict, number>>;
  /** Sent as a message, away from a reply, yet mostly the last reply's own words. */
  sentLooksLikeReply: number;
}

function newStats(): TalkStats {
  return { utterances: 0, interruptions: 0, guarded: 0, screened: 0, stoppedWithMusic: 0, tooShort: 0, tooFaint: 0, overReply: {}, clear: {}, sentLooksLikeReply: 0 };
}

function summary(stats: TalkStats): string {
  const verdicts = (tally: Partial<Record<TranscriptVerdict, number>>): string =>
    Object.entries(tally).map(([verdict, count]) => `${verdict}=${count}`).join(",") || "none";
  return (
    `utterances=${stats.utterances} pausedAReply=${stats.interruptions} verdictsOverReply=[${verdicts(stats.overReply)}] verdictsOtherwise=[${verdicts(stats.clear)}]` +
    ` sentThatLooksLikeTheReply=${stats.sentLooksLikeReply} heldBackByGuard=${stats.guarded} underMusicScreen=${stats.screened} stoppedWithMusic=${stats.stoppedWithMusic} tooShort=${stats.tooShort} tooFaint=${stats.tooFaint}`
  );
}

function ms(value: number): string {
  return `${Math.round(value)}ms`;
}

/** Where an engine event fell relative to the reply. */
function when(event: { duringPlayback: boolean; replyForMs?: number; sinceReplyMs?: number }): string {
  if (event.replyForMs !== undefined && event.replyForMs >= 0) return `${ms(event.replyForMs)} into the reply`;
  if (event.sinceReplyMs !== undefined && event.sinceReplyMs >= 0) return `${ms(event.sinceReplyMs)} after the reply stopped`;
  return event.duringPlayback ? "during the reply" : "with no reply played yet";
}

/** Errors carry what the host or the file system said, which can quote what was heard: only their kind is logged. */
function errorName(error: unknown): string {
  return error instanceof Error ? error.name : typeof error;
}

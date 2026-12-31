// One voice session with one pane (docs/mobile/voice-mode-plan.md §5.2,
// design.md §9.11), without React: the host readiness probe, the session
// registration the host needs to push replies here, hold-to-talk →
// transcribe → TERMINAL_INPUT, pushed replies → the one player, and End
// session. The session outlives the screen: `voiceRegistry` keeps the
// controller until `endSession()`; the screen `focus()`es and `blur()`s it.

import { jsBackgroundTimer, type BackgroundTimer, type BackgroundTimerHandle } from "../../protocol/backgroundTimer";
import { ConnectionClosedError, HostError, type HostConnection } from "../../protocol/HostConnection";
import type { VoiceSpeech } from "../../protocol/gen/envelope_pb";
import { newOperationId, terminalInput, voiceProvision, voiceSession, voiceSpeak, voiceStatus, voiceTranscribe } from "../../protocol/requests";
import { utf8Encode } from "../terminal/bytes";
import { CR } from "../terminal/chips";
import { SUBMIT_DELAY_MS } from "../terminal/TerminalController";
import type { AgentLifecycle } from "../../store/sessionStore";
import { RECORDING_MIME, type PlayerStatus, type VoiceAudioHold, type VoiceFiles, type VoicePlayer, type VoiceRecorder } from "./audioPorts";
import type { VoiceHaptics } from "./haptics";
import type { VoiceRecorderCoordinator } from "./recorderCoordinator";
import type { VoiceTones } from "./tones";
import { describeVoiceError, STATUS_CHANGING_CODES } from "./voiceErrors";
import { latestReply, type VoiceMessage, type VoiceReadinessState, type VoiceStore } from "./voiceStore";

export interface VoiceControllerOptions {
  serverIdentity: string;
  /** Registry-assigned immutable local identity; defaults to the pane id in direct tests. */
  sessionKey?: string;
  paneId: string;
  sessionId: string;
  store: VoiceStore;
  getConnection: () => HostConnection | null;
  recorder: VoiceRecorder;
  /** Process-global ordering and listening state for the shared native recorder. */
  recorderCoordinator: VoiceRecorderCoordinator;
  player: VoicePlayer;
  files: VoiceFiles;
  /** `AppState.currentState === "active"`: nothing auto-plays in the background (§1). */
  appInForeground: () => boolean;
  /** `AppState.currentState === "background"`; iOS `inactive` (Control Center) is not. Absent means never. */
  appInBackground?: () => boolean;
  /**
   * The phone is off or locked and the preference allows replies then. Checked
   * when the app backgrounds and every `SCREEN_OFF_CHECK_MS` after, so unlocking
   * into another app ends it. Absent means never.
   */
  canPlayScreenOff?: () => boolean;
  /** Android freezes JS timers while the app is backgrounded; the delays that must still elapse then run here. */
  backgroundTimer?: BackgroundTimer;
  /** Tactile acknowledgements for the steps the user cannot see; absent in tests that do not care. */
  haptics?: VoiceHaptics;
  /** Short tones for the same steps, all but the press (a sound there would be recorded). */
  tones?: VoiceTones;
  /** Pauses other apps' audio while this session is in use, or for each take (`syncAudioHold`). */
  audioHold?: VoiceAudioHold;
  /**
   * Android: other apps are paused only for each take, from the press until
   * the take has landed or failed (or its screen is left), and play in
   * between; a reply pauses them itself while it plays. Otherwise (iOS) they
   * stay paused for as long as the session is in use.
   */
  audioHoldPerTake?: boolean;
  /** Initial reply playback speed; `setPlaybackRate` follows the preference afterwards. */
  playbackRate?: number;
  /** Initial autoplay preference; `setAutoPlay` follows it afterwards. */
  autoPlay?: boolean;
  toast?: (message: string) => void;
  log?: (line: string) => void;
  now?: () => number;
  /** The host holds a 10-minute TTL on a session; the phone refreshes it every 5 (§4.3). */
  sessionRefreshMs?: number;
  /** Test seam for `TAIL_HOLD_MS`; 0 stops the recorder the moment the press ends. */
  tailHoldMs?: number;
  /** Gap between the transcript paste and the CR that submits it (`SUBMIT_DELAY_MS`); tests pass 0. */
  submitDelayMs?: number;
  /** Rechecked after transcription and before Enter so an ordinary shell never receives a submission. */
  canSubmit?: (paneId: string) => boolean;
  /** iOS: holds off suspension while an utterance is on its way to the pane. The answer ends the hold. */
  keepAlive?: () => () => void;
  /**
   * Where a released take goes, asked once at release: leaving voice mode or
   * the screen afterwards does not change it. Without it the transcript is
   * typed into the terminal as it is.
   */
  route?: () => TakeRoute;
  /**
   * Whether the host pushes this pane's replies (VOICE_SESSION). Default true.
   * A chat reads its own replies aloud with `syncChatReply`, so it registers nothing.
   */
  registerWithHost?: boolean;
}

/** A released take's way to the pane, settled at release. */
export interface TakeRoute {
  /**
   * Delivers the transcript. A chat sends it as a message (docs/design/chat-plan.md
   * §5 F); a terminal's hold to dictate types it with the reply field's text,
   * through `typeIntoPane`. False when nothing was sent, or it was not confirmed.
   */
  submit: (text: string, typeIntoPane: (text: string) => Promise<boolean>) => Promise<boolean | void>;
  /** Puts a transcript that was not sent where the user finds it. False when there is nowhere: it is only reported. */
  park?: (text: string) => boolean;
  /** The take has landed or failed: whatever the route held for it goes. */
  end?: () => void;
}

/** One released take on its way. */
interface Take {
  route: TakeRoute | undefined;
  /** `TAKE_DEADLINE_MS` passed: the take was reported as failed and does nothing more. */
  expired: boolean;
  /** The transcript, once there is one. */
  text: string | undefined;
  /** It has been handed to its route: it may have been sent. */
  sending: boolean;
}

export const SESSION_REFRESH_MS = 5 * 60_000;
/**
 * From release, a take has this long to reach its pane, whatever happens
 * meanwhile (the screen or the app left, the connection lost). Then it fails.
 */
export const TAKE_DEADLINE_MS = 3 * 60_000;
/** Nothing tells a backgrounded app that the phone was unlocked into another one, so it looks. */
export const SCREEN_OFF_CHECK_MS = 2_000;
/** The steps between press and pane whose failure loses the utterance; each gets the error haptic. */
const UTTERANCE_STEPS = new Set(["record", "recorder.stop", "transcribe", "input"]);
/** Releases shorter than this are a mis-tap, not an utterance (§5.2). */
export const MIN_UTTERANCE_MS = 300;
/**
 * A take still recording this long after the press is sent as if released.
 * The host refuses audio over 300 s (`MAX_AUDIO_MILLIS`); the gap covers
 * `TAIL_HOLD_MS` and the encoder's clock not matching the phone's.
 */
export const MAX_UTTERANCE_MS = 295_000;
/**
 * How long the recorder keeps running after the finger lifts. Android's
 * MediaRecorder drops the audio still in its encoder pipeline when stopped
 * (the phone's clips came out ~200 ms shorter than the hold), and a speaker
 * lets go on the last syllable, so an immediate stop loses the final word.
 */
export const TAIL_HOLD_MS = 350;
/** VOICE_SPEAK refuses longer text (`MAX_SPEAK_CHARS` in apps/host/src/service/voice.rs). */
export const MAX_SPEAK_CHARS = 32 * 1024;
/**
 * A warm host answers a short take in ~1 s. The budget covers the longest one:
 * uploading ~1.2 MB over a weak mobile link, a cold sidecar load and ~6 s of
 * recognition.
 */
export const TRANSCRIBE_TIMEOUT_MS = 120_000;
/**
 * One wait for a lost connection to come back. A take waits again after it
 * until its deadline (`TAKE_DEADLINE_MS`); the bytes stay in memory meanwhile.
 */
export const TRANSCRIBE_RECONNECT_WAIT_MS = 90_000;
export const SPEAK_TIMEOUT_MS = 60_000;
/** The speech model download answers only when done; progress arrives as events. */
export const PROVISION_TIMEOUT_MS = 60 * 60_000;

/** Refusals that are really a readiness report (§4.6): the card shows them, no toast. */
const READINESS_CODES: Record<string, VoiceReadinessState> = {
  voice_uv_missing: "uvMissing",
  voice_model_missing: "modelMissing",
  voice_provisioning: "provisioning",
};

export class VoiceController {
  /** Immutable key for local messages, audio ownership, and controller state. */
  readonly sessionKey: string;
  private paneId: string;
  private sessionId: string;
  private focused = false;
  /** The screen has been opened at least once: the host should know about this session. */
  private wantRegistered = false;
  private disposed = false;
  /** Runs only after a registration succeeded; stops on a refusal that says the host is not ready. */
  private refreshTimer: BackgroundTimerHandle | undefined;
  /** Set while the app is backgrounded with this screen on top because the phone was turned off or locked. */
  private screenOffTimer: BackgroundTimerHandle | undefined;
  private registering = false;
  /** A `reregister()` that arrived while one was in flight runs right after it settles. */
  private registerAgain = false;
  /** The host acknowledged a registration at least once on this session's life. */
  private everRegistered = false;
  /** The message whose file the shared player currently holds, when this controller loaded it. */
  private loadedMessageId: string | undefined;
  private synthesis: AbortController | undefined;
  /** Returning to this answer (e.g. after a reconnect) keeps manual playback available without repeating it. */
  private lastPlayedChatReply: VoiceMessage | undefined;
  /** A superseded chat answer stays dismissed across screen remounts, until this pane's controller is disposed. */
  private dismissedChatItemId: string | undefined;
  private lastReplyGeneration = 0n;
  private messageCounter = 0;
  /** The `prepare()` in flight, so a press that lands before it settles waits for it instead of failing. */
  private arming: Promise<void> | undefined;
  /** A right-swipe or locked-screen exit is stopping and discarding the current take. */
  private canceling: Promise<void> | undefined;
  /** Ends the current take at `MAX_UTTERANCE_MS` so it is sent instead of refused. */
  private autoSendTimer: ReturnType<typeof setTimeout> | undefined;
  /** Stable identity for this controller's entry in the shared listening set. */
  private readonly recorderOwner = Symbol("voice-recorder-owner");
  private readonly unsubscribePlayer: () => void;
  private readonly now: () => number;
  private readonly sessionRefreshMs: number;
  private readonly backgroundTimer: BackgroundTimer;
  private readonly tailHoldMs: number;
  private readonly submitDelayMs: number;
  private playbackRate: number;
  private autoPlay: boolean;
  /** A reply that arrived off screen in chat or while the microphone was listening stays manual-play only. */
  private autoPlaySuppressedMessageId: string | undefined;
  /** The utterance on its way to the pane, from release until it lands or fails. */
  private submission: Promise<void> | undefined;
  /** Takes waiting for a connection to transcribe on; woken by `onConnected` and `dispose`. */
  private readonly connectionWaiters = new Set<() => void>();
  /** The agent lifecycle last reported by the screen; the working acknowledgement fires on the edge into `working`. */
  private lastLifecycle: AgentLifecycle | undefined;
  /** The "you" message whose pickup by the agent was already acknowledged. */
  private workingAckedFor: string | undefined;
  /** This controller holds `audioHold`. */
  private holdingAudio = false;
  /** A released take of the recorder is on its way: with `audioHoldPerTake` the hold stays until it lands. */
  private takeLanding = false;
  /**
   * A talk is on with this pane (features/talk): the session is in use whatever
   * screen or app is in front, its replies always play, and the microphone is
   * talk mode's, not the recorder's.
   */
  private talking = false;
  /** A talk is on with another agent: this one's replies wait (`setTalkElsewhere`). */
  private talkElsewhere = false;

  constructor(private readonly options: VoiceControllerOptions) {
    this.sessionKey = options.sessionKey ?? `${options.serverIdentity}:${options.paneId}`;
    this.paneId = options.paneId;
    this.sessionId = options.sessionId;
    this.now = options.now ?? Date.now;
    this.sessionRefreshMs = options.sessionRefreshMs ?? SESSION_REFRESH_MS;
    this.backgroundTimer = options.backgroundTimer ?? jsBackgroundTimer;
    this.tailHoldMs = options.tailHoldMs ?? TAIL_HOLD_MS;
    this.submitDelayMs = options.submitDelayMs ?? SUBMIT_DELAY_MS;
    this.playbackRate = options.playbackRate ?? 1;
    this.autoPlay = options.autoPlay ?? true;
    options.store.getState().ensureSession(this.sessionKey, options.paneId, options.sessionId, this.now());
    this.unsubscribePlayer = options.player.onStatus((status) => this.onPlayerStatus(status));
  }

  get isDisposed(): boolean {
    return this.disposed;
  }

  /** A chat's: it reads its own replies aloud, so the host pushes none (`registerWithHost` false). */
  get forChat(): boolean {
    return this.options.registerWithHost === false;
  }

  /** Its screen is on display with voice in use. */
  get isFocused(): boolean {
    return this.focused;
  }

  get pendingSubmission(): Promise<void> | undefined {
    return this.submission;
  }

  /** What the newest reply says aloud: talk mode tells its echo in the microphone from the user. */
  get latestReplySpeech(): string {
    return latestReply(this.options.store.getState().sessions[this.sessionKey])?.speechText ?? "";
  }

  get target(): { paneId: string; sessionId: string } {
    return { paneId: this.paneId, sessionId: this.sessionId };
  }

  /** The agent moved panes: the next transcript types into the new one. */
  retarget(paneId: string, sessionId: string): void {
    if (this.disposed || (paneId === this.paneId && sessionId === this.sessionId)) return;
    this.paneId = paneId;
    this.sessionId = sessionId;
    this.options.store.getState().ensureSession(this.sessionKey, paneId, sessionId, this.now());
  }

  // ---- lifecycle ------------------------------------------------------------

  /**
   * Voice came into use on this agent's screen: probe (and pre-warm) the
   * host, register the session unless `register` is false (a dictation has
   * no reply read aloud), prepare the microphone, and play a reply that
   * arrived while nobody was listening.
   */
  focus(register = true): void {
    if (this.disposed) return;
    this.focused = true;
    this.log("screen.focus");
    this.syncAudioHold();
    void this.refreshStatus(true);
    if (register && this.options.registerWithHost !== false) {
      this.wantRegistered = true;
      void this.registerSession();
    }
    this.arm();
    this.playUnplayedIfListening();
  }

  /**
   * A talk with this pane began or ended. While it is on, leaving the screen
   * or the app stops nothing, and the recorder is let go: talk mode's engine
   * has the microphone and plays the replies (`sharedAudio` switches both
   * before this is called, so a reply loaded in the player being left is
   * forgotten here rather than played on the other).
   */
  setTalking(on: boolean): void {
    if (this.disposed || this.talking === on) return;
    this.stopForExit(on ? "talk" : "talk.end");
    this.talking = on;
    this.log(`talk ${on ? "on" : "off"}`);
    if (on) {
      if (this.recordingPhase() !== undefined) void this.cancelUtterance();
      else this.disarm();
      // A terminal's replies are pushed for as long as the talk is on, with or without voice mode's screen.
      if (this.options.registerWithHost !== false && !this.wantRegistered) {
        this.wantRegistered = true;
        void this.registerSession();
      }
    } else if (!this.focused) {
      // The talk outlived its screen: what leaving it would have done.
      this.endScreenOff();
      this.disarm();
    }
    this.syncAudioHold();
    this.playUnplayedIfListening();
  }

  /** The screen left (Back, Files); the session and its registration stay. */
  blur(): void {
    this.focused = false;
    this.log("screen.blur");
    // The next mount re-baselines the lifecycle: an edge that happened while
    // another screen was up is not acknowledged late, or for the wrong turn.
    this.lastLifecycle = undefined;
    // A talk goes on without its screen.
    if (this.talking) return;
    this.endScreenOff();
    this.stopForExit("blur");
    // React Native can unmount the pressed control without delivering
    // `onPressOut`, so a held take is canceled here and cannot keep the
    // process-global recorder from the next voice screen. A locked take is no
    // longer held by a finger: leaving sends it, however the screen was left.
    if (this.recordingPhase() === "recordingLocked") void this.endUtterance();
    else if (this.recordingPhase() !== undefined) void this.cancelUtterance();
    else this.disarm();
    this.syncAudioHold();
  }

  /** The app came back to the foreground while this screen is on top. */
  onAppActive(): void {
    this.endScreenOff();
    this.syncAudioHold();
    if (this.focused) this.arm();
    this.playUnplayedIfListening();
  }

  /** A live take never keeps the microphone when the app leaves the foreground. */
  onAppInactive(): void {
    if (this.recordingPhase() !== undefined) void this.cancelUtterance();
    else this.disarm();
  }

  /**
   * A reply is only heard on its screen, so backgrounding ends it, unless the
   * phone was turned off with that screen on top. iOS `inactive` (Control
   * Center) does not end it either.
   */
  onAppBackground(): void {
    this.endScreenOff();
    // A talk goes on with the app off screen, as a call does.
    if (this.talking) return;
    if (this.focused && this.options.canPlayScreenOff?.() === true) this.watchScreenOff();
    else this.stopForExit("background");
    this.syncAudioHold();
  }

  /** Every reconnect is a new connection, and the host's registration is per connection (§4.3). */
  onConnected(): void {
    if (this.disposed) return;
    this.wakeConnectionWaiters();
    this.reregister();
    if (this.focused) void this.refreshStatus(true);
  }

  /** Registers again on the current connection (a reconnect, or another session's End cleared it). */
  reregister(): void {
    if (this.disposed || !this.wantRegistered) return;
    void this.registerSession();
  }

  /**
   * Voice mode was left: the host stops pushing this pane's replies. The
   * session and its kept reply stay, for the next time. True when the
   * connection's registrations were cleared, which is all of them: release
   * through `voiceRegistry.release`, which registers the others again.
   */
  async release(): Promise<boolean> {
    // Not under a talk, which may be going on without voice mode's screen: ending the talk releases.
    if (this.disposed || !this.wantRegistered || this.talking) return false;
    this.wantRegistered = false;
    this.registerAgain = false;
    this.stopRefreshTimer();
    const connection = this.liveConnection();
    const registered = this.everRegistered || this.registering;
    this.everRegistered = false;
    if (!connection || !registered) return false;
    try {
      await connection.request(voiceSession(""));
      this.log("session.released");
    } catch (error) {
      this.log(`session.release.failed ${diagnosticError(error)}`);
    }
    return true;
  }

  /** Clears the host registration, deletes the kept MP3 and forgets the session. */
  async endSession(): Promise<void> {
    if (this.disposed) return;
    const connection = this.liveConnection();
    // A registration the host may hold (acknowledged, or still in flight) is cleared; one it refused is not.
    const registered = this.everRegistered || this.registering;
    this.dispose();
    if (!connection || !registered) return;
    try {
      await connection.request(voiceSession(""));
      this.log("session.cleared");
    } catch (error) {
      this.log(`session.clear.failed ${diagnosticError(error)}`);
    }
  }

  /** Local teardown only (the connection is gone or another host is being dialled). */
  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.wakeConnectionWaiters();
    this.synthesis?.abort();
    this.focused = false;
    this.wantRegistered = false;
    this.endScreenOff();
    this.clearAutoSend();
    this.disarm(true);
    this.stopRefreshTimer();
    this.unsubscribePlayer();
    const store = this.options.store.getState();
    this.stopForExit("dispose");
    this.syncAudioHold();
    this.loadedMessageId = undefined;
    const reply = latestReply(store.sessions[this.sessionKey]);
    if (reply?.fileUri) this.options.files.delete(reply.fileUri);
    store.removeSession(this.sessionKey);
  }

  // ---- host readiness ---------------------------------------------------------

  /** `quiet`: a failure is logged, not said, for a check nobody asked for (a chat opening). */
  async refreshStatus(warm = false, quiet = false): Promise<void> {
    const connection = this.liveConnection();
    if (!connection) {
      // Nothing to ask yet; `onConnected` asks again once the lane is live.
      this.log(`status.skipped warm=${warm} connection=${this.options.getConnection()?.state ?? "none"}`);
      return;
    }
    const operationId = newOperationId();
    this.log(`status.request operation=${operationId} warm=${warm}`);
    try {
      const response = await connection.request(voiceStatus(operationId, warm));
      if (this.disposed) return;
      if (response.voice?.status) this.options.store.getState().setHostStatus(response.voice.status);
      this.log(`status readiness=${response.voice?.status?.readiness ?? "?"} warm=${warm}`);
      // A host that became ready since the last try can take the registration now.
      if (this.options.store.getState().hostStatus.readiness === "ready" && this.refreshTimer === undefined && !this.registering) this.reregister();
    } catch (error) {
      if (this.applyReadinessRefusal(error)) return;
      if (quiet) this.log(`status.failed ${diagnosticError(error)}`);
      else this.fail("status", error);
    }
  }

  /** The consent dialog's confirm: start the download; progress arrives as events. */
  async provision(): Promise<void> {
    const connection = this.liveConnection();
    if (!connection) return;
    const store = this.options.store.getState();
    // The button reads as taken before the host's first progress line lands.
    store.applyProvisionProgress({ phase: "installing_runtime", transferredBytes: 0, totalBytes: 0, error: "" });
    const operationId = newOperationId();
    this.log(`provision.request operation=${operationId}`);
    try {
      const response = await connection.request(voiceProvision(operationId), { timeoutMs: PROVISION_TIMEOUT_MS });
      if (this.disposed) return;
      if (response.voice?.status) this.options.store.getState().setHostStatus(response.voice.status);
      this.log("provision → ok");
      this.reregister();
    } catch (error) {
      this.fail("provision", error);
      // Whatever the refusal was, the card should show the host's own view of it.
      void this.refreshStatus(false);
    }
  }

  // ---- hold to talk -----------------------------------------------------------

  /** Press-in. Any playback stops: the user is talking now. */
  beginUtterance(): void {
    if (this.disposed) return;
    const store = this.options.store.getState();
    if (store.sessions[this.sessionKey]?.phase !== "idle" || store.recorderError) return;
    // Whatever is playing, this session's reply or another's, yields to the voice.
    if (store.playback?.state === "playing") {
      this.options.player.stop();
      store.setPlayback({ ...store.playback, state: "stopped", positionMs: 0 });
    }
    store.setPhase(this.sessionKey, "recording");
    this.setListening(true);
    this.log(`utterance.begin recorder=${this.recorderState()}`);
    // A press that lands while the recorder is still re-arming after the
    // previous release waits for it; a release before then finds nothing
    // recorded and is discarded.
    const armed = this.arming ?? Promise.resolve();
    void armed.then(async () => {
      if (this.disposed || this.recordingPhase() === undefined) return;
      try {
        const started = await this.options.recorderCoordinator.runOwned(this.recorderOwner, () => {
          if (this.disposed || this.recordingPhase() === undefined) return;
          this.log(`recorder.start.requested actual=${this.recorderState()}`);
          this.options.recorder.record();
          this.log(`recorder.started actual=${this.recorderState()}`);
          return true;
        });
        if (!started || this.disposed || this.recordingPhase() === undefined) {
          this.setListening(false);
          this.setPhaseIfAlive("idle");
          return;
        }
        // Armed only once the recorder runs: a start that fails never leaves
        // a timer behind to end some later take early.
        this.clearAutoSend();
        this.autoSendTimer = setTimeout(() => {
          this.autoSendTimer = undefined;
          this.log("utterance.autoSend");
          void this.endUtterance();
        }, MAX_UTTERANCE_MS);
        this.options.haptics?.listening();
      } catch (error) {
        this.setListening(false);
        this.fail("record", error);
        this.setPhaseIfAlive("idle");
      }
    });
  }

  /** A left swipe detaches the recording from the finger that started it. */
  lockUtterance(): void {
    if (this.recordingPhase() !== "recording") return;
    this.options.store.getState().setPhase(this.sessionKey, "recordingLocked");
    this.log("utterance.locked");
  }

  /** Stop the current take and delete it without transcription or terminal input. */
  async cancelUtterance(): Promise<void> {
    if (this.canceling) return this.canceling;
    if (this.recordingPhase() === undefined) return;
    this.clearAutoSend();
    this.options.store.getState().setPhase(this.sessionKey, "canceling");
    this.log("utterance.canceled");
    const { recorder, files } = this.options;
    this.canceling = this.options.recorderCoordinator.teardown(this.recorderOwner, async () => {
      let uri: string | null = null;
      try {
        ({ uri } = await recorder.stop());
      } catch (error) {
        this.log(`recorder.stop.failed ${diagnosticError(error)}`);
      }
      this.setListening(false);
      if (uri) files.delete(uri);
      recorder.release();
    }).then(() => undefined);
    try {
      await this.canceling;
    } finally {
      this.setListening(false);
      this.canceling = undefined;
      this.setPhaseIfAlive("idle");
      if (!this.disposed && this.focused && this.options.appInForeground()) this.arm();
    }
  }

  /**
   * Press-out: stop → read → VOICE_TRANSCRIBE → TERMINAL_INPUT of the transcript
   * as a paste, then a CR on its own. From here the take is on its way: leaving
   * the screen or the app does not stop it, and its route is the one asked for
   * now. It has `TAKE_DEADLINE_MS` to land, on the background clock.
   */
  async endUtterance(): Promise<void> {
    if (this.disposed || this.recordingPhase() === undefined) return;
    // Begun here, while the app is still in the foreground, so a user who leaves right after letting go is covered.
    const endKeepAlive = this.options.keepAlive?.();
    const take: Take = { route: this.options.route?.(), expired: false, text: undefined, sending: false };
    let deadline: BackgroundTimerHandle | undefined;
    const expired = new Promise<void>((resolve) => {
      deadline = this.backgroundTimer.set(TAKE_DEADLINE_MS, () => {
        take.expired = true;
        // A take waiting for a connection gives up now.
        this.wakeConnectionWaiters();
        resolve();
      });
    });
    this.takeLanding = true;
    this.submission = Promise.race([this.submitUtterance(take), expired.then(() => this.expire(take))]).finally(() => {
      if (deadline !== undefined) this.backgroundTimer.clear(deadline);
      this.submission = undefined;
      take.route?.end?.();
      endKeepAlive?.();
      this.takeLanding = false;
      this.syncAudioHold();
    });
    return this.submission;
  }

  /** The take ran out of time. What it does after this touches nothing: the next take may be under way. */
  private expire(take: Take): void {
    this.log(`utterance.expired stage=${take.sending ? "sending" : take.text === undefined ? "transcribing" : "transcribed"}`);
    if (this.disposed) return;
    this.setPhaseIfAlive("idle");
    if (take.sending) {
      this.undelivered("Couldn't confirm your voice message was sent.");
      return;
    }
    if (take.text !== undefined && take.route?.park?.(take.text) === true) {
      this.undelivered("Your voice message wasn't sent. It's in the reply field.");
      return;
    }
    this.undelivered("Your voice message wasn't sent.");
  }

  /** Tells the user a released take did not reach its pane. */
  private undelivered(message: string): void {
    if (this.disposed) return;
    this.options.toast?.(message);
    this.options.haptics?.failed();
    this.options.tones?.failed();
  }

  private async submitUtterance(take: Take): Promise<void> {
    // The take ran out of time (or the session ended) while this waited.
    const over = () => this.disposed || take.expired;
    const store = this.options.store.getState();
    this.clearAutoSend();
    store.setPhase(this.sessionKey, "transcribing");
    const { recorder, files } = this.options;
    // The press may still be waiting for the recorder (see beginUtterance).
    await (this.arming ?? Promise.resolve()).catch(() => undefined);
    // Let the last syllable land before the encoder is stopped (TAIL_HOLD_MS).
    // On the background clock: locking the phone right after sending must not leave the take recording.
    if (this.tailHoldMs > 0) await new Promise<void>((resolve) => this.backgroundTimer.set(this.tailHoldMs, resolve));
    if (this.disposed) return;
    let uri: string | null = null;
    let durationMs = 0;
    let audio: Uint8Array | undefined;
    let stopFailed = false;
    let stopFailure: unknown;
    try {
      await this.options.recorderCoordinator.teardown(this.recorderOwner, async () => {
        try {
          try {
            this.log(`recorder.stop.requested actual=${this.recorderState()}`);
            ({ uri, durationMs } = await recorder.stop());
            this.log(`recorder.stopped actual=${this.recorderState()} durationMs=${durationMs}`);
          } catch (error) {
            stopFailed = true;
            stopFailure = error;
            return;
          } finally {
            this.setListening(false);
          }
          if (!uri || durationMs < MIN_UTTERANCE_MS) return;
          try {
            // On iOS a bare prepare reuses (and truncates) the same file URL, so
            // recorder ownership lasts until these bytes have been consumed.
            audio = await files.read(uri);
          } finally {
            files.delete(uri);
          }
        } finally {
          if (this.disposed || !this.focused) recorder.release();
        }
      });
      this.setListening(false);
    } catch (error) {
      if (over()) return;
      this.rearm();
      this.fail("transcribe", error);
      this.setPhaseIfAlive("idle");
      return;
    }
    if (over()) return;
    if (stopFailed) this.fail("recorder.stop", stopFailure);
    if (!uri || durationMs < MIN_UTTERANCE_MS) {
      this.log(`utterance.discarded durationMs=${durationMs}`);
      this.rearm();
      this.setPhaseIfAlive("idle");
      return;
    }
    const startedAt = this.now();
    let text: string;
    try {
      // Re-arm for the next press while the host works on this one.
      this.rearm();
      const response = await this.transcribe(audio!, durationMs, over);
      const transcript = response.voice?.transcript;
      // The host single-lines the transcript (§4.4); a newline here would submit mid-text, so it is never trusted to.
      text = (transcript?.text ?? "").replace(/\s*[\r\n]+\s*/g, " ").trim();
      this.log(`transcribe ${audio!.byteLength} bytes durationMs=${durationMs} → ${text.length} chars in ${this.now() - startedAt} ms (audio ${transcript?.audioMillis ?? 0} ms, decode ${transcript?.decodeMillis ?? 0} ms)`);
    } catch (error) {
      if (over()) return;
      this.rearm();
      this.fail("transcribe", error);
      this.setPhaseIfAlive("idle");
      return;
    }
    if (over()) return;
    if (!text) {
      this.options.toast?.("Didn't catch that.");
      this.setPhaseIfAlive("idle");
      return;
    }
    await this.deliver(take, text, startedAt);
  }

  /**
   * The transcript of a clip talk mode cut by itself, as a released take's
   * audio is transcribed. Empty when nothing was heard. A lost connection is
   * waited for as long as a take's is (`TAKE_DEADLINE_MS`).
   */
  async transcribeClip(audio: Uint8Array, durationMs: number): Promise<string> {
    const startedAt = this.now();
    const response = await this.transcribe(audio, durationMs, () => this.disposed || this.now() - startedAt > TAKE_DEADLINE_MS);
    const transcript = response.voice?.transcript;
    const text = (transcript?.text ?? "").replace(/\s*[\r\n]+\s*/g, " ").trim();
    this.log(`transcribe ${audio.byteLength} bytes durationMs=${durationMs} → ${text.length} chars in ${this.now() - startedAt} ms (audio ${transcript?.audioMillis ?? 0} ms, decode ${transcript?.decodeMillis ?? 0} ms)`);
    return text;
  }

  /**
   * Sends what was said in a talk, by the route and with the deadline a
   * released take has. True when it was sent. Talk mode sends one at a time.
   */
  async submitTalkText(text: string): Promise<boolean> {
    if (this.disposed || !text) return false;
    const endKeepAlive = this.options.keepAlive?.();
    const take: Take = { route: this.options.route?.(), expired: false, text: undefined, sending: false };
    let deadline: BackgroundTimerHandle | undefined;
    const expired = new Promise<boolean>((resolve) => {
      deadline = this.backgroundTimer.set(TAKE_DEADLINE_MS, () => {
        take.expired = true;
        this.wakeConnectionWaiters();
        this.expire(take);
        resolve(false);
      });
    });
    const sent = Promise.race([this.deliver(take, text, this.now()), expired]).finally(() => {
      if (deadline !== undefined) this.backgroundTimer.clear(deadline);
      this.submission = undefined;
      take.route?.end?.();
      endKeepAlive?.();
    });
    this.submission = sent.then(() => undefined);
    return sent;
  }

  /** A transcript on its way to the pane: waits for a connection, sends it by the take's route, and says how it went. True when it was sent. */
  private async deliver(take: Take, text: string, startedAt: number): Promise<boolean> {
    const over = () => this.disposed || take.expired;
    take.text = text;
    // A connection lost after the transcript is waited for, until the deadline.
    if (!this.liveConnection()) this.log("submission.waiting-for-connection");
    while (!this.liveConnection() && !over()) await this.waitForConnection();
    if (over()) return false;
    if (this.options.canSubmit?.(this.paneId) === false) {
      this.log("utterance.discarded pane-agent-departed");
      this.setPhaseIfAlive("idle");
      this.undelivered("The agent has left. Your voice message wasn't sent.");
      return false;
    }
    const live = this.options.store.getState();
    live.setPhase(this.sessionKey, "sending");
    const outgoing = this.message("you", text);
    live.appendMessage(this.sessionKey, outgoing);
    take.sending = true;
    let sent: boolean | void;
    try {
      // False when the Enter was held back, or the message was not confirmed: it is not acknowledged.
      sent = take.route
        ? await take.route.submit(text, (typed) => this.typeIntoPane(typed))
        : await this.typeIntoPane(text);
    } catch (error) {
      if (over()) return false;
      this.fail("input", error);
      take.route?.park?.(text);
      this.setPhaseIfAlive("idle");
      return false;
    }
    if (over()) return false;
    if (sent !== false) {
      this.log(`submission.ack message=${outgoing.id} chars=${text.length} elapsedMs=${this.now() - startedAt}`);
      this.options.haptics?.sent();
      this.options.tones?.sent();
    } else {
      // The agent left before the Enter, or the host never confirmed the chat message.
      this.log(`submission.unconfirmed message=${outgoing.id}`);
      this.undelivered(take.route?.park?.(text) === true
        ? "Couldn't confirm your voice message was sent. It's in the reply field."
        : "Couldn't confirm your voice message was sent.");
    }
    this.setPhaseIfAlive("idle");
    return sent !== false;
  }

  /**
   * VOICE_TRANSCRIBE, sent again from the same bytes after each reconnect when
   * the connection drops before the answer (or was already down), until the
   * take's deadline: transcription has no side effects, so a repeat costs only
   * host time. A host refusal or a timeout on a live connection is not retried.
   */
  private async transcribe(audio: Uint8Array, durationMs: number, over: () => boolean) {
    for (let retried = false; ; retried = true) {
      const connection = this.liveConnection();
      try {
        if (!connection) throw new ConnectionClosedError("Not connected.");
        const operationId = newOperationId();
        this.log(`transcribe.request operation=${operationId} bytes=${audio.byteLength} durationMs=${durationMs}${retried ? " retry=true" : ""}`);
        return await connection.request(voiceTranscribe(operationId, audio, RECORDING_MIME), { timeoutMs: TRANSCRIBE_TIMEOUT_MS });
      } catch (error) {
        if (over() || !(error instanceof ConnectionClosedError)) throw error;
        this.log(`transcribe.waiting-for-connection ${diagnosticError(error)}`);
        while (!this.liveConnection() && !over()) await this.waitForConnection();
        if (over()) throw error;
      }
    }
  }

  /** True once a connection is live again; false on dispose or after TRANSCRIBE_RECONNECT_WAIT_MS. */
  private waitForConnection(): Promise<boolean> {
    if (this.liveConnection()) return Promise.resolve(true);
    return new Promise((resolve) => {
      const done = () => {
        this.connectionWaiters.delete(done);
        this.backgroundTimer.clear(timer);
        resolve(!this.disposed && this.liveConnection() !== null);
      };
      const timer = this.backgroundTimer.set(TRANSCRIBE_RECONNECT_WAIT_MS, done);
      this.connectionWaiters.add(done);
    });
  }

  private wakeConnectionWaiters(): void {
    for (const wake of [...this.connectionWaiters]) wake();
  }

  /**
   * Types `text` into the pane and submits it. False when the agent left the
   * pane before the Enter, which is then not sent.
   */
  private async typeIntoPane(text: string): Promise<boolean> {
    const connection = this.liveConnection();
    if (!connection) throw new Error("Not connected.");
    // The terminal Send's shape (`TerminalController.submitText`): the text as
    // one paste, which the host never coalesces with its neighbours and tmux
    // brackets when the composer asked for it, then the CR as a keystroke after
    // a gap. Claude Code and Codex both read an Enter inside a fast burst as a
    // pasted newline; on its own it submits. A refused paste sends no CR.
    const body = utf8Encode(text);
    await connection.request(terminalInput(this.paneId, body, {
      paste: true,
      voice: true,
      expectedServerIdentity: this.options.serverIdentity,
    }));
    // On the background clock: locking the phone right after sending must not hold back the Enter.
    if (this.submitDelayMs > 0) await new Promise<void>((resolve) => this.backgroundTimer.set(this.submitDelayMs, resolve));
    if (this.disposed || this.options.canSubmit?.(this.paneId) === false) {
      this.log("input.submit.skipped pane-agent-departed");
      return false;
    }
    await connection.request(terminalInput(this.paneId, CR, {
      voice: true,
      expectedServerIdentity: this.options.serverIdentity,
    }));
    return true;
  }

  /**
   * The agent's lifecycle as the screen sees it. The edge into `working`
   * while the last turn is the user's is the agent picking the utterance up:
   * one haptic per utterance, none when the agent was already working (it has
   * not reached this message yet) and none for a screen that opens onto an
   * agent mid-turn (each mount re-baselines, see `blur`). Delivered only while
   * the terminal's voice mode is on: that is where lifecycles are reported
   * from, and where the user is waiting without looking.
   */
  onAgentLifecycle(lifecycle: AgentLifecycle): void {
    const previous = this.lastLifecycle;
    this.lastLifecycle = lifecycle;
    if (this.disposed || lifecycle !== "working" || previous === undefined || previous === "working") return;
    const last = this.options.store.getState().sessions[this.sessionKey]?.messages.at(-1);
    if (!last || last.kind !== "you" || this.workingAckedFor === last.id) return;
    this.workingAckedFor = last.id;
    this.log(`working.ack message=${last.id}`);
    this.options.haptics?.working();
    this.options.tones?.working();
  }

  // ---- replies ----------------------------------------------------------------

  /**
   * A terminal reply pushed by the host (EVENT_KIND_VOICE_REPLY).
   * `failureDetail` is set when the host could not
   * synthesize (`audio` empty): the text still shows, with a Retry that calls
   * VOICE_SPEAK.
   */
  onVoiceReply(speech: VoiceSpeech, failureDetail = ""): void {
    if (this.disposed || this.forChat) return;
    const message = this.appendReplyMessage(speech);
    if (!message) return;
    // Only a reply that lands on this screen mid-take is held back; one for a
    // session in the background waits for its own screen, like any other.
    this.autoPlaySuppressedMessageId = this.focused && this.options.recorderCoordinator.isListening ? message.id : undefined;
    const store = this.options.store.getState();
    let audioError: string | undefined;
    if (speech.audio.byteLength > 0) {
      try {
        store.setMessageAudio(this.sessionKey, message.id, this.options.files.writeReply(this.sessionKey, speech.audio));
      } catch (error) {
        audioError = describe(error);
      }
    } else {
      audioError = failureDetail || "The host couldn't synthesize this reply.";
    }
    if (audioError !== undefined) store.setMessageAudioError(this.sessionKey, message.id, audioError);
    this.log(`reply message=${message.id} stateGeneration=${speech.stateGeneration} audioBytes=${speech.audio.byteLength} markdownChars=${speech.displayMarkdown.length} speechChars=${speech.speechText.length} truncated=${speech.truncated} audioError=${audioError !== undefined}`);
    this.playUnplayedIfListening();
  }

  /** The next reply replaces the last one's audio. Answers undefined for a repeat of the same turn. */
  private appendReplyMessage(speech: VoiceSpeech): VoiceMessage | undefined {
    if (speech.stateGeneration !== 0n && speech.stateGeneration === this.lastReplyGeneration) {
      this.log(`reply.duplicate generation=${speech.stateGeneration}`);
      return undefined;
    }
    this.lastReplyGeneration = speech.stateGeneration;
    const store = this.options.store.getState();
    const previous = latestReply(store.sessions[this.sessionKey]);
    if (previous) this.releaseReply(previous);
    const message = this.message("agent", speech.displayMarkdown, {
      at: speech.replyAtUnixMillis > 0n ? Number(speech.replyAtUnixMillis) : this.now(),
      speechText: speech.speechText,
      truncated: speech.truncated,
      played: false,
    });
    store.appendReply(this.sessionKey, message);
    return message;
  }

  private releaseReply(message: VoiceMessage): void {
    this.synthesis?.abort();
    if (this.ownPlayback()?.messageId === message.id) this.stopForExit("reply replaced");
    if (message.fileUri) this.options.files.delete(message.fileUri);
  }

  /** A new user message, turn, or rewind immediately retires the old chat audio, even mid-request. */
  dismissChatReply(retiredItemId?: string): void {
    if (this.disposed) return;
    if (retiredItemId) this.dismissedChatItemId = retiredItemId;
    const store = this.options.store.getState();
    const message = latestReply(store.sessions[this.sessionKey]);
    if (!message?.chatItemId) return;
    this.releaseReply(message);
    store.removeMessage(this.sessionKey, message.id);
  }

  /** Reserve the reply's identity before requesting audio. A snapshot of the same reply keeps its player. */
  async syncChatReply(voiceMode: boolean, itemId: string, markdown: string, at: number, manualOnly = false): Promise<void> {
    if (this.disposed) return;
    const store = this.options.store.getState();
    const current = latestReply(store.sessions[this.sessionKey]);
    if (current?.chatItemId === itemId && current.displayText === markdown) {
      if (manualOnly) this.autoPlaySuppressedMessageId = current.id;
      if (voiceMode) return;
      // Switching to the keyboard stops playback. The same completed answer can still be replayed offline.
      if (current.fileUri) {
        this.stopForExit("keyboard");
        return;
      }
    }
    this.dismissChatReply();
    if (!voiceMode || itemId === this.dismissedChatItemId) return;
    const message = this.message("agent", markdown, {
      chatItemId: itemId,
      at: at || this.now(),
      speechText: markdown.slice(0, MAX_SPEAK_CHARS),
      truncated: markdown.length > MAX_SPEAK_CHARS,
      played: this.lastPlayedChatReply?.chatItemId === itemId && this.lastPlayedChatReply.displayText === markdown,
    });
    if (manualOnly) this.autoPlaySuppressedMessageId = message.id;
    store.appendReply(this.sessionKey, message);
    await this.requestReplyAudio(message, false);
  }

  async retrySpeak(messageId: string): Promise<void> {
    const message = latestReply(this.options.store.getState().sessions[this.sessionKey]);
    if (message?.id !== messageId || !message.audioError || this.disposed) return;
    this.options.store.getState().setMessageAudioError(this.sessionKey, message.id, undefined);
    await this.requestReplyAudio(message, true);
  }

  private async requestReplyAudio(message: VoiceMessage, retry: boolean): Promise<void> {
    const store = this.options.store.getState();
    const synthesis = new AbortController();
    this.synthesis = synthesis;
    const stillCurrent = () => !this.disposed && !synthesis.signal.aborted && latestReply(this.options.store.getState().sessions[this.sessionKey])?.id === message.id;
    try {
      const connection = this.liveConnection();
      if (!connection) throw new Error("Not connected.");
      const operationId = newOperationId();
      this.log(`speak.request operation=${operationId} message=${message.id} chars=${message.speechText.length}`);
      const response = await connection.request(voiceSpeak(operationId, message.speechText), { timeoutMs: SPEAK_TIMEOUT_MS, signal: synthesis.signal });
      // All replies in a pane share one MP3 path. Check before touching the file as well as the UI.
      if (!stillCurrent()) return;
      const speech = response.voice?.speech;
      if (!speech?.audio.byteLength) throw new Error("The host returned no audio.");
      const uri = this.options.files.writeReply(this.sessionKey, speech.audio);
      store.setMessageAudio(this.sessionKey, message.id, uri, { speechText: speech.speechText, truncated: speech.truncated || message.truncated });
      if (this.focused && this.options.recorderCoordinator.isListening) this.autoPlaySuppressedMessageId = message.id;
      if (retry) this.play(message.id);
      else this.playUnplayedIfListening();
    } catch (error) {
      if (!stillCurrent()) return;
      store.setMessageAudioError(this.sessionKey, message.id, describe(error) || "The host returned no audio.");
      if (retry) this.fail("speak", error);
    } finally {
      if (this.synthesis === synthesis) this.synthesis = undefined;
    }
  }

  // ---- playback ---------------------------------------------------------------

  play(messageId: string): void {
    if (!this.playbackAllowed()) return;
    const message = this.find(messageId);
    if (!message?.fileUri) return;
    const store = this.options.store.getState();
    const current = store.playback;
    if (this.loadedMessageId !== messageId || current?.messageId !== messageId) {
      this.options.player.load(message.fileUri);
      this.options.player.setRate(this.playbackRate);
      this.loadedMessageId = messageId;
      store.setPlayback({ messageId, state: "playing", positionMs: 0, durationMs: 0 });
    } else {
      store.setPlayback({ ...current, state: "playing" });
    }
    this.options.player.play();
    if (message.chatItemId) this.lastPlayedChatReply = message;
    store.markPlayed(this.sessionKey, messageId);
    this.log(`play message=${messageId}`);
  }

  /** The preference changed: the reply playing now and every later one take the new speed. */
  setPlaybackRate(rate: number): void {
    if (this.playbackRate === rate) return;
    this.playbackRate = rate;
    if (this.loadedMessageId !== undefined) this.options.player.setRate(rate);
  }

  /** A talk with another agent has the player and the microphone: nothing of this agent's plays into it. */
  setTalkElsewhere(on: boolean): void {
    this.talkElsewhere = on;
  }

  /** The preference changed; enabling it also plays the newest reply that arrived while it was off. */
  setAutoPlay(autoPlay: boolean): void {
    if (this.autoPlay === autoPlay) return;
    this.autoPlay = autoPlay;
    if (autoPlay) this.playUnplayedIfListening();
  }

  pause(): void {
    const playback = this.ownPlayback();
    if (!playback) return;
    this.options.player.pause();
    this.options.store.getState().setPlayback({ ...playback, state: "paused" });
  }

  resume(): void {
    const playback = this.ownPlayback();
    if (!playback || !this.playbackAllowed()) return;
    this.options.player.play();
    this.options.store.getState().setPlayback({ ...playback, state: "playing" });
  }

  stop(): void {
    const playback = this.ownPlayback();
    if (!playback) return;
    this.options.player.stop();
    this.options.store.getState().setPlayback({ ...playback, state: "stopped", positionMs: 0 });
  }

  seek(positionMs: number): void {
    const playback = this.ownPlayback();
    if (!playback) return;
    const clamped = Math.max(0, playback.durationMs > 0 ? Math.min(positionMs, playback.durationMs) : positionMs);
    this.options.player.seek(clamped);
    this.options.store.getState().setPlayback({ ...playback, positionMs: clamped });
  }

  private onPlayerStatus(status: PlayerStatus): void {
    const playback = this.ownPlayback();
    if (!playback) return;
    const store = this.options.store.getState();
    if (status.finished) {
      this.options.player.stop();
      store.setPlayback({ ...playback, state: "stopped", positionMs: 0, durationMs: status.durationMs || playback.durationMs });
      return;
    }
    const state = status.playing ? "playing" : playback.state;
    const positionMs = playback.state === "stopped" && !status.playing ? 0 : status.positionMs;
    store.setPlayback({ ...playback, state, positionMs, durationMs: status.durationMs || playback.durationMs });
  }

  /** Replies are heard only on their own focused screen, and never into a live microphone. A talk's are heard anywhere. */
  private playbackAllowed(): boolean {
    if (this.disposed || this.talkElsewhere || this.options.recorderCoordinator.isListening) return false;
    if (this.talking) return true;
    if (!this.focused) return false;
    return this.options.appInForeground() || (this.screenOffTimer !== undefined && this.options.canPlayScreenOff?.() === true);
  }

  /** Runs until the app returns or the phone is in use elsewhere, which ends it for good. */
  private watchScreenOff(): void {
    this.screenOffTimer = this.backgroundTimer.set(SCREEN_OFF_CHECK_MS, () => {
      if (this.options.appInForeground() || this.options.canPlayScreenOff?.() === true) {
        this.watchScreenOff();
        return;
      }
      this.screenOffTimer = undefined;
      this.stopForExit("screenOn");
      this.syncAudioHold();
    });
  }

  private endScreenOff(): void {
    if (this.screenOffTimer !== undefined) this.backgroundTimer.clear(this.screenOffTimer);
    this.screenOffTimer = undefined;
  }

  /**
   * The reply is over once its screen goes. `stop` is not enough: the OS may
   * have paused the player already, and it resumes such a player on its own.
   */
  private stopForExit(reason: string): void {
    if (!this.ownPlayback()) return;
    this.options.player.release();
    this.options.store.getState().setPlayback(undefined);
    this.loadedMessageId = undefined;
    this.log(`playback.stopped reason=${reason}`);
  }

  /** The store's playback entry when the shared player holds one of this session's replies. */
  private ownPlayback() {
    const playback = this.options.store.getState().playback;
    return playback && this.loadedMessageId !== undefined && playback.messageId === this.loadedMessageId ? playback : undefined;
  }

  /** §1: the newest unplayed reply plays when this screen is focused, in the foreground, with auto-play on. */
  private playUnplayedIfListening(): void {
    // A talk's replies always play: nobody is there to tap one.
    if (!this.playbackAllowed() || !(this.autoPlay || this.talking)) return;
    const store = this.options.store.getState();
    const reply = latestReply(store.sessions[this.sessionKey]);
    if (reply && !reply.played && reply.fileUri && reply.id !== this.autoPlaySuppressedMessageId) this.play(reply.id);
  }

  // ---- helpers ------------------------------------------------------------------

  /**
   * Nobody is listening: an armed recorder holds an open (empty) file in the
   * cache, so release it when this screen is no longer usable. The next active
   * focus arms again. An already captured utterance may keep transcribing.
   */
  private disarm(disposing = false): void {
    const { recorder, files } = this.options;
    // Disposed mid-hold (End, disconnect): endUtterance() will not run, so the
    // live recording is stopped here, or the microphone stays hot.
    if (disposing && (this.recordingPhase() !== undefined || this.options.recorderCoordinator.isListeningFor(this.recorderOwner))) {
      void this.options.recorderCoordinator.teardown(this.recorderOwner, async () => {
        try {
          const { uri } = await recorder.stop();
          if (uri) files.delete(uri);
        } catch (error) {
          this.log(`recorder.stop.failed ${diagnosticError(error)}`);
        } finally {
          this.setListening(false);
          recorder.release();
        }
      }).finally(() => this.setListening(false));
      return;
    }
    void this.options.recorderCoordinator.release(this.recorderOwner, () => {
      if (!this.talking && this.focused && this.options.appInForeground()) return false;
      return !this.options.recorderCoordinator.isListeningFor(this.recorderOwner);
    }, () => recorder.release());
  }

  /** After a release: arm again for the next press if someone is still on the screen, else let the recorder go. */
  private rearm(): void {
    if (this.focused) this.arm();
    else void this.options.recorderCoordinator.release(this.recorderOwner, () => true, () => this.options.recorder.release());
  }

  /** Prepares the recorder once per release so press-in is `record()` alone (§2b). */
  private arm(): void {
    // The microphone is talk mode's for as long as a talk is on.
    if (this.arming || this.canceling || this.talking) return;
    const store = this.options.store.getState();
    if (store.recorderError) return;
    this.log(`recorder.prepare.requested actual=${this.recorderState()}`);
    this.arming = this.options.recorderCoordinator.claim(
      this.recorderOwner,
      // A claim may wait behind another voice session. Re-check foreground
      // state when it is eventually retried so a canceled background session
      // cannot acquire and retain the shared recorder later.
      () => !this.disposed && !this.talking && this.focused && this.options.appInForeground(),
      () => this.options.recorder.prepare(),
    )
      .then((claimed) => {
        if (claimed && !this.disposed) {
          this.options.store.getState().setRecorderError(undefined);
          this.log(`recorder.prepared actual=${this.recorderState()}`);
        }
      })
      .catch((error: unknown) => {
        if (this.disposed) return;
        // Permission denied is a phone-side state the mic shows until it changes;
        // any other prepare failure is transient and toasts once, and the next
        // focus or release arms again.
        if ((error as { name?: unknown }).name === "RecordingPermissionDenied") {
          this.log(`recorder.prepare.denied ${diagnosticError(error)}`);
          this.options.store.getState().setRecorderError(describe(error));
        } else {
          this.fail("recorder.prepare", error);
        }
      })
      .finally(() => {
        this.arming = undefined;
        // A talk began while this was on its way: the microphone is not the recorder's to keep.
        if (this.talking) this.disarm();
        this.syncAudioHold();
      });
  }

  private clearAutoSend(): void {
    if (this.autoSendTimer !== undefined) clearTimeout(this.autoSendTimer);
    this.autoSendTimer = undefined;
  }

  private recordingPhase(): "recording" | "recordingLocked" | undefined {
    const phase = this.options.store.getState().sessions[this.sessionKey]?.phase;
    return phase === "recording" || phase === "recordingLocked" ? phase : undefined;
  }

  private async registerSession(): Promise<void> {
    const connection = this.liveConnection();
    if (!connection || this.disposed || !this.wantRegistered) return;
    if (this.registering) {
      // Another session's End may have wiped this registration while ours was in flight: go again after it.
      this.registerAgain = true;
      return;
    }
    this.registering = true;
    try {
      await connection.request(voiceSession(this.paneId, this.options.serverIdentity));
      // Released meanwhile: the release's clear went after this, so nothing is held.
      if (this.disposed || !this.wantRegistered) return;
      this.everRegistered = true;
      this.log("session.registered");
      this.startRefreshTimer();
      // The host just answered on this lane, so a status probe that never
      // settled (or was skipped) is not the host's fault: ask once more rather
      // than leave the card at "Checking voice on the host…".
      if (this.options.store.getState().hostStatus.readiness === "unknown") void this.refreshStatus(false);
    } catch (error) {
      // A host that is not set up cannot hold a session; the readiness card
      // says so, and the loop restarts once STATUS reports ready.
      if (this.applyReadinessRefusal(error)) {
        this.stopRefreshTimer();
        this.log(`session.refused ${diagnosticError(error)}`);
      } else if (this.focused) {
        this.fail("session", error);
      } else {
        // A refresh failing behind another screen (link drop, slow host) is not worth a toast there.
        this.log(`session.refresh.failed ${diagnosticError(error)}`);
      }
    } finally {
      this.registering = false;
      if (this.registerAgain) {
        this.registerAgain = false;
        void this.registerSession();
      }
    }
  }

  /** On the background clock: the host drops a session it has not heard from, and any reply with it. */
  private startRefreshTimer(): void {
    this.refreshTimer ??= this.backgroundTimer.set(this.sessionRefreshMs, () => {
      this.refreshTimer = undefined;
      this.startRefreshTimer();
      void this.registerSession();
    });
  }

  private stopRefreshTimer(): void {
    if (this.refreshTimer !== undefined) this.backgroundTimer.clear(this.refreshTimer);
    this.refreshTimer = undefined;
  }

  /** A `voice_uv_missing` / `voice_model_missing` / `voice_provisioning` refusal becomes the readiness shown on the card. */
  private applyReadinessRefusal(error: unknown): boolean {
    if (!(error instanceof HostError)) return false;
    const readiness = READINESS_CODES[error.code];
    if (!readiness || this.disposed) return false;
    const store = this.options.store.getState();
    if (readiness !== "provisioning" || store.hostStatus.readiness !== "provisioning") store.setReadiness(readiness, error.message);
    return true;
  }

  private liveConnection(): HostConnection | null {
    const connection = this.options.getConnection();
    return connection && connection.state === "connected" ? connection : null;
  }

  private setPhaseIfAlive(phase: "idle"): void {
    if (this.disposed) return;
    this.options.store.getState().setPhase(this.sessionKey, phase);
    // The screen may have been left while the host was transcribing: the recorder re-armed then is nobody's now.
    if (!this.focused) this.disarm();
  }

  private find(messageId: string): VoiceMessage | undefined {
    return this.options.store.getState().sessions[this.sessionKey]?.messages.find((message) => message.id === messageId);
  }

  private message(kind: VoiceMessage["kind"], text: string, overrides: Partial<VoiceMessage> = {}): VoiceMessage {
    this.messageCounter += 1;
    return {
      id: `${this.sessionKey}:${this.now()}:${this.messageCounter}`,
      kind,
      displayText: text,
      speechText: text,
      at: this.now(),
      truncated: false,
      fileUri: undefined,
      audioError: undefined,
      played: true,
      ...overrides,
    };
  }

  private fail(what: string, error: unknown): void {
    const message = describeVoiceError(error);
    this.log(`${what}.failed ${diagnosticError(error)}`);
    // A request that settles after End or disconnect has nobody to tell.
    if (message === undefined || this.disposed) return;
    this.options.store.getState().setLastError(message);
    this.options.toast?.(message);
    if (UTTERANCE_STEPS.has(what)) {
      this.options.haptics?.failed();
      this.options.tones?.failed();
    }
    const code = (error as { code?: unknown }).code;
    if (typeof code === "string" && STATUS_CHANGING_CODES.has(code) && what !== "status") void this.refreshStatus(false);
  }

  private recorderState(): string {
    return this.options.recorder.state?.() ?? "unknown";
  }

  private setListening(listening: boolean): void {
    this.options.recorderCoordinator.setListening(this.recorderOwner, listening);
    this.syncAudioHold();
  }

  /**
   * Other apps' audio stays paused while this session is in use: its screen is
   * focused and in front (or playing with the phone off), or its take is still
   * recording or arming. A take on its way after that does not keep it, and neither does
   * iOS `inactive` (Control Center) undo it.
   *
   * With `audioHoldPerTake` it is paused for each take instead: from the press,
   * so music never plays into the recording (or over a headset in call mode),
   * until the take has landed or failed, so its tone is not said over music.
   * A take still on its way when the session stops being in use does not keep it.
   */
  private syncAudioHold(): void {
    const listening = this.options.recorderCoordinator.isListeningFor(this.recorderOwner);
    const inBackground = this.options.appInBackground?.() === true;
    // Not during a talk: its engine pauses other apps for each turn, not for the whole of it.
    const inUse = !this.disposed && !this.talking && this.focused && (!inBackground || this.screenOffTimer !== undefined);
    const want = this.options.audioHoldPerTake === true
      ? listening || (this.takeLanding && inUse)
      // A prepare still running activates the iOS session when it lands, so the hold waits for it.
      : inUse || this.arming !== undefined || listening;
    if (want === this.holdingAudio) return;
    this.holdingAudio = want;
    this.log(`audio.${want ? "hold" : "release"}`);
    if (want) this.options.audioHold?.acquire();
    else this.options.audioHold?.release();
  }

  private log(line: string): void {
    this.options.log?.(`[muxflow] voice pane=${this.paneId} session=${this.sessionId} ${line}`);
  }
}

function describe(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Content-free error identity for copied diagnostics; UI still receives the friendly message. */
function diagnosticError(error: unknown): string {
  if (error instanceof HostError) {
    return `type=HostError code=${safeToken(error.code)} operation=${safeToken(error.voice?.operationId ?? "none")} retryable=${error.voice?.retryable ?? false}`;
  }
  if (error instanceof Error) return `type=Error messageChars=${error.message.length}`;
  return `type=${typeof error}`;
}

function safeToken(value: string): string {
  return value.replace(/[^A-Za-z0-9._:-]/g, "_").slice(0, 160) || "unknown";
}

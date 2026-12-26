// Talk mode's native audio engine (modules/muxflow-talk), as JavaScript sees
// it. Android only. Types here mirror `TalkConfig` and the `onTalkEvent`
// payloads in `TalkEngine.kt`.

/**
 * Where a talk's replies play (Settings → Talk audio).
 * - `auto`: the phone's media path; in a car with a Bluetooth call link, each
 *   reply goes over that link, so a voice can interrupt it.
 * - `standard`: the media path everywhere. In a car replies play as assistant
 *   audio and only a tap interrupts them.
 * - `call`: phone-call audio (call volume, Bluetooth's call profile), for cars
 *   and headsets that only carry calls. In a car it uses the link per reply,
 *   as `auto` does; elsewhere the whole talk is a call.
 */
export type TalkAudio = "auto" | "standard" | "call";

export function isTalkAudio(value: unknown): value is TalkAudio {
  return value === "auto" || value === "standard" || value === "call";
}

/** What the engine is told. `call` and `carLink` are the audio path: changing either restarts the microphone. */
export interface TalkConfig {
  /** Phone-call audio (call volume, Bluetooth's call profile) instead of the standard media path. */
  call: boolean;
  /** In a car, each reply goes over the car's call link although `call` is false. */
  carLink: boolean;
  threshold: number;
  startMs: number;
  endSilenceMs: number;
  preRollMs: number;
  minUtteranceMs: number;
  maxUtteranceMs: number;
  bargeMinMs: number;
  bargeGuardMs: number;
  playbackThresholdBoost: number;
  postPlaybackGuardMs: number;
}

/**
 * The engine's settings. Speech must hold for a quarter of a second to open
 * an utterance, and 1.3 s of silence ends it: a pause to think does not send
 * half a sentence. While a reply plays, speech must be surer and longer to
 * interrupt it, and the reply's first second is not interruptible (echo
 * cancellers leak at the onset).
 */
export function talkConfig(audio: TalkAudio): TalkConfig {
  return {
    call: audio === "call",
    carLink: audio === "auto",
    threshold: 0.6,
    startMs: 250,
    endSilenceMs: 1300,
    preRollMs: 400,
    minUtteranceMs: 300,
    maxUtteranceMs: 60_000,
    bargeMinMs: 400,
    bargeGuardMs: 1000,
    playbackThresholdBoost: 0.15,
    postPlaybackGuardMs: 300,
  };
}

export interface TalkStatus {
  type: "status";
  running: boolean;
  error: string | null;
  /** "normal", "communication", or what else the phone is in. */
  mode: string;
  /** Times the engine had to put the phone back in communication mode. */
  modeReasserted: number;
  /** What other apps' audio is asked to do now. */
  music: "playing" | "quiet" | "paused";
  /** "none", "held", "quiet", "refused", "lost", "lost for a moment". */
  focus: string;
  effects: Partial<Record<"echoCanceler" | "noiseSuppressor" | "autoGain", { available: boolean; enabled: boolean; attached: boolean }>>;
  inputDevice: string;
  /** Replies come out of the phone's own speaker. */
  phoneSpeaker: boolean;
  /** Another app was playing when the engine last looked, while it was not holding it paused. */
  otherAudio: boolean;
  /** Media goes to a car (Android Auto). */
  car: boolean;
  /** What a reply would play as now. */
  replyAs: "media" | "assistant" | "call";
  /** The call link opened for each reply: "off" when replies do not use one. */
  link: "off" | "closed" | "opening" | "up";
  /** False in a car on the phone's own microphone, which hears the reply as loud as the user: only a tap interrupts. */
  voiceInterrupt: boolean;
}

export type TalkEvent =
  | TalkStatus
  /** The detector's answer for the newest frame, a few times a second while the app is in front. */
  | { type: "level"; probability: number }
  // `id` counts utterances: an utterance's end can arrive after the next one's start (its clip is encoded first).
  | { type: "speechStart"; id: number; duringPlayback: boolean }
  | { type: "bargeIn"; afterMs: number }
  | { type: "speechEnd"; id: number; uri: string; durationMs: number; speechMs: number; duringPlayback: boolean; peak: number }
  /** Too short to be speech, or (`dropped`) cut off by a mute, a restart or a stop. */
  | { type: "speechDiscarded"; id: number; speechMs: number; duringPlayback: boolean; dropped: boolean }
  | { type: "speechFailed"; id: number; duringPlayback: boolean; message: string }
  | { type: "playback"; state: "playing" | "paused" | "stopped" | "finished" | "failed"; source: string; positionMs: number; durationMs: number; outputDevice: string; message: string | null }
  /** A button of the talk's notification. "mute" is a toggle. */
  | { type: "action"; action: "mute" | "end" };

export interface NativeTalkModule {
  start(config: TalkConfig): void;
  update(config: TalkConfig): void;
  stop(): void;
  setMuted(muted: boolean): void;
  /** The ongoing notification that keeps the talk alive off screen. Throws when Android refuses it. */
  showSession(title: string, body: string, muted: boolean): void;
  updateSession(title: string, body: string, muted: boolean): void;
  hideSession(): void;
  load(uri: string): void;
  play(): void;
  pause(): void;
  stopPlayback(): void;
  seek(positionMs: number): void;
  setRate(rate: number): void;
  release(): void;
  playTone(name: "sent" | "working" | "failed"): void;
  /** Media goes to a car now (Android Auto). */
  carAudio(): boolean;
  addListener(event: "onTalkEvent", listener: (event: TalkEvent) => void): { remove(): void };
}

let cached: NativeTalkModule | null | undefined;

/** The engine, or null where it is not built in (iOS, tests). Required lazily, like the app's other native modules. */
export function talkNative(): NativeTalkModule | null {
  if (cached === undefined) {
    try {
      // eslint-disable-next-line @typescript-eslint/no-require-imports
      cached = (require("../../../modules/muxflow-talk") as { default: NativeTalkModule | null }).default;
    } catch {
      cached = null;
    }
  }
  return cached;
}

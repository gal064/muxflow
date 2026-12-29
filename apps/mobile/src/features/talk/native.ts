// Talk mode's native audio engine (modules/muxflow-talk), as JavaScript sees
// it. Android only. Types here mirror `TalkConfig` and the `onTalkEvent`
// payloads in `TalkEngine.kt`.

/**
 * A talk's audio path (Settings → Talk audio).
 * - `auto` ("Music-friendly"): the phone's media path, so other apps' audio
 *   plays between turns; in a car with a Bluetooth call link, each reply goes
 *   over that link, so a voice can interrupt it.
 * - `call` ("Best voice, no music"): the whole talk is a phone call (call
 *   volume, Bluetooth's call profile), in a car too. A headset's or a car's
 *   microphone listens, and other apps' audio stays paused to its end.
 */
export type TalkAudio = "auto" | "call";

export function isTalkAudio(value: unknown): value is TalkAudio {
  return value === "auto" || value === "call";
}

/**
 * How sure the engine must be that a sound is the user speaking before it
 * listens (Settings → Talk threshold). Each level asks for a higher speech
 * score held for longer, and the upper two also for speech that stands out
 * from the sound around it, which is what tells a voice nearby from one
 * farther off. `medium` is what talks used before there was a setting. The
 * numbers are first values: the log's per-utterance measurements are there to
 * correct them.
 */
export type TalkThreshold = "low" | "medium" | "high" | "extra";

export const TALK_THRESHOLDS: Record<TalkThreshold, { threshold: number; startMs: number; overDb: number }> = {
  low: { threshold: 0.5, startMs: 200, overDb: 0 },
  medium: { threshold: 0.6, startMs: 250, overDb: 0 },
  high: { threshold: 0.7, startMs: 350, overDb: 6 },
  extra: { threshold: 0.8, startMs: 450, overDb: 12 },
};

export function isTalkThreshold(value: unknown): value is TalkThreshold {
  return typeof value === "string" && Object.hasOwn(TALK_THRESHOLDS, value);
}

/**
 * What a Bluetooth device is, as the user said when asked: Android tells no
 * speaker from a headset. A car's own Bluetooth is a speaker. On a speaker
 * the phone's microphone hears the reply, so only a tap interrupts one.
 */
export type TalkDeviceKind = "headset" | "speaker";

/** What the engine is told. `call` is the audio path: changing it restarts the microphone. */
export interface TalkConfig {
  /** The whole talk is a phone call (call volume, Bluetooth's call profile) instead of the media path. */
  call: boolean;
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
  /** Speech must be this many dB over what was not speech in the 3 s before it to open an utterance. 0: no such rule. */
  overDb: number;
}

/**
 * The engine's settings. At the medium threshold speech must hold for a
 * quarter of a second to open an utterance. 1.3 s of silence ends it: a pause
 * to think does not send half a sentence. While a reply plays, speech must be
 * surer and 150 ms longer to interrupt it, and the reply's first second is
 * not interruptible (echo cancellers leak at the onset).
 */
export function talkConfig(audio: TalkAudio, level: TalkThreshold): TalkConfig {
  const { threshold, startMs, overDb } = TALK_THRESHOLDS[level];
  return {
    call: audio === "call",
    threshold,
    startMs,
    endSilenceMs: 1300,
    preRollMs: 400,
    minUtteranceMs: 300,
    maxUtteranceMs: 60_000,
    bargeMinMs: startMs + 150,
    bargeGuardMs: 1000,
    playbackThresholdBoost: 0.15,
    postPlaybackGuardMs: 300,
    overDb,
  };
}

export interface TalkStatus {
  type: "status";
  running: boolean;
  error: string | null;
  /** "normal", "communication", or what else the phone is in. */
  mode: string;
  /** What other apps' audio is asked to do now. */
  music: "playing" | "quiet" | "paused";
  /** The kind of microphone in use ("phone mic", "Bluetooth call"), never a device's name. */
  inputDevice: string;
  /** Another app was playing when the engine last looked, while it was not holding it paused. */
  otherAudio: boolean;
  /** No headphones, headset or other output is connected: sound comes out of the phone itself. */
  phoneSpeaker: boolean;
  /** Media goes to a car (Android Auto). */
  car: boolean;
  /** The Bluetooth device media plays on: none, what the user said it is, or "unknown" until they say. Never its name. */
  bluetooth: "none" | "unknown" | TalkDeviceKind;
  /** What a reply would play as now. */
  replyAs: "media" | "assistant" | "call";
  /** The call link opened for each reply: "off" when replies do not use one. */
  link: "off" | "closed" | "opening" | "up";
  /** False in a car or on a Bluetooth speaker, on the phone's own microphone, which hears the reply as loud as the user: only a tap interrupts. */
  voiceInterrupt: boolean;
}

/** What the engine measured of an utterance. Numbers only: they go to the log. */
export interface TalkMeasures {
  /** How much of it the detector took for speech. */
  speechMs: number;
  /** The detector's highest and mean answer over that speech, 0 to 1. */
  peak: number;
  mean: number;
  /** How loud that speech was, in dB against full scale. */
  levelDb: number;
  /** How loud its last quarter second was as it opened: what the threshold's loudness rule compares. */
  openDb: number;
  /** How loud what was not speech in the 3 s before it was; null when too little had been heard. */
  backgroundDb: number | null;
}

export type TalkEvent =
  | TalkStatus
  /** The detector's answer for the newest frame, a few times a second while the app is in front. */
  | { type: "level"; probability: number }
  // `id` counts utterances: an utterance's end can arrive after the next one's start (its clip is encoded first).
  | { type: "speechStart"; id: number; duringPlayback: boolean }
  | { type: "bargeIn"; afterMs: number }
  | ({ type: "speechEnd"; id: number; uri: string; durationMs: number; duringPlayback: boolean } & TalkMeasures)
  /** Too short to be speech, or (`dropped`) cut off by a mute, a restart or a stop. */
  | ({ type: "speechDiscarded"; id: number; duringPlayback: boolean; dropped: boolean } & TalkMeasures)
  | { type: "speechFailed"; id: number; duringPlayback: boolean; message: string }
  | { type: "playback"; state: "playing" | "paused" | "stopped" | "finished" | "failed"; source: string; positionMs: number; durationMs: number; message: string | null }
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
  /** The user's answer for the Bluetooth device media plays on. The engine remembers it by the device. */
  setDeviceKind(kind: TalkDeviceKind): void;
  /** Every such answer is forgotten. */
  forgetDevices(): void;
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

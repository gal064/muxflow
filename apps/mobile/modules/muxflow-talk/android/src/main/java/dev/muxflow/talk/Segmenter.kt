package dev.muxflow.talk

import kotlin.math.max
import kotlin.math.min

/** How speech is told from silence and when an utterance begins and ends. All of it can change mid-stream. */
internal data class Detection(
  /** Speech probability at which a frame counts as speech. */
  val threshold: Float = 0.5f,
  /** Speech this long opens an utterance. */
  val startMs: Int = 200,
  /** Silence this long ends it. */
  val endSilenceMs: Int = 1300,
  /** Audio kept from before the speech began, so its first sound is not clipped. */
  val preRollMs: Int = 400,
  /** Shorter utterances are dropped as a click or a cough. */
  val minUtteranceMs: Int = 300,
  /** An utterance this long is ended and sent whatever the silence; speech that goes on opens the next one. */
  val maxUtteranceMs: Int = 60_000,
  /** While a reply plays, speech must last this long to interrupt it. */
  val bargeMinMs: Int = 400,
  /** Speech is ignored for this long after a reply starts playing: echo cancellers leak at the onset. */
  val bargeGuardMs: Int = 1000,
  /** Added to [threshold] while a reply plays. */
  val playbackThresholdBoost: Float = 0.15f,
  /** Speech is ignored for this long after a reply stops, for the room's echo of it. */
  val postPlaybackGuardMs: Int = 300,
)

/**
 * What the reply player is doing, as the detector needs it. [screened] (TEMPORARY RC 4): the sound
 * is too quiet to be the user over the car's music, so it opens nothing for now.
 */
internal data class PlaybackView(val playing: Boolean, val playingForMs: Long, val sinceEndMs: Long, val screened: Boolean = false)

/**
 * Cuts the microphone stream into utterances, one 32 ms frame at a time. No Android in it.
 *
 * Closed: frames are kept in a short pre-roll, and a run of speech frames as long as
 * [Detection.startMs] opens an utterance that begins with that pre-roll. The detector dips between
 * the syllables of real speech, so a dip of up to [MAX_DIP_FRAMES] frames does not end the run (it
 * does not count towards it either). Open: frames are appended
 * until [Detection.endSilenceMs] of silence. While a reply plays the run must be longer
 * ([Detection.bargeMinMs]) and the threshold higher, and opening is an interruption.
 */
internal class Segmenter(private val listener: Listener) {
  interface Listener {
    fun onSpeechStart(duringPlayback: Boolean)

    /** An utterance opened while a reply was playing. The reply is to pause now. */
    fun onBargeIn()

    fun onSpeechEnd(pcm: ShortArray, samples: Int, speechMs: Int, duringPlayback: Boolean, peak: Float)

    /** An utterance came to nothing: too short to be speech, or ([dropped]) cut off by a mute or a restart. */
    fun onSpeechDiscarded(speechMs: Int, duringPlayback: Boolean, dropped: Boolean)

    /** Speech would have opened an utterance but was ignored (a guard after the reply started or stopped). */
    fun onIgnoredSpeech(duringPlayback: Boolean)
  }

  companion object {
    const val FRAME_SAMPLES = SileroVad.FRAME_SAMPLES
    const val FRAME_MS = FRAME_SAMPLES * 1000 / SileroVad.SAMPLE_RATE
    /** Below the opening threshold by this much still continues an utterance. */
    private const val HYSTERESIS = 0.15f
    /** Trailing silence kept on a clip, so the last word is not cut. */
    private const val TAIL_KEEP_MS = 200
    private const val MAX_PRE_ROLL_FRAMES = 5_000 / FRAME_MS
    /** A run of speech survives this many frames below the threshold in a row (64 ms). */
    private const val MAX_DIP_FRAMES = 2
    /** The threshold while a reply plays never reaches 1, where no speech at all would pass. */
    private const val MAX_THRESHOLD = 0.9f
  }

  private val preRoll = ArrayDeque<ShortArray>()
  private var run = 0
  private var dip = 0
  private var ignoredReported = false
  private var lastPlaying = false

  @Volatile private var open = false
  private var clip = ShortArray(0)
  private var clipSamples = 0
  private var speechFrames = 0
  private var silenceFrames = 0
  private var openedDuringPlayback = false
  private var peak = 0f

  val inSpeech: Boolean
    get() = open

  /** A stretch of speech-like frames is under way that has not opened an utterance (yet). Capture thread only. */
  val running: Boolean
    get() = run > 0

  /**
   * Drops a half-heard utterance and the pre-roll: the stream stopped, or was muted. An utterance
   * that was open is reported as discarded, so whoever was told it began is told it is over.
   */
  fun reset() {
    val wasOpen = open
    preRoll.clear()
    run = 0
    dip = 0
    ignoredReported = false
    open = false
    clip = ShortArray(0)
    clipSamples = 0
    if (wasOpen) listener.onSpeechDiscarded(speechFrames * FRAME_MS, openedDuringPlayback, dropped = true)
  }

  /** `frame` holds [FRAME_SAMPLES] samples and is not kept. `speech` is the detector's answer for it, 0 to 1. */
  fun process(frame: ShortArray, speech: Float, playback: PlaybackView, config: Detection) {
    if (playback.playing != lastPlaying) {
      // A run that began under a reply is as likely the reply as the user: it does not carry past
      // the reply's end (its tail on a slow Bluetooth output), nor a quiet run into a reply.
      lastPlaying = playback.playing
      run = 0
      dip = 0
      ignoredReported = false
    }
    val startThreshold = min(MAX_THRESHOLD, config.threshold + if (playback.playing) config.playbackThresholdBoost else 0f)
    if (open) {
      append(frame)
      if (speech >= max(0.05f, startThreshold - HYSTERESIS)) {
        speechFrames += 1
        silenceFrames = 0
        peak = max(peak, speech)
      } else {
        silenceFrames += 1
      }
      val lengthMs = clipSamples / FRAME_SAMPLES * FRAME_MS
      if (silenceFrames * FRAME_MS >= config.endSilenceMs || lengthMs >= config.maxUtteranceMs) close(config)
      return
    }
    val needMs = if (playback.playing) max(config.startMs, config.bargeMinMs) else config.startMs
    // The whole run is kept, however long a guard held it back, so an utterance opens with its first word.
    keep(frame, config.preRollMs + max(max(config.startMs, config.bargeMinMs), (run + dip + 1) * FRAME_MS))
    if (speech < startThreshold) {
      dip += 1
      if (run == 0 || dip > MAX_DIP_FRAMES) {
        run = 0
        dip = 0
        ignoredReported = false
      }
      return
    }
    dip = 0
    run += 1
    peak = if (run == 1) speech else max(peak, speech)
    if (run * FRAME_MS < needMs) return
    val ignored =
      (playback.playing && playback.playingForMs < config.bargeGuardMs) ||
        (!playback.playing && playback.sinceEndMs < config.postPlaybackGuardMs) ||
        (!playback.playing && playback.screened)
    if (ignored) {
      // Once per run. The run is kept, so speech that outlasts the guard still opens.
      if (!ignoredReported) listener.onIgnoredSpeech(playback.playing)
      ignoredReported = true
      return
    }
    open(playback.playing)
  }

  private fun open(duringPlayback: Boolean) {
    open = true
    openedDuringPlayback = duringPlayback
    clip = ShortArray(max(preRoll.size * FRAME_SAMPLES * 2, SileroVad.SAMPLE_RATE * 4))
    clipSamples = 0
    for (kept in preRoll) {
      System.arraycopy(kept, 0, clip, clipSamples, FRAME_SAMPLES)
      clipSamples += FRAME_SAMPLES
    }
    preRoll.clear()
    speechFrames = run
    silenceFrames = 0
    run = 0
    dip = 0
    ignoredReported = false
    listener.onSpeechStart(duringPlayback)
    if (duringPlayback) listener.onBargeIn()
  }

  private fun close(config: Detection) {
    val speechMs = speechFrames * FRAME_MS
    val trim = max(0, silenceFrames - TAIL_KEEP_MS / FRAME_MS) * FRAME_SAMPLES
    val samples = max(0, clipSamples - trim)
    val pcm = clip
    val duringPlayback = openedDuringPlayback
    val loudest = peak
    open = false
    clip = ShortArray(0)
    clipSamples = 0
    if (speechMs < config.minUtteranceMs) listener.onSpeechDiscarded(speechMs, duringPlayback, dropped = false)
    else listener.onSpeechEnd(pcm, samples, speechMs, duringPlayback, loudest)
  }

  private fun append(frame: ShortArray) {
    if (clipSamples + FRAME_SAMPLES > clip.size) clip = clip.copyOf(clip.size * 2)
    System.arraycopy(frame, 0, clip, clipSamples, FRAME_SAMPLES)
    clipSamples += FRAME_SAMPLES
  }

  private fun keep(frame: ShortArray, keepMs: Int) {
    val frames = (keepMs / FRAME_MS + 1).coerceIn(1, MAX_PRE_ROLL_FRAMES)
    while (preRoll.size >= frames) preRoll.removeFirst()
    preRoll.addLast(frame.copyOf(FRAME_SAMPLES))
  }
}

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
  /** Speech must be this many dB over the sound around it to open an utterance ([LoudnessScreen]). 0: no such rule. */
  val overDb: Float = 0f,
)

/** What an utterance measured: numbers for the log, nothing of what was said. */
internal data class Heard(
  val speechMs: Int,
  /** The detector's highest and mean answer over its speech frames. */
  val peak: Float,
  val mean: Float,
  /** The mean square of its speech frames. */
  val power: Double,
)

/**
 * What the reply player is doing, as the detector needs it. Two answers of [LoudnessScreen]'s:
 * [screened], the sound is too quiet to be the user over a car's music, so it opens nothing for
 * now, though it may yet; [turnedAway], it does not stand out from the surroundings (the threshold
 * setting), so it is somebody else's and is let go: what the user says after it starts without it.
 */
internal data class PlaybackView(
  val playing: Boolean,
  val playingForMs: Long,
  val sinceEndMs: Long,
  val screened: Boolean = false,
  val turnedAway: Boolean = false,
)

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

    fun onSpeechEnd(pcm: ShortArray, samples: Int, heard: Heard, duringPlayback: Boolean)

    /** An utterance came to nothing: too short to be speech, or ([dropped]) cut off by a mute or a restart. */
    fun onSpeechDiscarded(heard: Heard, duringPlayback: Boolean, dropped: Boolean)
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
  /** The run's speech answers and frame powers, summed: an utterance that opens starts with them. */
  private var runSpeech = 0f
  private var runPower = 0.0
  private var lastPlaying = false

  @Volatile private var open = false
  private var clip = ShortArray(0)
  private var clipSamples = 0
  private var speechFrames = 0
  private var speechSum = 0f
  private var speechPower = 0.0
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
    endRun()
    open = false
    clip = ShortArray(0)
    clipSamples = 0
    if (wasOpen) listener.onSpeechDiscarded(heard(), openedDuringPlayback, dropped = true)
  }

  /**
   * `frame` holds [FRAME_SAMPLES] samples and is not kept. `speech` is the detector's answer for
   * it, 0 to 1, and `power` its mean square.
   */
  fun process(frame: ShortArray, speech: Float, power: Double, playback: PlaybackView, config: Detection) {
    if (playback.playing != lastPlaying) {
      // A run that began under a reply is as likely the reply as the user: it does not carry past
      // the reply's end (its tail on a slow Bluetooth output), nor a quiet run into a reply.
      lastPlaying = playback.playing
      endRun()
    }
    val startThreshold = min(MAX_THRESHOLD, config.threshold + if (playback.playing) config.playbackThresholdBoost else 0f)
    if (open) {
      append(frame)
      if (speech >= max(0.05f, startThreshold - HYSTERESIS)) {
        speechFrames += 1
        speechSum += speech
        speechPower += power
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
      if (run == 0 || dip > MAX_DIP_FRAMES) endRun()
      return
    }
    dip = 0
    run += 1
    runSpeech += speech
    runPower += power
    peak = if (run == 1) speech else max(peak, speech)
    if (run * FRAME_MS < needMs) return
    if (playback.turnedAway) {
      endRun()
      return
    }
    val ignored =
      (playback.playing && playback.playingForMs < config.bargeGuardMs) ||
        (!playback.playing && playback.sinceEndMs < config.postPlaybackGuardMs) ||
        playback.screened
    // The run is kept, so speech that outlasts the guard still opens.
    if (ignored) return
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
    speechSum = runSpeech
    speechPower = runPower
    silenceFrames = 0
    endRun()
    listener.onSpeechStart(duringPlayback)
    if (duringPlayback) listener.onBargeIn()
  }

  private fun close(config: Detection) {
    val heard = heard()
    val trim = max(0, silenceFrames - TAIL_KEEP_MS / FRAME_MS) * FRAME_SAMPLES
    val samples = max(0, clipSamples - trim)
    val pcm = clip
    val duringPlayback = openedDuringPlayback
    open = false
    clip = ShortArray(0)
    clipSamples = 0
    if (heard.speechMs < config.minUtteranceMs) listener.onSpeechDiscarded(heard, duringPlayback, dropped = false)
    else listener.onSpeechEnd(pcm, samples, heard, duringPlayback)
  }

  private fun endRun() {
    run = 0
    dip = 0
    runSpeech = 0f
    runPower = 0.0
  }

  /** The open utterance's numbers. */
  private fun heard(): Heard {
    val frames = max(1, speechFrames)
    return Heard(speechFrames * FRAME_MS, peak, speechSum / frames, speechPower / frames)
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

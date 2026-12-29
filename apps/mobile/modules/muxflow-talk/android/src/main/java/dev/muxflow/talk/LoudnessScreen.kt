package dev.muxflow.talk

import kotlin.math.log10
import kotlin.math.max
import kotlin.math.min

/**
 * Tells a sound that is loud against what was heard just before it from one that is not. No
 * Android in it. The engine keeps two, each with its own idea of "before":
 *
 *  - A car's music. The speech detector takes sung words for speech, and each such sound would
 *    pause the music and could be sent as a message. The user is closer to the phone than the car's
 *    speakers are, so a sound counts as theirs only when its last quarter second is loud in itself
 *    and loud against the music just before it. Quiet speech over music is not heard.
 *  - The surroundings, for the threshold setting: at its higher levels speech must stand out from
 *    what was not speech in the 3 s before it, which a voice across the street does not. Nothing
 *    speech-like is given to this one: a false start of the user's own would raise what their
 *    next words are held against. A sound that fails is let go, not kept as a car's is.
 *
 * Capture thread only.
 */
internal class LoudnessScreen {
  companion object {
    /** A quarter of a second. */
    private const val RECENT_FRAMES = 9
    /** The 3 s before a sound, and how much of it must be known for the comparison to count. */
    private const val BACKGROUND_FRAMES = 94
    private const val BACKGROUND_MIN_FRAMES = 16
    const val SILENT_DB = -99.0

    /** `meanSquare` of 16-bit samples, against full scale. */
    fun decibels(meanSquare: Double): Double = if (meanSquare <= 0.0) SILENT_DB else max(SILENT_DB, 10 * log10(meanSquare / (32768.0 * 32768.0)))
  }

  private val recentPower = DoubleArray(RECENT_FRAMES)
  private var recentAt = 0
  /** The level of the newest quarter second. */
  var recentDb = SILENT_DB
    private set
  /** The level of the last 3 s given to [background]. */
  private val backgroundPower = DoubleArray(BACKGROUND_FRAMES)
  private var backgroundAt = 0
  private var backgroundCount = 0
  /** How many of the newest frames in it belong to the sound now under way. */
  private var backgroundOfSound = 0

  /** The background's level as it was when the sound now under way began. NaN while too little is known. */
  var backgroundDb = Double.NaN
    private set

  fun reset() {
    recentPower.fill(0.0)
    recentAt = 0
    recentDb = SILENT_DB
    backgroundPower.fill(0.0)
    backgroundAt = 0
    backgroundCount = 0
    backgroundOfSound = 0
    backgroundDb = Double.NaN
  }

  /** Every frame, first. `power` is its mean square. */
  fun hear(power: Double) {
    recentPower[recentAt] = power
    recentAt = (recentAt + 1) % RECENT_FRAMES
    recentDb = decibels(recentPower.average())
  }

  /**
   * The newest quarter second is under `floorDb`, or less than `overDb` over the background.
   * `soundUnderWay`: a speech-like sound has begun; what it is compared with stays as it was when
   * it began, since the sound itself is not part of it.
   */
  fun tooQuiet(soundUnderWay: Boolean, floorDb: Double, overDb: Double): Boolean {
    if (!soundUnderWay) {
      backgroundDb = if (backgroundCount < BACKGROUND_MIN_FRAMES) Double.NaN else decibels(backgroundPower.sum() / backgroundCount)
      backgroundOfSound = 0
    }
    val before = backgroundDb
    return recentDb < floorDb || (!before.isNaN() && recentDb - before < overDb)
  }

  /** A frame of the background, with nobody known to be talking. `inSound`: it is part of a sound that may yet turn out to be the user. */
  fun background(power: Double, inSound: Boolean) {
    if (backgroundCount < BACKGROUND_FRAMES) backgroundCount += 1
    backgroundPower[backgroundAt] = power
    backgroundAt = (backgroundAt + 1) % BACKGROUND_FRAMES
    if (inSound) backgroundOfSound = min(BACKGROUND_FRAMES, backgroundOfSound + 1)
  }

  /** The sound opened an utterance: it was the user, so its frames are taken back out of the background. */
  fun opened() {
    while (backgroundOfSound > 0) {
      backgroundAt = (backgroundAt + BACKGROUND_FRAMES - 1) % BACKGROUND_FRAMES
      backgroundPower[backgroundAt] = 0.0
      backgroundCount = max(0, backgroundCount - 1)
      backgroundOfSound -= 1
    }
  }
}

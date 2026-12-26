package dev.muxflow.talk

import kotlin.math.log10
import kotlin.math.max
import kotlin.math.min

/**
 * Tells the user from a car's music at the phone's microphone, by loudness. No Android in it.
 *
 * The speech detector takes sung words for speech, and each such sound would pause the music and
 * could be sent as a message. The user is closer to the phone than the car's speakers are, so a
 * sound counts as theirs only when its last quarter second is loud in itself ([FLOOR_DB]) and loud
 * against the music just before it ([OVER_DB]). One car and one phone were measured: there the
 * music reached -18 dB and the user spoke at -13 to -17 dB, so the margins are a few dB. Quiet
 * speech over music is not heard.
 *
 * Capture thread only.
 */
internal class MusicScreen {
  private companion object {
    const val FLOOR_DB = -20.0
    const val OVER_DB = 12.0
    /** A quarter of a second. */
    const val RECENT_FRAMES = 9
    /** The 3 s before a sound, and how much of it must be known for the comparison to count. */
    const val BACKGROUND_FRAMES = 94
    const val BACKGROUND_MIN_FRAMES = 16
  }

  private val recentPower = DoubleArray(RECENT_FRAMES)
  private var recentAt = 0
  private var recentDb = -99.0
  /** The music's level over the last 3 s it was heard with nobody talking. */
  private val backgroundPower = DoubleArray(BACKGROUND_FRAMES)
  private var backgroundAt = 0
  private var backgroundCount = 0
  /** How many of the newest frames in it belong to the sound now under way. */
  private var backgroundOfSound = 0
  /** That level as it was when the sound now under way began. NaN while too little is known. */
  private var backgroundDb = Double.NaN

  fun reset() {
    recentPower.fill(0.0)
    recentAt = 0
    recentDb = -99.0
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
   * The newest quarter second is too quiet to be the user over music. `soundUnderWay`: a
   * speech-like sound has begun; what it is compared with stays as it was when it began, since the
   * sound itself is not part of it.
   */
  fun tooQuiet(soundUnderWay: Boolean): Boolean {
    if (!soundUnderWay) {
      backgroundDb = if (backgroundCount < BACKGROUND_MIN_FRAMES) Double.NaN else decibels(backgroundPower.sum() / backgroundCount)
      backgroundOfSound = 0
    }
    val before = backgroundDb
    return recentDb < FLOOR_DB || (!before.isNaN() && recentDb - before < OVER_DB)
  }

  /** A frame of music with nobody known to be talking. `inSound`: it is part of a sound that may yet turn out to be the user. */
  fun music(power: Double, inSound: Boolean) {
    if (backgroundCount < BACKGROUND_FRAMES) backgroundCount += 1
    backgroundPower[backgroundAt] = power
    backgroundAt = (backgroundAt + 1) % BACKGROUND_FRAMES
    if (inSound) backgroundOfSound = min(BACKGROUND_FRAMES, backgroundOfSound + 1)
  }

  /** The sound opened an utterance: it was the user, so its frames are taken back out of what the music sounds like. */
  fun opened() {
    while (backgroundOfSound > 0) {
      backgroundAt = (backgroundAt + BACKGROUND_FRAMES - 1) % BACKGROUND_FRAMES
      backgroundPower[backgroundAt] = 0.0
      backgroundCount = max(0, backgroundCount - 1)
      backgroundOfSound -= 1
    }
  }

  private fun decibels(meanSquare: Double): Double = if (meanSquare <= 0.0) -99.0 else max(-99.0, 10 * log10(meanSquare / (32768.0 * 32768.0)))
}

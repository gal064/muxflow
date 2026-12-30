package dev.muxflow.ssh

import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager

/**
 * Pauses other apps' audio (music, podcasts) while voice mode is in use, and lets it resume after.
 *
 * expo-audio requests focus only while one of its players plays, and never for the recorder, so on
 * its own a take is recorded over music and music comes back between replies. This request is held
 * for the whole of voice mode instead. A reply or tone that requests focus on top of it takes focus
 * from it for a moment; when that player gives focus back, Android returns it here, so the other app
 * stays paused until [release].
 */
internal class VoiceAudioFocus(private val audioManager: AudioManager) {
  private val request =
    AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
      .setAudioAttributes(
        AudioAttributes.Builder()
          .setUsage(AudioAttributes.USAGE_MEDIA)
          .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
          .build(),
      )
      // Nothing to do on a loss. A transient one comes back by itself. After a permanent one (the
      // user started music again) the request is gone until voice mode is next used: replies still
      // pause that music while they play, and it resumes after each.
      .setOnAudioFocusChangeListener {}
      .build()

  /** True when other audio was asked to pause; false when Android refused (a phone call is on). */
  fun hold(): Boolean = audioManager.requestAudioFocus(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED

  fun release() {
    audioManager.abandonAudioFocusRequest(request)
  }
}

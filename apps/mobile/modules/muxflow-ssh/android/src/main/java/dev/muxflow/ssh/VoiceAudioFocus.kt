package dev.muxflow.ssh

import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager

/**
 * Pauses other apps' audio (music, podcasts) for a voice mode take, and lets it resume after.
 *
 * expo-audio requests focus only while one of its players plays, and never for the recorder, so on
 * its own a take is recorded over music, and with a Bluetooth headset's microphone that music is
 * heard at call quality meanwhile. This request is held from the press until the take has landed.
 * Between takes other apps play: a reply pauses them itself for as long as it plays.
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
      // user started music again) the request is gone until the next take asks again.
      .setOnAudioFocusChangeListener {}
      .build()

  /** True when other audio was asked to pause; false when Android refused (a phone call is on). */
  fun hold(): Boolean = audioManager.requestAudioFocus(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED

  fun release() {
    audioManager.abandonAudioFocusRequest(request)
  }
}

package dev.muxflow.ssh

import android.media.AudioAttributes
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.os.Build

/**
 * Pauses other apps' audio (music, podcasts) while voice mode is in use, and lets it resume after.
 *
 * expo-audio requests focus only while one of its players plays, and never for the recorder, so on
 * its own a take is recorded over music and music comes back between replies. This request is held
 * for the whole of voice mode instead. A reply or tone that requests focus on top of it takes focus
 * from it for a moment; when that player gives focus back, Android returns it here, so the other app
 * stays paused until [release].
 *
 * DIAGNOSTIC BUILD: [onChange] reports what Android does to this request, and [snapshot] says where
 * the phone's audio is going. Neither changes what is asked of Android.
 */
internal class VoiceAudioFocus(private val audioManager: AudioManager, private val onChange: (String) -> Unit) {
  @Volatile private var state = "none"

  private val attributes =
    AudioAttributes.Builder()
      .setUsage(AudioAttributes.USAGE_MEDIA)
      .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
      .build()

  private val request =
    AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
      .setAudioAttributes(attributes)
      // Nothing to do on a loss. A transient one comes back by itself. After a permanent one (the
      // user started music again) the request is gone until voice mode is next used: replies still
      // pause that music while they play, and it resumes after each.
      .setOnAudioFocusChangeListener { change ->
        state =
          when (change) {
            AudioManager.AUDIOFOCUS_GAIN -> "regained"
            AudioManager.AUDIOFOCUS_LOSS -> "lost-for-good"
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> "lost-for-a-moment"
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> "ducked"
            else -> "change$change"
          }
        onChange(state)
      }
      .build()

  /** True when other audio was asked to pause; false when Android refused (a phone call is on). */
  fun hold(): Boolean {
    val granted = audioManager.requestAudioFocus(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
    state = if (granted) "held" else "refused"
    return granted
  }

  fun release() {
    audioManager.abandonAudioFocusRequest(request)
    state = "none"
  }

  /** One line: the hold's focus, the audio mode, whether anything plays, media volume, and where media goes. */
  fun snapshot(): String {
    val mode =
      when (val current = audioManager.mode) {
        AudioManager.MODE_NORMAL -> "normal"
        AudioManager.MODE_IN_COMMUNICATION -> "communication"
        AudioManager.MODE_IN_CALL -> "call"
        AudioManager.MODE_RINGTONE -> "ringing"
        else -> "mode$current"
      }
    val volume = audioManager.getStreamVolume(AudioManager.STREAM_MUSIC)
    val top = audioManager.getStreamMaxVolume(AudioManager.STREAM_MUSIC)
    val muted = audioManager.isStreamMute(AudioManager.STREAM_MUSIC)
    val route =
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
        runCatching { audioManager.getAudioDevicesForAttributes(attributes).joinToString("+") { label(it.type) } }.getOrDefault("?")
      } else {
        "?"
      }
    val outputs =
      audioManager.getDevices(AudioManager.GET_DEVICES_OUTPUTS).map { label(it.type) }.filter { it != "earpiece" && it != "telephony" }.distinct().joinToString("+")
    return "hold=$state mode=$mode soundPlaying=${audioManager.isMusicActive} vol=$volume/$top${if (muted) " MUTED" else ""} mediaTo=$route connected=$outputs"
  }

  private fun label(type: Int): String =
    when (type) {
      AudioDeviceInfo.TYPE_BUILTIN_EARPIECE -> "earpiece"
      AudioDeviceInfo.TYPE_BUILTIN_SPEAKER, AudioDeviceInfo.TYPE_BUILTIN_SPEAKER_SAFE -> "phone-speaker"
      AudioDeviceInfo.TYPE_WIRED_HEADSET, AudioDeviceInfo.TYPE_WIRED_HEADPHONES -> "wired"
      AudioDeviceInfo.TYPE_USB_HEADSET, AudioDeviceInfo.TYPE_USB_DEVICE, AudioDeviceInfo.TYPE_USB_ACCESSORY -> "usb"
      AudioDeviceInfo.TYPE_BLUETOOTH_SCO -> "bt-call"
      AudioDeviceInfo.TYPE_BLUETOOTH_A2DP -> "bt-music"
      AudioDeviceInfo.TYPE_BLE_HEADSET -> "ble-headset"
      AudioDeviceInfo.TYPE_BLE_SPEAKER -> "ble-speaker"
      AudioDeviceInfo.TYPE_TELEPHONY -> "telephony"
      AudioDeviceInfo.TYPE_BUS -> "car-bus"
      AudioDeviceInfo.TYPE_HDMI, AudioDeviceInfo.TYPE_HDMI_ARC, AudioDeviceInfo.TYPE_HDMI_EARC -> "hdmi"
      else -> "type$type"
    }
}

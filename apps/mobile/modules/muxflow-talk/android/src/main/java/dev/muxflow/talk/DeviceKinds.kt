package dev.muxflow.talk

import android.content.Context
import java.io.File
import java.security.MessageDigest

/**
 * What the user said each Bluetooth device is: a "headset" or a "speaker". Android tells the two
 * apart for no device, so the user is asked once and the answer is kept here. It is kept under a
 * digest of the device's name: no name is stored, and none leaves this class. The file is one
 * Android does not back up or move to a new phone, so the answers stay on this one.
 */
internal class DeviceKinds(context: Context) {
  companion object {
    const val HEADSET = "headset"
    const val SPEAKER = "speaker"
  }

  private val file = File(context.noBackupFilesDir, "talk-devices")
  private val kinds = HashMap<String, String>()

  init {
    // One "digest kind" a line. A file that cannot be read is as none: the user is asked again.
    runCatching {
      if (file.exists()) {
        file.forEachLine { line ->
          val parts = line.split(' ')
          if (parts.size == 2 && (parts[1] == HEADSET || parts[1] == SPEAKER)) kinds[parts[0]] = parts[1]
        }
      }
    }
  }

  @Synchronized fun kind(name: String): String? = kinds[key(name)]

  @Synchronized
  fun set(name: String, kind: String) {
    kinds[key(name)] = kind
    runCatching { file.writeText(kinds.entries.joinToString("\n") { "${it.key} ${it.value}" }) }
  }

  @Synchronized
  fun clear() {
    kinds.clear()
    runCatching { file.delete() }
  }

  private fun key(name: String): String =
    MessageDigest.getInstance("SHA-256").digest(name.toByteArray()).joinToString("") { "%02x".format(it) }
}

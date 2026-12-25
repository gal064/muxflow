package dev.muxflow.talk

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.MediaPlayer
import android.media.MediaRecorder
import android.media.audiofx.AcousticEchoCanceler
import android.media.audiofx.AutomaticGainControl
import android.media.audiofx.NoiseSuppressor
import android.os.Build
import android.os.SystemClock
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.math.log10
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import kotlin.math.sqrt

/**
 * DIAGNOSTIC BUILD ONLY (branch diag/talk-exchange). The audio lab behind the hidden panel.
 *
 * It plays one fixed test clip under different ways of asking for the phone's audio, and listens
 * with the microphone to say whether the clip was really heard in the room, how long the music
 * took to stop and to come back, how loud the clip's own echo is, and what would count as someone
 * talking. Nothing here is used by voice mode or Talk; it changes no behaviour outside the panel.
 * Results are numbers only: no audio and no words leave the phone.
 */
internal class AudioLab(private val context: Context, private val emit: (Map<String, Any?>) -> Unit) {
  private class Stopped : RuntimeException()

  private class Frame(val at: Long, val db: Float, val speech: Float)

  private companion object {
    const val RATE = SileroVad.SAMPLE_RATE
    const val SAMPLES = SileroVad.FRAME_SAMPLES
    const val FRAME_MS = SAMPLES * 1000 / RATE
    const val FLOOR_DB = -90f
    /** A plain microphone, so the phone's echo canceller cannot hide what the room hears. */
    const val MIC_PLAIN = MediaRecorder.AudioSource.VOICE_RECOGNITION
    /** Talk's microphone: echo cancelling and noise suppression on. */
    const val MIC_TALK = MediaRecorder.AudioSource.VOICE_COMMUNICATION
    const val SPEECH = 0.6f
    const val SURE = 0.75f
  }

  private val audioManager = context.getSystemService(AudioManager::class.java)

  @Volatile private var token: Any? = null
  private var worker: Thread? = null

  // Microphone. The capture thread appends; the worker reads windows of it by time.
  private val frames = ArrayList<Frame>()
  @Volatile private var captureToken: Any? = null
  private var capture: Thread? = null
  @Volatile private var micLabel = ""
  @Volatile private var micSource = 0
  @Volatile private var micPinned = false
  private var vad: SileroVad? = null

  private var player: MediaPlayer? = null
  private val held = ArrayList<AudioFocusRequest>()
  private var inCall = false
  private val clip: FloatArray by lazy { clipEnvelope() }
  private val clipMs: Long
    get() = clip.size.toLong() * FRAME_MS

  // What the echo run measured, for the interruption run.
  private var echoTypical = Float.NaN
  private var echoLoud = Float.NaN

  val running: Boolean
    get() = token != null

  fun run(name: String) {
    stop()
    val mine = Any()
    token = mine
    worker =
      Thread({
        try {
          say("=== $name: start | ${routeLine()}")
          when (name) {
            "routes" -> routes()
            "check" -> quickCheck()
            "timing" -> timingSeries()
            "routing" -> routingSeries()
            "call" -> callSeries()
            "echo" -> echoRun()
            "interrupt" -> interruptRuns()
            "musicSilent" -> musicRun(speaking = false)
            "musicSpeak" -> musicRun(speaking = true)
            else -> say("unknown test $name")
          }
          say("=== $name: done")
        } catch (_: Stopped) {
          say("=== $name: stopped")
        } catch (failure: Throwable) {
          say("=== $name: FAILED ${failure.javaClass.simpleName} ${failure.message.orEmpty()}")
        } finally {
          cleanUp()
          if (token === mine) token = null
          emit(mapOf("type" to "lab", "done" to true, "status" to ""))
        }
      }, "audio-lab").also { it.start() }
  }

  fun stop() {
    token = null
    worker?.let { thread ->
      thread.interrupt()
      thread.join(3_000)
    }
    worker = null
  }

  // ---- reporting -------------------------------------------------------------------

  private fun say(line: String) = emit(mapOf("type" to "lab", "line" to line))

  /** What the person in the car should do now, shown large on the panel. */
  private fun prompt(text: String) = emit(mapOf("type" to "lab", "status" to text))

  private fun now() = SystemClock.elapsedRealtime()

  private fun live() {
    if (token == null || Thread.currentThread().isInterrupted) throw Stopped()
  }

  private fun pause(ms: Long) {
    val until = now() + ms
    while (now() < until) {
      live()
      try {
        Thread.sleep(min(20, max(1, until - now())))
      } catch (_: InterruptedException) {
        throw Stopped()
      }
    }
  }

  private fun db(value: Float): String = if (value.isNaN()) "?" else "${value.roundToInt()}dB"

  // ---- microphone ------------------------------------------------------------------

  /** [phoneMic]: the phone's own microphone whatever else is connected, to hear the room during a call link. */
  private fun openMic(source: Int, phoneMic: Boolean = false) {
    if (captureToken != null && micSource == source && micPinned == phoneMic) return
    closeMic()
    val mine = Any()
    val ready = CountDownLatch(1)
    captureToken = mine
    micSource = source
    micPinned = phoneMic
    micLabel = "not open"
    capture =
      Thread({
        var record: AudioRecord? = null
        val effects = ArrayList<android.media.audiofx.AudioEffect>()
        try {
          val minimum = AudioRecord.getMinBufferSize(RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
          @Suppress("MissingPermission")
          record = AudioRecord(source, RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, max(minimum, SAMPLES * 2 * 8))
          if (record.state != AudioRecord.STATE_INITIALIZED) throw IllegalStateException("microphone not available")
          if (source == MIC_TALK) {
            if (AcousticEchoCanceler.isAvailable()) AcousticEchoCanceler.create(record.audioSessionId)?.let { it.enabled = true; effects.add(it) }
            if (NoiseSuppressor.isAvailable()) NoiseSuppressor.create(record.audioSessionId)?.let { it.enabled = true; effects.add(it) }
            if (AutomaticGainControl.isAvailable()) AutomaticGainControl.create(record.audioSessionId)?.let { it.enabled = false; effects.add(it) }
          }
          if (phoneMic) {
            audioManager.getDevices(AudioManager.GET_DEVICES_INPUTS).firstOrNull { it.type == AudioDeviceInfo.TYPE_BUILTIN_MIC }?.let { record.setPreferredDevice(it) }
          }
          record.startRecording()
          val detector = vad ?: SileroVad(context).also { vad = it }
          detector.reset()
          val kind = if (source == MIC_TALK) "talk-mic" else "plain-mic"
          micLabel = "${label(record.routedDevice)} $kind"
          ready.countDown()
          val buffer = ShortArray(SAMPLES)
          var count = 0
          while (captureToken === mine) {
            // Which microphone Android really gave, kept up to date: a call link can move it.
            count += 1
            if (count % 16 == 0) micLabel = "${label(record.routedDevice)} $kind"
            var filled = 0
            while (filled < SAMPLES && captureToken === mine) {
              val read = record.read(buffer, filled, SAMPLES - filled)
              if (read < 0) throw IllegalStateException("microphone stopped ($read)")
              filled += read
            }
            if (captureToken !== mine) break
            var squares = 0.0
            for (sample in buffer) squares += sample.toDouble() * sample
            val level = decibels(squares / SAMPLES)
            val speech = detector.process(buffer)
            synchronized(frames) {
              frames.add(Frame(now(), level, speech))
              // Ten minutes is far more than any test looks back.
              if (frames.size > 20_000) frames.subList(0, 5_000).clear()
            }
          }
        } catch (failure: Throwable) {
          micLabel = "FAILED ${failure.message.orEmpty()}"
        } finally {
          ready.countDown()
          effects.forEach { runCatching { it.release() } }
          record?.let {
            runCatching { it.stop() }
            it.release()
          }
        }
      }, "audio-lab-mic").also { it.start() }
    ready.await(3, TimeUnit.SECONDS)
    // The first frames after opening are the microphone settling.
    pause(250)
  }

  private fun closeMic() {
    captureToken = null
    capture?.join(1_500)
    capture = null
  }

  private fun decibels(meanSquare: Double): Float =
    if (meanSquare <= 0.0) FLOOR_DB else max(FLOOR_DB.toDouble(), 10 * log10(meanSquare / (32768.0 * 32768.0))).toFloat()

  private fun window(from: Long, to: Long): List<Frame> = synchronized(frames) { frames.filter { it.at > from && it.at <= to } }

  /** The level over a stretch, as the average power. NaN when the microphone gave nothing. */
  private fun level(from: Long, to: Long): Float {
    val part = window(from, to)
    if (part.isEmpty()) return Float.NaN
    var power = 0.0
    for (frame in part) power += Math.pow(10.0, frame.db / 10.0)
    return (10 * log10(power / part.size)).toFloat()
  }

  private fun percentile(values: List<Float>, share: Double): Float {
    if (values.isEmpty()) return Float.NaN
    val sorted = values.sorted()
    return sorted[min(sorted.size - 1, (sorted.size * share).toInt())]
  }

  // ---- the test clip ---------------------------------------------------------------

  /** The clip's loudness, frame by frame, to find it again in what the microphone hears. */
  private fun clipEnvelope(): FloatArray {
    val bytes = context.resources.openRawResource(R.raw.lab_clip).use { it.readBytes() }
    // A plain WAV file: the samples follow the "data" tag and its length.
    var at = 12
    var start = 44
    var length = bytes.size - 44
    while (at + 8 <= bytes.size) {
      val size = ByteBuffer.wrap(bytes, at + 4, 4).order(ByteOrder.LITTLE_ENDIAN).int
      if (bytes[at] == 'd'.code.toByte() && bytes[at + 1] == 'a'.code.toByte() && bytes[at + 2] == 't'.code.toByte() && bytes[at + 3] == 'a'.code.toByte()) {
        start = at + 8
        length = min(size, bytes.size - start)
        break
      }
      at += 8 + size
    }
    val samples = ByteBuffer.wrap(bytes, start, length).order(ByteOrder.LITTLE_ENDIAN).asShortBuffer()
    val count = samples.remaining() / SAMPLES
    return FloatArray(count) { frame ->
      var squares = 0.0
      for (index in 0 until SAMPLES) {
        val sample = samples.get(frame * SAMPLES + index).toDouble()
        squares += sample * sample
      }
      max(-70f, decibels(squares / SAMPLES))
    }
  }

  /**
   * How well the clip's rise and fall shows up in the microphone from [playedAt], and how late:
   * near 1 is the clip plainly heard, near 0 is not there at all.
   */
  private fun findClip(playedAt: Long): Pair<Float, Long> {
    val heard = window(playedAt, playedAt + clipMs + 2_500).map { max(-70f, it.db) }
    var best = 0f
    var bestLag = 0L
    val maxLag = 2_000 / FRAME_MS
    for (lag in 0..maxLag) {
      val count = min(clip.size, heard.size - lag)
      if (count < clip.size * 6 / 10) break
      var sumA = 0.0
      var sumB = 0.0
      for (index in 0 until count) {
        sumA += clip[index]
        sumB += heard[lag + index]
      }
      val meanA = sumA / count
      val meanB = sumB / count
      var top = 0.0
      var spreadA = 0.0
      var spreadB = 0.0
      for (index in 0 until count) {
        val a = clip[index] - meanA
        val b = heard[lag + index] - meanB
        top += a * b
        spreadA += a * a
        spreadB += b * b
      }
      val match = if (spreadA <= 0.0 || spreadB <= 0.0) 0f else (top / sqrt(spreadA * spreadB)).toFloat()
      if (match > best) {
        best = match
        bestLag = lag.toLong() * FRAME_MS
      }
    }
    return best to bestLag
  }

  private fun verdict(match: Float): String =
    when {
      match >= 0.5f -> "HEARD"
      match < 0.25f -> "NOT HEARD"
      else -> "UNCLEAR"
    }

  // ---- asking for the phone's audio ------------------------------------------------

  private fun attributes(usage: Int, content: Int): AudioAttributes = AudioAttributes.Builder().setUsage(usage).setContentType(content).build()

  private fun usageName(usage: Int): String =
    when (usage) {
      AudioAttributes.USAGE_MEDIA -> "media"
      AudioAttributes.USAGE_UNKNOWN -> "none"
      AudioAttributes.USAGE_ASSISTANT -> "assistant"
      AudioAttributes.USAGE_ASSISTANCE_NAVIGATION_GUIDANCE -> "guidance"
      AudioAttributes.USAGE_VOICE_COMMUNICATION -> "call"
      AudioAttributes.USAGE_ASSISTANCE_ACCESSIBILITY -> "accessibility"
      AudioAttributes.USAGE_NOTIFICATION -> "notification"
      else -> "usage$usage"
    }

  private fun gainName(gain: Int): String =
    when (gain) {
      AudioManager.AUDIOFOCUS_GAIN_TRANSIENT -> "pause-others"
      AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK -> "duck-others"
      AudioManager.AUDIOFOCUS_GAIN -> "take-over"
      else -> "gain$gain"
    }

  private fun takeFocus(usage: Int, content: Int, gain: Int, tag: String): Boolean {
    val request =
      AudioFocusRequest.Builder(gain)
        .setAudioAttributes(attributes(usage, content))
        .setOnAudioFocusChangeListener { change -> say("   ($tag focus changed: $change)") }
        .build()
    val granted = audioManager.requestAudioFocus(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
    if (granted) synchronized(held) { held.add(request) }
    return granted
  }

  private fun dropFocus() {
    val all = synchronized(held) { held.toList().also { held.clear() } }
    all.asReversed().forEach { audioManager.abandonAudioFocusRequest(it) }
  }

  /** Other apps' players that are running. Only meaningful while the lab's own player is not. */
  private fun othersPlaying(): Int = runCatching { audioManager.activePlaybackConfigurations.size }.getOrDefault(-1)

  /** Milliseconds until Android says nothing else plays, or -1 when it still did after [limitMs]. */
  private fun waitForQuiet(limitMs: Long): Long {
    val from = now()
    while (now() - from < limitMs) {
      if (!audioManager.isMusicActive && othersPlaying() <= 0) return now() - from
      pause(20)
    }
    return -1
  }

  // ---- the call link ---------------------------------------------------------------

  /** Opens the Bluetooth call link. Milliseconds until Android reports it as the call device, or null without one. */
  private fun enterCall(): Long? {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return null
    val pick =
      audioManager.availableCommunicationDevices.firstOrNull { it.type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO || it.type == AudioDeviceInfo.TYPE_BLE_HEADSET }
        ?: return null
    val from = now()
    inCall = true
    audioManager.mode = AudioManager.MODE_IN_COMMUNICATION
    audioManager.setCommunicationDevice(pick)
    while (now() - from < 8_000) {
      if (audioManager.communicationDevice?.id == pick.id) return now() - from
      pause(20)
    }
    return -1
  }

  private fun leaveCall() {
    if (!inCall) return
    inCall = false
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) runCatching { audioManager.clearCommunicationDevice() }
    audioManager.mode = AudioManager.MODE_NORMAL
  }

  // ---- playing the clip ------------------------------------------------------------

  /** Starts the clip and returns when it began. [playedTo] is where Android says it went. */
  private fun startClip(usage: Int, content: Int): Long {
    val next = MediaPlayer()
    next.setAudioAttributes(attributes(usage, content))
    context.resources.openRawResourceFd(R.raw.lab_clip).use { next.setDataSource(it.fileDescriptor, it.startOffset, it.length) }
    next.prepare()
    player = next
    next.start()
    return now()
  }

  private fun playedTo(): String = player?.let { runCatching { place(it.routedDevice) }.getOrDefault("?") } ?: "?"

  private fun endClip() {
    player?.let {
      runCatching { it.stop() }
      it.release()
    }
    player = null
  }

  private fun cleanUp() {
    endClip()
    dropFocus()
    leaveCall()
    closeMic()
    synchronized(frames) { frames.clear() }
  }

  // ---- where sound goes ------------------------------------------------------------

  private fun label(device: AudioDeviceInfo?): String {
    if (device == null) return "none"
    return when (device.type) {
      AudioDeviceInfo.TYPE_BUILTIN_EARPIECE -> "earpiece"
      AudioDeviceInfo.TYPE_BUILTIN_SPEAKER, AudioDeviceInfo.TYPE_BUILTIN_SPEAKER_SAFE -> "phone-speaker"
      AudioDeviceInfo.TYPE_BUILTIN_MIC -> "phone-mic"
      AudioDeviceInfo.TYPE_WIRED_HEADSET, AudioDeviceInfo.TYPE_WIRED_HEADPHONES -> "wired"
      AudioDeviceInfo.TYPE_USB_HEADSET, AudioDeviceInfo.TYPE_USB_DEVICE -> "usb"
      AudioDeviceInfo.TYPE_BLUETOOTH_SCO -> "bt-call"
      AudioDeviceInfo.TYPE_BLUETOOTH_A2DP -> "bt-music"
      AudioDeviceInfo.TYPE_BLE_HEADSET -> "ble-headset"
      AudioDeviceInfo.TYPE_BLE_SPEAKER -> "ble-speaker"
      AudioDeviceInfo.TYPE_REMOTE_SUBMIX -> "car-capture"
      AudioDeviceInfo.TYPE_TELEPHONY -> "telephony"
      AudioDeviceInfo.TYPE_BUS -> "car-bus"
      else -> "type${device.type}"
    }
  }

  /** The kind of device and, for the car's capture paths only, which one: Bluetooth addresses are never logged. */
  private fun place(device: AudioDeviceInfo?): String {
    if (device == null) return "none"
    val which = if (device.type == AudioDeviceInfo.TYPE_REMOTE_SUBMIX || device.type == AudioDeviceInfo.TYPE_BUS) device.address.orEmpty() else ""
    return if (which.isEmpty()) label(device) else "${label(device)}#$which"
  }

  private fun routeFor(usage: Int, content: Int): String {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return "?"
    return runCatching { audioManager.getAudioDevicesForAttributes(attributes(usage, content)).joinToString("+") { place(it) }.ifEmpty { "none" } }.getOrDefault("?")
  }

  private fun routeLine(): String {
    val connected = audioManager.getDevices(AudioManager.GET_DEVICES_OUTPUTS).map { place(it) }.filter { it != "earpiece" && it != "telephony" }.distinct().joinToString("+")
    val volume = "${audioManager.getStreamVolume(AudioManager.STREAM_MUSIC)}/${audioManager.getStreamMaxVolume(AudioManager.STREAM_MUSIC)}"
    return "connected=$connected mediaTo=${routeFor(AudioAttributes.USAGE_MEDIA, AudioAttributes.CONTENT_TYPE_SPEECH)} vol=$volume musicPlaying=${audioManager.isMusicActive}"
  }

  // ---- test 1: where each kind of sound would go ----------------------------------------

  private fun routes() {
    val speech = AudioAttributes.CONTENT_TYPE_SPEECH
    val kinds =
      listOf(
        "media-speech" to routeFor(AudioAttributes.USAGE_MEDIA, speech),
        "media-music" to routeFor(AudioAttributes.USAGE_MEDIA, AudioAttributes.CONTENT_TYPE_MUSIC),
        "none-music" to routeFor(AudioAttributes.USAGE_UNKNOWN, AudioAttributes.CONTENT_TYPE_MUSIC),
        "assistant" to routeFor(AudioAttributes.USAGE_ASSISTANT, speech),
        "guidance" to routeFor(AudioAttributes.USAGE_ASSISTANCE_NAVIGATION_GUIDANCE, speech),
        "accessibility" to routeFor(AudioAttributes.USAGE_ASSISTANCE_ACCESSIBILITY, speech),
        "notification" to routeFor(AudioAttributes.USAGE_NOTIFICATION, AudioAttributes.CONTENT_TYPE_SONIFICATION),
        "call" to routeFor(AudioAttributes.USAGE_VOICE_COMMUNICATION, speech),
      )
    say("routes: " + kinds.joinToString(" | ") { "${it.first}→${it.second}" })
    val callDevices =
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) audioManager.availableCommunicationDevices.joinToString("+") { label(it) } else "?"
    val callNow = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) label(audioManager.communicationDevice) else "?"
    say("routes: callDevicesAvailable=$callDevices callDeviceNow=$callNow mode=${audioManager.mode} echoCanceler=${AcousticEchoCanceler.isAvailable()}")
  }

  // ---- tests 2, 3, 4, 7: one played clip, scored by the microphone ---------------------------

  private class Ask(val usage: Int, val content: Int, val gain: Int)

  /**
   * One trial. Asks for the audio as [ask] (after [holdFirst], when given, has been held for
   * [holdMs]), waits until the music has really stopped, waits [leadMs] more, plays the clip as
   * [ask], and reports whether the microphone heard it and how the music came back.
   */
  private fun trial(name: String, ask: Ask, leadMs: Long, holdFirst: Ask? = null, holdMs: Long = 0, call: Boolean = false, carMic: Boolean = false) {
    live()
    openMic(MIC_PLAIN)
    val start = now()
    pause(1_000)
    val before = level(start, now())
    val musicBefore = audioManager.isMusicActive
    val asked = now()
    var granted = true
    if (holdFirst != null) {
      granted = takeFocus(holdFirst.usage, holdFirst.content, holdFirst.gain, "hold")
      pause(holdMs)
    }
    var link = ""
    if (call) {
      granted = takeFocus(ask.usage, ask.content, ask.gain, "reply") && granted
      val linked = enterCall()
      if (linked == null) {
        say("$name: no Bluetooth call device is connected, skipped")
        dropFocus()
        return
      }
      val reopen = now()
      // Either the microphone moves to the call link, as Talk does in Phone call audio, or the
      // phone's own microphone keeps listening to the room, to say whether the reply was heard.
      if (carMic) openMic(MIC_TALK) else openMic(MIC_PLAIN, phoneMic = true)
      link = " callLink=${if (linked < 0) "NOT UP after 8000" else "+$linked"}ms micReopen=+${now() - reopen}ms"
    } else {
      granted = takeFocus(ask.usage, ask.content, ask.gain, "reply") && granted
    }
    val ducking = ask.gain == AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK && holdFirst == null
    val quietAfter = if (ducking || call) -2L else waitForQuiet(3_000)
    val quietAt = now()
    pause(leadMs)
    val justBefore = if (now() - quietAt >= 3 * FRAME_MS) level(quietAt, now()) else Float.NaN
    val playedAt = startClip(ask.usage, ask.content)
    val sinceAsk = playedAt - asked
    pause(600)
    val to = playedTo()
    pause(clipMs - 600 + 300)
    val during = level(playedAt + 800, playedAt + clipMs)
    pause(1_500)
    val (match, lag) = findClip(playedAt)
    val heardBy = micLabel
    val speechMs = window(playedAt + 1_000, playedAt + clipMs).count { it.speech >= SURE } * FRAME_MS
    endClip()
    if (call) {
      leaveCall()
      openMic(MIC_PLAIN)
    }
    dropFocus()
    val released = now()
    // How the music comes back: when Android says it plays, and when the room hears it.
    var activeAfter = -1L
    var heardAfter = -1L
    if (musicBefore) {
      val bar = max(before - 8f, -60f)
      while (now() - released < 9_000 && (activeAfter < 0 || heardAfter < 0)) {
        pause(40)
        if (activeAfter < 0 && audioManager.isMusicActive) activeAfter = now() - released
        if (heardAfter < 0 && now() - released > 320 && level(now() - 320, now()) >= bar) heardAfter = now() - released
      }
    }
    val quiet =
      when (quietAfter) {
        -2L -> "not waited"
        -1L -> "STILL PLAYING after 3000ms"
        else -> "+${quietAfter}ms"
      }
    // The microphone cannot judge what plays inside headphones, nor a reply the car cancels from its own microphone.
    val judged =
      when {
        carMic -> "judge by ear (the car's microphone: its echo is cancelled); counted as speech for ${speechMs}ms"
        to.startsWith("bt-music") || to.startsWith("wired") || to.startsWith("ble") || to.startsWith("usb") -> "${verdict(match)} at the microphone; with headphones judge by ear"
        else -> verdict(match)
      }
    val back = if (!musicBefore) "no music was playing" else "playing ${if (activeAfter < 0) "NOT within 9s" else "+${activeAfter}ms"}, heard ${if (heardAfter < 0) "NOT within 9s" else "+${heardAfter}ms"}"
    say(
      "$name: as=${usageName(ask.usage)}/${gainName(ask.gain)}${if (holdFirst != null) " after ${usageName(holdFirst.usage)}/${gainName(holdFirst.gain)} held ${holdMs}ms" else ""} lead=${leadMs}ms" +
        " | granted=$granted musicBefore=$musicBefore(${db(before)}) musicStopped=$quiet roomBeforeReply=${db(justBefore)} replyStarted=+${sinceAsk}ms$link" +
        " | to=$to | mic=$heardBy during reply=${db(during)} match=${"%.2f".format(match)} late=${lag}ms → $judged" +
        " | music back: $back",
    )
    // The next trial starts from music that has been playing for a while.
    pause(3_000)
  }

  private val mediaPause = Ask(AudioAttributes.USAGE_MEDIA, AudioAttributes.CONTENT_TYPE_SPEECH, AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)

  private fun quickCheck() {
    routes()
    trial("check", mediaPause, leadMs = 0)
  }

  private fun timingSeries() {
    if (!audioManager.isMusicActive) say("timing: NOTE no music is playing; start music first for this test to mean anything")
    for (lead in listOf(0L, 500L, 1_000L, 2_000L, 4_000L)) {
      prompt("Timing test: wait ${lead / 1000.0} s after the music stops. Stay silent.")
      trial("timing", mediaPause, leadMs = lead)
    }
  }

  private fun routingSeries() {
    if (!audioManager.isMusicActive) say("routing: NOTE no music is playing; start music first for this test to mean anything")
    val speech = AudioAttributes.CONTENT_TYPE_SPEECH
    val guidance = AudioAttributes.USAGE_ASSISTANCE_NAVIGATION_GUIDANCE
    val duck = AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK
    val pauseOthers = AudioManager.AUDIOFOCUS_GAIN_TRANSIENT
    prompt("Routing test 1 of 6. Stay silent. Note by ear: is the voice heard, and does the music duck or pause?")
    trial("routing1", Ask(guidance, speech, duck), leadMs = 0)
    prompt("Routing test 2 of 6. Stay silent.")
    trial("routing2", Ask(guidance, speech, pauseOthers), leadMs = 0)
    prompt("Routing test 3 of 6. Stay silent.")
    trial("routing3", Ask(AudioAttributes.USAGE_ASSISTANT, speech, pauseOthers), leadMs = 0)
    prompt("Routing test 4 of 6. Stay silent.")
    trial("routing4", Ask(AudioAttributes.USAGE_ASSISTANT, speech, duck), leadMs = 0)
    prompt("Routing test 5 of 6: music paused first, then the voice as guidance. Stay silent.")
    trial("routing5", Ask(guidance, speech, duck), leadMs = 0, holdFirst = mediaPause, holdMs = 1_500)
    prompt("Routing test 6 of 6: the way voice mode asks today. Stay silent.")
    trial("routing6", Ask(AudioAttributes.USAGE_MEDIA, AudioAttributes.CONTENT_TYPE_UNKNOWN, pauseOthers), leadMs = 0)
  }

  private fun callSeries() {
    if (!audioManager.isMusicActive) say("call: NOTE no music is playing; start music first to see how it comes back")
    val ask = Ask(AudioAttributes.USAGE_VOICE_COMMUNICATION, AudioAttributes.CONTENT_TYPE_SPEECH, AudioManager.AUDIOFOCUS_GAIN_TRANSIENT)
    for (round in 1..4) {
      prompt("Call-link test $round of 4. Stay silent. Watch what the car screen shows.")
      // Twice with the phone listening to the room, twice with the car's microphone as Talk would use it.
      trial("call$round", ask, leadMs = 0, call = true, carMic = round > 2)
      pause(3_000)
    }
  }

  // ---- test 5: the reply's own echo, and talking over it ------------------------------------

  /** Frames of the stretch [from]..[to] that would count as someone talking, at [margin] dB over the echo. */
  private fun firstTalk(from: Long, to: Long, floor: Float): Long {
    var run = 0
    for (frame in window(from, to)) {
      if (frame.speech >= SURE && frame.db >= floor) {
        run += 1
        if (run * FRAME_MS >= 320) return frame.at
      } else {
        run = 0
      }
    }
    return -1
  }

  private fun echoRun() {
    if (audioManager.isMusicActive) say("echo: NOTE music is playing; pause it for this test")
    prompt("Echo test: stay completely silent while the voice plays.")
    openMic(MIC_TALK)
    val start = now()
    pause(1_000)
    val room = level(start, now())
    takeFocus(mediaPause.usage, mediaPause.content, mediaPause.gain, "reply")
    val playedAt = startClip(mediaPause.usage, mediaPause.content)
    pause(600)
    val to = playedTo()
    pause(clipMs - 600)
    val ended = now()
    pause(2_500)
    val heard = window(playedAt + 300, ended)
    val levels = heard.map { it.db }
    echoTypical = percentile(levels, 0.5)
    echoLoud = percentile(levels, 0.9)
    val speechMs = heard.count { it.speech >= SURE } * FRAME_MS
    var longest = 0
    var run = 0
    for (frame in heard) {
      run = if (frame.speech >= SURE) run + 1 else 0
      longest = max(longest, run)
    }
    // What Talk does today: after the first second, 400 ms of sure speech interrupts.
    val today = firstTalk(playedAt + 1_000, ended, FLOOR_DB)
    val false6 = firstTalk(playedAt + 1_000, ended, echoLoud + 6f)
    val false9 = firstTalk(playedAt + 1_000, ended, echoLoud + 9f)
    val (match, lag) = findClip(playedAt)
    // How long the room keeps sounding after the player stopped.
    var tail = 0L
    for (frame in window(ended, ended + 2_400)) if (frame.speech >= SPEECH || (frame.db >= echoTypical - 6f && frame.db >= room + 6f)) tail = frame.at - ended
    endClip()
    dropFocus()
    say(
      "echo: mic=$micLabel to=$to room=${db(room)} | reply at the mic: typical=${db(echoTypical)} loud=${db(echoLoud)} max=${db(levels.maxOrNull() ?: Float.NaN)} match=${"%.2f".format(match)} late=${lag}ms" +
        " | counted as speech for ${speechMs}ms of ${clipMs}ms, longest run ${longest * FRAME_MS}ms" +
        " | would interrupt itself: today=${at(today, playedAt)} with +6dB rule=${at(false6, playedAt)} with +9dB rule=${at(false9, playedAt)}" +
        " | still sounding ${tail}ms after the player stopped",
    )
  }

  private fun at(time: Long, from: Long): String = if (time < 0) "never" else "at ${time - from}ms"

  private fun interruptRuns() {
    if (echoLoud.isNaN()) {
      say("interrupt: run the echo test first (it measures the level to beat)")
      return
    }
    openMic(MIC_TALK)
    for (round in 1..5) {
      prompt("Interrupt test $round of 5: when the voice has played for about 3 seconds, say one normal sentence over it.")
      pause(2_500)
      takeFocus(mediaPause.usage, mediaPause.content, mediaPause.gain, "reply")
      val playedAt = startClip(mediaPause.usage, mediaPause.content)
      pause(clipMs)
      val ended = now()
      pause(800)
      val heard = window(playedAt + 1_000, ended)
      val over = heard.filter { it.speech >= SURE && it.db >= echoLoud + 6f }.map { it.db }
      val today = firstTalk(playedAt + 1_000, ended, FLOOR_DB)
      val with6 = firstTalk(playedAt + 1_000, ended, echoLoud + 6f)
      val with9 = firstTalk(playedAt + 1_000, ended, echoLoud + 9f)
      val with12 = firstTalk(playedAt + 1_000, ended, echoLoud + 12f)
      endClip()
      dropFocus()
      say(
        "interrupt$round: echo loud=${db(echoLoud)} | voice over it: typical=${db(percentile(over, 0.5))} loud=${db(percentile(over, 0.9))} for ${over.size * FRAME_MS}ms" +
          " | interrupts: today=${at(today, playedAt)} +6dB=${at(with6, playedAt)} +9dB=${at(with9, playedAt)} +12dB=${at(with12, playedAt)}",
      )
    }
  }

  // ---- test 6: music that sounds like someone talking -------------------------------------

  /**
   * Listens as Talk does while music plays. Each time the detector thinks someone began to talk,
   * the music is paused (as Talk does) and the lab measures whether the talking went on once the
   * music had stopped: a person's does, a song's does not.
   */
  private fun musicRun(speaking: Boolean) {
    val name = if (speaking) "musicSpeak" else "musicSilent"
    if (!audioManager.isMusicActive) say("$name: NOTE no music is playing; start music first")
    openMic(MIC_TALK)
    val total = if (speaking) 100_000L else 180_000L
    val began = now()
    var found = 0
    var kept = 0
    var lastNote = began
    var seen = began
    var run = 0
    var dip = 0
    var runFrom = 0L
    prompt(if (speaking) "Speak test: say YES, STOP, OKAY (a few seconds apart), then three full sentences. Music keeps playing." else "Silent test (3 minutes): music playing, stay silent.")
    while (now() - began < total) {
      pause(60)
      if (now() - lastNote >= 30_000) {
        val part = window(lastNote, now())
        say("$name: last 30s: music at the mic ${db(level(lastNote, now()))}, looked like speech ${part.count { it.speech >= SPEECH } * 100 / max(1, part.size)}% of the time, so far $found starts")
        lastNote = now()
      }
      // The same opening rule as Talk: a quarter second of speech, short dips allowed.
      var opened = -1L
      for (frame in window(seen, now())) {
        seen = frame.at
        if (frame.speech >= SPEECH) {
          if (run == 0) runFrom = frame.at
          run += 1
          dip = 0
          if (run * FRAME_MS >= 250) opened = frame.at
        } else if (run > 0) {
          dip += 1
          if (dip > 2) {
            run = 0
            dip = 0
          }
        }
        if (opened >= 0) break
      }
      if (opened < 0) continue
      found += 1
      val loud = level(runFrom - FRAME_MS, opened)
      takeFocus(mediaPause.usage, mediaPause.content, mediaPause.gain, "listen")
      val focusAt = now()
      val stopped = waitForQuiet(2_000)
      // Up to 15 s of talking; it ends after 1.3 s without speech, as in Talk.
      var last = now()
      while (now() - focusAt < 15_000) {
        pause(60)
        val recent = window(now() - 200, now())
        if (recent.any { it.speech >= 0.45f }) last = now()
        if (now() - last >= 1_300 && now() - focusAt >= 2_800) break
      }
      fun spoke(fromMs: Long, toMs: Long): Int = window(focusAt + fromMs, focusAt + toMs).count { it.speech >= SPEECH } * FRAME_MS
      val after = spoke(700, 2_700)
      val keep = after >= 300
      if (keep) kept += 1
      val whole = window(focusAt, last).count { it.speech >= SPEECH } * FRAME_MS
      say(
        "$name #$found: level=${db(loud)} musicStopped=${if (stopped < 0) "STILL PLAYING after 2000ms" else "+${stopped}ms"}" +
          " | speech after the pause: 0-0.3s=${spoke(0, 300)}ms 0.3-0.7s=${spoke(300, 700)}ms 0.7-1.5s=${spoke(700, 1_500)}ms 1.5-2.7s=${spoke(1_500, 2_700)}ms, ${whole}ms in all" +
          " → the rule would ${if (keep) "KEEP it (a person)" else "DROP it (the music)"}",
      )
      dropFocus()
      // The music comes back before the next one is looked for.
      pause(2_500)
      run = 0
      dip = 0
      seen = now()
    }
    say("$name: ${found} starts in ${(now() - began) / 1000}s, the rule would keep $kept and drop ${found - kept}")
  }
}

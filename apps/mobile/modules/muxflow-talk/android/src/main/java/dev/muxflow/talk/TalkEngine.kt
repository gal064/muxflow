package dev.muxflow.talk

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioDeviceCallback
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
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.Process
import android.os.SystemClock
import java.io.File
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import kotlin.math.max

/** How the phone's audio is set up for a talk. Changing it restarts the microphone. */
internal data class AudioPath(
  /**
   * False (music-friendly): the echo-cancelled microphone, with replies on media volume and
   * Bluetooth on its music profile, so other apps' audio plays between turns. In a car with a
   * Bluetooth call link each reply goes over that link, opened for it and closed after it: the one
   * path there where the microphone does not hear the reply, so where a voice can interrupt it.
   *
   * True (best voice): the whole talk is a call, in a car too. Communication mode, so call volume,
   * call routing and Bluetooth's call profile: a headset's or a car's microphone listens, and
   * other apps' audio stays paused to the talk's end.
   */
  val call: Boolean = false,
)

/** What other apps' audio is asked to do. */
private enum class Music { PLAYING, QUIET, PAUSED }

/**
 * Talk mode's audio engine: one microphone stream cut into utterances on the phone, and one reply
 * player that an utterance can interrupt. Everything it learns goes to JavaScript through [emit].
 *
 * Other apps' audio (music, podcasts) plays while nobody talks and pauses for each turn: from the
 * user's first word to their last, and for as long as a reply plays. On the phone's own speaker it
 * plays quietly in between, because at full volume it hides the user's voice from the microphone.
 * A short tone marks an utterance's opening and its close, which the music's pause and return
 * cannot do when none plays. With phone-call audio ([AudioPath.call]) other apps stay paused for
 * the whole talk.
 *
 * In a car (Android Auto, Android 13 and later) the phone's own microphone hears the car's speakers
 * as loud as the user, and the car's music channel stays silent for a few seconds after music
 * stops. So there, unless the whole talk is a call:
 *  - With a Bluetooth call link, each reply plays over the link, which is opened for it and closed
 *    after it. The microphone is the car's while it plays, and a voice can interrupt it.
 *  - Without one, replies and tones play as assistant audio, which the car carries at once, and a
 *    voice cannot interrupt a reply: only a tap does.
 *  - While music plays, a sound opens an utterance only when it is loud enough to be the user
 *    ([LoudnessScreen]), and the music is not touched for one that is not.
 *  - Music comes back a few seconds after the user's last word, not at it: it would hide a second
 *    sentence from the phone's microphone.
 *
 * Voice mode plays its replies and tones here too while no talk is on ([load], [play],
 * [playTone]): other apps then pause only while a reply plays.
 *
 * A Bluetooth speaker, a car's own Bluetooth among them, is heard by the phone's microphone as a
 * car under Android Auto is, and Android tells no speaker from a headset. The user is asked which
 * a device is, once ([DeviceKinds]). On one they called a speaker, unless the whole talk is a
 * call: replies stay media audio, a voice cannot interrupt one, and the two rules for music above
 * hold. Nothing goes over a call link there.
 */
internal class TalkEngine(private val context: Context, private val emit: (Map<String, Any?>) -> Unit) : Segmenter.Listener {
  private companion object {
    const val SAMPLE_RATE = SileroVad.SAMPLE_RATE
    const val FRAME = SileroVad.FRAME_SAMPLES
    const val LEVEL_EVERY_FRAMES = 8
    const val WATCHDOG_EVERY_FRAMES = 31
    const val MUTED_POLL_MS = 50L
    const val PLAYBACK_TICK_MS = 250L
    /** Android 11 and older: with one of these plugged in, call audio goes to it unless the speaker is forced. */
    val LEGACY_HEADSETS = setOf(AudioDeviceInfo.TYPE_WIRED_HEADSET, AudioDeviceInfo.TYPE_WIRED_HEADPHONES, AudioDeviceInfo.TYPE_USB_HEADSET)
    /** With none of these connected, replies and music come out of the phone's own speaker. */
    val EXTERNAL_OUTPUTS =
      setOf(
        AudioDeviceInfo.TYPE_WIRED_HEADSET,
        AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
        AudioDeviceInfo.TYPE_LINE_ANALOG,
        AudioDeviceInfo.TYPE_AUX_LINE,
        AudioDeviceInfo.TYPE_USB_HEADSET,
        AudioDeviceInfo.TYPE_USB_DEVICE,
        AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
        AudioDeviceInfo.TYPE_BLUETOOTH_SCO,
        AudioDeviceInfo.TYPE_BLE_HEADSET,
        AudioDeviceInfo.TYPE_BLE_SPEAKER,
        AudioDeviceInfo.TYPE_HEARING_AID,
      )
    /** In a car, other apps stay paused this long after the user's last word: a second sentence usually follows within it. */
    const val MUSIC_BACK_AFTER_SPEECH_MS = 3_000L
    /** And this long after a reply ends, or in a car after a sound that turned out not to be speech. */
    const val MUSIC_BACK_AFTER_REPLY_MS = 700L
    /**
     * Over a car's music a sound is the user's at this level or more, and this much over the music.
     * One car and one phone were measured: the music reached -18 dB and the user spoke at -13 to
     * -17 dB, so the margins are a few dB.
     */
    const val CAR_MUSIC_FLOOR_DB = -20.0
    const val CAR_MUSIC_OVER_DB = 12.0
    /** In a car a reply goes on sounding about 0.6 s after its player stops. */
    const val CAR_POST_REPLY_GUARD_MS = 900
    /** Music goes on sounding in a car about a second after it is asked to pause. */
    const val MUSIC_TAIL_MS = 1_500L
    /** A car's call link comes up in about a second. Past this a reply plays without it. */
    const val LINK_LIMIT_MS = 3_000L
    const val LINK_POLL_MS = 40L
    /** The microphone is opened again on the link before the reply starts. */
    const val LINK_MIC_SETTLE_MS = 200L
    /**
     * The link stays this long after a reply: for a reply that follows at once, and past the guard
     * after it ([CAR_POST_REPLY_GUARD_MS]), so that a prompt answer opens its utterance, and keeps
     * the link, before the microphone would move back under it.
     */
    const val LINK_LINGER_MS = 1_500L
    const val MIC_CHECK_EVERY_FRAMES = 8
    /** A frame the detector scores under this is not speech, whatever the threshold setting: it is the surroundings. */
    const val NOT_SPEECH = 0.35f
    /** The longest tone is 170 ms, and a Bluetooth output sounds it some 200 ms late. */
    const val TONE_HEARD_MS = 500L
    val CALL_LINK_TYPES = setOf(AudioDeviceInfo.TYPE_BLUETOOTH_SCO, AudioDeviceInfo.TYPE_BLE_HEADSET)
    /** Bluetooth outputs. Of the first three nothing says whether one is a headset or a speaker: the user does. */
    val BLUETOOTH_OUTPUTS =
      setOf(
        AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
        AudioDeviceInfo.TYPE_BLUETOOTH_SCO,
        AudioDeviceInfo.TYPE_BLE_HEADSET,
        AudioDeviceInfo.TYPE_BLE_SPEAKER,
        AudioDeviceInfo.TYPE_HEARING_AID,
      )
    const val NO_BLUETOOTH = "none"
    const val UNKNOWN_BLUETOOTH = "unknown"
  }

  private val audioManager = context.getSystemService(AudioManager::class.java)
  private val lock = Any()

  @Volatile private var path = AudioPath()
  @Volatile private var detection = Detection()
  @Volatile private var running = false
  @Volatile private var muted = false
  /** The screen is in front: the microphone level is worth reporting. */
  @Volatile var levels = true
  private var capture: Thread? = null
  /** The capture thread that may run: each has its own, so one that outlived its stop can never pick up again. */
  @Volatile private var captureToken: Any? = null
  private val segmenter = Segmenter(this)
  private var vad: SileroVad? = null
  /** Counts utterances, so their events can be told apart when they reach JavaScript out of order. */
  private var utterance = 0
  /** Bumped by [stop]: a clip still being encoded then was said to a listener that has gone. */
  @Volatile private var epoch = 0

  // Reply player. Touched on `playerThread` only; the three @Volatile fields are what the capture thread reads.
  private val playerThread = HandlerThread("talk-player").apply { start() }
  private val playerHandler = Handler(playerThread.looper)
  private var player: MediaPlayer? = null
  private var playerSource: String? = null
  private var sourceSetter: ((MediaPlayer) -> Unit)? = null
  /** Where a player that was let go mid-reply goes on from when it is made again. */
  private var resumeAt = 0
  /** Paused because something else took the phone's audio for a moment: it goes on when the audio comes back. */
  private var pausedForFocus = false
  /** Paused because the user spoke over it. JavaScript resumes or drops it once it knows what was said. */
  private var pausedForSpeech = false
  private var rate = 1f
  @Volatile private var playing = false
  @Volatile private var playStartedAt = 0L
  @Volatile private var playEndedAt = 0L

  /** Media goes to a car (Android Auto's capture path). */
  @Volatile private var carRoute = false
  /** The Bluetooth device media plays on, as last looked at, and what it is: none, a headset, a speaker, or unknown until the user says. */
  @Volatile private var bluetoothDevice: AudioDeviceInfo? = null
  @Volatile private var bluetooth = NO_BLUETOOTH
  /** Media plays on a Bluetooth speaker (a car's own too) and the talk is not a call. */
  @Volatile private var speakerRoute = false
  /** The reply comes out of speakers that the phone's own microphone hears as loud as the user. */
  private val loud: Boolean
    get() = carRoute || speakerRoute
  private val deviceKinds = DeviceKinds(context)
  /** Answers for devices that give no name, by the id Android gave this connection: asked again when one next connects. */
  private val unnamedKinds = java.util.concurrent.ConcurrentHashMap<Int, String>()
  /** The open microphone is a Bluetooth call link's, not the phone's own. */
  @Volatile private var micOnCall = false
  /** In a car with a Bluetooth call device: the link is opened for each reply. */
  @Volatile private var perExchange = false
  /** The link was asked for; [linkUp] once Android says it is the call device. */
  @Volatile private var linkRaised = false
  @Volatile private var linkUp = false
  /** A reply waits for the link. Player thread, and `start` under the lock. */
  @Volatile private var startPending = false
  private var linkDevice: AudioDeviceInfo? = null
  private var linkDeadline = 0L
  private var linkIdleSince = 0L
  /** The link did not come up for this reply: it plays without it. */
  private var linkGaveUp = false
  /** The player was made while the link was up, so it speaks as a call. */
  private var playerOnLink = false
  /** The capture thread opens the microphone again: the call link came up or went. */
  @Volatile private var reopenMic = false
  // Capture thread only: a car's music, and whatever sounds around the user.
  private val carMusic = LoudnessScreen()
  private val surroundings = LoudnessScreen()
  /** The utterance being heard: its last quarter second as it opened, and the surroundings' level then. */
  private var utteranceOpenDb = LoudnessScreen.SILENT_DB
  private var utteranceBackgroundDb = Double.NaN
  /** A tone of this app's may be sounding until then. */
  @Volatile private var toneUntil = 0L
  @Volatile private var musicPausedAt = 0L
  /** Outside a talk: the request that pauses other apps while a reply of voice mode's plays. Player thread. */
  private var soloFocus: AudioFocusRequest? = null

  private val encoder: ExecutorService = Executors.newSingleThreadExecutor()

  // What the session did to the phone, for the status event and for putting it back.
  @Volatile private var sessionApplied = false
  // Other apps' audio. The requests and `music` are written under `lock`. The capture thread and the
  // status event read `music` and move `musicBackAt` without it: they must never wait for a stop that
  // is itself waiting for the capture thread to end.
  private var pauseFocus: AudioFocusRequest? = null
  private var quietFocus: AudioFocusRequest? = null
  @Volatile private var music = Music.PLAYING
  @Volatile private var musicBackAt = 0L
  @Volatile private var hearing = false
  @Volatile private var phoneSpeaker = true
  /** Another app was playing when last looked, while this one was not holding it paused. */
  @Volatile private var otherAudio = false
  /**
   * Something else has the phone's audio for now (a phone call, as a rule) and the pause request
   * waits behind it: Android kept it in its queue when it was made, or took the audio from it since.
   */
  @Volatile private var pauseWaits = false
  @Volatile private var error: String? = null
  private var echoCanceler: AcousticEchoCanceler? = null
  private var noiseSuppressor: NoiseSuppressor? = null
  private var autoGain: AutomaticGainControl? = null
  @Volatile private var inputDevice = ""
  /** The audio mode the last status event said. Android applies a mode a moment after it is set. */
  @Volatile private var reportedMode = AudioManager.MODE_INVALID

  private val deviceCallback =
    object : AudioDeviceCallback() {
      override fun onAudioDevicesAdded(addedDevices: Array<out AudioDeviceInfo>?) = devicesChanged()

      override fun onAudioDevicesRemoved(removedDevices: Array<out AudioDeviceInfo>?) = devicesChanged()
    }

  // ---- session -----------------------------------------------------------------

  fun start(path: AudioPath, detection: Detection) {
    var waiting = false
    synchronized(lock) {
      // A reply that waits for the call link is not forgotten by the restart.
      waiting = startPending
      stopLocked()
      this.path = path
      this.detection = detection
      error = null
      applySession()
      running = true
      val token = Any()
      captureToken = token
      capture = Thread({ captureLoop(token) }, "talk-capture").also { it.start() }
    }
    // A reply already loaded or playing moves to the session's audio path and goes on.
    playerHandler.post {
      if (suspendPlayer(report = false) || waiting) startNow()
      syncMusic()
    }
  }

  /** Detection settings apply to the next frame. A changed audio path restarts the session. */
  fun update(path: AudioPath, detection: Detection) {
    synchronized(lock) {
      this.detection = detection
      if (!running) {
        this.path = path
        return
      }
      if (path == this.path) return
    }
    start(path, detection)
  }

  /**
   * Closes the microphone and gives the phone's audio back. A reply is paused and keeps its place:
   * played again, it goes on from there, on whatever audio path the phone is on then.
   */
  fun stop() {
    epoch += 1
    synchronized(lock) { stopLocked() }
    playerHandler.post {
      suspendPlayer(report = true)
      // A reply that was being started as the session stopped may have raised the link behind it.
      lowerLink(report = false)
      syncMusic()
    }
    emitStatus()
  }

  /** The microphone closes until it is unmuted; the talk, and a reply being read, go on. */
  fun setMuted(muted: Boolean) {
    this.muted = muted
    // Nothing is listening: music on the phone's speaker need not stay quiet.
    playerHandler.post(musicSync)
  }

  fun destroy() {
    stop()
    playerHandler.post {
      releasePlayer()
      holdSolo(false)
    }
    playerThread.quitSafely()
    encoder.shutdown()
    vad?.close()
    vad = null
  }

  private fun stopLocked() {
    running = false
    captureToken = null
    capture?.let { thread ->
      thread.join(1_500)
      if (thread.isAlive) thread.interrupt()
    }
    capture = null
    if (sessionApplied) restoreSession()
  }

  private fun applySession() {
    sessionApplied = true
    carRoute = onCarRoute()
    perExchange = wantsLink(carRoute) && callLinkDevice() != null
    bluetoothDevice = if (carRoute) null else bluetoothOutput()
    bluetooth = kindOf(bluetoothDevice)
    speakerRoute = bluetooth == DeviceKinds.SPEAKER && !path.call
    micOnCall = false
    resetLink()
    audioManager.mode = if (path.call) AudioManager.MODE_IN_COMMUNICATION else AudioManager.MODE_NORMAL
    runCatching { applyRoute() }
    audioManager.registerAudioDeviceCallback(deviceCallback, playerHandler)
    phoneSpeaker = onPhoneSpeaker()
    otherAudio = audioManager.isMusicActive && !playing
    pauseFocus = focusRequest(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT, ::onPauseFocusChange, waits = true)
    quietFocus = focusRequest(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK, ::onQuietFocusChange)
    music = Music.PLAYING
    musicBackAt = 0
    hearing = false
    pauseWaits = false
  }

  private fun restoreSession() {
    sessionApplied = false
    resetLink()
    bluetoothDevice = null
    bluetooth = NO_BLUETOOTH
    speakerRoute = false
    audioManager.unregisterAudioDeviceCallback(deviceCallback)
    playerHandler.removeCallbacks(musicSync)
    pauseFocus?.let(audioManager::abandonAudioFocusRequest)
    pauseFocus = null
    quietFocus?.let(audioManager::abandonAudioFocusRequest)
    quietFocus = null
    music = Music.PLAYING
    hearing = false
    pauseWaits = false
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) audioManager.clearCommunicationDevice() else legacySpeakerphone(false)
    // Normal withdraws this app's request and nothing else: a phone call that began meanwhile keeps its own mode.
    audioManager.mode = AudioManager.MODE_NORMAL
  }

  /** Phone-call audio only: a headset when there is one, else the speaker. Otherwise replies follow the media route. */
  private fun applyRoute() {
    if (perExchange) {
      // The call link, only while a reply needs it.
      val link = linkDevice
      if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
      if (!linkRaised || link == null) audioManager.clearCommunicationDevice()
      else if (audioManager.communicationDevice?.id != link.id) audioManager.setCommunicationDevice(link)
      return
    }
    if (!path.call) {
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) audioManager.clearCommunicationDevice()
      return
    }
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) {
      // The speaker is forced unless a wired headset is in. Bluetooth call audio is not set up on these versions.
      legacySpeakerphone(audioManager.getDevices(AudioManager.GET_DEVICES_OUTPUTS).none { it.type in LEGACY_HEADSETS })
      return
    }
    val devices = audioManager.availableCommunicationDevices
    fun first(vararg types: Int) = devices.firstOrNull { it.type in types }
    val pick =
      first(AudioDeviceInfo.TYPE_BLUETOOTH_SCO, AudioDeviceInfo.TYPE_BLE_HEADSET)
        ?: first(AudioDeviceInfo.TYPE_WIRED_HEADSET, AudioDeviceInfo.TYPE_USB_HEADSET, AudioDeviceInfo.TYPE_WIRED_HEADPHONES)
        ?: first(AudioDeviceInfo.TYPE_BUILTIN_SPEAKER)
    if (pick != null && audioManager.communicationDevice?.id != pick.id) audioManager.setCommunicationDevice(pick)
  }

  /** Android 11 and older have no communication-device API; the speakerphone switch is all there is. */
  @Suppress("DEPRECATION")
  private fun legacySpeakerphone(on: Boolean) {
    audioManager.isSpeakerphoneOn = on
  }

  /** Player thread. */
  private fun devicesChanged() {
    var resume = false
    // Under the lock: a session being put back must not have its route applied again behind it.
    synchronized(lock) {
      if (!sessionApplied) return
      phoneSpeaker = onPhoneSpeaker()
      val calls = routesAreCalls()
      val car = if (calls) carRoute else onCarRoute()
      val exchange = wantsLink(car) && callLinkDevice() != null
      // Asked again of the device already seen too: the user may have said what it is, or had it forgotten.
      if (!calls) bluetoothDevice = if (car) null else bluetoothOutput()
      bluetooth = kindOf(bluetoothDevice)
      speakerRoute = bluetooth == DeviceKinds.SPEAKER && !path.call
      if (car != carRoute || exchange != perExchange) {
        // What replies play as has changed: the player and the requests are made again for it.
        resume = suspendPlayer(report = false)
        lowerLink(report = false)
        pauseFocus?.let(audioManager::abandonAudioFocusRequest)
        quietFocus?.let(audioManager::abandonAudioFocusRequest)
        carRoute = car
        perExchange = exchange
        pauseFocus = focusRequest(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT, ::onPauseFocusChange, waits = true)
        quietFocus = focusRequest(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK, ::onQuietFocusChange)
        music = Music.PLAYING
        pauseWaits = false
        audioManager.mode = if (path.call) AudioManager.MODE_IN_COMMUNICATION else AudioManager.MODE_NORMAL
      }
      runCatching { applyRoute() }
    }
    if (resume) startNow()
    // Headphones went in or came out: music is quiet between turns only on the phone's own speaker.
    syncMusic()
    emitStatus()
  }

  private fun onPhoneSpeaker(): Boolean = audioManager.getDevices(AudioManager.GET_DEVICES_OUTPUTS).none { it.type in EXTERNAL_OUTPUTS }

  /**
   * Media would come out of a car: Android Auto takes it through a capture path of its own. (A
   * screen recording with sound makes one too; that is not told apart here.)
   */
  private fun onCarRoute(): Boolean {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return false
    val media = AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).setContentType(AudioAttributes.CONTENT_TYPE_SPEECH).build()
    return runCatching { audioManager.getAudioDevicesForAttributes(media).any { it.type == AudioDeviceInfo.TYPE_REMOTE_SUBMIX } }.getOrDefault(false)
  }

  /**
   * The Bluetooth device media plays on, if it plays on one. Android 13 and later can be asked. On
   * older phones nothing says which connected output media goes to, nor finds a car: no device is
   * asked about there, and each is as a headset.
   */
  private fun bluetoothOutput(): AudioDeviceInfo? {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return null
    val media = AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).setContentType(AudioAttributes.CONTENT_TYPE_SPEECH).build()
    return runCatching { audioManager.getAudioDevicesForAttributes(media).firstOrNull { it.type in BLUETOOTH_OUTPUTS } }.getOrNull()
  }

  /** A device's name, to remember it by. Null when Android gives none of its own (it then gives the phone's). */
  private fun nameOf(device: AudioDeviceInfo): String? =
    device.productName?.toString()?.trim()?.takeUnless { it.isEmpty() || it == Build.MODEL }

  private fun kindOf(device: AudioDeviceInfo?): String =
    when (device?.type) {
      null -> NO_BLUETOOTH
      AudioDeviceInfo.TYPE_BLE_SPEAKER -> DeviceKinds.SPEAKER
      AudioDeviceInfo.TYPE_HEARING_AID -> DeviceKinds.HEADSET
      else -> nameOf(device)?.let(deviceKinds::kind) ?: unnamedKinds[device.id] ?: UNKNOWN_BLUETOOTH
    }

  /** The user said what the Bluetooth device media plays on is. Kept for the next talks when the device has a name. */
  fun setDeviceKind(kind: String) {
    if (kind != DeviceKinds.HEADSET && kind != DeviceKinds.SPEAKER) return
    playerHandler.post {
      synchronized(lock) {
        val device = bluetoothDevice ?: return@post
        if (bluetooth != UNKNOWN_BLUETOOTH) return@post
        val name = nameOf(device)
        if (name != null) deviceKinds.set(name, kind) else unnamedKinds[device.id] = kind
      }
      devicesChanged()
    }
  }

  /** Every answer is forgotten: each Bluetooth device is asked about again. */
  fun forgetDevices() {
    deviceKinds.clear()
    unnamedKinds.clear()
    playerHandler.post { devicesChanged() }
  }

  /**
   * The phone's routes are a call's and say nothing of a car, which is not looked for then: the
   * link is up, or the whole talk is a call and a Bluetooth call device has the microphone.
   */
  private fun routesAreCalls(): Boolean = linkRaised || (path.call && micOnCall)

  /** Media goes to a car now, talk or no talk. */
  fun inCar(): Boolean = onCarRoute()

  /** The Bluetooth call device a reply's call link would use, if one is connected. */
  private fun callLinkDevice(): AudioDeviceInfo? {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return null
    val devices = runCatching { audioManager.availableCommunicationDevices }.getOrDefault(emptyList())
    return devices.firstOrNull { it.type in CALL_LINK_TYPES }
  }

  /**
   * In a car, replies go over its Bluetooth call link, one reply at a time, when there is one.
   * Not with phone-call audio: the whole talk is a call then, and the link stays up for it.
   */
  private fun wantsLink(car: Boolean): Boolean = car && !path.call

  private fun replyUsage(): Int =
    when {
      // Outside a session the phone is in its normal mode, where call-usage audio would go to the earpiece.
      !sessionApplied -> if (onCarRoute()) AudioAttributes.USAGE_ASSISTANT else AudioAttributes.USAGE_MEDIA
      linkUp || path.call -> AudioAttributes.USAGE_VOICE_COMMUNICATION
      carRoute -> AudioAttributes.USAGE_ASSISTANT
      else -> AudioAttributes.USAGE_MEDIA
    }

  private fun playbackAttributes(): AudioAttributes =
    AudioAttributes.Builder().setUsage(replyUsage()).setContentType(AudioAttributes.CONTENT_TYPE_SPEECH).build()

  // ---- the call link, one reply at a time (player thread) -------------------------------

  private fun resetLink() {
    playerHandler.removeCallbacks(linkPoll)
    playerHandler.removeCallbacks(linkStart)
    playerHandler.removeCallbacks(linkSync)
    linkRaised = false
    linkUp = false
    startPending = false
    linkDevice = null
    linkIdleSince = 0
    linkGaveUp = false
  }

  /** A reply that waits for the link no longer does. True when one was waiting. */
  private fun cancelPendingStart(): Boolean {
    val pending = startPending
    startPending = false
    playerHandler.removeCallbacks(linkPoll)
    playerHandler.removeCallbacks(linkStart)
    return pending
  }

  /** Opens the call link for the reply about to play. It starts from [linkStart], or without the link after [LINK_LIMIT_MS]. */
  private fun raiseLink() {
    if (startPending) return
    val device = callLinkDevice()
    if (device == null) {
      linkGaveUp = true
      startNow()
      return
    }
    // Other apps pause now: the link takes about a second.
    syncMusic(aboutToPlay = true)
    if (waitsForCall()) return
    startPending = true
    linkIdleSince = 0
    playerHandler.removeCallbacks(linkSync)
    linkDevice = device
    linkRaised = true
    linkDeadline = SystemClock.elapsedRealtime() + LINK_LIMIT_MS
    audioManager.mode = AudioManager.MODE_IN_COMMUNICATION
    runCatching { applyRoute() }
    emitStatus()
    playerHandler.postDelayed(linkPoll, LINK_POLL_MS)
  }

  private val linkPoll =
    object : Runnable {
      override fun run() {
        if (!startPending || !linkRaised) return
        val now = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) audioManager.communicationDevice else null
        if (now != null && now.id == linkDevice?.id) {
          // The user began to speak meanwhile: the microphone does not move under them.
          if (segmenter.inSpeech) {
            playerHandler.postDelayed(this, 100)
            return
          }
          synchronized(lock) {
            // A session stopped or started again meanwhile has let the link go.
            if (!startPending || !linkRaised) return
            linkUp = true
            // The microphone moves to the link before the reply starts.
            reopenMic = true
          }
          emitStatus()
          playerHandler.postDelayed(linkStart, LINK_MIC_SETTLE_MS)
          return
        }
        if (SystemClock.elapsedRealtime() >= linkDeadline) {
          linkGaveUp = true
          lowerLink(report = true)
          // Without the link, and still never over the user.
          playerHandler.post(linkStart)
          return
        }
        playerHandler.postDelayed(this, LINK_POLL_MS)
      }
    }

  private val linkStart =
    object : Runnable {
      override fun run() {
        if (!startPending) return
        // Never over the user: they began to speak while the link came up.
        if (segmenter.inSpeech) {
          playerHandler.postDelayed(this, 200)
          return
        }
        startPending = false
        startNow()
      }
    }

  private val linkSync = Runnable { syncLink(false) }

  /** Closes the link once no reply needs it, a moment after the last one. */
  private fun syncLink(aboutToPlay: Boolean) {
    if (!linkRaised) return
    // Nor while the user is speaking: the microphone would move under them.
    if (playing || aboutToPlay || startPending || pausedForSpeech || pausedForFocus || hearing) {
      linkIdleSince = 0
      playerHandler.removeCallbacks(linkSync)
      return
    }
    val now = SystemClock.elapsedRealtime()
    if (linkIdleSince == 0L) {
      linkIdleSince = now
      playerHandler.removeCallbacks(linkSync)
      playerHandler.postDelayed(linkSync, LINK_LINGER_MS)
      return
    }
    val idleMs = now - linkIdleSince
    if (idleMs < LINK_LINGER_MS) {
      playerHandler.removeCallbacks(linkSync)
      playerHandler.postDelayed(linkSync, LINK_LINGER_MS - idleMs)
      return
    }
    lowerLink(report = true)
  }

  private fun lowerLink(report: Boolean) {
    if (!linkRaised) return
    playerHandler.removeCallbacks(linkPoll)
    playerHandler.removeCallbacks(linkStart)
    playerHandler.removeCallbacks(linkSync)
    linkRaised = false
    linkUp = false
    linkIdleSince = 0
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) runCatching { audioManager.clearCommunicationDevice() }
    audioManager.mode = AudioManager.MODE_NORMAL
    // Back to the phone's own microphone.
    reopenMic = true
    if (report) emitStatus()
  }

  /** [waits]: during a phone call Android keeps the request and grants it when the call ends, where it would refuse it. */
  private fun focusRequest(gain: Int, onChange: (Int) -> Unit, waits: Boolean = false): AudioFocusRequest {
    // Asked as a call whenever a talk's replies are a call's, with the link up or not yet.
    val usage = if (sessionApplied && (path.call || perExchange)) AudioAttributes.USAGE_VOICE_COMMUNICATION else replyUsage()
    val attributes = AudioAttributes.Builder().setUsage(usage).setContentType(AudioAttributes.CONTENT_TYPE_SPEECH).build()
    return AudioFocusRequest.Builder(gain)
      .setAudioAttributes(attributes)
      .setAcceptsDelayedFocusGain(waits)
      .setOnAudioFocusChangeListener(onChange, playerHandler)
      .build()
  }

  // ---- other apps' audio (player thread) ---------------------------------------------

  private val musicSync = Runnable { syncMusic() }

  /**
   * Asks other apps for what this moment needs: paused while either side talks (and a little after),
   * quiet between turns on the phone's own speaker, left alone otherwise. With phone-call audio
   * they are paused for the whole talk: between turns they would play through the call. One the
   * user starts then is paused again. `aboutToPlay`: a reply starts right after this returns.
   */
  private fun syncMusic(aboutToPlay: Boolean = false) {
    syncLink(aboutToPlay)
    var changed = false
    synchronized(lock) {
      playerHandler.removeCallbacks(musicSync)
      // No talk is on: this is voice mode's reply, and other apps pause for as long as it plays.
      holdSolo(!sessionApplied && (playing || aboutToPlay || pausedForFocus))
      if (!sessionApplied) return
      val now = SystemClock.elapsedRealtime()
      val talking = hearing || playing || aboutToPlay || startPending || pausedForSpeech || pausedForFocus
      val want =
        when {
          talking || now < musicBackAt || path.call -> Music.PAUSED
          phoneSpeaker && !carRoute && !muted -> Music.QUIET
          else -> Music.PLAYING
        }
      if (!talking && now < musicBackAt) playerHandler.postDelayed(musicSync, musicBackAt - now)
      if (want == music) return
      // Looked at before it is paused: afterwards nothing says whether anything was playing.
      if (music != Music.PAUSED) otherAudio = audioManager.isMusicActive && !playing
      val pause = pauseFocus ?: return
      val quiet = quietFocus ?: return
      when (want) {
        Music.PAUSED -> {
          musicPausedAt = now
          // Taken before the quiet request goes, so the music never comes up to full volume between the two.
          pauseWaits = audioManager.requestAudioFocus(pause) == AudioManager.AUDIOFOCUS_REQUEST_DELAYED
          audioManager.abandonAudioFocusRequest(quiet)
        }
        Music.QUIET -> {
          // Given back first: Android tells a paused app to come back only when the request above it goes.
          audioManager.abandonAudioFocusRequest(pause)
          pauseWaits = false
          audioManager.requestAudioFocus(quiet)
        }
        Music.PLAYING -> {
          audioManager.abandonAudioFocusRequest(pause)
          audioManager.abandonAudioFocusRequest(quiet)
          pauseWaits = false
        }
      }
      music = want
      changed = true
    }
    if (changed) emitStatus()
  }

  /**
   * Player thread. A request another app took for good is let go too, and the next reply asks
   * again. One that Android refuses (a phone call is on) is not kept: [startNow] does not play then.
   */
  private fun holdSolo(wanted: Boolean) {
    val held = soloFocus
    if (wanted == (held != null)) return
    if (held != null) {
      audioManager.abandonAudioFocusRequest(held)
      soloFocus = null
      return
    }
    val request = focusRequest(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT, ::onPauseFocusChange)
    if (audioManager.requestAudioFocus(request) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED) soloFocus = request
  }

  /** Other apps come back this long from now, unless someone is talking then. */
  private fun musicBackIn(delayMs: Long) {
    musicBackAt = max(musicBackAt, SystemClock.elapsedRealtime() + delayMs)
    playerHandler.post(musicSync)
  }

  private fun onPauseFocusChange(change: Int) {
    if (change == AudioManager.AUDIOFOCUS_GAIN) {
      pauseWaits = false
      // The call or the navigation prompt is over. Not over the user, if they began to speak meanwhile.
      if (pausedForFocus && !segmenter.inSpeech) startNow()
      pausedForFocus = false
    } else {
      val comesBack = change != AudioManager.AUDIOFOCUS_LOSS
      // Something else has the phone's audio (a call, a navigation prompt): a reply does not talk over it.
      // Nor does one start before it is over, when it is a call or another sound that takes the audio whole.
      if (change == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT) pauseWaits = true
      if (playing) {
        pauseNow("paused")
        pausedForFocus = comesBack
      } else if (startPending) {
        // Still waiting for the call link: it waits for the other sound too, or is given up with it.
        cancelPendingStart()
        pausedForFocus = comesBack
        if (!comesBack) emitPlayback("paused")
      }
      // Gone for good (the user started something else): the request is no longer held. It is not
      // taken straight back for the moments after a reply; the next turn asks again.
      if (!comesBack) {
        // A reply that was waiting for a moment's loss to end waits no longer.
        pausedForFocus = false
        pauseWaits = false
        synchronized(lock) {
          if (music == Music.PAUSED) music = Music.PLAYING
          musicBackAt = 0
        }
      }
    }
    syncMusic()
    emitStatus()
  }

  private fun onQuietFocusChange(change: Int) {
    // Its own pause request taking over is not a loss. Another app taking it for good is: the next turn asks again.
    if (change == AudioManager.AUDIOFOCUS_LOSS) synchronized(lock) { if (music == Music.QUIET) music = Music.PLAYING }
  }

  // ---- microphone ----------------------------------------------------------------

  private fun captureLoop(token: Any) {
    Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
    fun live() = captureToken === token
    var opened: AudioRecord? = null
    fun openRecord(): AudioRecord {
      // The source Android cancels the phone's own output from, in a call or out of one.
      val source = MediaRecorder.AudioSource.VOICE_COMMUNICATION
      val minimum = AudioRecord.getMinBufferSize(SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
      @Suppress("MissingPermission")
      val next = AudioRecord(source, SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, max(minimum, FRAME * 2 * 8))
      opened = next
      if (next.state != AudioRecord.STATE_INITIALIZED) {
        throw IllegalStateException("The microphone could not be opened. Is the microphone permission granted, or is another app using it?")
      }
      attachEffects(next.audioSessionId)
      next.startRecording()
      if (next.recordingState != AudioRecord.RECORDSTATE_RECORDING) throw IllegalStateException("The microphone did not start.")
      inputDevice = deviceLabel(next.routedDevice)
      micOnCall = (next.routedDevice?.type ?: -1) in CALL_LINK_TYPES
      return next
    }
    try {
      reopenMic = false
      var record = openRecord()
      val detector = vad ?: SileroVad(context).also { vad = it }
      detector.reset()
      segmenter.reset()
      carMusic.reset()
      surroundings.reset()
      emitStatus()

      val frame = ShortArray(FRAME)
      var frames = 0L
      var closed = false
      while (live()) {
        if (muted) {
          // Muted is off for real: Android's microphone sign goes too.
          if (!closed) {
            record.stop()
            segmenter.reset()
            closed = true
          }
          Thread.sleep(MUTED_POLL_MS)
          frames += 1
          if (frames % (1000 / MUTED_POLL_MS) == 0L) watchdog(record)
          continue
        }
        if (closed) {
          record.startRecording()
          if (record.recordingState != AudioRecord.RECORDSTATE_RECORDING) throw IllegalStateException("The microphone did not start.")
          detector.reset()
          closed = false
        }
        if (reopenMic) {
          // The call link came up or went: the stream is opened again, on the microphone of now.
          reopenMic = false
          releaseEffects()
          runCatching { record.stop() }
          record.release()
          opened = null
          record = openRecord()
          // Another microphone hears the same room at another level.
          surroundings.reset()
          // Onto the link, a sound that began on the phone's microphone does not carry over: it may
          // be the music's tail. Back from it, one does: it is the user answering the reply, held
          // back so far by the guard after it, and its first words are theirs.
          if (linkUp && !segmenter.inSpeech) {
            segmenter.reset()
            detector.reset()
          }
          emitStatus()
        }
        var filled = 0
        while (filled < FRAME && live()) {
          val read = record.read(frame, filled, FRAME - filled)
          if (read < 0) throw IllegalStateException("The microphone stopped (error $read).")
          filled += read
        }
        if (!live()) break
        frames += 1
        val probability = detector.process(frame)
        if ((loud || perExchange || path.call) && frames % MIC_CHECK_EVERY_FRAMES == 0L) {
          val onCall = (record.routedDevice?.type ?: -1) in CALL_LINK_TYPES
          if (onCall != micOnCall) {
            micOnCall = onCall
            emitStatus()
          }
        }
        var squares = 0.0
        for (sample in frame) squares += sample.toDouble() * sample
        val power = squares / frame.size
        carMusic.hear(power)
        surroundings.hear(power)
        // In a car or by a speaker, on the phone's own microphone, the speakers are as loud as the
        // user: a voice cannot be told from a reply, and a reply's echo is still heard after it stops.
        val carEcho = loud && !micOnCall
        val config = detection
        val rules =
          when {
            carEcho -> config.copy(bargeGuardMs = Int.MAX_VALUE, postPlaybackGuardMs = max(config.postPlaybackGuardMs, CAR_POST_REPLY_GUARD_MS))
            carRoute -> config.copy(postPlaybackGuardMs = max(config.postPlaybackGuardMs, CAR_POST_REPLY_GUARD_MS))
            else -> config
          }
        val overMusic = carEcho && musicHeard()
        val sound = segmenter.running || segmenter.inSpeech
        val underMusic = carMusic.tooQuiet(sound, CAR_MUSIC_FLOOR_DB, CAR_MUSIC_OVER_DB)
        // Asked on every frame, whatever the setting: it also keeps the background level the log reports.
        val underSurroundings = surroundings.tooQuiet(sound, LoudnessScreen.SILENT_DB, rules.overDb.toDouble())
        val view = playbackView(screened = overMusic && underMusic, turnedAway = rules.overDb > 0 && underSurroundings)
        segmenter.process(frame, probability, power, view, rules)
        if (segmenter.inSpeech) {
          carMusic.opened()
        } else if (!view.playing) {
          // Not while a reply plays: what the microphone hears of it is not the surroundings.
          if (overMusic) carMusic.background(power, inSound = segmenter.running)
          // Nor this app's own sounds, a reply's echo just after it or a tone. And nothing speech-like:
          // the user's own false start would raise what their next words are held against.
          val own = view.sinceEndMs < rules.postPlaybackGuardMs || SystemClock.elapsedRealtime() < toneUntil
          if (probability < NOT_SPEECH && !own) surroundings.background(power, inSound = false)
        }
        if (levels && frames % LEVEL_EVERY_FRAMES == 0L) emit(mapOf("type" to "level", "probability" to probability.toDouble()))
        if (frames % WATCHDOG_EVERY_FRAMES == 0L) watchdog(record)
      }
    } catch (failure: Throwable) {
      if (live()) {
        error = failure.message ?: failure.javaClass.simpleName
        captureToken = null
        running = false
        // A microphone that failed must not leave the phone in call mode or other apps paused.
        // A reply goes on, on the phone's ordinary audio path.
        playerHandler.post {
          var resume = false
          synchronized(lock) {
            if (captureToken == null && sessionApplied) {
              resume = suspendPlayer(report = false)
              restoreSession()
            }
          }
          if (resume) startNow()
          emitStatus()
        }
      }
    } finally {
      releaseEffects()
      opened?.let {
        runCatching { it.stop() }
        it.release()
      }
      // Not when a later session has started: the detector and the segmenter are its by now.
      val current = captureToken
      if (current == null || current === token) {
        segmenter.reset()
        emitStatus()
      }
    }
  }

  /** Something else (another audio library, the system after a quiet spell) may put the phone back in normal mode. */
  private fun watchdog(record: AudioRecord) {
    var changed = false
    val mode = audioManager.mode
    // MODE_CALL_SCREENING is 4, from Android 11.
    if (mode == AudioManager.MODE_IN_CALL || mode == AudioManager.MODE_RINGTONE || mode == 4) {
      // A phone call has the phone. It is not fought for the audio mode, and a reply does not talk over it.
      if (playing) playerHandler.post { pauseNow("paused") }
    } else if ((path.call || linkRaised) && mode != AudioManager.MODE_IN_COMMUNICATION) {
      audioManager.mode = AudioManager.MODE_IN_COMMUNICATION
      runCatching { applyRoute() }
      changed = true
    }
    if (mode != reportedMode) changed = true
    val device = deviceLabel(record.routedDevice)
    if (device != inputDevice) {
      inputDevice = device
      changed = true
    }
    // The car was connected or went, without a device this app is told about.
    // Or media moved to another Bluetooth device, or off one, with both still connected.
    if (!routesAreCalls()) {
      val car = onCarRoute()
      if (car != carRoute || (if (car) null else bluetoothOutput())?.id != bluetoothDevice?.id) playerHandler.post { devicesChanged() }
    }
    // While this app holds other audio paused, or plays itself, nothing says whether another app would be playing.
    if (!playing && music != Music.PAUSED) {
      val others = audioManager.isMusicActive
      if (others != otherAudio) {
        otherAudio = others
        changed = true
      }
    }
    if (changed) emitStatus()
  }

  private fun attachEffects(session: Int) {
    echoCanceler = if (AcousticEchoCanceler.isAvailable()) runCatching { AcousticEchoCanceler.create(session) }.getOrNull() else null
    echoCanceler?.let { runCatching { it.enabled = true } }
    noiseSuppressor = if (NoiseSuppressor.isAvailable()) runCatching { NoiseSuppressor.create(session) }.getOrNull() else null
    noiseSuppressor?.let { runCatching { it.enabled = true } }
    autoGain = if (AutomaticGainControl.isAvailable()) runCatching { AutomaticGainControl.create(session) }.getOrNull() else null
    // Automatic gain raises the room's noise, and the reply's echo with it, between words.
    autoGain?.let { runCatching { it.enabled = false } }
  }

  private fun releaseEffects() {
    echoCanceler?.release()
    noiseSuppressor?.release()
    autoGain?.release()
    echoCanceler = null
    noiseSuppressor = null
    autoGain = null
  }

  private fun playbackView(screened: Boolean, turnedAway: Boolean): PlaybackView {
    val now = SystemClock.elapsedRealtime()
    val isPlaying = playing
    return PlaybackView(isPlaying, if (isPlaying) now - playStartedAt else 0, if (isPlaying) 0 else now - playEndedAt, screened, turnedAway)
  }

  /**
   * Another app's audio can be heard, as far as can be known: it plays and this app does not hold it
   * paused, or was asked to pause so lately that a car is still sounding it.
   */
  private fun musicHeard(): Boolean = otherAudio && (music != Music.PAUSED || SystemClock.elapsedRealtime() - musicPausedAt < MUSIC_TAIL_MS)

  // ---- utterances (capture thread) ------------------------------------------------

  override fun onSpeechStart(duringPlayback: Boolean) {
    utterance += 1
    hearing = true
    utteranceOpenDb = surroundings.recentDb
    utteranceBackgroundDb = surroundings.backgroundDb
    playerHandler.post(musicSync)
    // Over a reply the tone waits for [onBargeIn]: the reply pauses first.
    if (!duringPlayback) playTone("listen")
    emit(mapOf("type" to "speechStart", "id" to utterance, "duringPlayback" to duringPlayback))
  }

  override fun onBargeIn() {
    // Marked here, on the capture thread, so the very next frame is judged as "not playing".
    val position = SystemClock.elapsedRealtime() - playStartedAt
    playing = false
    playEndedAt = SystemClock.elapsedRealtime()
    playerHandler.post { pauseNow("bargeIn") }
    playTone("listen")
    emit(mapOf("type" to "bargeIn", "afterMs" to position.toDouble()))
  }

  override fun onSpeechEnd(pcm: ShortArray, samples: Int, heard: Heard, duringPlayback: Boolean) {
    val durationMs = samples * 1000L / SAMPLE_RATE
    val id = utterance
    val said = epoch
    val measured = measures(heard)
    hearing = false
    // Other apps come back with the tone, while the host transcribes: both say the utterance closed.
    musicBackIn(if (loud) MUSIC_BACK_AFTER_SPEECH_MS else 0)
    playTone("listen")
    encoder.execute {
      val file = File(context.cacheDir, "talk-${SystemClock.elapsedRealtimeNanos()}.m4a")
      try {
        // The session it was said to was stopped while it waited or was encoded: nobody is to hear it.
        if (said == epoch) ClipWriter.writeM4a(pcm, samples, SAMPLE_RATE, file)
        if (said != epoch) {
          file.delete()
          emit(mapOf("type" to "speechDiscarded", "id" to id, "duringPlayback" to duringPlayback, "dropped" to true) + measured)
          return@execute
        }
        emit(
          mapOf(
            "type" to "speechEnd",
            "id" to id,
            "uri" to Uri.fromFile(file).toString(),
            "durationMs" to durationMs.toDouble(),
            "duringPlayback" to duringPlayback,
          ) + measured,
        )
      } catch (failure: Throwable) {
        file.delete()
        emit(mapOf("type" to "speechFailed", "id" to id, "duringPlayback" to duringPlayback, "message" to (failure.message ?: failure.javaClass.simpleName)))
      }
    }
  }

  override fun onSpeechDiscarded(heard: Heard, duringPlayback: Boolean, dropped: Boolean) {
    hearing = false
    musicBackIn(if (loud) MUSIC_BACK_AFTER_REPLY_MS else 0)
    // Not when a mute, a restart or the talk's end cut it off: the user did that, and the talk's audio path may be gone.
    if (!dropped) playTone("listen")
    emit(mapOf("type" to "speechDiscarded", "id" to utterance, "duringPlayback" to duringPlayback, "dropped" to dropped) + measures(heard))
  }

  /** An utterance's numbers, for the log: how sure the detector was, and how loud it was against what sounded before it. */
  private fun measures(heard: Heard): Map<String, Any?> =
    mapOf(
      "speechMs" to heard.speechMs,
      "peak" to heard.peak.toDouble(),
      "mean" to heard.mean.toDouble(),
      "levelDb" to LoudnessScreen.decibels(heard.power),
      "openDb" to utteranceOpenDb,
      "backgroundDb" to utteranceBackgroundDb.takeUnless { it.isNaN() },
    )

  // ---- reply player ---------------------------------------------------------------

  /** Sets `uri` (a file URI or path) as what plays next, without playing it. */
  fun load(uri: String) = playerHandler.post { setSource(uri) { it.setDataSource(context, Uri.parse(if (uri.startsWith("/")) "file://$uri" else uri)) } }

  fun play() = playerHandler.post { startNow() }

  fun pause() = playerHandler.post { pauseNow("paused") }

  /** Pauses and rewinds. */
  fun stopPlayback() =
    playerHandler.post {
      pauseNow("stopped")
      runCatching { player?.seekTo(0) }
    }

  fun seek(positionMs: Int) =
    playerHandler.post {
      val current = player
      // No player yet, or it was let go: the one made next starts there.
      if (current == null) resumeAt = max(0, positionMs) else runCatching { current.seekTo(positionMs) }
    }

  fun setRate(next: Float) =
    playerHandler.post {
      rate = next
      if (playing) applyRate()
    }

  fun release() = playerHandler.post { releasePlayer() }

  /**
   * One of the short tones, on the session's own audio path: the three acknowledgements, and
   * "listen", which marks an utterance's opening and its close.
   */
  fun playTone(name: String) {
    toneUntil = SystemClock.elapsedRealtime() + TONE_HEARD_MS
    playerHandler.post {
      val resource =
        when (name) {
          "sent" -> R.raw.talk_tone_sent
          "working" -> R.raw.talk_tone_working
          "listen" -> R.raw.talk_tone_listen
          else -> R.raw.talk_tone_failed
        }
      val tone = MediaPlayer()
      runCatching {
        tone.setAudioAttributes(playbackAttributes())
        context.resources.openRawResourceFd(resource).use { tone.setDataSource(it.fileDescriptor, it.startOffset, it.length) }
        tone.setOnCompletionListener { it.release() }
        tone.setOnErrorListener { failed, _, _ ->
          failed.release()
          true
        }
        tone.prepare()
        tone.start()
      }.onFailure { tone.release() }
    }
  }

  /** Remembers what to play. The player itself is made when it first plays, on the audio path of that moment. */
  private fun setSource(source: String, setter: (MediaPlayer) -> Unit) {
    releasePlayer()
    linkGaveUp = false
    playerSource = source
    sourceSetter = setter
  }

  /** The player for the current source, made on first use. Null when there is no source or it cannot be played. */
  private fun open(): MediaPlayer? {
    player?.let { return it }
    val setter = sourceSetter ?: return null
    val next = MediaPlayer()
    return try {
      next.setAudioAttributes(playbackAttributes())
      setter(next)
      next.setOnCompletionListener {
        markStopped()
        emitPlayback("finished")
      }
      next.setOnErrorListener { failed, what, extra ->
        // Let go before anything is asked of it: a player in its error state answers each question
        // with another error. The source is kept, so playing again makes a new one.
        if (player === failed) player = null
        markStopped()
        runCatching { failed.release() }
        emitPlayback("failed", "player error $what/$extra")
        true
      }
      next.prepare()
      if (resumeAt > 0) next.seekTo(resumeAt)
      resumeAt = 0
      player = next
      playerOnLink = linkUp
      next
    } catch (failure: Throwable) {
      runCatching { next.release() }
      emitPlayback("failed", failure.message ?: failure.javaClass.simpleName)
      null
    }
  }

  /**
   * Lets the player go but keeps what it was playing and where: a player keeps the audio path it
   * was made on, so it is made again, on the path of that moment, when it next plays. True when it
   * was playing. `report` says so to JavaScript, as a pause.
   */
  private fun suspendPlayer(report: Boolean): Boolean {
    pausedForFocus = false
    pausedForSpeech = false
    // A reply that was waiting for the call link counts as playing: whoever asked starts it again.
    val pending = cancelPendingStart()
    val current = player ?: return pending
    val wasPlaying = playing
    val position = runCatching { current.currentPosition }.getOrDefault(0)
    if (wasPlaying) runCatching { current.pause() }
    markStopped()
    if (wasPlaying && report) emitPlayback("paused")
    player = null
    runCatching { current.release() }
    resumeAt = position
    return wasPlaying || pending
  }

  /** Lets go of a player made for another audio path. One that had finished starts over; another keeps its place. */
  private fun dropPlayerKeepingPlace() {
    val current = player ?: return
    val position = runCatching { current.currentPosition }.getOrDefault(0)
    val duration = runCatching { current.duration }.getOrDefault(0)
    player = null
    runCatching { current.release() }
    resumeAt = if (duration > 0 && position >= duration - 200) 0 else position
  }

  /**
   * A phone call (or another sound that will end) has the phone's audio: a talk's reply does not
   * start over it. It waits, and [onPauseFocusChange] starts it when Android says it is over.
   */
  private fun waitsForCall(): Boolean {
    if (!sessionApplied || !pauseWaits) return false
    pausedForFocus = true
    emitPlayback("paused")
    return true
  }

  private fun startNow() {
    if (playing) return
    pausedForFocus = false
    pausedForSpeech = false
    if (sourceSetter == null) {
      emitPlayback("failed", "nothing is loaded")
      return
    }
    // In a car with a Bluetooth call device: the link comes up first, and this runs again.
    if (sessionApplied && perExchange && !linkUp && !linkGaveUp) {
      raiseLink()
      return
    }
    if (player != null && playerOnLink != linkUp) dropPlayerKeepingPlace()
    val current = open()
    if (current == null) {
      syncMusic()
      return
    }
    try {
      // Other apps pause before the first word, not after it.
      syncMusic(aboutToPlay = true)
      if (waitsForCall()) return
      if (!sessionApplied && soloFocus == null) {
        // Voice mode's reply, and a phone call has the phone's audio: it does not talk over it.
        emitPlayback("failed", "the phone's audio is in use")
        return
      }
      current.start()
      playStartedAt = SystemClock.elapsedRealtime()
      playing = true
      applyRate()
      emitPlayback("playing")
      playerHandler.removeCallbacks(tick)
      playerHandler.postDelayed(tick, PLAYBACK_TICK_MS)
    } catch (failure: Throwable) {
      markStopped()
      emitPlayback("failed", failure.message ?: failure.javaClass.simpleName)
    }
  }

  private fun applyRate() {
    val current = player ?: return
    // Setting a speed on a paused player would start it, so this runs only while it plays.
    runCatching { current.playbackParams = current.playbackParams.setSpeed(rate) }
  }

  private fun pauseNow(state: String) {
    cancelPendingStart()
    pausedForFocus = false
    // JavaScript records an interruption's pause with a pause of its own: that one keeps the hold on other apps.
    val heldForSpeech = pausedForSpeech && state == "paused"
    pausedForSpeech = false
    val current = player
    if (current == null) {
      // Let go mid-reply and not made again yet: stopping still rewinds it.
      if (state == "stopped") resumeAt = 0
      syncMusic()
      return
    }
    val wasPlaying = runCatching { current.isPlaying }.getOrDefault(false)
    if (wasPlaying) runCatching { current.pause() }
    // Other apps stay paused until JavaScript has resumed or dropped the reply.
    pausedForSpeech = (state == "bargeIn" && wasPlaying) || heldForSpeech
    markStopped()
    if (wasPlaying || state == "stopped") emitPlayback(if (state == "bargeIn") "paused" else state)
  }

  private fun markStopped() {
    val sounding = playing
    if (sounding) {
      playing = false
      playEndedAt = SystemClock.elapsedRealtime()
    }
    playerHandler.removeCallbacks(tick)
    // Other apps wait a moment after a reply that was sounding. One that was not (let go as the next
    // message is sent, or dropped after an interruption) does not pause them again.
    if (sounding) musicBackIn(if (loud) MUSIC_BACK_AFTER_SPEECH_MS else MUSIC_BACK_AFTER_REPLY_MS) else playerHandler.post(musicSync)
  }

  /** Lets the player go and forgets what it was playing. */
  private fun releasePlayer() {
    cancelPendingStart()
    pausedForFocus = false
    pausedForSpeech = false
    val current = player
    val wasPlaying = playing
    markStopped()
    player = null
    runCatching { current?.release() }
    // Said before the source is forgotten, so the event still names whose playback stopped.
    if (wasPlaying) emitPlayback("stopped")
    playerSource = null
    sourceSetter = null
    resumeAt = 0
  }

  private val tick =
    object : Runnable {
      override fun run() {
        if (!playing) return
        emitPlayback("playing")
        playerHandler.postDelayed(this, PLAYBACK_TICK_MS)
      }
    }

  private fun emitPlayback(state: String, message: String? = null) {
    val current = player
    val position = current?.let { runCatching { it.currentPosition }.getOrDefault(0) } ?: 0
    val duration = current?.let { runCatching { it.duration }.getOrDefault(0) } ?: 0
    emit(
      mapOf(
        "type" to "playback",
        "state" to state,
        "source" to (playerSource ?: ""),
        "positionMs" to (if (state == "finished") duration else position).toDouble(),
        "durationMs" to max(0, duration).toDouble(),
        "message" to message,
      ),
    )
  }

  // ---- status ---------------------------------------------------------------------

  private fun emitStatus() {
    val current = audioManager.mode
    reportedMode = current
    val mode =
      when (current) {
        AudioManager.MODE_NORMAL -> "normal"
        AudioManager.MODE_IN_COMMUNICATION -> "communication"
        AudioManager.MODE_IN_CALL -> "phone call"
        AudioManager.MODE_RINGTONE -> "ringing"
        else -> "mode $current"
      }
    emit(
      mapOf(
        "type" to "status",
        "running" to running,
        "error" to error,
        "mode" to mode,
        "music" to music.name.lowercase(),
        "inputDevice" to inputDevice,
        "otherAudio" to otherAudio,
        "phoneSpeaker" to phoneSpeaker,
        "car" to carRoute,
        "bluetooth" to bluetooth,
        "replyAs" to
          when (replyUsage()) {
            AudioAttributes.USAGE_VOICE_COMMUNICATION -> "call"
            AudioAttributes.USAGE_ASSISTANT -> "assistant"
            else -> "media"
          },
        "link" to (if (!perExchange) "off" else if (linkUp) "up" else if (linkRaised) "opening" else "closed"),
        "voiceInterrupt" to !(loud && !micOnCall),
      ),
    )
  }

  private fun deviceLabel(device: AudioDeviceInfo?): String {
    if (device == null) return ""
    // The kind only: a Bluetooth device's name stays on the phone.
    return when (device.type) {
      AudioDeviceInfo.TYPE_BUILTIN_EARPIECE -> "earpiece"
      AudioDeviceInfo.TYPE_BUILTIN_SPEAKER, AudioDeviceInfo.TYPE_BUILTIN_SPEAKER_SAFE -> "phone speaker"
      AudioDeviceInfo.TYPE_BUILTIN_MIC -> "phone mic"
      AudioDeviceInfo.TYPE_WIRED_HEADSET -> "wired headset"
      AudioDeviceInfo.TYPE_WIRED_HEADPHONES -> "wired headphones"
      AudioDeviceInfo.TYPE_USB_HEADSET, AudioDeviceInfo.TYPE_USB_DEVICE -> "USB audio"
      AudioDeviceInfo.TYPE_BLUETOOTH_SCO -> "Bluetooth call"
      AudioDeviceInfo.TYPE_BLUETOOTH_A2DP -> "Bluetooth music"
      AudioDeviceInfo.TYPE_BLE_HEADSET -> "Bluetooth LE headset"
      AudioDeviceInfo.TYPE_BLE_SPEAKER -> "Bluetooth LE speaker"
      AudioDeviceInfo.TYPE_TELEPHONY -> "telephony"
      else -> "device ${device.type}"
    }
  }

}

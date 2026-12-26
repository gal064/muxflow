package dev.muxflow.talk

import android.content.Context
import android.media.AudioAttributes
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.audiofx.AudioEffect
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
import kotlin.math.log10
import kotlin.math.max
import kotlin.math.sqrt

/** How the phone's audio is set up for a talk. Changing it restarts the microphone. */
internal data class AudioPath(
  /**
   * False (standard): the echo-cancelled microphone, with replies on media volume and Bluetooth on
   * its music profile. True (phone call): communication mode as well, so call volume, call routing
   * and Bluetooth's call profile, for cars that only carry calls.
   */
  val call: Boolean = false,
  /** TEMPORARY RC 5: on standard audio, a car's replies still go over its call link, one reply at a time. */
  val carLink: Boolean = false,
)

/** What other apps' audio is asked to do. */
private enum class Music { PLAYING, QUIET, PAUSED }

/**
 * Talk mode's audio engine: one microphone stream cut into utterances on the phone, and one reply
 * player that an utterance can interrupt. Everything it learns goes to JavaScript through [emit].
 *
 * Other apps' audio (music, podcasts) plays while nobody talks and pauses for each turn: from the
 * user's first word until a few seconds after their last, and for as long as a reply plays. On the
 * phone's own speaker it plays quietly in between, because at full volume it hides the user's voice
 * from the microphone.
 */
internal class TalkEngine(private val context: Context, private val emit: (Map<String, Any?>) -> Unit) : Segmenter.Listener {
  /*
   * TEMPORARY RC 4 and RC 5 (branch diag/talk-exchange, not for merge): Talk's settings in a car,
   * chosen from the RC 3 and RC 4 audio labs and two drives, all on one car (Android Auto, the
   * phone's microphone, music at 9/25 and 14/25).
   *
   * Whenever the phone's own microphone listens in a car while music plays (RC 5):
   *  - A sound opens an utterance only if its loudest quarter second is at -20 dB or more and 12 dB
   *    or more over the 3 s before it. In the RC 4 screening test that let through 0 of 16 sounds
   *    the music made and 9 of 9 phrases (the user: -13 to -17 dB; the music: up to -18 dB). The
   *    margins are 1 to 3 dB, on one song. The music is not touched for a sound that fails.
   *  - Both hold for 1.5 s after this app pauses the music, which goes on sounding that long: a
   *    sound of the music's that was being ignored opened the instant a reply was asked for, and
   *    was sent as a message (RC 4, Phone call audio).
   *  - RC 4's check after the pause is gone: it would have dropped all six of the test's short words.
   * Auto (RC 5, the default), with the car's Bluetooth: as "Phone call audio" below. Voice
   * interruption works there and nowhere else in a car.
   *
   * Standard audio, with the car connected:
   *  - Replies and tones play as assistant audio. On the car's music channel a reply that started
   *    within about 2 to 4 s of the music stopping was silent to its end; as assistant audio it was
   *    heard 30 to 50 ms after the music stopped (lab routing 2 to 5).
   *  - A voice cannot interrupt a reply. The phone's microphone hears the car's speakers as loud as
   *    the user (reply -29 to -11 dB, user -14 to -26 dB): today's rule interrupted itself 1.3 s in
   *    on 6 of 6 replies, and loudness rules refused 5 of 5 real interruptions. A tap stops a reply.
   *  - Speech is ignored for 0.9 s after a reply stops: its echo lasted 0.6 s (0.3 s is the guard elsewhere).
   *  - Music comes back 3 s after a reply, not 0.7 s: a short answer given in that time is heard
   *    with the music still paused, so neither rule below applies to it.
   * Phone call audio, with a Bluetooth call device (the car, or headphones):
   *  - The call link is opened for each reply and closed after it, so music plays in between
   *    (lab call link: 4 of 4 replies heard, 1.2 to 1.5 s before each, music back 0.3 to 0.7 s
   *    after). The microphone is the car's during a reply, and a voice can interrupt it.
   * Phone speaker and headphones on standard audio are as in RC 1: the lab did not cover them.
   */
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
    /** Other apps stay paused this long after the user's last word: a second sentence usually follows within it. */
    const val MUSIC_BACK_AFTER_SPEECH_MS = 3_000L
    /** And this long after a reply ends, or after a sound that turned out not to be speech. */
    const val MUSIC_BACK_AFTER_REPLY_MS = 700L
    /** TEMPORARY RC 4: see the note at the top of the class. */
    const val CAR_POST_REPLY_GUARD_MS = 900
    const val MUSIC_SCREEN_FLOOR_DB = -20.0
    const val MUSIC_SCREEN_OVER_DB = 12.0
    const val MUSIC_SCREEN_FRAMES = 9
    /** The 3 s before a sound, and how much of it must be known for the comparison to count. */
    const val BACKGROUND_FRAMES = 94
    const val BACKGROUND_MIN_FRAMES = 16
    /** Music goes on sounding in a car about a second after it is asked to pause. */
    const val MUSIC_TAIL_MS = 1_500L
    /** The call link came up in 0.85 to 0.99 s in the lab. Past this a reply plays without it. */
    const val LINK_LIMIT_MS = 3_000L
    const val LINK_POLL_MS = 40L
    /** The microphone is opened again on the link before the reply starts. */
    const val LINK_MIC_SETTLE_MS = 200L
    /** The link stays this long after a reply, for one that follows at once. */
    const val LINK_LINGER_MS = 700L
    const val MIC_CHECK_EVERY_FRAMES = 8
    val CALL_LINK_TYPES = setOf(AudioDeviceInfo.TYPE_BLUETOOTH_SCO, AudioDeviceInfo.TYPE_BLE_HEADSET)
    // DIAGNOSTIC BUILD: the microphone meter. One line a second while a reply plays and for a few
    // seconds after it, and one every ten seconds otherwise, as the baseline.
    const val METER_WINDOW_FRAMES = 31
    const val METER_AFTER_REPLY_MS = 3_000L
    const val METER_IDLE_WINDOWS = 10
  }

  private val audioManager = context.getSystemService(AudioManager::class.java)
  private val lock = Any()

  @Volatile private var path = AudioPath()
  @Volatile private var detection = Detection()
  @Volatile private var running = false

  /** DIAGNOSTIC BUILD: the audio lab does not run while the microphone is Talk's. */
  val isRunning: Boolean
    get() = running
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

  // TEMPORARY RC 4. Media goes to a car (Android Auto's capture path).
  @Volatile private var carRoute = false
  /** The open microphone is a Bluetooth call link's, not the phone's own. */
  @Volatile private var micOnCall = false
  /** Phone-call audio with a Bluetooth call device: the link is opened for each reply. */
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
  // The music screen and the check after the pause. Capture thread only.
  private val recentPower = DoubleArray(MUSIC_SCREEN_FRAMES)
  private var recentAt = 0
  @Volatile private var recentDb = -99.0
  /** The music's level at the microphone over the last 3 s it was heard with nobody talking. */
  private val backgroundPower = DoubleArray(BACKGROUND_FRAMES)
  private var backgroundAt = 0
  private var backgroundCount = 0
  /** How many of the newest frames in it belong to the sound now under way. */
  private var backgroundOfRun = 0
  /** That level as it was when the sound now under way began. NaN while too little is known. */
  @Volatile private var backgroundDb = Double.NaN
  @Volatile private var musicPausedAt = 0L
  // DIAGNOSTIC: `adb shell settings put global muxflow_lab_car 1` (and `muxflow_lab_link 1`) make a
  // phone with no car behave as if one were connected, to exercise this on an emulator.
  private var forceCar = false
  private var forceLink = false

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
  @Volatile private var focusState = "none"
  @Volatile private var modeReasserted = 0
  @Volatile private var error: String? = null
  private var echoCanceler: AcousticEchoCanceler? = null
  private var noiseSuppressor: NoiseSuppressor? = null
  private var autoGain: AutomaticGainControl? = null
  @Volatile private var effects: Map<String, Any?> = emptyMap()
  @Volatile private var inputDevice = ""
  // DIAGNOSTIC BUILD: what Android says the open microphone stream really is.
  @Volatile private var recordSession = 0
  @Volatile private var recording = ""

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
      modeReasserted = 0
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
    playerHandler.post { suspendPlayer(report = true) }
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
    playerHandler.post { releasePlayer() }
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
    forceCar = labFlag("muxflow_lab_car")
    forceLink = labFlag("muxflow_lab_link")
    carRoute = onCarRoute()
    perExchange = wantsLink(carRoute) && callLinkDevice() != null
    micOnCall = false
    resetLink()
    audioManager.mode = if (path.call && !perExchange) AudioManager.MODE_IN_COMMUNICATION else AudioManager.MODE_NORMAL
    runCatching { applyRoute() }
    audioManager.registerAudioDeviceCallback(deviceCallback, playerHandler)
    phoneSpeaker = onPhoneSpeaker()
    otherAudio = audioManager.isMusicActive && !playing
    pauseFocus = focusRequest(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT, ::onPauseFocusChange)
    quietFocus = focusRequest(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK, ::onQuietFocusChange)
    music = Music.PLAYING
    musicBackAt = 0
    hearing = false
    focusState = "none"
  }

  private fun restoreSession() {
    sessionApplied = false
    resetLink()
    audioManager.unregisterAudioDeviceCallback(deviceCallback)
    playerHandler.removeCallbacks(musicSync)
    pauseFocus?.let(audioManager::abandonAudioFocusRequest)
    pauseFocus = null
    quietFocus?.let(audioManager::abandonAudioFocusRequest)
    quietFocus = null
    music = Music.PLAYING
    hearing = false
    focusState = "none"
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) audioManager.clearCommunicationDevice() else legacySpeakerphone(false)
    // Normal withdraws this app's request and nothing else: a phone call that began meanwhile keeps its own mode.
    audioManager.mode = AudioManager.MODE_NORMAL
  }

  /** Phone-call audio only: a headset when there is one, else the speaker. Standard audio follows the media route. */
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
      // While the link is up the phone's routes are the call's: the car is not looked for then.
      val car = if (linkRaised) carRoute else onCarRoute()
      val exchange = wantsLink(car) && callLinkDevice() != null
      if (car != carRoute || exchange != perExchange) {
        // What replies play as has changed: the player and the requests are made again for it.
        resume = suspendPlayer(report = false)
        lowerLink(report = false)
        pauseFocus?.let(audioManager::abandonAudioFocusRequest)
        quietFocus?.let(audioManager::abandonAudioFocusRequest)
        carRoute = car
        perExchange = exchange
        pauseFocus = focusRequest(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT, ::onPauseFocusChange)
        quietFocus = focusRequest(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK, ::onQuietFocusChange)
        music = Music.PLAYING
        focusState = "none"
        audioManager.mode = if (path.call && !perExchange) AudioManager.MODE_IN_COMMUNICATION else AudioManager.MODE_NORMAL
      }
      runCatching { applyRoute() }
    }
    if (resume) startNow()
    // Headphones went in or came out: music is quiet between turns only on the phone's own speaker.
    syncMusic()
    emitStatus()
  }

  private fun onPhoneSpeaker(): Boolean = audioManager.getDevices(AudioManager.GET_DEVICES_OUTPUTS).none { it.type in EXTERNAL_OUTPUTS }

  private fun labFlag(name: String): Boolean = runCatching { android.provider.Settings.Global.getInt(context.contentResolver, name, 0) == 1 }.getOrDefault(false)

  /**
   * Media would come out of a car: Android Auto takes it through a capture path of its own. (A
   * screen recording with sound makes one too; that is not told apart here.)
   */
  private fun onCarRoute(): Boolean {
    if (forceCar) return true
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return false
    val media = AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA).setContentType(AudioAttributes.CONTENT_TYPE_SPEECH).build()
    return runCatching { audioManager.getAudioDevicesForAttributes(media).any { it.type == AudioDeviceInfo.TYPE_REMOTE_SUBMIX } }.getOrDefault(false)
  }

  /** The Bluetooth call device a reply's call link would use, if one is connected. */
  private fun callLinkDevice(): AudioDeviceInfo? {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return null
    val devices = runCatching { audioManager.availableCommunicationDevices }.getOrDefault(emptyList())
    return devices.firstOrNull { it.type in CALL_LINK_TYPES } ?: if (forceLink) devices.firstOrNull { it.type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER } else null
  }

  /** Replies go over a Bluetooth call link, one reply at a time, when there is one: on phone-call audio, and in a car unless standard audio was chosen for it. */
  private fun wantsLink(car: Boolean): Boolean = path.call || (path.carLink && car)

  private fun replyUsage(): Int =
    when {
      // Outside a session the phone is in its normal mode, where call-usage audio would go to the earpiece.
      !sessionApplied -> AudioAttributes.USAGE_MEDIA
      linkUp || (path.call && !perExchange) -> AudioAttributes.USAGE_VOICE_COMMUNICATION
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
    startPending = true
    linkIdleSince = 0
    playerHandler.removeCallbacks(linkSync)
    // Other apps pause now: the link takes about a second.
    syncMusic(aboutToPlay = true)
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
          linkUp = true
          // The microphone moves to the link before the reply starts, as the lab did.
          reopenMic = true
          emitStatus()
          playerHandler.postDelayed(linkStart, LINK_MIC_SETTLE_MS)
          return
        }
        if (SystemClock.elapsedRealtime() >= linkDeadline) {
          startPending = false
          linkGaveUp = true
          lowerLink(report = true)
          startNow()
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
    if (now - linkIdleSince < LINK_LINGER_MS) return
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

  private fun focusRequest(gain: Int, onChange: (Int) -> Unit): AudioFocusRequest {
    // Asked as a call whenever the setting is phone-call audio, as before and as the lab's call-link test did.
    val usage = if (path.call || perExchange) AudioAttributes.USAGE_VOICE_COMMUNICATION else replyUsage()
    val attributes = AudioAttributes.Builder().setUsage(usage).setContentType(AudioAttributes.CONTENT_TYPE_SPEECH).build()
    return AudioFocusRequest.Builder(gain).setAudioAttributes(attributes).setOnAudioFocusChangeListener(onChange, playerHandler).build()
  }

  // ---- other apps' audio (player thread) ---------------------------------------------

  private val musicSync = Runnable { syncMusic() }

  /**
   * Asks other apps for what this moment needs: paused while either side talks (and a little after),
   * quiet between turns on the phone's own speaker, left alone otherwise. `aboutToPlay`: a reply
   * starts right after this returns.
   */
  private fun syncMusic(aboutToPlay: Boolean = false) {
    syncLink(aboutToPlay)
    var changed = false
    synchronized(lock) {
      playerHandler.removeCallbacks(musicSync)
      if (!sessionApplied) return
      val now = SystemClock.elapsedRealtime()
      val talking = hearing || playing || aboutToPlay || startPending || pausedForSpeech || pausedForFocus
      val want =
        when {
          talking || now < musicBackAt -> Music.PAUSED
          phoneSpeaker && !carRoute && !muted -> Music.QUIET
          else -> Music.PLAYING
        }
      if (want == Music.PAUSED && !talking) playerHandler.postDelayed(musicSync, musicBackAt - now)
      if (want == music) return
      // Looked at before it is paused: afterwards nothing says whether anything was playing.
      if (music != Music.PAUSED) otherAudio = audioManager.isMusicActive && !playing
      val pause = pauseFocus ?: return
      val quiet = quietFocus ?: return
      when (want) {
        Music.PAUSED -> {
          musicPausedAt = now
          // Taken before the quiet request goes, so the music never comes up to full volume between the two.
          focusState = if (audioManager.requestAudioFocus(pause) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED) "held" else "refused"
          audioManager.abandonAudioFocusRequest(quiet)
        }
        Music.QUIET -> {
          // Given back first: Android tells a paused app to come back only when the request above it goes.
          audioManager.abandonAudioFocusRequest(pause)
          focusState = if (audioManager.requestAudioFocus(quiet) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED) "quiet" else "refused"
        }
        Music.PLAYING -> {
          audioManager.abandonAudioFocusRequest(pause)
          audioManager.abandonAudioFocusRequest(quiet)
          focusState = "none"
        }
      }
      music = want
      changed = true
    }
    if (changed) emitStatus()
  }

  /** Other apps come back this long from now, unless someone is talking then. */
  private fun musicBackIn(delayMs: Long) {
    musicBackAt = max(musicBackAt, SystemClock.elapsedRealtime() + delayMs)
    playerHandler.post(musicSync)
  }

  private fun onPauseFocusChange(change: Int) {
    if (change == AudioManager.AUDIOFOCUS_GAIN) {
      focusState = "held"
      // The call or the navigation prompt is over. Not over the user, if they began to speak meanwhile.
      if (pausedForFocus && !segmenter.inSpeech) startNow()
      pausedForFocus = false
    } else {
      val comesBack = change != AudioManager.AUDIOFOCUS_LOSS
      focusState = if (comesBack) "lost for a moment" else "lost"
      // Something else has the phone's audio (a call, a navigation prompt): a reply does not talk over it.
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
      recordSession = next.audioSessionId
      recording = recordingLabel()
      return next
    }
    try {
      reopenMic = false
      var record = openRecord()
      val detector = vad ?: SileroVad(context).also { vad = it }
      detector.reset()
      segmenter.reset()
      recentPower.fill(0.0)
      backgroundCount = 0
      backgroundOfRun = 0
      backgroundPower.fill(0.0)
      backgroundDb = Double.NaN
      emitStatus()

      val frame = ShortArray(FRAME)
      var frames = 0L
      var closed = false
      val meter = Meter()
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
          meter.clear()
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
          // A sound that began on the other microphone does not carry over: it may be the music's tail.
          if (!segmenter.inSpeech) {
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
        if ((carRoute || perExchange) && frames % MIC_CHECK_EVERY_FRAMES == 0L) {
          val onCall = (record.routedDevice?.type ?: -1) in CALL_LINK_TYPES
          if (onCall != micOnCall) {
            micOnCall = onCall
            emitStatus()
          }
        }
        var squares = 0.0
        for (sample in frame) squares += sample.toDouble() * sample
        recentPower[recentAt] = squares / frame.size
        recentAt = (recentAt + 1) % recentPower.size
        recentDb = decibels(recentPower.average())
        // In a car, on the phone's own microphone, the car's speakers are as loud as the user.
        val carEcho = carRoute && !micOnCall
        val config = detection
        val rules =
          when {
            carEcho -> config.copy(bargeGuardMs = Int.MAX_VALUE, postPlaybackGuardMs = max(config.postPlaybackGuardMs, CAR_POST_REPLY_GUARD_MS))
            carRoute -> config.copy(postPlaybackGuardMs = max(config.postPlaybackGuardMs, CAR_POST_REPLY_GUARD_MS))
            else -> config
          }
        val overMusic = carEcho && musicHeard()
        // Kept as it was when a sound began: the sound itself is not part of what it is compared with.
        if (!segmenter.running && !segmenter.inSpeech) {
          backgroundDb = if (backgroundCount < BACKGROUND_MIN_FRAMES) Double.NaN else decibels(backgroundPower.sum() / backgroundCount)
          backgroundOfRun = 0
        }
        val before = backgroundDb
        val tooQuiet = recentDb < MUSIC_SCREEN_FLOOR_DB || (!before.isNaN() && recentDb - before < MUSIC_SCREEN_OVER_DB)
        val view = playbackView(screened = overMusic && tooQuiet)
        segmenter.process(frame, probability, view, rules)
        if (segmenter.inSpeech) {
          // It opened: it was the user, so its first frames are taken back out of what the music sounds like.
          while (backgroundOfRun > 0) {
            backgroundAt = (backgroundAt + BACKGROUND_FRAMES - 1) % BACKGROUND_FRAMES
            backgroundPower[backgroundAt] = 0.0
            backgroundCount = max(0, backgroundCount - 1)
            backgroundOfRun -= 1
          }
        } else if (overMusic && !view.playing) {
          // What the music sounds like here, with nobody known to be talking.
          if (backgroundCount < BACKGROUND_FRAMES) backgroundCount += 1
          backgroundPower[backgroundAt] = squares / frame.size
          backgroundAt = (backgroundAt + 1) % BACKGROUND_FRAMES
          if (segmenter.running) backgroundOfRun = kotlin.math.min(BACKGROUND_FRAMES, backgroundOfRun + 1)
        }
        meter.add(frame, probability, view)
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
    } else if (((path.call && !perExchange) || linkRaised) && mode != AudioManager.MODE_IN_COMMUNICATION) {
      audioManager.mode = AudioManager.MODE_IN_COMMUNICATION
      runCatching { applyRoute() }
      modeReasserted += 1
      changed = true
    }
    val device = deviceLabel(record.routedDevice)
    if (device != inputDevice) {
      inputDevice = device
      changed = true
    }
    val stream = recordingLabel()
    if (stream != recording) {
      recording = stream
      changed = true
    }
    // The car was connected or went, without a device this app is told about.
    if (!linkRaised && onCarRoute() != carRoute) playerHandler.post { devicesChanged() }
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
    val report = HashMap<String, Any?>()
    fun describe(name: String, available: Boolean, enabled: Boolean?) {
      report[name] = mapOf("available" to available, "enabled" to (enabled ?: false), "attached" to (enabled != null))
    }
    val echoAvailable = AcousticEchoCanceler.isAvailable()
    echoCanceler = if (echoAvailable) runCatching { AcousticEchoCanceler.create(session) }.getOrNull() else null
    echoCanceler?.let { runCatching { it.enabled = true } }
    describe("echoCanceler", echoAvailable, echoCanceler?.enabled)
    val noiseAvailable = NoiseSuppressor.isAvailable()
    noiseSuppressor = if (noiseAvailable) runCatching { NoiseSuppressor.create(session) }.getOrNull() else null
    noiseSuppressor?.let { runCatching { it.enabled = true } }
    describe("noiseSuppressor", noiseAvailable, noiseSuppressor?.enabled)
    val gainAvailable = AutomaticGainControl.isAvailable()
    autoGain = if (gainAvailable) runCatching { AutomaticGainControl.create(session) }.getOrNull() else null
    // Automatic gain raises the room's noise, and the reply's echo with it, between words.
    autoGain?.let { runCatching { it.enabled = false } }
    describe("autoGain", gainAvailable, autoGain?.enabled)
    effects = report
  }

  private fun releaseEffects() {
    echoCanceler?.release()
    noiseSuppressor?.release()
    autoGain?.release()
    echoCanceler = null
    noiseSuppressor = null
    autoGain = null
  }

  private fun playbackView(screened: Boolean = false): PlaybackView {
    val now = SystemClock.elapsedRealtime()
    val isPlaying = playing
    return PlaybackView(isPlaying, if (isPlaying) now - playStartedAt else 0, if (isPlaying) 0 else now - playEndedAt, screened)
  }

  /**
   * Another app's audio can be heard, as far as can be known: it plays and this app does not hold it
   * paused, or was asked to pause so lately that a car is still sounding it.
   */
  private fun musicHeard(): Boolean = otherAudio && (music != Music.PAUSED || SystemClock.elapsedRealtime() - musicPausedAt < MUSIC_TAIL_MS)

  // ---- DIAGNOSTIC BUILD: measurements, never audio or words ---------------------------

  /** Milliseconds since the reply stopped, or -1 when none has played in this process. */
  private fun sinceReply(view: PlaybackView): Double = if (view.playing || playEndedAt == 0L) -1.0 else view.sinceEndMs.toDouble()

  private fun decibels(meanSquare: Double): Double = if (meanSquare <= 0.0) -99.0 else max(-99.0, 10 * log10(meanSquare / (32768.0 * 32768.0)))

  /** What the detector and the microphone level did over about a second. Capture thread only. */
  private inner class Meter {
    private var frames = 0
    private var idleWindows = 0
    private var playingFrames = 0
    private var overFrames = 0
    private var highest = 0f
    private var sum = 0.0
    private var loudest = 0.0
    private var wasPlaying = false

    fun clear() {
      frames = 0
      idleWindows = 0
      playingFrames = 0
      overFrames = 0
      highest = 0f
      sum = 0.0
      loudest = 0.0
    }

    fun add(frame: ShortArray, probability: Float, view: PlaybackView) {
      // A reply began: the baseline gathered so far is not mixed into its first second.
      if (view.playing && !wasPlaying) clear()
      wasPlaying = view.playing
      var squares = 0.0
      for (sample in frame) squares += sample.toDouble() * sample
      val meanSquare = squares / frame.size
      frames += 1
      sum += meanSquare
      loudest = max(loudest, meanSquare)
      highest = max(highest, probability)
      if (view.playing) playingFrames += 1
      val config = detection
      if (probability >= config.threshold + (if (view.playing) config.playbackThresholdBoost else 0f)) overFrames += 1
      if (frames % METER_WINDOW_FRAMES != 0) return
      val nearReply = playingFrames > 0 || (playEndedAt != 0L && !view.playing && view.sinceEndMs < METER_AFTER_REPLY_MS)
      if (!nearReply) {
        idleWindows += 1
        if (idleWindows < METER_IDLE_WINDOWS) return
      }
      emit(
        mapOf(
          "type" to "meter",
          "windowMs" to frames * Segmenter.FRAME_MS,
          "playingMs" to playingFrames * Segmenter.FRAME_MS,
          "replyForMs" to (if (view.playing) view.playingForMs.toDouble() else -1.0),
          "sinceReplyMs" to sinceReply(view),
          "peak" to highest.toDouble(),
          "overMs" to overFrames * Segmenter.FRAME_MS,
          "levelDb" to decibels(sum / frames),
          "loudestDb" to decibels(loudest),
        ),
      )
      clear()
    }
  }

  /** The open microphone stream as Android reports it: the device, and the effects really applied to it. */
  private fun recordingLabel(): String {
    val session = recordSession
    val config = runCatching { audioManager.activeRecordingConfigurations.firstOrNull { it.clientAudioSessionId == session } }.getOrNull() ?: return "not listed"
    val device = deviceLabel(config.audioDevice).ifEmpty { "?" }
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return device
    fun names(effects: List<AudioEffect.Descriptor>): String =
      effects.joinToString("+") {
        when (it.type) {
          AudioEffect.EFFECT_TYPE_AEC -> "echo-cancel"
          AudioEffect.EFFECT_TYPE_NS -> "noise-suppress"
          AudioEffect.EFFECT_TYPE_AGC -> "auto-gain"
          else -> "other"
        }
      }.ifEmpty { "none" }
    return "$device source=${config.audioSource} applied=${names(config.effects)} asked=${names(config.clientEffects)}${if (config.isClientSilenced) " SILENCED" else ""}"
  }

  private fun outputsLabel(): String =
    audioManager.getDevices(AudioManager.GET_DEVICES_OUTPUTS).map { deviceLabel(it) }.filter { it != "earpiece" && it != "telephony" }.distinct().joinToString("+")

  /** Where a reply would come out now. */
  private fun routeLabel(): String {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return "?"
    return runCatching { audioManager.getAudioDevicesForAttributes(playbackAttributes()).joinToString("+") { deviceLabel(it) } }.getOrDefault("?")
  }

  // ---- utterances (capture thread) ------------------------------------------------

  override fun onSpeechStart(duringPlayback: Boolean) {
    utterance += 1
    // Looked at before the music is paused for it.
    val overMusic = !duringPlayback && carRoute && !micOnCall && musicHeard()
    hearing = true
    playerHandler.post(musicSync)
    val view = playbackView()
    emit(
      mapOf(
        "type" to "speechStart",
        "id" to utterance,
        "overMusic" to overMusic,
        "openDb" to recentDb,
        "backgroundDb" to (if (backgroundDb.isNaN()) null else backgroundDb),
        "duringPlayback" to duringPlayback,
        "replyForMs" to (if (view.playing) view.playingForMs.toDouble() else -1.0),
        "sinceReplyMs" to sinceReply(view),
      ),
    )
  }

  override fun onBargeIn() {
    // Marked here, on the capture thread, so the very next frame is judged as "not playing".
    val position = SystemClock.elapsedRealtime() - playStartedAt
    playing = false
    playEndedAt = SystemClock.elapsedRealtime()
    playerHandler.post { pauseNow("bargeIn") }
    emit(mapOf("type" to "bargeIn", "afterMs" to position.toDouble()))
  }

  override fun onSpeechEnd(pcm: ShortArray, samples: Int, speechMs: Int, duringPlayback: Boolean, peak: Float) {
    val durationMs = samples * 1000L / SAMPLE_RATE
    var squares = 0.0
    for (index in 0 until samples) squares += pcm[index].toDouble() * pcm[index]
    val levelDb = decibels(if (samples > 0) squares / samples else 0.0)
    val id = utterance
    val said = epoch
    hearing = false
    musicBackIn(MUSIC_BACK_AFTER_SPEECH_MS)
    encoder.execute {
      val file = File(context.cacheDir, "talk-${SystemClock.elapsedRealtimeNanos()}.m4a")
      try {
        // The session it was said to was stopped while it waited or was encoded: nobody is to hear it.
        if (said == epoch) ClipWriter.writeM4a(pcm, samples, SAMPLE_RATE, file)
        if (said != epoch) {
          file.delete()
          emit(mapOf("type" to "speechDiscarded", "id" to id, "speechMs" to speechMs, "duringPlayback" to duringPlayback, "dropped" to true))
          return@execute
        }
        emit(
          mapOf(
            "type" to "speechEnd",
            "id" to id,
            "uri" to Uri.fromFile(file).toString(),
            "durationMs" to durationMs.toDouble(),
            "speechMs" to speechMs,
            "duringPlayback" to duringPlayback,
            "peak" to peak.toDouble(),
            "levelDb" to levelDb,
          ),
        )
      } catch (failure: Throwable) {
        file.delete()
        emit(mapOf("type" to "speechFailed", "id" to id, "duringPlayback" to duringPlayback, "message" to (failure.message ?: failure.javaClass.simpleName)))
      }
    }
  }

  override fun onSpeechDiscarded(speechMs: Int, duringPlayback: Boolean, dropped: Boolean) {
    hearing = false
    musicBackIn(MUSIC_BACK_AFTER_REPLY_MS)
    emit(mapOf("type" to "speechDiscarded", "id" to utterance, "speechMs" to speechMs, "duringPlayback" to duringPlayback, "dropped" to dropped))
  }

  override fun onIgnoredSpeech(duringPlayback: Boolean) {
    val view = playbackView()
    emit(
      mapOf(
        "type" to "ignored",
        "screened" to (!duringPlayback && view.sinceEndMs >= CAR_POST_REPLY_GUARD_MS && carRoute && !micOnCall && musicHeard()),
        "levelDb" to recentDb,
        "backgroundDb" to (if (backgroundDb.isNaN()) null else backgroundDb),
        "duringPlayback" to duringPlayback,
        "replyForMs" to (if (view.playing) view.playingForMs.toDouble() else -1.0),
        "sinceReplyMs" to sinceReply(view),
      ),
    )
  }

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

  /** One of the three short acknowledgement tones, on the session's own audio path. */
  fun playTone(name: String) =
    playerHandler.post {
      val resource =
        when (name) {
          "sent" -> R.raw.talk_tone_sent
          "working" -> R.raw.talk_tone_working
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

  private fun startNow() {
    if (playing) return
    pausedForFocus = false
    pausedForSpeech = false
    if (sourceSetter == null) {
      emitPlayback("failed", "nothing is loaded")
      return
    }
    // Phone-call audio with a Bluetooth call device: the link comes up first, and this runs again.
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
    if (playing) {
      playing = false
      playEndedAt = SystemClock.elapsedRealtime()
    }
    playerHandler.removeCallbacks(tick)
    musicBackIn(if (carRoute) MUSIC_BACK_AFTER_SPEECH_MS else MUSIC_BACK_AFTER_REPLY_MS)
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
        "outputDevice" to (current?.let { runCatching { deviceLabel(it.routedDevice) }.getOrDefault("") } ?: ""),
        "message" to message,
      ),
    )
  }

  // ---- status ---------------------------------------------------------------------

  private fun emitStatus() {
    val mode =
      when (val current = audioManager.mode) {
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
        "modeReasserted" to modeReasserted,
        "music" to music.name.lowercase(),
        "focus" to focusState,
        "effects" to effects,
        "inputDevice" to inputDevice,
        "recording" to recording,
        "outputs" to runCatching { outputsLabel() }.getOrDefault("?"),
        "route" to routeLabel(),
        "communicationDevice" to (if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) deviceLabel(audioManager.communicationDevice) else ""),
        "phoneSpeaker" to phoneSpeaker,
        "otherAudio" to otherAudio,
        "car" to carRoute,
        "replyAs" to
          when (replyUsage()) {
            AudioAttributes.USAGE_VOICE_COMMUNICATION -> "call"
            AudioAttributes.USAGE_ASSISTANT -> "assistant"
            else -> "media"
          },
        "link" to (if (!perExchange) "off" else if (linkUp) "up" else if (linkRaised) "opening" else "closed"),
        "voiceInterrupt" to !(carRoute && !micOnCall),
      ),
    )
  }

  private fun deviceLabel(device: AudioDeviceInfo?): String {
    if (device == null) return ""
    val kind =
      when (device.type) {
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
    val name = device.productName?.toString().orEmpty()
    return if (name.isNotEmpty() && name != Build.MODEL && kind.startsWith("Bluetooth")) "$kind ($name)" else kind
  }

}

package dev.muxflow.talk

import android.Manifest
import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat

/**
 * Keeps a talk going while the app is not on screen: Android lets an app use the microphone in the
 * background only from a foreground service of the microphone type, started while the app is in
 * front. Like a call, it shows one ongoing notification that says what the talk is doing, with Mute
 * and End.
 *
 * There is no audio here. [TalkEngine] has the microphone and the player; the service only holds
 * the process in the foreground state, a wake lock, and the notification. Its two actions call back
 * into [MuxflowTalkModule].
 */
class TalkService : Service() {
  companion object {
    private const val CHANNEL_ID = "talk"
    private const val CHANNEL_NAME = "Talk"
    private const val NOTIFICATION_ID = 4712

    private const val ACTION_START = "dev.muxflow.talk.action.START"
    private const val ACTION_MUTE = "dev.muxflow.talk.action.MUTE"
    private const val ACTION_END = "dev.muxflow.talk.action.END"
    private const val WAKE_LOCK_TAG = "muxflow:talk"

    /** Set by [MuxflowTalkModule] while it is alive: "mute" (a toggle) or "end". */
    @Volatile var onAction: ((String) -> Unit)? = null

    /** True from `startForeground` in a START until `onDestroy`. Main thread only, as in the connection service. */
    private var live = false

    /** The service that is up. Main thread only. */
    private var instance: TalkService? = null

    /** A talk is on. A start that runs after its talk ended enters the foreground only to leave it. */
    @Volatile private var wanted = false

    // Shared by [start] and [update] rather than carried in the START intent, so an update that
    // lands before `onStartCommand` runs is not lost.
    @Volatile private var title = ""
    @Volatile private var body = ""
    @Volatile private var muted = false

    private val main = Handler(Looper.getMainLooper())

    /**
     * Throws when the start is refused: the microphone is not granted (the microphone type needs
     * it), or the app is not in front. The talk then lasts only while the app is on screen.
     */
    fun start(context: Context, title: String, body: String, muted: Boolean) {
      if (ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
        throw IllegalStateException("The microphone permission is not granted.")
      }
      this.title = title
      this.body = body
      this.muted = muted
      wanted = true
      try {
        ContextCompat.startForegroundService(context, Intent(context, TalkService::class.java).setAction(ACTION_START))
      } catch (refused: Throwable) {
        wanted = false
        throw refused
      }
    }

    /** Replaces the text of the notification a running service shows. Kept for its start when it is not up yet. */
    fun update(context: Context, title: String, body: String, muted: Boolean) {
      this.title = title
      this.body = body
      this.muted = muted
      // Not once it was told to go: a service on its way out no longer owns the notification, and this would leave one behind.
      main.post { if (live && wanted) post(context.applicationContext) }
    }

    /**
     * Stops a service that has entered the foreground. One whose start has not run yet is not
     * stopped from outside, which Android answers by killing the process: it sees [wanted] when it
     * runs, enters the foreground and leaves it in the same turn.
     */
    fun stop() {
      wanted = false
      // A talk that began since then keeps it.
      main.post { if (live && !wanted) instance?.stopSelf() }
    }

    // Without the notification permission Android hides the notification and keeps the service.
    @SuppressLint("MissingPermission")
    private fun post(context: Context) {
      createChannel(context)
      NotificationManagerCompat.from(context).notify(NOTIFICATION_ID, buildNotification(context))
    }

    private fun createChannel(context: Context) {
      val manager = context.getSystemService(NotificationManager::class.java) ?: return
      if (manager.getNotificationChannel(CHANNEL_ID) != null) return
      val channel =
        // Not a silent channel: Android folds those away in the shade and leaves them off the lock
        // screen, and a talk must be seen and ended from both. It makes no sound of its own.
        NotificationChannel(CHANNEL_ID, CHANNEL_NAME, NotificationManager.IMPORTANCE_DEFAULT).apply {
          setShowBadge(false)
          setSound(null, null)
          enableVibration(false)
        }
      manager.createNotificationChannel(channel)
    }

    private fun buildNotification(context: Context): Notification {
      val flags = PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
      fun action(code: Int, name: String) = PendingIntent.getService(context, code, Intent(context, TalkService::class.java).setAction(name), flags)
      val builder =
        NotificationCompat.Builder(context, CHANNEL_ID)
          .setSmallIcon(R.drawable.talk_notification_mic)
          .setContentTitle(title.ifEmpty { context.applicationInfo.loadLabel(context.packageManager).toString() })
          .setContentText(body)
          .setOngoing(true)
          .setSilent(true)
          .setShowWhen(false)
          .setCategory(NotificationCompat.CATEGORY_CALL)
          .setOnlyAlertOnce(true)
          .setPriority(NotificationCompat.PRIORITY_DEFAULT)
          // What it says is the talk's state, not what was said: it shows on the lock screen.
          .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
          .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
          .addAction(0, if (muted) "Unmute" else "Mute", action(1, ACTION_MUTE))
          .addAction(0, "End", action(2, ACTION_END))
      context.packageManager.getLaunchIntentForPackage(context.packageName)?.let { launch ->
        builder.setContentIntent(PendingIntent.getActivity(context, 0, launch, flags))
      }
      return builder.build()
    }
  }

  private var wakeLock: PowerManager.WakeLock? = null

  override fun onBind(intent: Intent?): IBinder? = null

  override fun onCreate() {
    super.onCreate()
    instance = this
  }

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    // The buttons are drawn only by a service that is up, so neither arrives as its start.
    if (live && intent?.action == ACTION_MUTE) {
      onAction?.invoke("mute")
      return START_NOT_STICKY
    }
    if (live && intent?.action == ACTION_END) {
      wanted = false
      onAction?.invoke("end")
      stopSelf()
      return START_NOT_STICKY
    }
    if (live) {
      // A second talk began before the first one's service went: it is this one's now.
      post(applicationContext)
      return START_NOT_STICKY
    }
    // Every start must enter the foreground, even one whose talk has ended meanwhile.
    if (!enterForeground() || !wanted) {
      stopSelf()
      return START_NOT_STICKY
    }
    live = true
    acquireWakeLock()
    return START_NOT_STICKY
  }

  /** The app was swiped away: nobody is left to talk to. */
  override fun onTaskRemoved(rootIntent: Intent?) {
    wanted = false
    onAction?.invoke("end")
    stopSelf()
  }

  override fun onDestroy() {
    live = false
    if (instance === this) instance = null
    wakeLock?.let { if (it.isHeld) it.release() }
    wakeLock = null
    ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
    // One posted between the stop and here is not the service's to take down with it.
    if (!wanted) NotificationManagerCompat.from(this).cancel(NOTIFICATION_ID)
    super.onDestroy()
  }

  /**
   * False when Android refuses the microphone type (the app left the screen before this ran): the
   * talk then lasts only while the app is in front. A started service that never enters the
   * foreground has its process killed, so it enters as a short service, which needs nothing, and
   * the caller stops it.
   */
  private fun enterForeground(): Boolean {
    createChannel(this)
    val notification = buildNotification(this)
    return try {
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
        startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE)
      } else {
        startForeground(NOTIFICATION_ID, notification)
      }
      true
    } catch (refused: Throwable) {
      runCatching {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
          startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SHORT_SERVICE)
        } else {
          startForeground(NOTIFICATION_ID, notification)
        }
      }
      false
    }
  }

  private fun acquireWakeLock() {
    if (wakeLock?.isHeld == true) return
    val power = getSystemService(PowerManager::class.java) ?: return
    wakeLock =
      power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, WAKE_LOCK_TAG).apply {
        setReferenceCounted(false)
        // No timeout on purpose: the talk, not a clock, decides when it ends.
        @Suppress("WakelockTimeout") acquire()
      }
  }
}

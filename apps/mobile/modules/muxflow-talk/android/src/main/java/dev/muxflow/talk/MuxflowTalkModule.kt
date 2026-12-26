package dev.muxflow.talk

import android.content.Context
import expo.modules.kotlin.exception.Exceptions
import expo.modules.kotlin.modules.Module
import expo.modules.kotlin.modules.ModuleDefinition
import expo.modules.kotlin.records.Field
import expo.modules.kotlin.records.Record

/** What JavaScript sets, split into [AudioPath] and [Detection]. */
class TalkConfig : Record {
  @Field var call: Boolean = false

  // TEMPORARY RC 5: in a car, open the call link for each reply even on standard audio.
  @Field var carLink: Boolean = false

  @Field var threshold: Double = 0.5
  @Field var startMs: Int = 200
  @Field var endSilenceMs: Int = 1300
  @Field var preRollMs: Int = 400
  @Field var minUtteranceMs: Int = 300
  @Field var maxUtteranceMs: Int = 60_000
  @Field var bargeMinMs: Int = 400
  @Field var bargeGuardMs: Int = 1000
  @Field var playbackThresholdBoost: Double = 0.15
  @Field var postPlaybackGuardMs: Int = 300

  internal fun path() = AudioPath(call, carLink)

  internal fun detection() =
    Detection(threshold.toFloat(), startMs, endSilenceMs, preRollMs, minUtteranceMs, maxUtteranceMs, bargeMinMs, bargeGuardMs, playbackThresholdBoost.toFloat(), postPlaybackGuardMs)
}

/**
 * `muxflow-talk`: talk mode's audio engine and its foreground service (Android only).
 *
 * One microphone stream, cut into utterances on the phone by a speech detector, and one reply
 * player that speech can interrupt. Every event reaches JavaScript through `onTalkEvent`,
 * discriminated by `type`.
 */
class MuxflowTalkModule : Module() {
  private companion object {
    const val EVENT_NAME = "onTalkEvent"
  }

  private var engine: TalkEngine? = null

  /** DIAGNOSTIC BUILD: the audio lab behind the hidden panel. It never runs during a talk. */
  private var lab: AudioLab? = null

  private val context: Context
    get() = appContext.reactContext ?: throw Exceptions.ReactContextLost()

  private fun emit(event: Map<String, Any?>) {
    runCatching { sendEvent(EVENT_NAME, event) }
  }

  private fun engine(): TalkEngine = engine ?: TalkEngine(context.applicationContext, ::emit).also { engine = it }

  override fun definition() = ModuleDefinition {
    Name("MuxflowTalk")

    Events(EVENT_NAME)

    OnCreate {
      // Clips a process that died left behind: what was said does not stay on the phone.
      runCatching {
        appContext.reactContext?.cacheDir?.listFiles { file -> file.name.startsWith("talk-") && file.name.endsWith(".m4a") }?.forEach { it.delete() }
      }
      // The notification's buttons. End closes the microphone here, so it hangs up even if JavaScript is slow to hear of it.
      TalkService.onAction = { action ->
        if (action == "end") engine?.stop()
        emit(mapOf("type" to "action", "action" to action))
      }
    }

    Function("start") { config: TalkConfig -> engine().start(config.path(), config.detection()) }

    Function("update") { config: TalkConfig -> engine().update(config.path(), config.detection()) }

    Function("stop") { engine?.stop() ?: Unit }

    Function("setMuted") { muted: Boolean -> engine().setMuted(muted) }

    // The ongoing notification that keeps the talk alive off screen. `showSession` throws when Android refuses the service.
    Function("showSession") { title: String, body: String, muted: Boolean -> TalkService.start(context.applicationContext, title, body, muted) }

    Function("updateSession") { title: String, body: String, muted: Boolean -> TalkService.update(context.applicationContext, title, body, muted) }

    Function("hideSession") { TalkService.stop() }

    Function("load") { uri: String ->
      engine().load(uri)
      Unit
    }

    Function("play") {
      engine().play()
      Unit
    }

    Function("pause") {
      engine().pause()
      Unit
    }

    Function("stopPlayback") {
      engine().stopPlayback()
      Unit
    }

    Function("seek") { positionMs: Double ->
      engine().seek(positionMs.toInt())
      Unit
    }

    Function("setRate") { rate: Double ->
      engine().setRate(rate.toFloat())
      Unit
    }

    Function("release") {
      engine?.release()
      Unit
    }

    Function("playTone") { name: String ->
      engine().playTone(name)
      Unit
    }

    // DIAGNOSTIC BUILD: runs one of the audio lab's tests. Its results come back as `lab` events.
    Function("labRun") { name: String ->
      if (engine?.isRunning == true) throw IllegalStateException("End the talk first.")
      (lab ?: AudioLab(context.applicationContext, ::emit).also { lab = it }).run(name)
    }

    Function("labStop") { lab?.stop() ?: Unit }

    // The microphone level is for the screen: off it, it would only wake JavaScript eight times a second.
    OnActivityEntersForeground { engine?.levels = true }

    OnActivityEntersBackground { engine?.levels = false }

    OnDestroy {
      TalkService.onAction = null
      TalkService.stop()
      lab?.stop()
      lab = null
      engine?.destroy()
      engine = null
    }
  }
}

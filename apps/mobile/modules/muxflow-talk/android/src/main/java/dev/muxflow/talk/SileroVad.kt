package dev.muxflow.talk

import ai.onnxruntime.OnnxTensor
import ai.onnxruntime.OrtEnvironment
import ai.onnxruntime.OrtSession
import android.content.Context
import java.nio.FloatBuffer
import java.nio.LongBuffer

/**
 * Silero VAD v6 (MIT) on ONNX Runtime: the probability that a 32 ms frame of 16 kHz audio is speech.
 *
 * The model takes 512 new samples behind the last 64 of the frame before (576 in all), a recurrent
 * state of [2, 1, 128] and the sample rate, and answers the probability and the next state. Without
 * the 64 samples of context it answers near zero for everything, so [process] keeps them.
 */
internal class SileroVad(context: Context) : AutoCloseable {
  companion object {
    const val SAMPLE_RATE = 16_000
    const val FRAME_SAMPLES = 512
    private const val CONTEXT_SAMPLES = 64
    private const val STATE_SIZE = 2 * 1 * 128
    private const val MODEL_ASSET = "silero_vad.onnx"
  }

  private val environment: OrtEnvironment = OrtEnvironment.getEnvironment()
  private val session: OrtSession
  private val input = FloatArray(CONTEXT_SAMPLES + FRAME_SAMPLES)
  private var state = FloatArray(STATE_SIZE)
  private val rate: OnnxTensor

  init {
    val model = context.assets.open(MODEL_ASSET).use { it.readBytes() }
    val options =
      OrtSession.SessionOptions().apply {
        setIntraOpNumThreads(1)
        setInterOpNumThreads(1)
      }
    session = environment.createSession(model, options)
    rate = OnnxTensor.createTensor(environment, LongBuffer.wrap(longArrayOf(SAMPLE_RATE.toLong())), longArrayOf())
  }

  /** Forgets the audio heard so far: a new stream, or a gap in this one. */
  fun reset() {
    state = FloatArray(STATE_SIZE)
    input.fill(0f)
  }

  /** Speech probability of `frame`, which must hold [FRAME_SAMPLES] samples from `offset`. */
  fun process(frame: ShortArray, offset: Int = 0): Float {
    // The last 64 samples of the previous call become this call's context.
    System.arraycopy(input, FRAME_SAMPLES, input, 0, CONTEXT_SAMPLES)
    for (index in 0 until FRAME_SAMPLES) input[CONTEXT_SAMPLES + index] = frame[offset + index] / 32768f
    OnnxTensor.createTensor(environment, FloatBuffer.wrap(input), longArrayOf(1, input.size.toLong())).use { audio ->
      OnnxTensor.createTensor(environment, FloatBuffer.wrap(state), longArrayOf(2, 1, 128)).use { previous ->
        session.run(mapOf("input" to audio, "state" to previous, "sr" to rate)).use { result ->
          val probability = (result.get(0) as OnnxTensor).floatBuffer.get(0)
          (result.get(1) as OnnxTensor).floatBuffer.get(state)
          return probability
        }
      }
    }
  }

  override fun close() {
    rate.close()
    session.close()
  }
}

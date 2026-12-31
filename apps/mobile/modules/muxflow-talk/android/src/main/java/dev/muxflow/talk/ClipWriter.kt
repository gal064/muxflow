package dev.muxflow.talk

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.MediaMuxer
import java.io.File
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.min

/** Writes an utterance (16-bit mono PCM) as the file the host transcribes. */
internal object ClipWriter {
  private const val BIT_RATE = 32_000
  private const val TIMEOUT_US = 10_000L

  /**
   * AAC-LC at 32 kbps in an MP4 container: what the phone's recorder sends today, so the host's
   * VOICE_TRANSCRIBE takes it unchanged (`audio/mp4`).
   */
  fun writeM4a(pcm: ShortArray, samples: Int, sampleRate: Int, out: File) {
    val format =
      MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_AAC, sampleRate, 1).apply {
        setInteger(MediaFormat.KEY_AAC_PROFILE, MediaCodecInfo.CodecProfileLevel.AACObjectLC)
        setInteger(MediaFormat.KEY_BIT_RATE, BIT_RATE)
        setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 16 * 1024)
      }
    val codec = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_AUDIO_AAC)
    val muxer = MediaMuxer(out.absolutePath, MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4)
    var track = -1
    var muxing = false
    try {
      codec.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
      codec.start()
      val info = MediaCodec.BufferInfo()
      var offset = 0
      var inputDone = false
      var outputDone = false
      while (!outputDone) {
        if (!inputDone) {
          val index = codec.dequeueInputBuffer(TIMEOUT_US)
          if (index >= 0) {
            val buffer = codec.getInputBuffer(index) ?: throw IllegalStateException("no encoder input buffer")
            buffer.clear()
            val count = min(buffer.remaining() / 2, samples - offset)
            val timeUs = offset * 1_000_000L / sampleRate
            if (count <= 0) {
              codec.queueInputBuffer(index, 0, 0, timeUs, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
              inputDone = true
            } else {
              buffer.order(ByteOrder.LITTLE_ENDIAN).asShortBuffer().put(pcm, offset, count)
              codec.queueInputBuffer(index, 0, count * 2, timeUs, 0)
              offset += count
            }
          }
        }
        while (true) {
          val index = codec.dequeueOutputBuffer(info, if (inputDone) TIMEOUT_US else 0)
          if (index == MediaCodec.INFO_TRY_AGAIN_LATER) break
          if (index == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
            track = muxer.addTrack(codec.outputFormat)
            muxer.start()
            muxing = true
            continue
          }
          if (index < 0) continue
          val data = codec.getOutputBuffer(index) ?: throw IllegalStateException("no encoder output buffer")
          // The codec's setup bytes are in the track format already.
          if (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) info.size = 0
          if (info.size > 0 && muxing) {
            data.position(info.offset)
            data.limit(info.offset + info.size)
            muxer.writeSampleData(track, data, info)
          }
          codec.releaseOutputBuffer(index, false)
          if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) {
            outputDone = true
            break
          }
        }
      }
    } finally {
      runCatching { codec.stop() }
      codec.release()
      if (muxing) runCatching { muxer.stop() }
      muxer.release()
    }
  }
}

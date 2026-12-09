// SPDX-License-Identifier: GPL-3.0-or-later
// OmniCam — privacy-first open-source camera. Original code; see NOTICE.

package app.omnicam.camera

import android.content.Context
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.MediaMuxer
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import app.omnicam.core.Core
import app.omnicam.core.Native
import app.omnicam.storage.MediaOutput
import java.io.File
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors

/**
 * Automatic time-lapse, modelled on the iPhone: one button, no speed setting, and the finished clip
 * stays short (about 20-40 s) however long you record, at a uniform speed.
 *
 * How:
 *  - Frames come from an ImageAnalysis stream (YUV) and are sampled every [intervalMs]
 *    (starting at 0.5 s = 15x). Only the sampled frames are encoded, so the work is tiny.
 *  - Every frame is encoded as a key frame (all-intra H.264) and appended to a cache file.
 *  - When the clip would pass 40 s (1200 frames at 30 fps), every other stored frame is dropped
 *    and the interval doubles (15x -> 30x -> 60x ...). Because all frames are key frames, dropping
 *    them needs no re-encoding, and the remaining frames stay evenly spaced.
 *  - On stop, the kept frames are written to an MP4 at 30 fps.
 * If an encoder refuses to make every frame a key frame, frames are never dropped (the clip then
 * simply keeps growing, at a speed that still doubles every 40 s of output).
 *
 * Stabilisation (a crop window that moves against hand shake), deflicker and the copy of each
 * frame into the encoder run in the Rust core (rust/core/src/lapse.rs).
 */
class TimelapseRecorder(private val ctx: Context) : ImageAnalysis.Analyzer {

    val executor: ExecutorService = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())

    private class Sample(val offset: Long, val size: Int, val key: Boolean)

    @Volatile var isRecording = false
        private set

    /** Current speed factor shown in the UI (15 = 15x faster than real time). */
    @Volatile var speed = 15
        private set

    @Volatile var keptFrames = 0
        private set

    private var intervalMs = START_INTERVAL_MS
    private var lastCaptureAt = 0L
    private var codec: MediaCodec? = null
    private var outFormat: MediaFormat? = null
    private var rotation = 0
    private var cache: RandomAccessFile? = null
    private var cacheFile: File? = null
    private var kept = ArrayList<Sample>()
    private var allKeyFrames = true
    private var frameLimit = MAX_FRAMES
    private var frameIndex = 0L
    @Volatile private var failed: String? = null
    private var configBytes: ByteArray? = null   // SPS/PPS, for encoders that never report an output format
    private var encW = 0
    private var encH = 0

    // Native stabiliser + deflicker state (rust/core/src/lapse.rs); 0 = none yet
    private var margin = 0
    private var stab = 0L

    companion object {
        const val START_INTERVAL_MS = 500L       // 2 frames per second of real time = 15x
        const val OUTPUT_FPS = 30
        const val MAX_FRAMES = 40 * OUTPUT_FPS   // 40 s; halving brings it back to 20 s
        private const val MIME = MediaFormat.MIMETYPE_VIDEO_AVC
    }

    fun start() {
        if (isRecording) return   // a quick double tap must not start a second clip
        isRecording = true
        executor.execute {
            resetState()
            val f = File(ctx.cacheDir, "timelapse_${System.currentTimeMillis()}.h264")
            cacheFile = f
            cache = RandomAccessFile(f, "rw")
        }
    }

    private fun resetState() {
        intervalMs = START_INTERVAL_MS
        speed = (START_INTERVAL_MS * OUTPUT_FPS / 1000).toInt()
        lastCaptureAt = 0L
        kept = ArrayList()
        keptFrames = 0
        allKeyFrames = true
        frameLimit = MAX_FRAMES
        frameIndex = 0
        failed = null
        outFormat = null
        configBytes = null
        freeStabiliser()
    }

    private fun freeStabiliser() {
        val h = stab
        stab = 0L
        if (h != 0L) runCatching { Native.lapseFree(h) }
    }

    /** True once the encoder failed while recording; the engine then stops and saves what was captured. */
    val hasFailed: Boolean get() = isRecording && failed != null

    override fun analyze(image: ImageProxy) {
        try {
            if (!isRecording || failed != null || cache == null) return
            val now = SystemClock.elapsedRealtime()
            if (lastCaptureAt != 0L && now - lastCaptureAt < intervalMs) return
            // Keep an even rhythm (frame arrival delay must not add up), but resync after a long gap
            lastCaptureAt = if (lastCaptureAt == 0L || now - lastCaptureAt >= 2 * intervalMs) now else lastCaptureAt + intervalMs
            val c = codec ?: createEncoder(image) ?: return
            val y = image.planes[0]
            val packed = Native.lapseAnalyze(stab, y.buffer, y.rowStride, image.width, image.height)
            val ox = (packed shr 32).toInt()
            val oy = packed.toInt()
            encodeFrame(c, image, ox, oy)
            drain(c, endOfStream = false)
            decimateIfNeeded()
        } catch (e: Exception) {
            failed = e.message ?: "encoder error"
        } finally {
            image.close()
        }
    }

    private fun createEncoder(image: ImageProxy): MediaCodec? {
        if (!Native.loaded) error("OmniCam's image library is missing; please reinstall the app")
        rotation = image.imageInfo.rotationDegrees
        // 6 % on each side is kept in reserve so the crop window can move to cancel hand shake
        val (m, w0, h0) = Core.lapseEncoderSize(image.width, image.height)
        margin = m
        var w = w0
        var h = h0
        stab = Native.lapseNew(margin)
        val c = MediaCodec.createEncoderByType(MIME)
        // Some (older) encoders only take sizes aligned to 16: crop a few lines rather than fail
        val caps = runCatching { c.codecInfo.getCapabilitiesForType(MIME) }.getOrNull()
        val video = caps?.videoCapabilities
        if (video != null && !video.isSizeSupported(w, h)) {
            val w16 = w and 15.inv()
            val h16 = h and 15.inv()
            if (video.isSizeSupported(w16, h16)) { w = w16; h = h16 }
        }
        if (caps != null && MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420Flexible !in caps.colorFormats) {
            c.release()
            error("this phone's video encoder does not accept camera frames")
        }
        encW = w
        encH = h
        val bitrate = Core.timelapseBitrate(w, h)
        fun format(iFrameInterval: Int) = MediaFormat.createVideoFormat(MIME, w, h).apply {
            setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420Flexible)
            setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
            setInteger(MediaFormat.KEY_FRAME_RATE, OUTPUT_FPS)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, iFrameInterval)   // 0 = every frame is a key frame
        }
        try {
            try {
                c.configure(format(0), null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            } catch (e: Exception) {
                c.reset()
                c.configure(format(1), null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            }
            c.start()
        } catch (e: Exception) {
            runCatching { c.release() }   // otherwise each failed attempt leaks a hardware encoder
            throw e
        }
        codec = c
        return c
    }

    private fun encodeFrame(c: MediaCodec, image: ImageProxy, ox: Int, oy: Int) {
        // Ask for a key frame every time, in case the encoder ignored I-frame interval 0
        runCatching { c.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0) }) }
        val idx = c.dequeueInputBuffer(200_000)
        if (idx < 0) return   // encoder busy: skip this sample
        val dst = c.getInputImage(idx) ?: error("encoder has no image input")
        copyYuv(image, dst, ox, oy)
        val pts = frameIndex * 1_000_000L / OUTPUT_FPS
        frameIndex++
        c.queueInputBuffer(idx, 0, dst.width * dst.height * 3 / 2, pts, 0)
    }

    /**
     * Copies the window at (ox, oy) of a YUV_420_888 frame into the encoder's input image, whatever the
     * plane layouts are, applying the deflicker curve to luma (in the Rust core).
     */
    private fun copyYuv(src: ImageProxy, dst: android.media.Image, ox: Int, oy: Int) {
        val w = minOf(src.width - ox, dst.width) and 1.inv()
        val h = minOf(src.height - oy, dst.height) and 1.inv()
        for (p in 0 until 3) {
            val sp = src.planes[p]
            val dp = dst.planes[p]
            Native.lapseCopyPlane(
                stab, sp.buffer, sp.rowStride, sp.pixelStride, dp.buffer, dp.rowStride, dp.pixelStride,
                if (p == 0) w else w / 2, if (p == 0) h else h / 2,
                if (p == 0) ox else ox / 2, if (p == 0) oy else oy / 2, p == 0,
            )
        }
    }

    private fun drain(c: MediaCodec, endOfStream: Boolean) {
        val info = MediaCodec.BufferInfo()
        var emptyPolls = 0
        while (true) {
            val idx = try {
                c.dequeueOutputBuffer(info, if (endOfStream) 100_000 else 10_000)
            } catch (e: IllegalStateException) {
                return
            }
            when {
                idx == MediaCodec.INFO_TRY_AGAIN_LATER -> {
                    // Never wait forever for end-of-stream: some encoders drop it (about 3 s max)
                    if (!endOfStream || ++emptyPolls > 30) return
                }
                idx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED -> outFormat = c.outputFormat
                idx >= 0 -> {
                    val buf: ByteBuffer? = c.getOutputBuffer(idx)
                    if (buf == null) { c.releaseOutputBuffer(idx, false); continue }
                    val isConfig = info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0
                    if (isConfig && info.size > 0) {
                        configBytes = ByteArray(info.size).also { buf.position(info.offset); buf.get(it) }
                    }
                    if (!isConfig && info.size > 0) {
                        val key = info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0
                        if (!key) allKeyFrames = false
                        val bytes = ByteArray(info.size)
                        buf.position(info.offset); buf.get(bytes)
                        val f = cache!!
                        val off = f.length()
                        f.seek(off); f.write(bytes)
                        kept.add(Sample(off, info.size, key))
                        keptFrames = kept.size
                    }
                    c.releaseOutputBuffer(idx, false)
                    if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) return
                }
            }
        }
    }

    /** Keeps the clip between ~20 and 40 s: drop every other frame and double the interval. */
    private fun decimateIfNeeded() {
        if (kept.size < frameLimit) return
        if (allKeyFrames) {
            kept = ArrayList(kept.filterIndexed { i, _ -> i % 2 == 0 })
            keptFrames = kept.size
        } else {
            // This encoder does not make every frame a key frame, so frames cannot be dropped:
            // allow another 40 s before doubling again (otherwise the interval would explode)
            frameLimit += MAX_FRAMES
        }
        intervalMs *= 2
        speed = (intervalMs * OUTPUT_FPS / 1000).toInt()
    }

    /** Finishes the clip. [onResult] runs on the main thread with the saved video, or null. */
    fun stop(onResult: (Uri?, String?) -> Unit) {
        executor.execute {
            if (!isRecording) { main.post { onResult(null, null) }; return@execute }
            isRecording = false
            var uri: Uri? = null
            var err = failed
            try {
                // After an encoder failure the codec is unusable; the frames encoded so far are still saved
                if (err == null) codec?.let { c ->
                    val idx = c.dequeueInputBuffer(500_000)
                    if (idx >= 0) c.queueInputBuffer(idx, 0, 0, frameIndex * 1_000_000L / OUTPUT_FPS, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
                    drain(c, endOfStream = true)
                }
            } catch (e: Exception) {
                err = err ?: (e.message ?: "encoder error")
            }
            try {
                if (kept.isNotEmpty()) uri = runCatching { writeMp4() }.getOrNull()
                if (uri != null) err = null
                else err = if (kept.isEmpty()) "Recording too short" else "Could not save the time-lapse"
            } catch (e: Exception) {
                err = e.message ?: "Could not save the time-lapse"
            } finally {
                runCatching { codec?.stop() }
                runCatching { codec?.release() }
                codec = null
                runCatching { cache?.close() }
                cache = null
                cacheFile?.delete()
                cacheFile = null
                freeStabiliser()
            }
            main.post { onResult(uri, err) }
        }
    }

    /**
     * Output format for the muxer. Normally reported by the encoder; otherwise rebuilt from its
     * codec-config buffer (SPS/PPS), as older devices did.
     */
    private fun muxerFormat(): MediaFormat? {
        outFormat?.let { return it }
        val cfg = configBytes ?: return null
        val starts = ArrayList<Int>()
        var i = 0
        while (i + 3 < cfg.size) {
            if (cfg[i] == 0.toByte() && cfg[i + 1] == 0.toByte() && cfg[i + 2] == 0.toByte() && cfg[i + 3] == 1.toByte()) {
                starts += i; i += 4
            } else i++
        }
        if (starts.size < 2) return null
        val sps = cfg.copyOfRange(starts[0], starts[1])
        val pps = cfg.copyOfRange(starts[1], cfg.size)
        return MediaFormat.createVideoFormat(MIME, encW, encH).apply {
            setByteBuffer("csd-0", ByteBuffer.wrap(sps))
            setByteBuffer("csd-1", ByteBuffer.wrap(pps))
        }
    }

    private fun writeMp4(): Uri? {
        val format = muxerFormat() ?: return null
        if (kept.isEmpty()) return null
        val (uri, fd) = MediaOutput.newPendingVideo(ctx, MediaOutput.stamp(), "LAPSE") ?: return null
        var ok = false
        var muxer: MediaMuxer? = null
        try {
            val m = MediaMuxer(fd.fileDescriptor, MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4)
            muxer = m
            m.setOrientationHint(rotation)
            val track = m.addTrack(format)
            m.start()
            val f = cache!!
            val info = MediaCodec.BufferInfo()
            val buf = ByteBuffer.allocate(kept.maxOf { it.size })
            kept.forEachIndexed { i, s ->
                val bytes = ByteArray(s.size)
                f.seek(s.offset); f.readFully(bytes)
                buf.clear(); buf.put(bytes); buf.flip()
                info.set(0, s.size, i * 1_000_000L / OUTPUT_FPS, if (s.key) MediaCodec.BUFFER_FLAG_KEY_FRAME else 0)
                m.writeSampleData(track, buf, info)
            }
            m.stop()
            m.release()
            ok = true
        } finally {
            if (!ok) runCatching { muxer?.release() }
            runCatching { fd.close() }
            if (ok) MediaOutput.finishPendingVideo(ctx, uri) else runCatching { ctx.contentResolver.delete(uri, null, null) }
        }
        return if (ok) uri else null
    }

    fun release() {
        executor.execute {
            runCatching { codec?.release() }
            codec = null
            runCatching { cache?.close() }
            cacheFile?.delete()
            freeStabiliser()
        }
        executor.shutdown()
    }
}

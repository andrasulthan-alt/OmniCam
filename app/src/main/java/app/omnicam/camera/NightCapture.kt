// SPDX-License-Identifier: GPL-3.0-or-later
// OmniCam — privacy-first open-source camera. Original code; see NOTICE.

package app.omnicam.camera

import android.graphics.ImageFormat
import android.graphics.Rect
import android.graphics.YuvImage
import android.os.SystemClock
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import app.omnicam.core.Native
import java.io.ByteArrayOutputStream
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors

/**
 * NIGHT mode: collects a burst of full-size frames from the camera stream and hands them to the
 * Rust core (rust/core/src/merge.rs), which aligns and averages them like HDR+ / Night Sight and
 * tones the result. Here only the frames are passed along and the result is turned into a JPEG.
 *
 * Between shots the analyzer just keeps a cheap running brightness, used to plan the burst.
 */
class NightCapture(private val onProgress: (Float) -> Unit) : ImageAnalysis.Analyzer {

    val executor: ExecutorService = Executors.newSingleThreadExecutor()

    class Result(val jpeg: ByteArray, val rotationDegrees: Int, val frames: Int)

    private class Request(
        val id: Int, val frames: Int, val evShift: Float, val night: Boolean, val startAfter: Long,
        val done: (Result?) -> Unit,
    )

    /** Average brightness of the latest frames (0..255). */
    @Volatile var meanLuma = 128f
        private set

    @Volatile private var request: Request? = null
    private var nextId = 0
    private var lastMean = 0L

    // Only touched on [executor]
    private var handle = 0L
    private var forId = -1
    private var count = 0
    private var misses = 0
    private var w = 0
    private var h = 0
    private var rotation = 0

    /**
     * Starts a burst of [frames]. Frames arriving within [settleMs] are skipped (exposure is still
     * changing). [done] runs on the analysis thread with the JPEG, or null if it failed.
     */
    fun capture(frames: Int, evShift: Float, night: Boolean, settleMs: Long, done: (Result?) -> Unit) {
        request = Request(++nextId, frames.coerceIn(2, 15), evShift, night, SystemClock.elapsedRealtime() + settleMs, done)
    }

    fun cancel() {
        request = null
        runCatching { executor.execute { free() } }
    }

    private fun free() {
        val hdl = handle
        handle = 0L
        forId = -1
        count = 0
        misses = 0
        if (hdl != 0L) runCatching { Native.mergeFree(hdl) }
    }

    override fun analyze(image: ImageProxy) {
        var current: Request? = null   // a burst in progress that must always get an answer
        try {
            val y = image.planes[0]
            val now = SystemClock.elapsedRealtime()
            if (now - lastMean > 250 && Native.loaded) {
                lastMean = now
                meanLuma = Native.lumaMean(y.buffer, y.rowStride, y.pixelStride, image.width, image.height)
            }
            val r = request ?: run { if (handle != 0L) free(); return }
            if (!Native.loaded) { request = null; r.done(null); return }
            if (now < r.startAfter) return
            current = r
            if (forId != r.id) {
                free()
                w = image.width and 1.inv()
                h = image.height and 1.inv()
                rotation = image.imageInfo.rotationDegrees
                handle = Native.mergeNew(w, h)
                forId = r.id
                if (handle == 0L) { request = null; r.done(null); return }
            }
            val u = image.planes[1]
            val v = image.planes[2]
            if (Native.mergeAdd(handle, y.buffer, y.rowStride, u.buffer, v.buffer, u.rowStride, u.pixelStride)) {
                count++
            } else if (++misses > r.frames) {
                // The merger keeps refusing these frames (too small or cut short): give up now
                fail(r)
                current = null
                return
            }
            onProgress(count.toFloat() / r.frames)
            if (count < r.frames) return

            if (request === r) request = null
            val out = ByteArray(w * h * 3 / 2)
            val ok = Native.mergeFinish(handle, r.evShift, r.night, out)
            val merged = count
            free()
            if (!ok) { current = null; r.done(null); return }
            val jpeg = ByteArrayOutputStream(w * h / 3).use { bos ->
                YuvImage(out, ImageFormat.NV21, w, h, null).compressToJpeg(Rect(0, 0, w, h), 95, bos)
                bos.toByteArray()
            }
            current = null
            r.done(Result(jpeg, rotation, merged))
        } catch (_: OutOfMemoryError) {
            fail(current)
        } catch (_: Exception) {
            fail(current)
        } finally {
            image.close()
        }
    }

    private fun fail(r: Request?) {
        if (r != null && request === r) request = null
        free()
        r?.done?.invoke(null)
    }

    fun release() {
        request = null
        runCatching { executor.execute { free() } }
        executor.shutdown()
    }
}

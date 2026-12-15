// SPDX-License-Identifier: GPL-3.0-or-later
// OmniCam — privacy-first open-source camera. Original code; see NOTICE.

package app.omnicam.camera

import android.graphics.Bitmap
import android.os.SystemClock
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import app.omnicam.core.Native

class ScopeFrame(val histogram: IntArray, val overlay: ImageBitmap?)

/**
 * PRO helpers: luma histogram, zebra (blown highlights) and focus peaking. The pixel work runs in
 * the Rust core (rust/core/src/scope.rs); this class only hands over the camera's Y plane.
 */
class ScopeAnalyzer(private val onFrame: (ScopeFrame) -> Unit) : ImageAnalysis.Analyzer {

    @Volatile var histogram = true
    @Volatile var zebra = false
    @Volatile var peaking = false
    /** Front camera: the viewfinder is mirrored, so the overlay is mirrored too. */
    @Volatile var mirror = false

    private var lastEmit = 0L
    private var pixels = IntArray(0)
    // Overlay bitmaps are reused in turn instead of a new one ~16 times a second: the screen draws
    // one while the next is filled, and a bitmap is only written again two frames later.
    private val ring = arrayOfNulls<Bitmap>(3)
    private var slot = 0

    override fun analyze(image: ImageProxy) {
        try {
            if (!Native.loaded || (!histogram && !zebra && !peaking)) return
            val now = SystemClock.elapsedRealtime()
            if (now - lastEmit < 60) return
            lastEmit = now

            val plane = image.planes[0]
            val rot = image.imageInfo.rotationDegrees
            val cols = image.width / STEP
            val rows = image.height / STEP
            val swap = rot == 90 || rot == 270
            val outW = if (swap) rows else cols
            val outH = if (swap) cols else rows
            val wantOverlay = zebra || peaking
            if (wantOverlay && pixels.size != outW * outH) pixels = IntArray(outW * outH)
            val flags = (if (zebra) 1 else 0) or (if (peaking) 2 else 0) or (if (mirror) 4 else 0)
            val hist = IntArray(BINS)
            val any = Native.scope(
                plane.buffer, plane.rowStride, plane.pixelStride, image.width, image.height,
                rot, flags, hist, if (wantOverlay) pixels else null,
            )
            val overlay = if (wantOverlay && any) {
                val i = slot
                slot = (slot + 1) % ring.size
                val bmp = ring[i]?.takeIf { it.width == outW && it.height == outH }
                    ?: Bitmap.createBitmap(outW, outH, Bitmap.Config.ARGB_8888).also { ring[i] = it }
                bmp.setPixels(pixels, 0, outW, 0, 0, outW, outH)
                bmp.asImageBitmap()
            } else null
            onFrame(ScopeFrame(hist, overlay))
        } catch (_: Exception) {
        } finally {
            image.close()
        }
    }

    companion object {
        const val BINS = 64
        private const val STEP = 4
    }
}

/**
 * QR and barcode scanner. Decoding runs in the Rust core with rxing, a Rust port of ZXing
 * (Apache-2.0): no Google Play Services, nothing leaves the phone.
 */
class QrAnalyzer(private val onResult: (text: String, format: String) -> Unit) : ImageAnalysis.Analyzer {

    /** True while a result card is shown: no decoding work under it. */
    @Volatile var paused = false
    private var handle = 0L

    override fun analyze(image: ImageProxy) {
        try {
            if (paused || !Native.loaded) return
            if (handle == 0L) handle = Native.qrNew()
            if (handle == 0L) return
            val plane = image.planes[0]
            val sideways = image.imageInfo.rotationDegrees.let { it == 90 || it == 270 }
            val hit = Native.qrScan(handle, plane.buffer, plane.rowStride, image.width, image.height, sideways) ?: return
            val nl = hit.indexOf('\n')
            if (nl > 0) onResult(hit.substring(nl + 1), hit.substring(0, nl))
        } catch (_: Exception) {
        } finally {
            image.close()
        }
    }

    /** Frees the native reader; call from the analysis thread or after analysis stopped. */
    fun release() {
        val h = handle
        handle = 0L
        if (h != 0L) runCatching { Native.qrFree(h) }
    }
}

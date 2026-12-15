// SPDX-License-Identifier: GPL-3.0-or-later
// OmniCam — privacy-first open-source camera. Original code; see NOTICE.

package app.omnicam.core

import java.nio.ByteBuffer

/**
 * The Rust core (libomnicam.so, sources in rust/). Every decision and all pixel work happen there;
 * Kotlin keeps only what needs Android itself (CameraX/Camera2, encoders, MediaStore, screens).
 *
 * ByteBuffers must be direct (camera planes and encoder inputs are). Handles returned by the
 * `*New` functions are freed with the matching `*Free`, and each handle is used from one thread.
 */
object Native {
    /** False only if the library could not be loaded (a broken install); callers then fall back. */
    val loaded: Boolean = runCatching { System.loadLibrary("omnicam") }.isSuccess

    @JvmStatic external fun call(op: String, args: String): String

    @JvmStatic external fun scope(
        y: ByteBuffer, rowStride: Int, pixelStride: Int, width: Int, height: Int,
        rotation: Int, flags: Int, hist: IntArray, overlay: IntArray?,
    ): Boolean

    /** Time-lapse rhythm: new reference time if the frame at [nowMs] is kept, else -1. */
    @JvmStatic external fun lapseDue(nowMs: Long, lastMs: Long, intervalMs: Long): Long

    /** One gyroscope sample for the tap-to-focus hold; infinity once the phone faces a new scene. */
    @JvmStatic external fun sceneStep(turned: Double, dtNs: Long, x: Float, y: Float, z: Float): Double

    @JvmStatic external fun lumaMean(y: ByteBuffer, rowStride: Int, pixelStride: Int, width: Int, height: Int): Float

    @JvmStatic external fun qrNew(): Long
    @JvmStatic external fun qrFree(handle: Long)
    @JvmStatic external fun qrScan(handle: Long, y: ByteBuffer, rowStride: Int, width: Int, height: Int, sideways: Boolean): String?

    @JvmStatic external fun lapseNew(margin: Int): Long
    @JvmStatic external fun lapseFree(handle: Long)
    @JvmStatic external fun lapseAnalyze(handle: Long, y: ByteBuffer, rowStride: Int, width: Int, height: Int): Long
    @JvmStatic external fun lapseCopyPlane(
        handle: Long, src: ByteBuffer, sRow: Int, sPix: Int, dst: ByteBuffer, dRow: Int, dPix: Int,
        pw: Int, ph: Int, sx: Int, sy: Int, useLut: Boolean,
    )

    @JvmStatic external fun mergeNew(width: Int, height: Int): Long
    @JvmStatic external fun mergeFree(handle: Long)
    @JvmStatic external fun mergeAdd(handle: Long, y: ByteBuffer, yRow: Int, u: ByteBuffer, v: ByteBuffer, uvRow: Int, uvPix: Int): Boolean
    @JvmStatic external fun mergeFrames(handle: Long): Int
    @JvmStatic external fun mergeFinish(handle: Long, evShift: Float, night: Boolean, out: ByteArray): Boolean
}

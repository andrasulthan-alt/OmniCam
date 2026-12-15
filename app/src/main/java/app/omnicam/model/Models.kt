// SPDX-License-Identifier: GPL-3.0-or-later
// OmniCam — privacy-first open-source camera. Original code; see NOTICE.

package app.omnicam.model

import android.hardware.camera2.CaptureRequest
import android.net.Uri
import androidx.camera.core.ImageCapture
import androidx.camera.video.Quality
import app.omnicam.core.Core

enum class Mode(val label: String) {
    PHOTO("PHOTO"), NIGHT("NIGHT"), PRO("PRO"), VIDEO("VIDEO"), SLOWMO("SLO-MO"), TIMELAPSE("TIME-LAPSE"), QR("QR");

    val isVideo: Boolean get() = this == VIDEO || this == SLOWMO || this == TIMELAPSE
}

/** High-speed (slow-motion) recording state. Frames are captured at [fps] and played back at 30 fps. */
data class SlowMoUi(
    val qualities: List<Quality> = emptyList(),
    val quality: Quality? = null,
    val rates: List<Int> = emptyList(),
    val fps: Int = 0,
    /** True when recording through OmniCam's own Camera2 high-speed recorder instead of CameraX. */
    val camera2: Boolean = false,
    /** Camera2 path: exact high-speed stream size (landscape) the preview surface must use. */
    val size: android.util.Size? = null,
)

enum class PhotoFormat(val label: String, val outputFormat: Int) {
    JPEG("JPEG", ImageCapture.OUTPUT_FORMAT_JPEG),
    ULTRA_HDR("Ultra HDR", ImageCapture.OUTPUT_FORMAT_JPEG_ULTRA_HDR),
    RAW("RAW (DNG)", ImageCapture.OUTPUT_FORMAT_RAW),
    RAW_JPEG("RAW+JPEG", ImageCapture.OUTPUT_FORMAT_RAW_JPEG);

    val hasRaw: Boolean get() = this == RAW || this == RAW_JPEG
}

enum class GridType(val label: String) {
    OFF("Off"), THIRDS("3×3"), GRID4("4×4"), GOLDEN("Golden")
}


/** CameraX quality constant ⇄ name used by the Rust core. */
fun qualityName(q: Quality?): String? = when (q) {
    Quality.UHD -> "UHD"
    Quality.FHD -> "FHD"
    Quality.HD -> "HD"
    Quality.SD -> "SD"
    else -> null
}

fun qualityOf(name: String?): Quality? = when (name) {
    "UHD" -> Quality.UHD
    "FHD" -> Quality.FHD
    "HD" -> Quality.HD
    "SD" -> Quality.SD
    else -> null
}

fun qualityLabel(q: Quality): String = Core.qualityLabel(qualityName(q) ?: q.toString())

fun awbLabel(mode: Int): String = Core.awbLabel(mode)

/** 1/250, 0.5s, 2s; f/1.8 (always with a dot) */
fun formatAperture(f: Float): String = Core.aperture(f)

fun formatShutter(ns: Long): String = Core.shutter(ns)

data class LensOption(
    val id: String,
    val front: Boolean,
    /** 35 mm equivalent focal length; 0 when unknown */
    val eqMm: Float,
) {
    val label: String = Core.lensLabel(id, eqMm)
}

data class ManualState(
    val exposureManual: Boolean = false,
    val iso: Int = 100,
    val exposureNs: Long = 16_000_000L,
    val focusManual: Boolean = false,
    /** 0 = infinity, minFocusDiopter = closest */
    val focusDiopter: Float = 0f,
    val awbMode: Int = CaptureRequest.CONTROL_AWB_MODE_AUTO,
    val evIndex: Int = 0,
    /** Lens f-number for variable-aperture cameras (e.g. Galaxy S9: f/1.5, f/2.4). 0 = camera default. */
    val aperture: Float = 0f,
)

data class ManualRanges(
    val manualSensor: Boolean,
    val isoMin: Int,
    val isoMax: Int,
    val expMinNs: Long,
    val expMaxNs: Long,
    val minFocusDiopter: Float,
    val evMin: Int,
    val evMax: Int,
    val evStep: Float,
    val evSupported: Boolean,
    val awbModes: List<Int>,
    /** Available f-numbers; more than one means the lens has a variable aperture. */
    val apertures: List<Float> = emptyList(),
    /** Optical image stabilization available on this lens. */
    val ois: Boolean = false,
) {
    val variableAperture: Boolean get() = apertures.size > 1

    val manualFocus: Boolean get() = minFocusDiopter > 0f

    // Log-scale slider positions (each step the same number of stops), computed in the Rust core
    fun isoAt(f: Float): Int = Core.isoAt(f, isoMin, isoMax)

    fun isoFrac(iso: Int): Float = Core.isoFrac(iso, isoMin, isoMax)

    fun expAt(f: Float): Long = Core.expAt(f, expMinNs, expMaxNs)

    fun expFrac(ns: Long): Float = Core.expFrac(ns, expMinNs, expMaxNs)
}

data class ScopeSettings(
    val histogram: Boolean = true,
    val zebra: Boolean = false,
    val peaking: Boolean = false,
)

data class VideoUi(
    val qualities: List<Quality> = emptyList(),
    val quality: Quality? = null,
    val fps: Int = 30,
    val fps60Ok: Boolean = false,
    val hdr: Boolean = false,
    val hdrOk: Boolean = false,
    /** On by default like stock camera apps; turned off automatically if the phone rejects it. */
    val stab: Boolean = true,
    val stabOk: Boolean = false,
    val mic: Boolean = true,
)

data class FocusRing(val x: Float, val y: Float, val stamp: Long)
data class QrHit(val text: String, val format: String)

/** Live sensor values (ISO, shutter, focus), kept apart so they do not recompose the whole UI. */
data class Readout(val iso: Int = 0, val expNs: Long = 0L, val focusDiopter: Float = 0f, val aperture: Float = 0f)

data class CamUi(
    val ready: Boolean = false,
    val mode: Mode = Mode.PHOTO,
    val front: Boolean = false,
    val lensId: String? = null,
    val lenses: List<LensOption> = emptyList(),

    val zoom: Float = 1f,
    val minZoom: Float = 1f,
    val maxZoom: Float = 1f,

    val hasFlash: Boolean = false,
    val flash: Int = ImageCapture.FLASH_MODE_OFF,
    val torch: Boolean = false,
    val timer: Int = 0,
    val burst: Int = 1,
    val countdown: Int = 0,
    val busy: Boolean = false,

    val format: PhotoFormat = PhotoFormat.JPEG,
    val formats: List<PhotoFormat> = listOf(PhotoFormat.JPEG),
    /** Screen-as-flash for photo capture, offered when the active camera has no physical flash (e.g. front camera). */
    val screenFlash: Boolean = false,
    /** Quick brightness (exposure compensation index) for PHOTO/VIDEO, iPhone-style. PRO has its own. */
    val ev: Int = 0,
    /** Time-lapse: current automatic speed (15 = 15x) and the length of the clip so far, in frames. */
    val lapseSpeed: Int = 15,
    val lapseFrames: Int = 0,

    val manual: ManualState = ManualState(),
    val ranges: ManualRanges? = null,
    val scope: ScopeSettings = ScopeSettings(),

    val video: VideoUi = VideoUi(),
    val slowMo: SlowMoUi = SlowMoUi(),
    /** The current camera supports high-speed recording (enables the SLO-MO mode). */
    val slowMoOk: Boolean = false,
    val recording: Boolean = false,
    val paused: Boolean = false,
    val recordedMs: Long = 0L,
    /** NIGHT: share of the burst collected so far (0 = not capturing). */
    val nightProgress: Float = 0f,

    val lastUri: Uri? = null,
    /** Newest photo or video OmniCam saved before this session, shown in the thumbnail until the first shot. */
    val thumbUri: Uri? = null,
    val qr: QrHit? = null,
    val focusRing: FocusRing? = null,
    val message: String? = null,
)

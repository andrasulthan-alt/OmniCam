// SPDX-License-Identifier: GPL-3.0-or-later
// OmniCam — privacy-first open-source camera. Original code; see NOTICE.

package app.omnicam.camera

import android.content.Context
import android.graphics.ImageFormat
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CameraMetadata
import android.os.Build
import app.omnicam.core.Core
import org.json.JSONArray
import org.json.JSONObject

data class CameraReport(val id: String, val title: String, val lines: List<Pair<String, String>>)

/**
 * Like the "CameraX Info" app: what each camera on this phone really supports. Kotlin only reads the
 * Camera2 values; the Rust core (rust/core/src/inspect.rs) names them and writes the report.
 */
object CameraInspector {

    fun inspect(ctx: Context): List<CameraReport> {
        val cm = ctx.getSystemService(CameraManager::class.java) ?: return emptyList()
        val ids = runCatching { cm.cameraIdList }.getOrElse { return emptyList() }   // camera service unavailable
        return ids.mapNotNull { id -> runCatching { report(cm, id) }.getOrNull() }
    }

    private fun pair(a: Number?, b: Number?): Any = if (a != null && b != null) JSONArray().put(a).put(b) else JSONObject.NULL

    private fun report(cm: CameraManager, id: String): CameraReport {
        val c = cm.getCameraCharacteristics(id)
        val map = c.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
        fun maxSize(fmt: Int) = runCatching { map?.getOutputSizes(fmt) }.getOrNull()
            ?.maxByOrNull { it.width.toLong() * it.height }?.let { pair(it.width, it.height) } ?: JSONObject.NULL
        val vs = c.get(CameraCharacteristics.CONTROL_AVAILABLE_VIDEO_STABILIZATION_MODES) ?: IntArray(0)
        val sensor = c.get(CameraCharacteristics.SENSOR_INFO_PHYSICAL_SIZE)
        val pixels = c.get(CameraCharacteristics.SENSOR_INFO_PIXEL_ARRAY_SIZE)
        val iso = c.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
        val exp = c.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
        val zoom = if (Build.VERSION.SDK_INT >= 30) c.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE) else null
        val minFocus = c.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE)
        val ext = if (Build.VERSION.SDK_INT >= 31) {
            runCatching { cm.getCameraExtensionCharacteristics(id).supportedExtensions }.getOrNull()
        } else null
        fun floats(v: FloatArray?) = JSONArray().apply { v?.forEach { if (it.isFinite()) put(it.toDouble()) } }
        val facts = JSONObject()
            .put("id", id)
            .put("facing", c.get(CameraCharacteristics.LENS_FACING) ?: JSONObject.NULL)
            .put("level", c.get(CameraCharacteristics.INFO_SUPPORTED_HARDWARE_LEVEL) ?: JSONObject.NULL)
            .put("caps", JSONArray().apply { c.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES)?.forEach { put(it) } })
            .put("physical", JSONArray(c.physicalCameraIds.toList()))
            .put("focal", floats(c.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)))
            .put("sensor", if (sensor != null && sensor.width.isFinite() && sensor.height.isFinite()) pair(sensor.width.toDouble(), sensor.height.toDouble()) else JSONObject.NULL)
            .put("pixels", pair(pixels?.width, pixels?.height))
            .put("apertures", floats(c.get(CameraCharacteristics.LENS_INFO_AVAILABLE_APERTURES)))
            .put("iso", pair(iso?.lower, iso?.upper))
            .put("exp", pair(exp?.lower, exp?.upper))
            .put("min_focus", minFocus?.takeIf { it.isFinite() }?.toDouble() ?: JSONObject.NULL)
            .put("zoom", if (zoom != null && zoom.lower.isFinite() && zoom.upper.isFinite()) pair(zoom.lower.toDouble(), zoom.upper.toDouble()) else JSONObject.NULL)
            .put("flash", c.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true)
            .put("ois", c.get(CameraCharacteristics.LENS_INFO_AVAILABLE_OPTICAL_STABILIZATION)
                ?.contains(CameraMetadata.LENS_OPTICAL_STABILIZATION_MODE_ON) == true)
            .put("eis", vs.contains(CameraMetadata.CONTROL_VIDEO_STABILIZATION_MODE_ON))
            .put("preview_stab", Build.VERSION.SDK_INT >= 33 && vs.contains(CameraMetadata.CONTROL_VIDEO_STABILIZATION_MODE_PREVIEW_STABILIZATION))
            .put("max_jpeg", maxSize(ImageFormat.JPEG))
            .put("max_raw", maxSize(ImageFormat.RAW_SENSOR))
            .put("high_speed_fps", runCatching { map?.highSpeedVideoFpsRanges?.maxOfOrNull { it.upper } }.getOrNull() ?: JSONObject.NULL)
            .put("extensions", JSONArray().apply { ext?.forEach { put(it) } })
        val (title, rows) = Core.inspectReport(facts) ?: ("Camera $id" to emptyList())
        return CameraReport(id, title, rows)
    }
}

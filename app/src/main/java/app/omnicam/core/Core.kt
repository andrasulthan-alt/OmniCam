// SPDX-License-Identifier: GPL-3.0-or-later
// OmniCam — privacy-first open-source camera. Original code; see NOTICE.

package app.omnicam.core

import org.json.JSONArray
import org.json.JSONObject

/**
 * Typed calls into the Rust core's `call(op, json)`. Each function has a safe answer for the
 * (theoretical) case that the library is missing, so the camera keeps working.
 */
object Core {
    private fun raw(op: String, args: JSONObject = JSONObject()): String? =
        if (!Native.loaded) null
        else runCatching { Native.call(op, args.toString()) }.getOrNull()?.takeIf { !it.startsWith("{\"error\"") }

    private fun str(op: String, args: JSONObject, fallback: String): String =
        raw(op, args)?.let { runCatching { JSONArray("[$it]").getString(0) }.getOrNull() } ?: fallback

    private fun int(op: String, args: JSONObject): Int? =
        raw(op, args)?.takeIf { it != "null" }?.toDoubleOrNull()?.toInt()

    private fun long(op: String, args: JSONObject): Long? =
        raw(op, args)?.takeIf { it != "null" }?.toDoubleOrNull()?.toLong()

    private fun float(op: String, args: JSONObject): Float? =
        raw(op, args)?.toFloatOrNull()

    private fun bool(op: String, args: JSONObject, fallback: Boolean): Boolean =
        raw(op, args)?.toBooleanStrictOrNull() ?: fallback

    // JSONObject.put throws on NaN/Infinity (e.g. an uncalibrated sensor value): send null instead, the
    // Rust op then refuses the input and the caller's Kotlin fallback answers.
    private fun obj(vararg kv: Pair<String, Any?>) = JSONObject().apply {
        kv.forEach { (k, v) ->
            val safe = when (v) {
                null -> JSONObject.NULL
                is Double -> if (v.isFinite()) v else JSONObject.NULL
                is Float -> if (v.isFinite()) v.toDouble() else JSONObject.NULL
                else -> v
            }
            put(k, safe)
        }
    }

    // ── text ──
    fun qualityLabel(q: String) = str("format.quality", obj("quality" to q), q)
    fun awbLabel(mode: Int) = str("format.awb", obj("mode" to mode), "WB $mode")
    fun aperture(f: Float) = str("format.aperture", obj("f" to f.toDouble()), "—")
    fun shutter(ns: Long) = str("format.shutter", obj("ns" to ns), "—")
    fun time(ms: Long) = str("format.time", obj("ms" to ms), "00:00")
    fun lensLabel(id: String, mm: Float) = str("format.lens", obj("id" to id, "mm" to mm.toDouble()), "Cam $id")

    // ── PRO sliders ──
    fun isoAt(f: Float, min: Int, max: Int) = int("manual.iso_at", obj("f" to f.toDouble(), "min" to min, "max" to max)) ?: min
    fun isoFrac(iso: Int, min: Int, max: Int) = float("manual.iso_frac", obj("iso" to iso, "min" to min, "max" to max)) ?: 0f
    fun expAt(f: Float, min: Long, max: Long) = long("manual.exp_at", obj("f" to f.toDouble(), "min" to min, "max" to max)) ?: min
    fun expFrac(ns: Long, min: Long, max: Long) = float("manual.exp_frac", obj("ns" to ns, "min" to min, "max" to max)) ?: 0f
    fun clampEv(index: Int, min: Int, max: Int, supported: Boolean) =
        int("manual.clamp_ev", obj("index" to index, "min" to min, "max" to max, "supported" to supported)) ?: 0

    // ── video ──
    fun targetBitrate(quality: String?, fps: Int, tenBit: Boolean): Int? =
        quality?.let { int("video.target_bitrate", obj("quality" to it, "fps" to fps, "ten_bit" to tenBit)) }
    fun qualityForSize(w: Int, h: Int) = str("video.quality_for_size", obj("w" to w, "h" to h), "SD")
    fun slowMoBitrate(w: Int, h: Int, fps: Int, realtime: Int?, compat: Boolean) =
        int("video.slowmo_bitrate", obj("w" to w, "h" to h, "fps" to fps, "realtime" to realtime, "compat" to compat)) ?: 16_000_000
    fun timelapseBitrate(w: Int, h: Int) = int("video.timelapse_bitrate", obj("w" to w, "h" to h)) ?: 14_000_000
    fun stabilizationSafe(quality: String?, fps: Int) =
        bool("video.stabilization_safe", obj("quality" to quality, "fps" to fps), quality != "UHD" && fps != 60)
    fun orientationHint(sensor: Int, front: Boolean, deviceDeg: Int) =
        int("video.orientation_hint", obj("sensor" to sensor, "front" to front, "device_deg" to deviceDeg)) ?: sensor

    /** Next, less demanding video settings after the camera rejected a configuration, or null. */
    fun streamFallback(stab: Boolean, stabOk: Boolean, fps: Int, hdr: Boolean, quality: String?, qualities: List<String>, attempts: Int): JSONObject? {
        val v = obj("stab" to stab, "stab_ok" to stabOk, "fps" to fps, "hdr" to hdr, "quality" to quality, "qualities" to JSONArray(qualities))
        return raw("video.stream_fallback", obj("video" to v, "attempts" to attempts))
            ?.takeIf { it != "null" }?.let { runCatching { JSONObject(it) }.getOrNull() }
    }

    /** What to do after a slow-motion take failed to start: {"action": retry|compat|lower|unsupported, ...}. */
    fun slowMoStartFailed(step: String, retried: Boolean, compat: Boolean, fps: Int, rates: List<Int>): JSONObject =
        raw("video.slowmo_start_failed", obj("step" to step, "retried" to retried, "compat" to compat, "fps" to fps, "rates" to JSONArray(rates)))
            ?.let { runCatching { JSONObject(it) }.getOrNull() }
            ?: JSONObject().put("action", "retry").put("message", "Slow motion could not start, please try again")

    // ── orientation ──
    /** New Surface rotation for an orientation reading, or null to keep [current]. */
    fun rotationFor(deg: Int, current: Int): Int? = int("orient.rotation_for", obj("deg" to deg, "current" to current))
    fun surfaceDegrees(rotation: Int) = int("orient.surface_degrees", obj("rotation" to rotation)) ?: 0
    /** Horizon level: smoothed roll in degrees and whether to show it. */
    fun level(x: Float, y: Float, smooth: Float): Pair<Float, Boolean> =
        raw("orient.level", obj("x" to x.toDouble(), "y" to y.toDouble(), "smooth" to smooth.toDouble()))
            ?.let { runCatching { JSONArray(it).let { a -> a.getDouble(0).toFloat() to a.getBoolean(1) } }.getOrNull() }
            ?: (smooth to false)

    // ── privacy ──
    fun scrubTags(keepGps: Boolean): List<String> =
        raw("privacy.scrub_tags", obj("keep_gps" to keepGps))
            ?.let { runCatching { JSONArray(it).let { a -> List(a.length()) { i -> a.getString(i) } } }.getOrNull() }
            ?: ((if (keepGps) emptyList() else listOf("GPSLatitude", "GPSLatitudeRef", "GPSLongitude", "GPSLongitudeRef")) +
                listOf("Make", "Model"))

    fun outputAllowed(facts: JSONObject): Boolean = bool("privacy.output_allowed", facts, false)

    // ── time-lapse ──
    /** (margin, encoder width, encoder height) for a camera frame. */
    fun lapseEncoderSize(w: Int, h: Int): Triple<Int, Int, Int> =
        raw("lapse.encoder_size", obj("w" to w, "h" to h))
            ?.let { runCatching { JSONArray(it).let { a -> Triple(a.getInt(0), a.getInt(1), a.getInt(2)) } }.getOrNull() }
            ?: Triple(0, w and 15.inv(), h and 15.inv())

    // ── night ──
    data class NightPlan(val frames: Int, val ev: Float, val night: Boolean)

    fun nightPlan(meanLuma: Float, evSupported: Boolean): NightPlan =
        raw("night.plan", obj("mean_luma" to meanLuma.toDouble(), "ev_supported" to evSupported))
            ?.let { runCatching { JSONObject(it).let { o -> NightPlan(o.getInt("frames"), o.getDouble("ev").toFloat(), o.getBoolean("night")) } }.getOrNull() }
            ?: NightPlan(6, 0f, meanLuma < 80f)
}

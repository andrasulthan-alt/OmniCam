// SPDX-License-Identifier: GPL-3.0-or-later
// OmniCam — privacy-first open-source camera. Original code; see NOTICE.

package app.omnicam.core

import app.omnicam.model.LensOption
import app.omnicam.model.ManualRanges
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

    // ── camera facts (device.rs): Kotlin reads Camera2 values, Rust decides ──
    private fun pair(a: IntArray?) = a?.let { JSONArray().put(it[0]).put(it[1]) } ?: JSONObject.NULL
    private fun pairL(lo: Long?, hi: Long?) = if (lo != null && hi != null) JSONArray().put(lo).put(hi) else JSONObject.NULL
    private fun floats(v: FloatArray?) = JSONArray().apply { v?.forEach { if (it.isFinite()) put(it.toDouble()) } }
    private fun sizeArr(w: Float?, h: Float?) =
        if (w != null && h != null && w.isFinite() && h.isFinite()) JSONArray().put(w.toDouble()).put(h.toDouble()) else JSONObject.NULL

    /** One camera for [lenses]: id, front, BACKWARD_COMPATIBLE, focal lengths, physical sensor size (mm). */
    fun camFacts(id: String, front: Boolean, compat: Boolean, focal: FloatArray?, sensorW: Float?, sensorH: Float?): JSONObject =
        JSONObject().put("id", id).put("front", front).put("compat", compat).put("focal", floats(focal)).put("sensor", sizeArr(sensorW, sensorH))

    /** The cameras offered in the lens picker (depth-only sensors left out). */
    fun lenses(cams: List<JSONObject>): List<LensOption> =
        raw("camera.lenses", JSONObject().put("cams", JSONArray(cams)))?.let { r ->
            runCatching {
                val a = JSONArray(r)
                List(a.length()) { i -> a.getJSONObject(i).let { LensOption(it.getString("id"), it.getBoolean("front"), it.getDouble("eq_mm").toFloat()) } }
            }.getOrNull()
        } ?: cams.filter { it.optBoolean("compat") }.map { LensOption(it.optString("id"), it.optBoolean("front"), 0f) }

    /** Ranges the PRO controls may offer, from the raw Camera2 values. */
    fun manualRanges(
        iso: IntArray?, exp: LongArray?, minFocus: Float?, manualSensor: Boolean, awb: IntArray?, apertures: FloatArray?,
        ois: Boolean, evMin: Int, evMax: Int, evStep: Float, evSupported: Boolean,
    ): ManualRanges {
        val args = JSONObject()
            .put("iso", pair(iso)).put("exp", pairL(exp?.getOrNull(0), exp?.getOrNull(1)))
            .put("min_focus", minFocus?.takeIf { it.isFinite() }?.toDouble() ?: 0.0).put("manual_sensor", manualSensor)
            .put("awb", JSONArray().apply { awb?.forEach { put(it) } }).put("apertures", floats(apertures)).put("ois", ois)
            .put("ev", JSONArray().put(evMin).put(evMax)).put("ev_step", if (evStep.isFinite()) evStep.toDouble() else 0.0)
            .put("ev_supported", evSupported)
        return raw("camera.manual_ranges", args)?.let { r ->
            runCatching {
                val o = JSONObject(r)
                fun ints(k: String) = o.getJSONArray(k).let { a -> List(a.length()) { a.getInt(it) } }
                ManualRanges(
                    manualSensor = o.getBoolean("manual_sensor"),
                    isoMin = o.getInt("iso_min"), isoMax = o.getInt("iso_max"),
                    expMinNs = o.getLong("exp_min_ns"), expMaxNs = o.getLong("exp_max_ns"),
                    minFocusDiopter = o.getDouble("min_focus_diopter").toFloat(),
                    evMin = o.getInt("ev_min"), evMax = o.getInt("ev_max"),
                    evStep = o.getDouble("ev_step").toFloat(), evSupported = o.getBoolean("ev_supported"),
                    awbModes = ints("awb_modes"),
                    apertures = o.getJSONArray("apertures").let { a -> List(a.length()) { a.getDouble(it).toFloat() } },
                    ois = o.getBoolean("ois"),
                )
            }.getOrNull()
        } ?: ManualRanges(false, 100, 100, 1_000_000L, 1_000_000_000L, 0f, 0, 0, 0f, false, emptyList())
    }

    /** AE frame-rate range for NIGHT (lower, upper), or null to leave the camera's default. */
    fun nightFps(ranges: List<IntArray>): IntArray? =
        raw("camera.night_fps", JSONObject().put("ranges", JSONArray(ranges.map { JSONArray().put(it[0]).put(it[1]) })))
            ?.takeIf { it != "null" }
            ?.let { runCatching { JSONArray(it).let { a -> intArrayOf(a.getInt(0), a.getInt(1)) } }.getOrNull() }

    /** Slow-motion sizes, largest first, with their fixed rates: (width, height, rates). */
    fun highSpeed(sizes: List<Triple<Int, Int, List<IntArray>>>): List<Triple<Int, Int, List<Int>>> {
        val arg = JSONArray(sizes.map { (w, h, r) ->
            JSONObject().put("w", w).put("h", h).put("ranges", JSONArray(r.map { JSONArray().put(it[0]).put(it[1]) }))
        })
        return raw("camera.high_speed", JSONObject().put("sizes", arg))?.let { out ->
            runCatching {
                val a = JSONArray(out)
                List(a.length()) { i ->
                    a.getJSONObject(i).let { o -> Triple(o.getInt("w"), o.getInt("h"), o.getJSONArray("fps").let { f -> List(f.length()) { f.getInt(it) } }) }
                }
            }.getOrNull()
        } ?: emptyList()
    }

    /** CamcorderProfile.QUALITY_HIGH_SPEED_* whose bitrate suits a slow-motion clip of this height. */
    fun highSpeedProfile(height: Int) = int("camera.high_speed_profile", obj("h" to height)) ?: 2002

    /** Reaction to a thermal status change: (stop recordings, message to show or null). */
    fun thermal(last: Int, status: Int, recording: Boolean): Pair<Boolean, String?> =
        raw("camera.thermal", obj("last" to last, "status" to status, "recording" to recording))
            ?.let { runCatching { JSONObject(it).let { o -> o.getBoolean("stop") to o.optString("message").takeIf { m -> !o.isNull("message") && m.isNotEmpty() } } }.getOrNull() }
            ?: (false to null)

    fun nextTimer(t: Int) = int("camera.next_timer", obj("t" to t)) ?: 0
    fun nextBurst(n: Int) = int("camera.next_burst", obj("n" to n)) ?: 1
    fun nextFlash(mode: Int) = int("camera.next_flash", obj("mode" to mode)) ?: 2
    fun tapHoldSeconds(gyro: Boolean) = long("camera.tap_hold_s", obj("gyro" to gyro)) ?: 5L

    /** "Camera info" report (title, rows) from raw Camera2 values; null if it could not be made. */
    fun inspectReport(facts: JSONObject): Pair<String, List<Pair<String, String>>>? =
        raw("inspect.report", facts)?.let { r ->
            runCatching {
                val o = JSONObject(r)
                val rows = o.getJSONArray("rows")
                o.getString("title") to List(rows.length()) { i -> rows.getJSONArray(i).let { it.getString(0) to it.getString(1) } }
            }.getOrNull()
        }

    // ── time-lapse schedule ──
    data class LapseStart(val intervalMs: Long, val limit: Int, val fps: Int, val speed: Int)
    data class Decimate(val dropOdd: Boolean, val limit: Int, val intervalMs: Long, val speed: Int)

    fun lapseStart(): LapseStart =
        raw("lapse.start")?.let { runCatching { JSONObject(it).let { o -> LapseStart(o.getLong("interval"), o.getInt("limit"), o.getInt("fps"), o.getInt("speed")) } }.getOrNull() }
            ?: LapseStart(500L, 1200, 30, 15)

    /** Whether the frame arriving at [now] is kept, and the new reference time. */
    fun lapseDue(now: Long, last: Long, intervalMs: Long): Pair<Boolean, Long> =
        raw("lapse.due", obj("now" to now, "last" to last, "interval" to intervalMs))
            ?.let { runCatching { JSONObject(it).let { o -> o.getBoolean("capture") to o.getLong("last") } }.getOrNull() }
            ?: (true to now)

    fun lapseDecimate(kept: Int, limit: Int, allKey: Boolean, intervalMs: Long): Decimate =
        raw("lapse.decimate", obj("kept" to kept, "limit" to limit, "all_key" to allKey, "interval" to intervalMs))
            ?.let { runCatching { JSONObject(it).let { o -> Decimate(o.getBoolean("drop_odd"), o.getInt("limit"), o.getLong("interval_ms"), o.getInt("speed")) } }.getOrNull() }
            ?: Decimate(false, limit + 1200, intervalMs, (intervalMs * 30 / 1000).toInt())

    // ── file names ──
    private fun whenOf(c: java.util.Calendar) = obj(
        "y" to c.get(java.util.Calendar.YEAR), "mo" to c.get(java.util.Calendar.MONTH) + 1, "d" to c.get(java.util.Calendar.DAY_OF_MONTH),
        "h" to c.get(java.util.Calendar.HOUR_OF_DAY), "mi" to c.get(java.util.Calendar.MINUTE), "s" to c.get(java.util.Calendar.SECOND),
        "ms" to c.get(java.util.Calendar.MILLISECOND),
    )

    /** Time stamp for file names, e.g. 20261215_102730_123 (local time). */
    fun stamp(c: java.util.Calendar = java.util.Calendar.getInstance()) =
        str("storage.stamp", whenOf(c), c.timeInMillis.toString())

    /** EXIF DateTime, e.g. 2026:12:15 10:27:30 (local time). */
    fun exifTime(c: java.util.Calendar = java.util.Calendar.getInstance()) =
        str("storage.exif_time", whenOf(c), "")

    /** EXIF Orientation value for a picture turned by [rotationDeg] and, for mirrored selfies, flipped. */
    fun exifOrientation(rotationDeg: Int, mirror: Boolean) =
        int("storage.exif_orientation", obj("rotation" to rotationDeg, "mirror" to mirror)) ?: 1

    /** File name such as IMG_<stamp>_NIGHT.jpg; empty [ext] when MediaStore adds the extension. */
    fun fileName(prefix: String, stamp: String, suffix: String = "", ext: String = "") =
        str("storage.file_name", obj("prefix" to prefix, "stamp" to stamp, "suffix" to suffix, "ext" to ext),
            listOf(prefix, stamp, suffix).filter { it.isNotEmpty() }.joinToString("_") + if (ext.isEmpty()) "" else ".$ext")
}

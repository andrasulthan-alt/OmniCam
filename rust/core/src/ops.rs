// SPDX-License-Identifier: GPL-3.0-or-later
//! One entry point for the Android side: `call("module.name", json) -> json`. Pixel work has its
//! own functions in the JNI layer (no JSON for image data).

use crate::{device, format, inspect, lapse, manual, merge, orient, privacy, storage, video};
use serde_json::{json, Value};

fn s(v: &Value, k: &str) -> String {
    v.get(k)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}
fn i(v: &Value, k: &str) -> i64 {
    v.get(k).and_then(Value::as_i64).unwrap_or(0)
}
fn f(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or(0.0)
}
fn b(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool).unwrap_or(false)
}
/// Deserialises the whole argument object; missing fields take their defaults, bad input gives None.
fn parse<T: serde::de::DeserializeOwned>(v: &Value) -> Option<T> {
    serde_json::from_value(v.clone()).ok()
}
fn list<T: serde::de::DeserializeOwned>(v: &Value, k: &str) -> Vec<T> {
    v.get(k)
        .and_then(|x| serde_json::from_value(x.clone()).ok())
        .unwrap_or_default()
}

/// Runs `op` with JSON `args`. Errors come back as {"error": "..."}; never panics on bad input.
pub fn call(op: &str, args: &str) -> String {
    let a: Value = serde_json::from_str(args).unwrap_or(Value::Null);
    let out = match op {
        "core.version" => json!(env!("CARGO_PKG_VERSION")),

        "format.quality" => json!(format::quality_label(&s(&a, "quality"))),
        "format.awb" => json!(format::awb_label(i(&a, "mode") as i32)),
        "format.aperture" => json!(format::aperture(f(&a, "f") as f32)),
        "format.shutter" => json!(format::shutter(i(&a, "ns"))),
        "format.time" => json!(format::time(i(&a, "ms"))),
        "format.lens" => json!(format::lens_label(&s(&a, "id"), f(&a, "mm") as f32)),
        "format.ev" => json!(format::ev(i(&a, "index") as i32, f(&a, "step") as f32)),

        "manual.iso_at" => json!(manual::iso_at(
            f(&a, "f") as f32,
            i(&a, "min") as i32,
            i(&a, "max") as i32
        )),
        "manual.iso_frac" => json!(manual::iso_frac(
            i(&a, "iso") as i32,
            i(&a, "min") as i32,
            i(&a, "max") as i32
        )),
        "manual.exp_at" => json!(manual::exp_at(
            f(&a, "f") as f32,
            i(&a, "min"),
            i(&a, "max")
        )),
        "manual.exp_frac" => json!(manual::exp_frac(i(&a, "ns"), i(&a, "min"), i(&a, "max"))),
        "manual.clamp_ev" => json!(manual::clamp_ev(
            i(&a, "index") as i32,
            i(&a, "min") as i32,
            i(&a, "max") as i32,
            b(&a, "supported")
        )),

        "video.target_bitrate" => {
            json!(video::target_bitrate(
                &s(&a, "quality"),
                i(&a, "fps") as i32,
                b(&a, "ten_bit")
            ))
        }
        "video.quality_for_size" => json!(video::quality_for_size(
            i(&a, "w") as i32,
            i(&a, "h") as i32
        )),
        "video.slowmo_bitrate" => json!(video::slowmo_bitrate(
            i(&a, "w") as i32,
            i(&a, "h") as i32,
            i(&a, "fps") as i32,
            a.get("realtime").and_then(Value::as_i64).map(|v| v as i32),
            b(&a, "compat")
        )),
        "video.timelapse_bitrate" => json!(video::timelapse_bitrate(
            i(&a, "w") as i32,
            i(&a, "h") as i32
        )),
        "video.stabilization_safe" => json!(video::stabilization_safe(
            a.get("quality").and_then(Value::as_str),
            i(&a, "fps") as i32
        )),
        "video.stream_fallback" => {
            match serde_json::from_value::<video::VideoSettings>(a["video"].clone()) {
                Ok(v) => json!(video::stream_fallback(&v, i(&a, "attempts") as i32)),
                Err(e) => json!({ "error": e.to_string() }),
            }
        }
        "video.slowmo_start_failed" => {
            let rates: Vec<i32> = a["rates"]
                .as_array()
                .map(|r| {
                    r.iter()
                        .filter_map(Value::as_i64)
                        .map(|v| v as i32)
                        .collect()
                })
                .unwrap_or_default();
            json!(video::slowmo_start_failed(
                &s(&a, "step"),
                b(&a, "retried"),
                b(&a, "compat"),
                i(&a, "fps") as i32,
                &rates
            ))
        }
        "video.orientation_hint" => {
            json!(video::orientation_hint(
                i(&a, "sensor") as i32,
                b(&a, "front"),
                i(&a, "device_deg") as i32
            ))
        }

        "orient.rotation_for" => json!(orient::rotation_for(
            i(&a, "deg") as i32,
            i(&a, "current") as i32
        )),
        "orient.level" => {
            let (roll, valid) =
                orient::level(f(&a, "x") as f32, f(&a, "y") as f32, f(&a, "smooth") as f32);
            json!([roll, valid])
        }
        "lapse.encoder_size" => {
            let (m, w, h) = lapse::encoder_size(i(&a, "w") as i32, i(&a, "h") as i32);
            json!([m, w, h])
        }
        "orient.surface_degrees" => json!(orient::surface_degrees(i(&a, "rotation") as i32)),

        "privacy.scrub_tags" => json!(privacy::scrub_tags(b(&a, "keep_gps"))),
        "privacy.output_allowed" => match serde_json::from_value::<privacy::OutputFacts>(a.clone())
        {
            Ok(facts) => json!(privacy::output_allowed(&facts)),
            Err(_) => json!(false),
        },

        "night.plan" => {
            let (frames, ev, night) = merge::plan(f(&a, "mean_luma") as f32, b(&a, "ev_supported"));
            json!({ "frames": frames, "ev": ev, "night": night })
        }

        "camera.lenses" => json!(device::lenses(&list::<device::CamFacts>(&a, "cams"))),
        "camera.manual_ranges" => match parse::<device::RangeFacts>(&a) {
            Some(r) => json!(device::manual_ranges(&r)),
            None => json!(device::manual_ranges(&device::RangeFacts::default())),
        },
        "camera.night_fps" => json!(device::night_fps(&list::<[i32; 2]>(&a, "ranges"))),
        "camera.high_speed" => json!(device::high_speed(&list::<device::HsSize>(&a, "sizes"))),
        "camera.high_speed_profile" => json!(device::high_speed_profile(i(&a, "h") as i32)),
        "camera.thermal" => json!(device::thermal(
            i(&a, "last") as i32,
            i(&a, "status") as i32,
            b(&a, "recording")
        )),
        "camera.next_timer" => json!(device::next_timer(i(&a, "t") as i32)),
        "camera.next_burst" => json!(device::next_burst(i(&a, "n") as i32)),
        "camera.next_flash" => json!(device::next_flash(i(&a, "mode") as i32)),
        "camera.tap_hold_s" => json!(device::tap_hold_s(b(&a, "gyro"))),

        "inspect.report" => match parse::<inspect::Facts>(&a) {
            Some(facts) => json!(inspect::report(&facts)),
            None => json!({ "error": "bad camera facts" }),
        },

        "lapse.start" => json!({
            "interval": lapse::START_INTERVAL_MS,
            "limit": lapse::MAX_FRAMES,
            "fps": lapse::OUTPUT_FPS,
            "speed": lapse::speed(lapse::START_INTERVAL_MS),
        }),
        "lapse.due" => {
            let (capture, last) = lapse::due(i(&a, "now"), i(&a, "last"), i(&a, "interval"));
            json!({ "capture": capture, "last": last })
        }
        "lapse.decimate" => json!(lapse::decimate(
            i(&a, "kept"),
            i(&a, "limit"),
            b(&a, "all_key"),
            i(&a, "interval")
        )),

        "storage.stamp" => json!(storage::stamp(parse(&a).unwrap_or_default())),
        "storage.exif_time" => json!(storage::exif_time(parse(&a).unwrap_or_default())),
        "storage.exif_orientation" => json!(storage::exif_orientation(
            i(&a, "rotation").clamp(i32::MIN as i64, i32::MAX as i64) as i32,
            b(&a, "mirror")
        )),
        "storage.file_name" => json!(storage::file_name(
            &s(&a, "prefix"),
            &s(&a, "stamp"),
            &s(&a, "suffix"),
            &s(&a, "ext")
        )),

        _ => json!({ "error": format!("unknown op {op}") }),
    };
    out.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatches() {
        assert_eq!(call("format.shutter", r#"{"ns":4000000}"#), "\"1/250\"");
        assert_eq!(
            call("video.target_bitrate", r#"{"quality":"FHD","fps":30}"#),
            "18000000"
        );
        assert_eq!(call("video.target_bitrate", r#"{"quality":"x"}"#), "null");
        assert_eq!(
            call("orient.rotation_for", r#"{"deg":70,"current":0}"#),
            "3"
        );
        assert_eq!(
            call("orient.rotation_for", r#"{"deg":10,"current":0}"#),
            "null"
        );
        assert!(call("nope", "{}").contains("unknown op"));
        assert_eq!(
            call("lapse.encoder_size", r#"{"w":1920,"h":1080}"#),
            "[64,1792,944]"
        );
        assert!(call("orient.level", r#"{"x":0,"y":9.8,"smooth":0}"#).ends_with("true]"));
        assert!(call("format.time", "not json").contains("00:00"));
        let plan: Value = serde_json::from_str(&call(
            "video.slowmo_start_failed",
            r#"{"step":"encoder","fps":240,"rates":[120,240]}"#,
        ))
        .unwrap();
        assert_eq!(plan["action"], "compat");
        let fb: Value = serde_json::from_str(&call(
            "video.stream_fallback",
            r#"{"video":{"stab":false,"fps":60,"hdr":false,"quality":"UHD","qualities":["UHD","FHD"]},"attempts":0}"#,
        ))
        .unwrap();
        assert_eq!(fb["fps"], 30);
        let ok = call(
            "privacy.output_allowed",
            r#"{"scheme":"content","authority":"media","media_owner":"com.whatsapp","own_package":"app.omnicam"}"#,
        );
        assert_eq!(ok, "true");
        assert_eq!(
            call("night.plan", r#"{"mean_luma":20,"ev_supported":true}"#),
            r#"{"ev":0.0,"frames":10,"night":true}"#
        );
    }

    /// Every op the app calls, with the keys and value types Core.kt sends.
    const OPS: &[&str] = &[
        "core.version",
        "format.quality",
        "format.awb",
        "format.aperture",
        "format.shutter",
        "format.time",
        "format.lens",
        "format.ev",
        "manual.iso_at",
        "manual.iso_frac",
        "manual.exp_at",
        "manual.exp_frac",
        "manual.clamp_ev",
        "video.target_bitrate",
        "video.quality_for_size",
        "video.slowmo_bitrate",
        "video.timelapse_bitrate",
        "video.stabilization_safe",
        "video.stream_fallback",
        "video.slowmo_start_failed",
        "video.orientation_hint",
        "orient.rotation_for",
        "orient.level",
        "lapse.encoder_size",
        "orient.surface_degrees",
        "privacy.scrub_tags",
        "privacy.output_allowed",
        "night.plan",
        "camera.lenses",
        "camera.manual_ranges",
        "camera.night_fps",
        "camera.high_speed",
        "camera.high_speed_profile",
        "camera.thermal",
        "camera.next_timer",
        "camera.next_burst",
        "camera.next_flash",
        "camera.tap_hold_s",
        "inspect.report",
        "lapse.start",
        "lapse.due",
        "lapse.decimate",
        "storage.stamp",
        "storage.exif_time",
        "storage.file_name",
        "storage.exif_orientation",
    ];

    #[test]
    fn garbage_never_panics_and_always_returns_json() {
        let keys = [
            "quality",
            "mode",
            "f",
            "ns",
            "ms",
            "id",
            "mm",
            "index",
            "step",
            "min",
            "max",
            "iso",
            "supported",
            "fps",
            "ten_bit",
            "w",
            "h",
            "realtime",
            "compat",
            "video",
            "attempts",
            "rates",
            "retried",
            "sensor",
            "front",
            "device_deg",
            "deg",
            "current",
            "x",
            "y",
            "smooth",
            "rotation",
            "keep_gps",
            "scheme",
            "authority",
            "port",
            "mean_luma",
            "ev_supported",
            "own_package",
            "cams",
            "ranges",
            "sizes",
            "last",
            "status",
            "recording",
            "t",
            "n",
            "gyro",
            "now",
            "interval",
            "kept",
            "limit",
            "all_key",
            "prefix",
            "stamp",
            "suffix",
            "ext",
            "y",
            "mo",
            "d",
            "mi",
            "s",
            "focal",
            "caps",
            "physical",
            "exp",
            "min_focus",
            "manual_sensor",
            "awb",
            "apertures",
            "ois",
            "ev",
            "ev_step",
            "pixels",
            "zoom",
            "flash",
            "eis",
            "preview_stab",
            "max_jpeg",
            "max_raw",
            "high_speed_fps",
            "extensions",
            "facing",
            "level",
            "mirror",
        ];
        let values = [
            "null",
            "0",
            "-1",
            "1",
            "2147483647",
            "-2147483648",
            "9223372036854775807",
            "-9223372036854775808",
            "1e308",
            "-1e308",
            "0.5",
            "true",
            "\"\"",
            "\"UHD\"",
            "[]",
            "[1,2,null]",
            "{}",
            "{\"fps\":60}",
            "[[1,2],[3,4]]",
            "[{\"id\":\"0\",\"compat\":true,\"w\":1,\"h\":1,\"ranges\":[[120,120]]}]",
            "[1e40,-1e40]",
        ];
        for op in OPS {
            for args in ["", "null", "[]", "{", "\"x\"", "{}"] {
                let out = call(op, args);
                assert!(
                    serde_json::from_str::<Value>(&out).is_ok(),
                    "{op} {args}: {out}"
                );
            }
            for v in values {
                let all: String = keys
                    .iter()
                    .map(|k| format!("\"{k}\":{v}"))
                    .collect::<Vec<_>>()
                    .join(",");
                let out = call(op, &format!("{{{all}}}"));
                assert!(
                    serde_json::from_str::<Value>(&out).is_ok(),
                    "{op} {v}: {out}"
                );
            }
        }
    }

    #[test]
    fn answers_have_the_shapes_core_kt_parses() {
        let v = |op: &str, args: &str| -> Value { serde_json::from_str(&call(op, args)).unwrap() };
        // str(): one JSON string
        for (op, args) in [
            ("format.quality", r#"{"quality":"UHD"}"#),
            ("format.awb", r#"{"mode":5}"#),
            ("format.aperture", r#"{"f":1.8}"#),
            ("format.shutter", r#"{"ns":1000000}"#),
            ("format.time", r#"{"ms":61000}"#),
            ("format.lens", r#"{"id":"0","mm":24.0}"#),
            ("video.quality_for_size", r#"{"w":1920,"h":1080}"#),
        ] {
            assert!(v(op, args).is_string(), "{op}");
        }
        // int() / long(): a number (or null for "none")
        for (op, args) in [
            ("manual.iso_at", r#"{"f":0.5,"min":50,"max":3200}"#),
            (
                "manual.exp_at",
                r#"{"f":0.5,"min":100000,"max":1000000000}"#,
            ),
            (
                "manual.clamp_ev",
                r#"{"index":3,"min":-6,"max":6,"supported":true}"#,
            ),
            (
                "video.target_bitrate",
                r#"{"quality":"FHD","fps":30,"ten_bit":false}"#,
            ),
            (
                "video.slowmo_bitrate",
                r#"{"w":1920,"h":1080,"fps":240,"realtime":null,"compat":false}"#,
            ),
            ("video.timelapse_bitrate", r#"{"w":1920,"h":1080}"#),
            (
                "video.orientation_hint",
                r#"{"sensor":90,"front":false,"device_deg":270}"#,
            ),
            ("orient.rotation_for", r#"{"deg":90,"current":0}"#),
            ("orient.surface_degrees", r#"{"rotation":1}"#),
        ] {
            assert!(v(op, args).is_i64(), "{op}");
        }
        // float(): a plain number Kotlin's toFloatOrNull reads
        for (op, args) in [
            ("manual.iso_frac", r#"{"iso":400,"min":50,"max":3200}"#),
            (
                "manual.exp_frac",
                r#"{"ns":1000000,"min":100000,"max":1000000000}"#,
            ),
        ] {
            let out = call(op, args);
            assert!(out.parse::<f32>().is_ok(), "{op}: {out}");
        }
        // bool(): exactly true / false
        assert_eq!(
            call("video.stabilization_safe", r#"{"quality":null,"fps":30}"#),
            "true"
        );
        assert_eq!(
            call("privacy.output_allowed", r#"{"scheme":"content"}"#),
            "false"
        );
        // arrays and objects
        let lvl = v("orient.level", r#"{"x":0.0,"y":9.81,"smooth":0.0}"#);
        assert!(lvl[0].is_f64() && lvl[1].is_boolean());
        let tags = v("privacy.scrub_tags", r#"{"keep_gps":false}"#);
        assert!(tags.as_array().unwrap().iter().all(Value::is_string));
        let es = v("lapse.encoder_size", r#"{"w":1920,"h":1080}"#);
        assert!(es.as_array().unwrap().iter().all(Value::is_i64));
        let plan = v("night.plan", r#"{"mean_luma":30.5,"ev_supported":true}"#);
        assert!(plan["frames"].is_u64() && plan["ev"].is_f64() && plan["night"].is_boolean());
        let fb = v(
            "video.stream_fallback",
            r#"{"video":{"stab":true,"stab_ok":true,"fps":60,"hdr":false,"quality":null,"qualities":[]},"attempts":0}"#,
        );
        assert!(fb["stab"].is_boolean() && fb["fps"].is_i64() && fb["hdr"].is_boolean());
        assert!(fb.get("quality").is_some() && fb.get("qualities").is_some());
        for step in ["storage", "camera", "session", "encoder"] {
            let p = v(
                "video.slowmo_start_failed",
                &format!(
                    r#"{{"step":"{step}","retried":true,"compat":true,"fps":240,"rates":[120,240]}}"#
                ),
            );
            let action = p["action"].as_str().unwrap();
            assert!(["retry", "compat", "lower", "unsupported"].contains(&action));
            if action == "retry" || action == "lower" {
                assert!(p["message"].is_string());
            }
            if action == "lower" {
                assert_eq!(p["fps"], 120);
            }
        }
        // the extreme values Kotlin could send do not wrap into nonsense
        assert_eq!(
            call(
                "video.orientation_hint",
                r#"{"sensor":2147483647,"front":true,"device_deg":2147483647}"#
            ),
            ((2 * 2147483647i64) % 360).to_string()
        );
        // 2147483647 mod 360 = 127: held sideways
        assert_eq!(
            call("orient.rotation_for", r#"{"deg":2147483647,"current":0}"#),
            "3"
        );
    }

    #[test]
    fn new_ops_answer_in_the_shapes_core_kt_reads() {
        let v = |op: &str, args: &str| -> Value { serde_json::from_str(&call(op, args)).unwrap() };
        let l = v(
            "camera.lenses",
            r#"{"cams":[{"id":"0","front":false,"compat":true,"focal":[5.4],"sensor":[7.0,5.3]},{"id":"5","compat":false}]}"#,
        );
        assert_eq!(l.as_array().unwrap().len(), 1);
        assert!(l[0]["eq_mm"].as_f64().unwrap() > 20.0);
        assert_eq!(l[0]["id"], "0");
        let m = v(
            "camera.manual_ranges",
            r#"{"iso":[50,3200],"exp":[1000,2000000000],"manual_sensor":true,"ev":[-24,24],"ev_step":0.1666,"ev_supported":true,"awb":[1,2],"apertures":[1.8],"ois":true,"min_focus":10}"#,
        );
        for k in [
            "manual_sensor",
            "iso_min",
            "iso_max",
            "exp_min_ns",
            "exp_max_ns",
            "min_focus_diopter",
            "ev_min",
            "ev_max",
            "ev_step",
            "ev_supported",
            "awb_modes",
            "apertures",
            "ois",
        ] {
            assert!(!m[k].is_null(), "{k}");
        }
        assert_eq!(m["exp_max_ns"], 1_000_000_000);
        assert_eq!(
            v("camera.night_fps", r#"{"ranges":[[15,30],[7,30]]}"#),
            serde_json::json!([7, 30])
        );
        assert!(v("camera.night_fps", r#"{"ranges":[]}"#).is_null());
        let hs = v(
            "camera.high_speed",
            r#"{"sizes":[{"w":1280,"h":720,"ranges":[[240,240],[30,240]]}]}"#,
        );
        assert_eq!(hs[0]["fps"], serde_json::json!([240]));
        let t = v(
            "camera.thermal",
            r#"{"last":2,"status":3,"recording":true}"#,
        );
        assert_eq!(t["stop"], true);
        assert!(t["message"].is_string());
        assert!(v("camera.thermal", r#"{"last":-1,"status":3}"#)["message"].is_null());
        assert_eq!(v("camera.next_timer", r#"{"t":3}"#), 10);
        assert_eq!(v("camera.tap_hold_s", r#"{"gyro":true}"#), 60);
        let r = v("inspect.report", r#"{"id":"0","facing":1,"caps":[0]}"#);
        assert!(r["title"].is_string());
        assert!(r["rows"][0][0].is_string() && r["rows"][0][1].is_string());
        let st = v("lapse.start", "{}");
        assert_eq!(
            (st["interval"].as_i64(), st["speed"].as_i64()),
            (Some(500), Some(15))
        );
        let d = v("lapse.due", r#"{"now":10540,"last":10000,"interval":500}"#);
        assert_eq!(
            (d["capture"].as_bool(), d["last"].as_i64()),
            (Some(true), Some(10500))
        );
        let d = v(
            "lapse.decimate",
            r#"{"kept":1200,"limit":1200,"all_key":true,"interval":500}"#,
        );
        assert_eq!(d["drop_odd"], true);
        assert_eq!(d["interval_ms"], 1000);
        assert_eq!(d["speed"], 30);
        assert_eq!(
            v(
                "storage.stamp",
                r#"{"y":2026,"mo":12,"d":15,"h":10,"mi":27,"s":3,"ms":5}"#
            ),
            "20261215_102703_005"
        );
        assert_eq!(
            v(
                "storage.file_name",
                r#"{"prefix":"IMG","stamp":"1","suffix":"NIGHT","ext":"jpg"}"#
            ),
            "IMG_1_NIGHT.jpg"
        );
    }
}

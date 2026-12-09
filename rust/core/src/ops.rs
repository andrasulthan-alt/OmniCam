// SPDX-License-Identifier: GPL-3.0-or-later
//! One entry point for the Android side: `call("module.name", json) -> json`. Pixel work has its
//! own functions in the JNI layer (no JSON for image data).

use crate::{format, lapse, manual, merge, orient, privacy, video};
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
}

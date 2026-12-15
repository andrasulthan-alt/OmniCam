// SPDX-License-Identifier: GPL-3.0-or-later
//! "Camera info" screen (like the CameraX Info app): what each camera on this phone really
//! supports, written out from the raw Camera2 values the Android side collects.

use crate::device::equiv_mm;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Facts {
    pub id: String,
    /// CameraMetadata.LENS_FACING_*: 0 front, 1 back, 2 external
    pub facing: Option<i32>,
    /// INFO_SUPPORTED_HARDWARE_LEVEL_*
    pub level: Option<i32>,
    pub caps: Vec<i32>,
    pub physical: Vec<String>,
    pub focal: Vec<f32>,
    pub sensor: Option<[f32; 2]>,
    pub pixels: Option<[i32; 2]>,
    pub apertures: Vec<f32>,
    pub iso: Option<[i64; 2]>,
    pub exp: Option<[i64; 2]>,
    pub min_focus: Option<f32>,
    pub zoom: Option<[f32; 2]>,
    pub flash: bool,
    pub ois: bool,
    pub eis: bool,
    pub preview_stab: bool,
    pub max_jpeg: Option<[i32; 2]>,
    pub max_raw: Option<[i32; 2]>,
    pub high_speed_fps: Option<i32>,
    /// CameraExtensionCharacteristics.EXTENSION_* (Android 12+)
    pub extensions: Vec<i32>,
}

#[derive(Serialize, Debug)]
pub struct Report {
    pub id: String,
    pub title: String,
    pub rows: Vec<[String; 2]>,
}

const CAPS: [&str; 21] = [
    "BACKWARD_COMPATIBLE",
    "MANUAL_SENSOR",
    "MANUAL_POST_PROCESSING",
    "RAW",
    "PRIVATE_REPROCESSING",
    "READ_SENSOR_SETTINGS",
    "BURST_CAPTURE",
    "YUV_REPROCESSING",
    "DEPTH_OUTPUT",
    "HIGH_SPEED_VIDEO",
    "MOTION_TRACKING",
    "LOGICAL_MULTI_CAMERA",
    "MONOCHROME",
    "SECURE_IMAGE_DATA",
    "SYSTEM_CAMERA",
    "OFFLINE_PROCESSING",
    "ULTRA_HIGH_RES_SENSOR",
    "REMOSAIC_REPROCESSING",
    "10BIT_HDR",
    "STREAM_USE_CASE",
    "COLOR_SPACE_PROFILES",
];

fn join<T>(v: &[T], f: impl Fn(&T) -> String) -> String {
    v.iter().map(f).collect::<Vec<_>>().join(", ")
}

fn size(s: [i32; 2]) -> String {
    let mp = s[0] as f64 * s[1] as f64 / 1e6;
    format!("{}×{} ({:.1} MP)", s[0], s[1], mp)
}

pub fn report(f: &Facts) -> Report {
    let mut rows: Vec<[String; 2]> = Vec::new();
    let mut add = |k: &str, v: String| {
        if !v.trim().is_empty() {
            rows.push([k.to_string(), v]);
        }
    };
    let facing = match f.facing {
        Some(0) => "Front",
        Some(1) => "Back",
        Some(2) => "External",
        _ => "?",
    };
    let level = match f.level {
        Some(2) => "LEGACY",
        Some(0) => "LIMITED",
        Some(1) => "FULL",
        Some(3) => "LEVEL_3",
        Some(4) => "EXTERNAL",
        _ => "?",
    };
    add("Facing", facing.into());
    add("Hardware level", level.into());
    add(
        "Capabilities",
        join(&f.caps, |c| {
            usize::try_from(*c)
                .ok()
                .and_then(|i| CAPS.get(i))
                .map_or(format!("#{c}"), |s| s.to_string())
        }),
    );
    if !f.physical.is_empty() {
        add(
            "Physical cameras (behind logical camera)",
            f.physical.join(", "),
        );
    }
    add("Focal length", join(&f.focal, |v| format!("{v:.2} mm")));
    if let (Some(&fl), Some([w, h])) = (f.focal.first(), f.sensor) {
        let eq = equiv_mm(fl, w, h);
        if eq > 0.0 {
            add("35mm equivalent", format!("{} mm", eq.round() as i32));
        }
    }
    if let Some([w, h]) = f.sensor {
        add("Sensor size", format!("{w:.2} × {h:.2} mm"));
    }
    if let Some([w, h]) = f.pixels {
        add("Sensor pixels", format!("{w} × {h}"));
    }
    add("Aperture", join(&f.apertures, |a| format!("f/{a:.1}")));
    if let Some([lo, hi]) = f.iso {
        add("ISO range", format!("{lo} – {hi}"));
    }
    if let Some([lo, hi]) = f.exp {
        add(
            "Shutter range",
            format!("{} µs – {:.1} s", lo / 1000, hi as f64 / 1e9),
        );
    }
    add(
        "Manual focus",
        match f.min_focus {
            Some(d) if d.is_finite() && d > 0.0 => {
                format!("Yes (closest ≈ {} cm)", (100.0 / d).round() as i64)
            }
            _ => "No (fixed/AF only)".into(),
        },
    );
    if let Some([lo, hi]) = f.zoom {
        add("Zoom ratio", format!("{lo:.1}× – {hi:.1}×"));
    }
    add("Flash", if f.flash { "Yes" } else { "None" }.into());
    add("OIS", if f.ois { "Yes" } else { "No" }.into());
    let mut stab = Vec::new();
    if f.eis {
        stab.push("EIS");
    }
    if f.preview_stab {
        stab.push("Preview");
    }
    add(
        "Video stabilization",
        if stab.is_empty() {
            "None".into()
        } else {
            stab.join(" ")
        },
    );
    if let Some(s) = f.max_jpeg {
        add("Max JPEG", size(s));
    }
    if let Some(s) = f.max_raw {
        add("Max RAW_SENSOR", size(s));
    }
    if let Some(fps) = f.high_speed_fps.filter(|v| *v > 0) {
        add("High-speed video up to", format!("{fps} fps"));
    }
    add(
        "Vendor extensions",
        join(&f.extensions, |e| match e {
            0 => "Auto".into(),
            1 => "Face retouch".into(),
            2 => "Bokeh".into(),
            3 => "HDR".into(),
            4 => "Night".into(),
            _ => format!("#{e}"),
        }),
    );
    let logical = if f.physical.is_empty() {
        ""
    } else {
        " (logical)"
    };
    Report {
        id: f.id.clone(),
        title: format!("Camera {} — {facing}{logical}", f.id),
        rows,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_a_readable_report() {
        let r = report(&Facts {
            id: "0".into(),
            facing: Some(1),
            level: Some(3),
            caps: vec![0, 1, 3, 99],
            physical: vec!["2".into(), "3".into()],
            focal: vec![5.4],
            sensor: Some([7.0, 5.3]),
            pixels: Some([4000, 3000]),
            apertures: vec![1.8],
            iso: Some([50, 3200]),
            exp: Some([12_000, 32_000_000_000]),
            min_focus: Some(10.0),
            zoom: Some([0.6, 10.0]),
            flash: true,
            ois: true,
            eis: true,
            max_jpeg: Some([4000, 3000]),
            high_speed_fps: Some(240),
            extensions: vec![4, 3],
            ..Default::default()
        });
        assert_eq!(r.title, "Camera 0 — Back (logical)");
        let get = |k: &str| {
            r.rows
                .iter()
                .find(|[a, _]| a == k)
                .map(|[_, b]| b.clone())
                .unwrap_or_default()
        };
        assert_eq!(get("Hardware level"), "LEVEL_3");
        assert_eq!(
            get("Capabilities"),
            "BACKWARD_COMPATIBLE, MANUAL_SENSOR, RAW, #99"
        );
        assert_eq!(get("35mm equivalent"), "27 mm");
        assert_eq!(get("Shutter range"), "12 µs – 32.0 s");
        assert_eq!(get("Manual focus"), "Yes (closest ≈ 10 cm)");
        assert_eq!(get("Max JPEG"), "4000×3000 (12.0 MP)");
        assert_eq!(get("Video stabilization"), "EIS");
        assert_eq!(get("Vendor extensions"), "Night, HDR");
        assert_eq!(get("High-speed video up to"), "240 fps");
        assert!(r.rows.iter().all(|[_, v]| !v.is_empty()));
    }

    #[test]
    fn a_camera_that_reports_almost_nothing() {
        let r = report(&Facts {
            id: "7".into(),
            ..Default::default()
        });
        assert_eq!(r.title, "Camera 7 — ?");
        assert!(r
            .rows
            .iter()
            .any(|[k, v]| k == "Manual focus" && v.starts_with("No")));
        assert!(!r.rows.iter().any(|[k, _]| k == "Capabilities"));
    }
}

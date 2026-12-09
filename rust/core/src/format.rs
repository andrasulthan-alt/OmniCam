// SPDX-License-Identifier: GPL-3.0-or-later
//! Text shown in the camera UI: shutter speeds, apertures, timers, labels.
//! Always uses a dot as decimal separator, whatever the phone's language.

/// Video quality names used by CameraX (`Quality.UHD` …), as short labels.
pub fn quality_label(quality: &str) -> String {
    match quality {
        "UHD" => "4K".into(),
        "FHD" => "1080p".into(),
        "HD" => "720p".into(),
        "SD" => "480p".into(),
        other => other.into(),
    }
}

/// Camera2 `CONTROL_AWB_MODE_*` values.
pub fn awb_label(mode: i32) -> String {
    match mode {
        1 => "Auto".into(),
        2 => "Incandescent".into(),
        3 => "Fluorescent".into(),
        4 => "Warm fluorescent".into(),
        5 => "Daylight".into(),
        6 => "Cloudy".into(),
        7 => "Twilight".into(),
        8 => "Shade".into(),
        m => format!("WB {m}"),
    }
}

pub fn aperture(f: f32) -> String {
    if f <= 0.0 {
        "—".into()
    } else {
        format!("f/{f:.1}")
    }
}

/// 1/250, 0.5s, 2s, 15s
pub fn shutter(ns: i64) -> String {
    if ns <= 0 {
        return "—".into();
    }
    let sec = ns as f64 / 1e9;
    if sec >= 0.5 {
        if sec >= 10.0 {
            format!("{}s", sec.round() as i64)
        } else {
            format!("{sec:.1}s")
        }
    } else {
        format!("1/{}", (1.0 / sec).round() as i64)
    }
}

/// Recording timer: 00:00 … 99:59, then 100:00 and up.
pub fn time(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    format!("{:02}:{:02}", s / 60, s % 60)
}

/// Lens button label: "24mm", or "Cam 3" when the focal length is unknown.
pub fn lens_label(id: &str, eq_mm: f32) -> String {
    if eq_mm > 0.0 {
        format!("{}mm", eq_mm.round() as i64)
    } else {
        format!("Cam {id}")
    }
}

/// Exposure compensation shown as +0.7 / -1.0 / 0.0
pub fn ev(index: i32, step: f32) -> String {
    let v = index as f32 * step;
    if v.abs() < 0.05 {
        "0.0".into()
    } else {
        format!("{v:+.1}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutter_speeds() {
        assert_eq!(shutter(0), "—");
        assert_eq!(shutter(4_000_000), "1/250");
        assert_eq!(shutter(500_000_000), "0.5s");
        assert_eq!(shutter(2_000_000_000), "2.0s");
        assert_eq!(shutter(15_000_000_000), "15s");
    }

    #[test]
    fn labels() {
        assert_eq!(quality_label("UHD"), "4K");
        assert_eq!(aperture(1.5), "f/1.5");
        assert_eq!(aperture(0.0), "—");
        assert_eq!(time(65_000), "01:05");
        assert_eq!(time(-5), "00:00");
        assert_eq!(lens_label("2", 24.4), "24mm");
        assert_eq!(lens_label("5", 0.0), "Cam 5");
        assert_eq!(awb_label(5), "Daylight");
        assert_eq!(ev(3, 1.0 / 3.0), "+1.0");
        assert_eq!(ev(-2, 0.5), "-1.0");
        assert_eq!(ev(0, 0.5), "0.0");
    }
}

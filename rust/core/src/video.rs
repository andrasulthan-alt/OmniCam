// SPDX-License-Identifier: GPL-3.0-or-later
//! Video decisions: bitrates, slow-motion settings and what to try when the camera refuses.

use serde::{Deserialize, Serialize};

/// Bitrate for normal video, at or slightly above flagship stock camera apps (measured on the
/// Galaxy S20 stock app: ~14 Mbps at 1080p30, ~21 at 1080p60, ~38 at 4K30, ~69 at 4K60). Without
/// it, CameraX uses the device's encoder profile, which on some phones and custom ROMs is lower.
pub fn target_bitrate(quality: &str, fps: i32, ten_bit: bool) -> Option<i32> {
    let base: i64 = match quality {
        "UHD" => 48_000_000,
        "FHD" => 18_000_000,
        "HD" => 10_000_000,
        "SD" => 5_000_000,
        _ => return None,
    };
    let mut b = base;
    if fps >= 60 {
        b = b * 3 / 2;
    }
    if ten_bit {
        b = b * 5 / 4;
    }
    Some(b.min(100_000_000) as i32)
}

/// CameraX quality name for a recording size.
pub fn quality_for_size(w: i32, h: i32) -> &'static str {
    if h >= 1080 || w >= 1920 {
        "FHD"
    } else if h >= 720 || w >= 1280 {
        "HD"
    } else {
        "SD"
    }
}

/// Bitrate of a slowed-down slow-motion file. The encoder receives every captured frame in real
/// time (e.g. 240 per second), so its real load is this value × fps / 30. The phone maker's own
/// high-speed profile (`realtime`) tells what its encoder handles in real time; scale that to 30 fps
/// playback. Otherwise use 20 Mbps at most, as in Google's official sample.
pub fn slowmo_bitrate(w: i32, h: i32, fps: i32, realtime: Option<i32>, compat: bool) -> i32 {
    let cap = if h >= 1080 || w >= 1920 {
        20_000_000
    } else if h >= 720 || w >= 1280 {
        16_000_000
    } else {
        8_000_000
    };
    if compat {
        return cap;
    }
    match realtime.filter(|r| *r > 0) {
        Some(rt) => ((rt as i64 * 30 / fps.max(30) as i64) as i32).clamp(6_000_000, cap),
        None => cap,
    }
}

/// Bitrate for the time-lapse encoder (every frame a key frame, so more bits than normal video).
pub fn timelapse_bitrate(w: i32, h: i32) -> i32 {
    let px = w as i64 * h as i64;
    if px >= 1920 * 1080 {
        24_000_000
    } else if px >= 1280 * 720 {
        14_000_000
    } else {
        8_000_000
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoSettings {
    pub stab: bool,
    #[serde(default)]
    pub stab_ok: bool,
    pub fps: i32,
    pub hdr: bool,
    pub quality: Option<String>,
    #[serde(default)]
    pub qualities: Vec<String>,
}

/// The camera accepted a video configuration when binding but rejected it afterwards: the next,
/// less demanding settings to try, in the order that costs the least picture quality.
pub fn stream_fallback(v: &VideoSettings, attempts: i32) -> Option<VideoSettings> {
    if attempts >= 4 {
        return None;
    }
    let mut n = v.clone();
    if v.stab && v.stab_ok {
        n.stab = false;
    } else if v.fps == 60 {
        n.fps = 30;
    } else if v.hdr {
        n.hdr = false;
    } else if v.quality.as_deref() != Some("FHD") && v.qualities.iter().any(|q| q == "FHD") {
        n.quality = Some("FHD".into());
    } else {
        return None;
    }
    Some(n)
}

/// Stabilization only where Android guarantees the stream combination: not at 4K and not at 60 fps.
/// Asking for it there freezes the preview or silently lowers the quality on many phones.
pub fn stabilization_safe(quality: Option<&str>, fps: i32) -> bool {
    quality != Some("UHD") && fps != 60
}

/// What to do when a slow-motion take could not start at `step`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SlowMoStartPlan {
    /// Temporary problem: tell the user, change nothing.
    Retry { message: String },
    /// Retry once with the file written at the capture rate (remembered for this camera).
    Compat,
    /// Switch to the next lower frame rate.
    Lower { fps: i32, message: String },
    /// Nothing works on this camera: hide slow motion.
    Unsupported,
}

pub fn slowmo_start_failed(
    step: &str,
    retried: bool,
    compat: bool,
    fps: i32,
    rates: &[i32],
) -> SlowMoStartPlan {
    match step {
        "storage" => {
            return SlowMoStartPlan::Retry {
                message: "Could not create the video file. Is the storage full?".into(),
            }
        }
        "camera" => {
            return SlowMoStartPlan::Retry {
                message: "Slow motion could not start, please try again".into(),
            }
        }
        _ => {}
    }
    // Only an encoder that rejects the retimed file is helped by compatibility mode; a rejected
    // [viewfinder + recorder] session is helped by a lower frame rate instead.
    if step != "session" && !retried && !compat {
        return SlowMoStartPlan::Compat;
    }
    match rates.iter().copied().filter(|r| *r < fps).max() {
        Some(lower) => SlowMoStartPlan::Lower {
            fps: lower,
            message: format!("{fps} fps cannot record on this phone. Switched to {lower} fps, press record again."),
        },
        None => SlowMoStartPlan::Unsupported,
    }
}

/// Orientation hint for a Camera2 slow-motion file. `device_deg` is the display rotation the
/// phone is held at (Surface.ROTATION_* in degrees: 0, 90, 180, 270).
pub fn orientation_hint(sensor: i32, front: bool, device_deg: i32) -> i32 {
    let (sensor, device) = (sensor as i64, device_deg as i64);
    let deg = if front {
        sensor + device
    } else {
        sensor - device
    };
    deg.rem_euclid(360) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitrates() {
        assert_eq!(target_bitrate("FHD", 30, false), Some(18_000_000));
        assert_eq!(target_bitrate("UHD", 60, true), Some(90_000_000));
        assert_eq!(target_bitrate("XYZ", 30, false), None);
        assert_eq!(quality_for_size(1920, 1080), "FHD");
        assert_eq!(quality_for_size(1280, 720), "HD");
        assert_eq!(quality_for_size(640, 480), "SD");
        assert_eq!(timelapse_bitrate(1920, 1080), 24_000_000);
    }

    #[test]
    fn slowmo_bitrate_follows_profile() {
        // 1080p240 profile of 60 Mbps real time -> 7.5 Mbps in the 30 fps file
        assert_eq!(
            slowmo_bitrate(1920, 1080, 240, Some(60_000_000), false),
            7_500_000
        );
        // too low a profile is kept at 6 Mbps, too high capped at 20
        assert_eq!(
            slowmo_bitrate(1920, 1080, 240, Some(10_000_000), false),
            6_000_000
        );
        assert_eq!(
            slowmo_bitrate(1920, 1080, 120, Some(200_000_000), false),
            20_000_000
        );
        assert_eq!(slowmo_bitrate(1280, 720, 240, None, false), 16_000_000);
        assert_eq!(
            slowmo_bitrate(1280, 720, 240, Some(50_000_000), true),
            16_000_000
        );
    }

    #[test]
    fn fallback_order() {
        let v = VideoSettings {
            stab: true,
            stab_ok: true,
            fps: 60,
            hdr: true,
            quality: Some("UHD".into()),
            qualities: vec!["UHD".into(), "FHD".into(), "HD".into()],
        };
        let a = stream_fallback(&v, 0).unwrap();
        assert!(!a.stab && a.fps == 60);
        let b = stream_fallback(&a, 1).unwrap();
        assert_eq!(b.fps, 30);
        let c = stream_fallback(&b, 2).unwrap();
        assert!(!c.hdr);
        let d = stream_fallback(&c, 3).unwrap();
        assert_eq!(d.quality.as_deref(), Some("FHD"));
        assert!(stream_fallback(&d, 4).is_none());
        assert!(stream_fallback(&d, 0).is_none());
        // stabilization that was never applied is not a step
        let e = VideoSettings {
            stab_ok: false,
            ..d.clone()
        };
        assert!(stream_fallback(&VideoSettings { stab: true, ..e }, 0).is_none());
    }

    #[test]
    fn slowmo_plans() {
        let rates = [120, 240];
        assert_eq!(
            slowmo_start_failed("encoder", false, false, 240, &rates),
            SlowMoStartPlan::Compat
        );
        assert!(matches!(
            slowmo_start_failed("session", false, false, 240, &rates),
            SlowMoStartPlan::Lower { fps: 120, .. }
        ));
        assert!(matches!(
            slowmo_start_failed("encoder", true, true, 240, &rates),
            SlowMoStartPlan::Lower { fps: 120, .. }
        ));
        assert_eq!(
            slowmo_start_failed("encoder", true, true, 120, &rates),
            SlowMoStartPlan::Unsupported
        );
        assert!(matches!(
            slowmo_start_failed("camera", false, false, 240, &rates),
            SlowMoStartPlan::Retry { .. }
        ));
        assert!(matches!(
            slowmo_start_failed("storage", false, false, 240, &rates),
            SlowMoStartPlan::Retry { .. }
        ));
    }

    #[test]
    fn hints() {
        assert_eq!(orientation_hint(90, false, 0), 90);
        assert_eq!(orientation_hint(90, false, 270), 180); // held landscape (top to the left)
        assert_eq!(orientation_hint(270, true, 90), 0);
        assert!(stabilization_safe(Some("FHD"), 30));
        assert!(!stabilization_safe(Some("UHD"), 30));
        assert!(!stabilization_safe(Some("FHD"), 60));
    }
}

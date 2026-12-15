// SPDX-License-Identifier: GPL-3.0-or-later
//! Decisions made from what a camera reports about itself (Camera2 characteristics). The Android
//! side reads the raw values and passes them in; nothing here touches Android.

use serde::{Deserialize, Serialize};

/// 35 mm equivalent focal length from the lens focal length and the sensor's physical size (mm).
/// 0 when the values are missing or nonsense.
pub fn equiv_mm(focal: f32, sensor_w: f32, sensor_h: f32) -> f32 {
    let diag = (sensor_w * sensor_w + sensor_h * sensor_h).sqrt();
    if !(focal.is_finite() && diag.is_finite()) || focal <= 0.0 || diag <= 0.0 {
        return 0.0;
    }
    let eq = focal * 43.27 / diag;
    if eq.is_finite() {
        eq
    } else {
        0.0
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct CamFacts {
    pub id: String,
    pub front: bool,
    /// Has the BACKWARD_COMPATIBLE capability (can do normal photos and video)
    pub compat: bool,
    pub focal: Vec<f32>,
    /// Physical sensor size in mm
    pub sensor: Option<[f32; 2]>,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Lens {
    pub id: String,
    pub front: bool,
    pub eq_mm: f32,
}

/// The cameras the app offers. Depth-only helper sensors (ToF and the like) lack
/// BACKWARD_COMPATIBLE and cannot take normal photos; some phones list them as extra cameras.
pub fn lenses(cams: &[CamFacts]) -> Vec<Lens> {
    cams.iter()
        .filter(|c| c.compat && !c.id.is_empty())
        .map(|c| Lens {
            id: c.id.clone(),
            front: c.front,
            eq_mm: match (c.focal.first(), c.sensor) {
                (Some(&f), Some([w, h])) => equiv_mm(f, w, h),
                _ => 0.0,
            },
        })
        .collect()
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct RangeFacts {
    pub iso: Option<[i64; 2]>,
    pub exp: Option<[i64; 2]>,
    pub min_focus: f32,
    /// Has the MANUAL_SENSOR capability
    pub manual_sensor: bool,
    pub awb: Vec<i32>,
    pub apertures: Vec<f32>,
    pub ois: bool,
    pub ev: [i32; 2],
    pub ev_step: f32,
    pub ev_supported: bool,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct ManualRanges {
    pub manual_sensor: bool,
    pub iso_min: i32,
    pub iso_max: i32,
    pub exp_min_ns: i64,
    pub exp_max_ns: i64,
    pub min_focus_diopter: f32,
    pub ev_min: i32,
    pub ev_max: i32,
    pub ev_step: f32,
    pub ev_supported: bool,
    pub awb_modes: Vec<i32>,
    pub apertures: Vec<f32>,
    pub ois: bool,
}

/// Longest manual shutter offered: longer exposures make the preview crawl.
pub const MAX_SHUTTER_NS: i64 = 1_000_000_000;

/// What the PRO controls may offer on this camera. Missing or broken values fall back to safe ones,
/// and every range comes out ordered (min ≤ max).
pub fn manual_ranges(r: &RangeFacts) -> ManualRanges {
    let iso = r.iso.filter(|[lo, hi]| *lo > 0 && hi >= lo);
    let exp = r.exp.filter(|[lo, hi]| *lo > 0 && hi >= lo);
    let iso_min = iso.map_or(100, |v| v[0].min(i32::MAX as i64) as i32);
    let iso_max = iso
        .map_or(100, |v| v[1].min(i32::MAX as i64) as i32)
        .max(iso_min);
    let exp_min = exp.map_or(1_000_000, |v| v[0]).min(MAX_SHUTTER_NS);
    let exp_max = exp
        .map_or(MAX_SHUTTER_NS, |v| v[1])
        .clamp(exp_min, MAX_SHUTTER_NS);
    let mut apertures: Vec<f32> = r
        .apertures
        .iter()
        .copied()
        .filter(|a| a.is_finite() && *a > 0.0)
        .collect();
    apertures.sort_by(f32::total_cmp);
    apertures.dedup();
    let (ev_min, ev_max) = (r.ev[0].min(r.ev[1]), r.ev[0].max(r.ev[1]));
    let ev_step = if r.ev_step.is_finite() && r.ev_step > 0.0 {
        r.ev_step
    } else {
        0.0
    };
    let mut awb = r.awb.clone();
    awb.dedup();
    ManualRanges {
        manual_sensor: r.manual_sensor && iso.is_some() && exp.is_some(),
        iso_min,
        iso_max,
        exp_min_ns: exp_min,
        exp_max_ns: exp_max,
        min_focus_diopter: if r.min_focus.is_finite() && r.min_focus > 0.0 {
            r.min_focus
        } else {
            0.0
        },
        ev_min,
        ev_max,
        ev_step,
        ev_supported: r.ev_supported && ev_step > 0.0 && ev_min < ev_max,
        awb_modes: awb,
        apertures,
        ois: r.ois,
    }
}

/// Frame-rate range for NIGHT: the lowest minimum (longest exposures in the dark) that can still
/// reach 15 fps, so the preview and the burst stay fluid. Ties go to the higher maximum.
pub fn night_fps(ranges: &[[i32; 2]]) -> Option<[i32; 2]> {
    ranges
        .iter()
        .copied()
        .filter(|[lo, hi]| *lo > 0 && hi >= lo && *hi >= 15)
        .min_by(|a, b| a[0].cmp(&b[0]).then(b[1].cmp(&a[1])))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct HsSize {
    pub w: i32,
    pub h: i32,
    pub ranges: Vec<[i32; 2]>,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct HsMode {
    pub w: i32,
    pub h: i32,
    pub fps: Vec<i32>,
}

/// Slow-motion sizes (largest first) with their fixed high-speed rates (120 fps and up).
pub fn high_speed(sizes: &[HsSize]) -> Vec<HsMode> {
    let mut out: Vec<HsMode> = sizes
        .iter()
        .filter(|s| s.w > 0 && s.h > 0)
        .filter_map(|s| {
            let mut fps: Vec<i32> = s
                .ranges
                .iter()
                .filter(|[lo, hi]| lo == hi && *hi >= 120)
                .map(|r| r[1])
                .collect();
            fps.sort_unstable();
            fps.dedup();
            (!fps.is_empty()).then_some(HsMode {
                w: s.w,
                h: s.h,
                fps,
            })
        })
        .collect();
    out.sort_by_key(|m| std::cmp::Reverse(m.w as i64 * m.h as i64));
    out.dedup_by(|a, b| a.w == b.w && a.h == b.h);
    out
}

/// CamcorderProfile.QUALITY_HIGH_SPEED_* constant whose bitrate fits a slow-motion clip of this height.
pub fn high_speed_profile(height: i32) -> i32 {
    match height {
        h if h >= 2160 => 2005,
        h if h >= 1080 => 2004,
        h if h >= 720 => 2003,
        _ => 2002,
    }
}

#[derive(Serialize, Debug, PartialEq, Default)]
pub struct Thermal {
    /// Stop every recording now (the clip is saved).
    pub stop: bool,
    pub message: Option<&'static str>,
}

/// What to do when the phone's thermal status changes (PowerManager.THERMAL_STATUS_*). `last` is
/// the previous status or -1 for the first report, which only tells the current state.
pub fn thermal(last: i32, status: i32, recording: bool) -> Thermal {
    const MODERATE: i32 = 2;
    const SEVERE: i32 = 3;
    if last < 0 || status <= last {
        return Thermal::default();
    }
    if status >= SEVERE {
        Thermal {
            stop: true,
            message: recording.then_some("The phone is too hot. Recording stopped and saved."),
        }
    } else if status == MODERATE {
        Thermal {
            stop: false,
            message: Some("The phone is getting hot. Long 4K or slow-motion recordings may stop."),
        }
    } else {
        Thermal::default()
    }
}

/// Self-timer: off → 3 s → 10 s → off.
pub fn next_timer(t: i32) -> i32 {
    match t {
        0 => 3,
        3 => 10,
        _ => 0,
    }
}

/// Burst count: 1 → 3 → 5 → 10 → 1.
pub fn next_burst(n: i32) -> i32 {
    match n {
        1 => 3,
        3 => 5,
        5 => 10,
        _ => 1,
    }
}

/// Flash (CameraX ImageCapture.FLASH_MODE_*: AUTO 0, ON 1, OFF 2): off → auto → on → off.
pub fn next_flash(mode: i32) -> i32 {
    match mode {
        2 => 0,
        0 => 1,
        _ => 2,
    }
}

/// How long a tapped focus/exposure point is held, in seconds. With a gyroscope it is released
/// as soon as the phone turns to a new scene (see [`scene_step`]); 60 s is only the upper bound.
pub fn tap_hold_s(has_gyro: bool) -> i64 {
    if has_gyro {
        60
    } else {
        5
    }
}

/// Turning (radians) that counts as a new scene.
pub const SCENE_TURN_RAD: f64 = 0.3;
/// Slower rotation than this is sensor noise or hand tremor.
pub const GYRO_NOISE_RAD_S: f64 = 0.05;

/// Adds one gyroscope sample (rad/s around x, y, z; `dt_s` since the previous one) to the turning
/// counted since the tap. Returns infinity once the phone has turned to a new scene.
pub fn scene_step(turned: f64, dt_s: f64, x: f32, y: f32, z: f32) -> f64 {
    if turned.is_infinite() {
        return turned;
    }
    let w = ((x * x + y * y + z * z) as f64).sqrt();
    // a long gap (sensor paused) must not count as one huge turn
    let dt = if dt_s.is_finite() {
        dt_s.clamp(0.0, 0.1)
    } else {
        0.0
    };
    let t = if turned.is_finite() && turned > 0.0 {
        turned
    } else {
        0.0
    };
    let t = if w.is_finite() && w > GYRO_NOISE_RAD_S {
        t + w * dt
    } else {
        t
    };
    if t >= SCENE_TURN_RAD {
        f64::INFINITY
    } else {
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equivalent_focal_length() {
        // S20 Ultra main camera: 9 mm (approx) on a 9.6 x 7.2 mm sensor → ≈ 32 mm
        let eq = equiv_mm(9.0, 9.6, 7.2);
        assert!((eq - 32.45).abs() < 0.1, "{eq}");
        assert_eq!(equiv_mm(0.0, 9.6, 7.2), 0.0);
        assert_eq!(equiv_mm(f32::NAN, 9.6, 7.2), 0.0);
        assert_eq!(equiv_mm(4.0, 0.0, 0.0), 0.0);
    }

    #[test]
    fn depth_sensors_are_left_out() {
        let cams = vec![
            CamFacts {
                id: "0".into(),
                compat: true,
                focal: vec![5.4],
                sensor: Some([7.0, 5.3]),
                ..Default::default()
            },
            CamFacts {
                id: "4".into(),
                compat: false,
                ..Default::default()
            },
            CamFacts {
                id: "1".into(),
                front: true,
                compat: true,
                ..Default::default()
            },
        ];
        let l = lenses(&cams);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].id, "0");
        assert!(l[0].eq_mm > 20.0);
        assert!(l[1].front);
        assert_eq!(l[1].eq_mm, 0.0);
    }

    #[test]
    fn manual_ranges_are_ordered_and_safe() {
        let r = manual_ranges(&RangeFacts {
            iso: Some([50, 3200]),
            exp: Some([10_000, 30_000_000_000]),
            min_focus: 10.0,
            manual_sensor: true,
            awb: vec![0, 1, 1, 2],
            apertures: vec![2.4, 1.5, 2.4, f32::NAN],
            ev: [-24, 24],
            ev_step: 1.0 / 6.0,
            ev_supported: true,
            ..Default::default()
        });
        assert!(r.manual_sensor);
        assert_eq!((r.iso_min, r.iso_max), (50, 3200));
        assert_eq!(r.exp_max_ns, MAX_SHUTTER_NS);
        assert_eq!(r.apertures, vec![1.5, 2.4]);
        assert_eq!(r.awb_modes, vec![0, 1, 2]);
        assert!(r.ev_supported);

        // a camera that reports nothing useful
        let r = manual_ranges(&RangeFacts {
            iso: Some([800, 100]),
            manual_sensor: true,
            min_focus: f32::NAN,
            ev_step: 0.0,
            ev_supported: true,
            ..Default::default()
        });
        assert!(!r.manual_sensor);
        assert_eq!((r.iso_min, r.iso_max), (100, 100));
        assert!(r.exp_min_ns <= r.exp_max_ns);
        assert_eq!(r.min_focus_diopter, 0.0);
        assert!(!r.ev_supported);
    }

    #[test]
    fn night_fps_picks_the_slowest_fluid_range() {
        let r = night_fps(&[[15, 15], [7, 30], [15, 30], [30, 30], [8, 10], [10, 24]]);
        assert_eq!(r, Some([7, 30]));
        assert_eq!(night_fps(&[[7, 24], [7, 30]]), Some([7, 30]));
        assert_eq!(night_fps(&[[8, 10]]), None);
        assert_eq!(night_fps(&[]), None);
    }

    #[test]
    fn high_speed_modes() {
        let m = high_speed(&[
            HsSize {
                w: 1280,
                h: 720,
                ranges: vec![[30, 240], [240, 240], [120, 120], [240, 240]],
            },
            HsSize {
                w: 1920,
                h: 1080,
                ranges: vec![[120, 120]],
            },
            HsSize {
                w: 640,
                h: 480,
                ranges: vec![[30, 120]],
            },
        ]);
        assert_eq!(m.len(), 2);
        assert_eq!((m[0].w, m[0].fps.clone()), (1920, vec![120]));
        assert_eq!(m[1].fps, vec![120, 240]);
        assert_eq!(high_speed_profile(2160), 2005);
        assert_eq!(high_speed_profile(1080), 2004);
        assert_eq!(high_speed_profile(720), 2003);
        assert_eq!(high_speed_profile(480), 2002);
    }

    #[test]
    fn thermal_only_reacts_when_it_gets_hotter() {
        assert_eq!(thermal(-1, 4, true), Thermal::default());
        assert_eq!(thermal(3, 3, true), Thermal::default());
        let t = thermal(2, 3, true);
        assert!(t.stop && t.message.is_some());
        let t = thermal(2, 3, false);
        assert!(t.stop && t.message.is_none());
        let t = thermal(1, 2, false);
        assert!(!t.stop && t.message.is_some());
        assert_eq!(thermal(0, 1, true), Thermal::default());
    }

    #[test]
    fn cycles() {
        assert_eq!(
            (next_timer(0), next_timer(3), next_timer(10), next_timer(7)),
            (3, 10, 0, 0)
        );
        assert_eq!(
            (next_burst(1), next_burst(3), next_burst(5), next_burst(10)),
            (3, 5, 10, 1)
        );
        assert_eq!((next_flash(2), next_flash(0), next_flash(1)), (0, 1, 2));
        assert_eq!((tap_hold_s(true), tap_hold_s(false)), (60, 5));
    }

    #[test]
    fn scene_change_after_a_real_turn_only() {
        // tremor below the noise level never adds up
        let mut t = 0.0;
        for _ in 0..10_000 {
            t = scene_step(t, 0.02, 0.03, 0.0, 0.02);
        }
        assert_eq!(t, 0.0);
        // a quarter turn in half a second
        let mut t = 0.0;
        for _ in 0..25 {
            t = scene_step(t, 0.02, 0.0, 3.0, 0.0);
        }
        assert!(t.is_infinite());
        // a long pause between samples counts as at most 0.1 s
        assert!(scene_step(0.0, 5.0, 1.0, 0.0, 0.0) < 0.11);
        assert_eq!(scene_step(f64::NAN, f64::NAN, f32::NAN, 0.0, 0.0), 0.0);
    }
}

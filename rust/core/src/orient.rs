// SPDX-License-Identifier: GPL-3.0-or-later
//! How the phone is held. The activity is locked to portrait, so photos and videos get their
//! orientation from the accelerometer.

/// Surface.ROTATION_* constants.
pub const ROTATION_0: i32 = 0;
pub const ROTATION_90: i32 = 1;
pub const ROTATION_180: i32 = 2;
pub const ROTATION_270: i32 = 3;

/// Degrees the phone is turned clockwise for a given display rotation.
pub fn device_degrees(rotation: i32) -> i32 {
    match rotation {
        ROTATION_270 => 90,
        ROTATION_180 => 180,
        ROTATION_90 => 270,
        _ => 0,
    }
}

/// Degrees of a Surface rotation constant (ROTATION_90 → 90), as used for recorder hints.
pub fn surface_degrees(rotation: i32) -> i32 {
    match rotation {
        ROTATION_90 => 90,
        ROTATION_180 => 180,
        ROTATION_270 => 270,
        _ => 0,
    }
}

/// New display rotation for an OrientationEventListener reading `deg` (0..359), or None to keep
/// `current`. Switches only once the phone is clearly past the diagonal (45° + 20°), so a slightly
/// tilted phone does not flip photos between portrait and landscape.
pub fn rotation_for(deg: i32, current: i32) -> Option<i32> {
    if deg < 0 {
        return None;
    }
    let cur = device_degrees(current);
    let dist = (((deg as i64 - cur as i64 + 540) % 360) - 180).abs();
    if dist < 65 {
        return None;
    }
    let r = match deg % 360 {
        45..=134 => ROTATION_270,
        135..=224 => ROTATION_180,
        225..=314 => ROTATION_90,
        _ => ROTATION_0,
    };
    (r != current).then_some(r)
}

/// Horizon level from the accelerometer (x, y in m/s²). Returns the smoothed roll in degrees and
/// whether the indicator should show (hidden when the phone lies flat or is tilted over 30°).
pub fn level(x: f32, y: f32, smooth: f32) -> (f32, bool) {
    let flat = x.hypot(y) < 3.0;
    let deg = x.atan2(y).to_degrees();
    let valid = !flat && deg.abs() <= 30.0;
    (smooth + (deg - smooth) * 0.2, valid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hysteresis() {
        // upright portrait stays portrait until well past 45°
        assert_eq!(rotation_for(50, ROTATION_0), None);
        assert_eq!(rotation_for(64, ROTATION_0), None);
        assert_eq!(rotation_for(70, ROTATION_0), Some(ROTATION_270));
        assert_eq!(rotation_for(295, ROTATION_0), Some(ROTATION_90));
        // back from landscape needs a clear turn too
        assert_eq!(rotation_for(30, ROTATION_270), None);
        assert_eq!(rotation_for(20, ROTATION_270), Some(ROTATION_0));
        assert_eq!(rotation_for(180, ROTATION_0), Some(ROTATION_180));
        assert_eq!(rotation_for(-1, ROTATION_0), None);
    }

    #[test]
    fn degrees() {
        assert_eq!(device_degrees(ROTATION_270), 90);
        assert_eq!(surface_degrees(ROTATION_270), 270);
    }

    #[test]
    fn level_indicator() {
        let (roll, ok) = level(0.0, 9.8, 0.0);
        assert!(ok && roll.abs() < 1e-3);
        let (_, flat) = level(0.1, 0.1, 0.0);
        assert!(!flat);
        let (r, ok) = level(9.8, 9.8, 0.0); // 45°: too tilted
        assert!(!ok && r > 0.0);
    }
}

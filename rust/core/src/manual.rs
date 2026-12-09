// SPDX-License-Identifier: GPL-3.0-or-later
//! PRO mode sliders. ISO and shutter speed are spread logarithmically over the slider,
//! like on a real camera dial (each step is the same number of stops).

pub fn iso_at(f: f32, min: i32, max: i32) -> i32 {
    if max <= min || min <= 0 {
        return min.max(0);
    }
    let v = min as f64 * (max as f64 / min as f64).powf(f.clamp(0.0, 1.0) as f64);
    (v.round() as i32).clamp(min, max)
}

pub fn iso_frac(iso: i32, min: i32, max: i32) -> f32 {
    if max <= min || min <= 0 || iso <= 0 {
        return 0.0;
    }
    ((iso as f64 / min as f64).ln() / (max as f64 / min as f64).ln()).clamp(0.0, 1.0) as f32
}

pub fn exp_at(f: f32, min_ns: i64, max_ns: i64) -> i64 {
    if max_ns <= min_ns || min_ns <= 0 {
        return min_ns.max(0);
    }
    let v = min_ns as f64 * (max_ns as f64 / min_ns as f64).powf(f.clamp(0.0, 1.0) as f64);
    (v as i64).clamp(min_ns, max_ns)
}

pub fn exp_frac(ns: i64, min_ns: i64, max_ns: i64) -> f32 {
    if max_ns <= min_ns || min_ns <= 0 || ns <= 0 {
        return 0.0;
    }
    ((ns as f64 / min_ns as f64).ln() / (max_ns as f64 / min_ns as f64).ln()).clamp(0.0, 1.0) as f32
}

/// An exposure-compensation index from another lens, kept inside this lens's range.
pub fn clamp_ev(index: i32, min: i32, max: i32, supported: bool) -> i32 {
    if !supported || max < min {
        0
    } else {
        index.clamp(min, max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_round_trip() {
        assert_eq!(iso_at(0.0, 50, 3200), 50);
        assert_eq!(iso_at(1.0, 50, 3200), 3200);
        // halfway on a log scale between 50 and 3200 is 400
        assert_eq!(iso_at(0.5, 50, 3200), 400);
        assert!((iso_frac(400, 50, 3200) - 0.5).abs() < 1e-4);
        assert_eq!(iso_frac(10, 50, 3200), 0.0);
        assert_eq!(iso_at(0.3, 100, 100), 100);
    }

    #[test]
    fn exposure_round_trip() {
        let (lo, hi) = (100_000i64, 1_000_000_000i64);
        assert_eq!(exp_at(0.0, lo, hi), lo);
        assert_eq!(exp_at(1.0, lo, hi), hi);
        let mid = exp_at(0.5, lo, hi);
        assert!((exp_frac(mid, lo, hi) - 0.5).abs() < 1e-3);
    }

    #[test]
    fn ev_clamped() {
        assert_eq!(clamp_ev(12, -6, 6, true), 6);
        assert_eq!(clamp_ev(-3, -6, 6, true), -3);
        assert_eq!(clamp_ev(4, -6, 6, false), 0);
    }
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! Time-lapse image work: stabilisation (moving crop window that cancels hand shake), deflicker
//! (brightness pulled towards a moving average so auto-exposure steps do not flash) and copying
//! YUV planes into the encoder with the deflicker curve applied.

use std::collections::VecDeque;

/// Share of the shorter side kept in reserve on each edge so the crop can move.
pub const MARGIN: f32 = 0.06;

pub struct Stabiliser {
    margin: i32,
    /// Previous sampled frame at 1/2 and 1/8 size, with the 1/2-size dimensions it had.
    prev: Option<(Vec<i32>, Vec<i32>, usize, usize)>,
    path_x: f32,
    path_y: f32,
    smooth_x: f32,
    smooth_y: f32,
    luma_history: VecDeque<f32>,
    pub lut: [u8; 256],
    pub mean_luma: f32,
}

/// Encoder input size for a camera frame: the frame minus the stabilisation margin, rounded down
/// to a multiple of 16 (some encoders accept nothing else). Returns (margin, width, height); never
/// negative (a frame too small for an encoder gives 0).
pub fn encoder_size(w: i32, h: i32) -> (i32, i32, i32) {
    let (w, h) = (w.max(0), h.max(0));
    let margin = ((w.min(h) as f32 * MARGIN) as i32) & !1;
    (margin, (w - 2 * margin) & !15, (h - 2 * margin) & !15)
}

/// Box-filtered luma at 1/`s` size from a strided Y plane. Samples past the end of `y` count as 0.
pub(crate) fn luma_down(
    y: &[u8],
    w: usize,
    h: usize,
    stride: usize,
    s: usize,
) -> (Vec<i32>, usize, usize) {
    if s == 0 {
        return (Vec::new(), 0, 0);
    }
    let (dw, dh) = (w / s, h / s);
    let mut out = vec![0i32; dw * dh];
    for (oy, o) in out.chunks_exact_mut(dw.max(1)).enumerate().take(dh) {
        for j in 0..s {
            let line = (oy * s + j)
                .checked_mul(stride)
                .and_then(|row| y.get(row..))
                .unwrap_or(&[]);
            let line = &line[..line.len().min(dw * s)];
            for (acc, px) in o.iter_mut().zip(line.chunks(s)) {
                *acc += px.iter().map(|v| *v as i32).sum::<i32>();
            }
        }
        let n = (s * s) as i32;
        o.iter_mut().for_each(|v| *v /= n);
    }
    (out, dw, dh)
}

/// 1/4-size box filter of a 1/2-size luma plane (so 1/8 of the frame).
pub(crate) fn eighth_of(half: &[i32], hw: usize, hh: usize) -> (Vec<i32>, usize, usize) {
    let (ew, eh) = (hw / 4, hh / 4);
    let mut e = vec![0i32; ew * eh];
    for y in 0..eh {
        for x in 0..ew {
            let mut s = 0;
            for j in 0..4 {
                let r = (y * 4 + j) * hw + x * 4;
                s += half[r..r + 4].iter().sum::<i32>();
            }
            e[y * ew + x] = s / 16;
        }
    }
    (e, ew, eh)
}

/// Best (dx, dy) within `r` of (`cx`, `cy`) so that cur(x + dx, y + dy) matches prev(x, y) inside
/// the given region, or None when the region tells nothing about motion: no shift fits inside the
/// picture, or no shift matches clearly better than average (black frame, clear sky, pure noise).
/// "Clearly" is measured against the noise of the best match itself, so it works for any region
/// size and noise level. When shifts far apart match as well as the best one within that noise
/// (all along a smooth gradient, or a repeating pattern), the one closest to the centre wins, so
/// texture-less directions do not make the estimate wander.
#[allow(clippy::too_many_arguments)]
pub(crate) fn match_region(
    prev: &[i32],
    cur: &[i32],
    w: i32,
    h: i32,
    (x0, x1, y0, y1): (i32, i32, i32, i32),
    (cx, cy): (i32, i32),
    r: i32,
    step: i32,
) -> Option<(i32, i32)> {
    let n = (w.max(0) as usize).checked_mul(h.max(0) as usize)?;
    if prev.len() < n || cur.len() < n || step < 1 || r < 0 {
        return None;
    }
    if x0 < 0 || y0 < 0 || x1 <= x0 || y1 <= y0 || x1 > w || y1 > h {
        return None;
    }
    let st = step as usize;
    let len = (x1 - x0) as usize;
    // Rows of the region in `prev` and, shifted, in `cur` (in bounds: checked by the callers below)
    let rows = move |dx: i32, dy: i32| {
        (y0..y1).step_by(st).map(move |y| {
            let a = (y * w + x0) as usize;
            let b = ((y + dy) * w + x0 + dx) as usize;
            (&prev[a..a + len], &cur[b..b + len])
        })
    };
    // Sum of |difference| over the region's samples for one shift (per row in i32: a row holds
    // at most a few thousand samples of 0..255, so no overflow; that sum vectorises well)
    let sad_of = |dx: i32, dy: i32| -> i64 {
        rows(dx, dy)
            .map(|(p, c)| {
                let row: i32 = if st == 1 {
                    p.iter().zip(c).map(|(p, c)| (p - c).abs()).sum()
                } else {
                    p.iter()
                        .step_by(st)
                        .zip(c.iter().step_by(st))
                        .map(|(p, c)| (p - c).abs())
                        .sum()
                };
                row as i64
            })
            .sum()
    };
    let sq_of = |dx: i32, dy: i32| -> i64 {
        rows(dx, dy)
            .flat_map(|(p, c)| p.iter().step_by(st).zip(c.iter().step_by(st)))
            .map(|(p, c)| {
                let d = (p - c) as i64;
                d * d
            })
            .sum()
    };
    let mut sads: Vec<(i64, i32, i32)> = Vec::with_capacity(((2 * r + 1) * (2 * r + 1)) as usize);
    for dy in cy - r..=cy + r {
        for dx in cx - r..=cx + r {
            if x0 + dx < 0 || y0 + dy < 0 || x1 + dx > w || y1 + dy > h {
                continue;
            }
            sads.push((sad_of(dx, dy), dx, dy));
        }
    }
    let &(best, bx, by) = sads.iter().min_by_key(|s| s.0)?;
    let mean = sads.iter().map(|s| s.0 as f64).sum::<f64>() / sads.len() as f64;
    // Spread of a SAD caused by noise alone: √samples × standard deviation of one |difference|
    let samples = (((x1 - x0 + step - 1) / step) * ((y1 - y0 + step - 1) / step)) as f64;
    let sq = sq_of(bx, by) as f64;
    let m1 = best as f64 / samples;
    let sigma = samples.sqrt() * (sq / samples - m1 * m1).max(0.0).sqrt();
    // Pure noise puts the best of a few hundred shifts about 3 σ below the mean
    if mean - (best as f64) <= 6.0 * sigma || mean <= best as f64 {
        return None;
    }
    // Shifts the noise cannot tell apart from the best one. Gathered around it (a basin): the
    // best one. Spread out (a line along a smooth gradient, or a repeating pattern): the one
    // closest to the centre, as nothing in the picture tells which one is right.
    let tol = (3.0 * sigma) as i64;
    let near = || sads.iter().filter(|s| s.0 <= best + tol);
    if near().all(|s| (s.1 - bx).abs() <= 1 && (s.2 - by).abs() <= 1) {
        return Some((bx, by));
    }
    near()
        .min_by_key(|s| {
            let (ddx, ddy) = ((s.1 - cx) as i64, (s.2 - cy) as i64);
            (ddx * ddx + ddy * ddy, s.0)
        })
        .map(|s| (s.1, s.2))
}

/// Global motion (in 1/2-size pixels) so that cur(x + dx, y + dy) matches prev(x, y): median of
/// the confident matches of 3×3 tiles at 1/8 size (people, cars or clouds moving in part of the
/// picture do not fool it; the whole picture at once when fewer than 3 tiles can tell), refined
/// at 1/2 size. (0, 0) when nothing in the picture can tell.
#[allow(clippy::too_many_arguments)]
pub(crate) fn global_motion(
    prev_eighth: &[i32],
    cur_eighth: &[i32],
    ew: usize,
    eh: usize,
    prev_half: &[i32],
    cur_half: &[i32],
    hw: usize,
    hh: usize,
) -> (i32, i32) {
    let (ewi, ehi) = (ew as i32, eh as i32);
    let mut dxs = Vec::with_capacity(9);
    let mut dys = Vec::with_capacity(9);
    if ew >= 12 && eh >= 12 {
        for ty in 0..3 {
            for tx in 0..3 {
                let x0 = tx * ewi / 3 + ewi / 12;
                let x1 = (tx + 1) * ewi / 3 - ewi / 12;
                let y0 = ty * ehi / 3 + ehi / 12;
                let y1 = (ty + 1) * ehi / 3 - ehi / 12;
                let region = (x0, x1, y0, y1);
                if let Some((dx, dy)) =
                    match_region(prev_eighth, cur_eighth, ewi, ehi, region, (0, 0), 8, 1)
                {
                    dxs.push(dx);
                    dys.push(dy);
                }
            }
        }
    }
    let (mx, my) = if dxs.len() >= 3 {
        dxs.sort_unstable();
        dys.sort_unstable();
        (dxs[dxs.len() / 2] * 4, dys[dys.len() / 2] * 4)
    } else if ew >= 12 && eh >= 12 {
        // Too few tiles can tell (dark, low-contrast scene): the whole picture together has more
        // to go on than any tile
        let region = (ewi / 12, ewi - ewi / 12, ehi / 12, ehi - ehi / 12);
        match_region(prev_eighth, cur_eighth, ewi, ehi, region, (0, 0), 8, 1)
            .map_or((0, 0), |(dx, dy)| (dx * 4, dy * 4))
    } else {
        (0, 0)
    };
    let (hwi, hhi) = (hw as i32, hh as i32);
    let region = (hwi / 4, hwi * 3 / 4, hhi / 4, hhi * 3 / 4);
    match_region(prev_half, cur_half, hwi, hhi, region, (mx, my), 3, 2).unwrap_or((mx, my))
}

impl Stabiliser {
    pub fn new(margin: i32) -> Self {
        let mut lut = [0u8; 256];
        for (i, v) in lut.iter_mut().enumerate() {
            *v = i as u8;
        }
        Self {
            margin: margin.max(0),
            prev: None,
            path_x: 0.0,
            path_y: 0.0,
            smooth_x: 0.0,
            smooth_y: 0.0,
            luma_history: VecDeque::new(),
            lut,
            mean_luma: 128.0,
        }
    }

    /// Estimates the global motion since the previous sampled frame ([global_motion]), low-passes
    /// the accumulated path and returns the crop origin (even numbers in 0..=2×margin, so the
    /// 4:2:0 chroma stays aligned). Also updates the deflicker curve.
    pub fn analyze(&mut self, y: &[u8], w: usize, h: usize, stride: usize) -> (i32, i32) {
        let (half, hw, hh) = luma_down(y, w, h, stride, 2);
        let (eighth, ew, eh) = eighth_of(&half, hw, hh);
        self.mean_luma = if eighth.is_empty() {
            128.0
        } else {
            eighth.iter().map(|v| *v as f64).sum::<f64>() as f32 / eighth.len() as f32
        };
        if let Some((ph, pe, phw, phh)) = &self.prev {
            if (*phw, *phh) == (hw, hh) {
                let f = global_motion(pe, &eighth, ew, eh, ph, &half, hw, hh);
                let (dx, dy) = (f.0 as f32 * 2.0, f.1 as f32 * 2.0);
                // Ignore implausible jumps (scene change, lens covered)
                if dx.abs() < w as f32 / 4.0 && dy.abs() < h as f32 / 4.0 {
                    self.path_x += dx;
                    self.path_y += dy;
                }
            }
        }
        self.prev = Some((half, eighth, hw, hh));
        self.smooth_x += 0.15 * (self.path_x - self.smooth_x);
        self.smooth_y += 0.15 * (self.path_y - self.smooth_y);
        let m = self.margin as f32;
        let cx = (self.path_x - self.smooth_x).clamp(-m, m);
        let cy = (self.path_y - self.smooth_y).clamp(-m, m);
        let ox = (((m + cx) as i32) & !1).clamp(0, 2 * self.margin);
        let oy = (((m + cy) as i32) & !1).clamp(0, 2 * self.margin);
        self.deflicker(self.mean_luma);
        (ox, oy)
    }

    /// Brightness pulled towards a weighted moving average of the last frames, so auto-exposure
    /// steps do not flash, while slow changes (a sunset) are kept.
    fn deflicker(&mut self, mean: f32) {
        self.luma_history.push_back(mean);
        while self.luma_history.len() > 8 {
            self.luma_history.pop_front();
        }
        let (mut num, mut den) = (0f32, 0f32);
        for (i, v) in self.luma_history.iter().enumerate() {
            let wgt = (i + 1) as f32;
            num += v * wgt;
            den += wgt;
        }
        let target = num / den;
        let gain = if mean > 4.0 {
            (target / mean).clamp(0.85, 1.18)
        } else {
            1.0
        };
        for (i, v) in self.lut.iter_mut().enumerate() {
            *v = ((i as f32 * gain) as i32).clamp(0, 255) as u8;
        }
    }
}

/// One plane copy: `pw`×`ph` samples starting at (`sx`, `sy`) of the source into the top-left of
/// the destination, with any pixel strides, optionally through a lookup table. Whatever lies
/// outside either buffer is skipped (U and V planes with pixel stride 2 end one byte early).
#[allow(clippy::too_many_arguments)]
pub fn copy_plane(
    src: &[u8],
    s_row: usize,
    s_pix: usize,
    dst: &mut [u8],
    d_row: usize,
    d_pix: usize,
    pw: usize,
    ph: usize,
    sx: usize,
    sy: usize,
    lut: Option<&[u8; 256]>,
) {
    if s_pix == 0 || d_pix == 0 {
        return;
    }
    for y in 0..ph {
        let sb = (y + sy)
            .checked_mul(s_row)
            .and_then(|r| r.checked_add(sx.checked_mul(s_pix)?));
        let db = y.checked_mul(d_row);
        let (Some(s), Some(d)) = (
            sb.and_then(|b| src.get(b..)),
            db.and_then(|b| dst.get_mut(b..)),
        ) else {
            break; // later rows lie further out
        };
        if s_pix == 1 && d_pix == 1 {
            let n = pw.min(s.len()).min(d.len());
            match lut {
                None => d[..n].copy_from_slice(&s[..n]),
                Some(l) => d[..n]
                    .iter_mut()
                    .zip(&s[..n])
                    .for_each(|(o, i)| *o = l[*i as usize]),
            }
        } else {
            let pairs = d.iter_mut().step_by(d_pix).zip(s.iter().step_by(s_pix));
            match lut {
                None => pairs.take(pw).for_each(|(o, i)| *o = *i),
                Some(l) => pairs.take(pw).for_each(|(o, i)| *o = l[*i as usize]),
            }
        }
    }
}

/// Output frame rate of a time-lapse clip.
pub const OUTPUT_FPS: i64 = 30;
/// Real time between kept frames at the start: 2 frames per second of real time = 15× speed.
pub const START_INTERVAL_MS: i64 = 500;
/// The clip may grow to 40 s; then every other frame is dropped (back to 20 s) and the interval doubles.
pub const MAX_FRAMES: i64 = 40 * OUTPUT_FPS;
/// The interval stops doubling at one frame per hour.
const MAX_INTERVAL_MS: i64 = 3_600_000;

/// Speed factor of a time-lapse taken every `interval_ms`.
pub fn speed(interval_ms: i64) -> i64 {
    interval_ms.clamp(1, MAX_INTERVAL_MS) * OUTPUT_FPS / 1000
}

/// Whether the camera frame arriving at `now_ms` is kept, and the new reference time. Kept frames
/// follow an even rhythm (late arrivals do not add up), but after a long gap the rhythm restarts.
pub fn due(now_ms: i64, last_ms: i64, interval_ms: i64) -> (bool, i64) {
    let interval = interval_ms.clamp(1, MAX_INTERVAL_MS);
    if last_ms == 0 || now_ms < last_ms {
        return (true, now_ms);
    }
    let gap = now_ms - last_ms;
    if gap < interval {
        (false, last_ms)
    } else if gap >= 2 * interval {
        (true, now_ms)
    } else {
        (true, last_ms + interval)
    }
}

#[derive(Debug, PartialEq, serde::Serialize)]
pub struct Decimate {
    /// Drop every other stored frame (keep indices 0, 2, 4 ...)
    pub drop_odd: bool,
    pub limit: i64,
    pub interval_ms: i64,
    pub speed: i64,
}

/// Called after each kept frame. When the clip is full, halve it and double the interval. If the
/// encoder did not make every frame a key frame, frames cannot be dropped: the clip is allowed to
/// grow another 40 s instead (otherwise the interval would double after every frame).
pub fn decimate(kept: i64, limit: i64, all_key_frames: bool, interval_ms: i64) -> Decimate {
    let interval = interval_ms.clamp(1, MAX_INTERVAL_MS);
    let limit = limit.max(2);
    if kept < limit {
        return Decimate {
            drop_odd: false,
            limit,
            interval_ms: interval,
            speed: speed(interval),
        };
    }
    let interval = (interval * 2).min(MAX_INTERVAL_MS);
    Decimate {
        drop_odd: all_key_frames,
        limit: if all_key_frames {
            limit
        } else {
            limit.saturating_add(MAX_FRAMES)
        },
        interval_ms: interval,
        speed: speed(interval),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn scene(w: usize, h: usize, ox: i32, oy: i32) -> Vec<u8> {
        // smooth random-ish texture, shifted by (ox, oy)
        (0..w * h)
            .map(|i| {
                let x = (i % w) as i32 + ox;
                let y = (i / w) as i32 + oy;
                let v = ((x * 7 + y * 13) % 97) as f32
                    + ((x / 9 + y / 11) % 5) as f32 * 30.0
                    + ((x as f32 / 17.0).sin() * 40.0);
                (v.clamp(0.0, 255.0)) as u8
            })
            .collect()
    }

    #[test]
    fn sizes() {
        let (m, w, h) = encoder_size(1920, 1080);
        assert_eq!(m, 64);
        assert_eq!(w % 16, 0);
        assert_eq!(h % 16, 0);
        assert_eq!((w, h), (1792, 944));
    }

    #[test]
    fn follows_shake() {
        let (w, h) = (640usize, 480usize);
        let mut s = Stabiliser::new(28);
        let a = scene(w, h, 0, 0);
        let first = s.analyze(&a, w, h, w);
        assert_eq!(first, (28, 28));
        // the camera moved: content shifted by 8 px; the crop window moves with it
        let b = scene(w, h, 8, 0);
        let (ox, _oy) = s.analyze(&b, w, h, w);
        assert_ne!(ox, 28);
        assert_eq!(ox % 2, 0);
    }

    #[test]
    fn deflicker_damps_jumps() {
        let mut s = Stabiliser::new(0);
        for _ in 0..8 {
            s.deflicker(100.0);
        }
        s.deflicker(150.0); // sudden exposure step
        assert!(s.lut[200] < 200);
        assert!(s.lut[200] >= 170);
    }

    #[test]
    fn copies_planes() {
        let src: Vec<u8> = (0..32u8).collect(); // 4 rows, stride 8
        let mut dst = vec![0u8; 12];
        copy_plane(&src, 8, 2, &mut dst, 3, 1, 3, 2, 1, 1, None);
        assert_eq!(&dst[..6], &[10, 12, 14, 18, 20, 22]);
        let mut lut = [0u8; 256];
        lut[10] = 99;
        copy_plane(&src, 8, 2, &mut dst, 3, 1, 1, 1, 1, 1, Some(&lut));
        assert_eq!(dst[0], 99);
    }

    /// Smooth, non-repeating texture (bilinear value noise on a 12 px grid plus finer detail).
    pub(crate) fn texture(x: i32, y: i32) -> f32 {
        fn hash(x: i32, y: i32) -> f32 {
            let mut v = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77);
            v ^= v >> 15;
            v = v.wrapping_mul(0x2C1B_3C6D);
            v ^= v >> 12;
            (v & 0xff) as f32
        }
        let layer = |g: i32| {
            let (gx, gy) = (x.div_euclid(g), y.div_euclid(g));
            let (fx, fy) = (
                x.rem_euclid(g) as f32 / g as f32,
                y.rem_euclid(g) as f32 / g as f32,
            );
            let a = hash(gx, gy) * (1.0 - fx) + hash(gx + 1, gy) * fx;
            let b = hash(gx, gy + 1) * (1.0 - fx) + hash(gx + 1, gy + 1) * fx;
            a * (1.0 - fy) + b * fy
        };
        0.6 * layer(12) + 0.4 * layer(5)
    }

    fn xorshift(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    fn textured(
        w: usize,
        h: usize,
        stride: usize,
        ox: i32,
        oy: i32,
        noise: u64,
        seed: &mut u64,
    ) -> Vec<u8> {
        let mut out = vec![0u8; (h - 1) * stride + w]; // exact capacity, like a camera plane
        for y in 0..h {
            for x in 0..w {
                let n = if noise > 0 {
                    (xorshift(seed) % (2 * noise + 1)) as f32 - noise as f32
                } else {
                    0.0
                };
                let v = texture(x as i32 + ox, y as i32 + oy) * 0.8 + 20.0 + n;
                out[y * stride + x] = v.clamp(0.0, 255.0) as u8;
            }
        }
        out
    }

    fn motion(a: &[u8], b: &[u8], w: usize, h: usize, stride: usize) -> (i32, i32) {
        let (ha, hw, hh) = luma_down(a, w, h, stride, 2);
        let (hb, _, _) = luma_down(b, w, h, stride, 2);
        let (ea, ew, eh) = eighth_of(&ha, hw, hh);
        let (eb, _, _) = eighth_of(&hb, hw, hh);
        global_motion(&ea, &eb, ew, eh, &ha, &hb, hw, hh)
    }

    #[test]
    fn finds_the_shift_exactly() {
        let (w, h, stride) = (640usize, 480usize, 704usize);
        let mut seed = 5u64;
        let a = textured(w, h, stride, 0, 0, 3, &mut seed);
        for (dx, dy) in [
            (0, 0),
            (8, 0),
            (0, -6),
            (-14, 10),
            (30, -24),
            (-60, 40),
            (2, 2),
        ] {
            let b = textured(w, h, stride, dx, dy, 3, &mut seed);
            // content moved by (-dx, -dy): cur(x + d) = prev(x) for d = -(dx, dy)
            assert_eq!(
                motion(&a, &b, w, h, stride),
                (-dx / 2, -dy / 2),
                "shift ({dx}, {dy})"
            );
        }
    }

    #[test]
    fn featureless_frames_do_not_move_the_crop() {
        let (w, h) = (1280usize, 720usize);
        let (m, _, _) = encoder_size(w as i32, h as i32);
        // black (lens covered, night) and pure noise (clear sky, dark scene)
        let mut s = Stabiliser::new(m);
        let black = vec![0u8; w * h];
        for _ in 0..10 {
            assert_eq!(s.analyze(&black, w, h, w), (m, m));
        }
        let mut s = Stabiliser::new(m);
        let mut seed = 77u64;
        for _ in 0..12 {
            let f: Vec<u8> = (0..w * h)
                .map(|_| 40 + (xorshift(&mut seed) % 9) as u8)
                .collect();
            let (ox, oy) = s.analyze(&f, w, h, w);
            assert!(
                (ox - m).abs() <= 2 && (oy - m).abs() <= 2,
                "{ox},{oy} vs {m}"
            );
        }
        // a vertical gradient only tells vertical motion: no sideways drift
        let mut s = Stabiliser::new(m);
        for k in 0..8 {
            let f: Vec<u8> = (0..w * h)
                .map(|i| {
                    let y = (i / w) as i32 + k * 4;
                    (30 + y / 6 + (xorshift(&mut seed) % 5) as i32) as u8
                })
                .collect();
            let (ox, _) = s.analyze(&f, w, h, w);
            assert!((ox - m).abs() <= 2, "sideways drift {ox} vs {m}");
        }
    }

    #[test]
    fn steady_shake_is_followed_then_recentred() {
        let (w, h) = (640usize, 480usize);
        let (m, _, _) = encoder_size(w as i32, h as i32);
        let mut s = Stabiliser::new(m);
        let mut seed = 9u64;
        let mut last = (0, 0);
        for k in 0..30 {
            let f = textured(w, h, w, if k >= 1 { 10 } else { 0 }, 0, 2, &mut seed);
            last = s.analyze(&f, w, h, w);
            if k == 1 {
                // content moved 10 px left: the window follows at once
                assert!(last.0 <= m - 8, "{last:?}");
            }
        }
        // a lasting move is a reframing, not shake: back to the centre
        assert!(
            (last.0 - m).abs() <= 2 && (last.1 - m).abs() <= 2,
            "{last:?}"
        );
    }

    #[test]
    fn analyze_never_panics() {
        let mut s = Stabiliser::new(10);
        let data = vec![7u8; 1000];
        for (w, h, st) in [
            (0, 0, 1),
            (3, 3, 3),
            (640, 480, 640),
            (100, 9, 100),
            (64, 64, 2000),
            (31, 31, 31),
        ] {
            let (ox, oy) = s.analyze(&data, w, h, st);
            assert!((0..=20).contains(&ox) && (0..=20).contains(&oy) && ox % 2 == 0 && oy % 2 == 0);
        }
        assert_eq!(s.analyze(&[], 640, 480, 640), (10, 10));
    }

    #[test]
    fn luma_down_matches_naive_with_any_stride() {
        let mut seed = 3u64;
        for (w, h, stride) in [
            (17usize, 9usize, 17usize),
            (16, 8, 16),
            (33, 21, 40),
            (5, 5, 7),
        ] {
            let y = textured(w, h, stride, 0, 0, 20, &mut seed);
            let (d, dw, dh) = luma_down(&y, w, h, stride, 2);
            assert_eq!((dw, dh), (w / 2, h / 2));
            for oy in 0..dh {
                for ox in 0..dw {
                    let mut s = 0;
                    for j in 0..2 {
                        for i in 0..2 {
                            s += y[(oy * 2 + j) * stride + ox * 2 + i] as i32;
                        }
                    }
                    assert_eq!(d[oy * dw + ox], s / 4);
                }
            }
        }
        // a buffer cut short reads zeros instead of panicking
        let (d, _, _) = luma_down(&[200; 10], 8, 8, 8, 2);
        assert_eq!(d.len(), 16);
        assert_eq!(d[0], 200);
        assert_eq!(d[15], 0);
        assert!(luma_down(&[1, 2, 3], 4, 4, 4, 0).0.is_empty());
    }

    #[test]
    fn encoder_sizes_for_small_and_odd_frames() {
        assert_eq!(encoder_size(640, 480), (28, 576, 416));
        assert_eq!(encoder_size(176, 144), (8, 160, 128));
        assert_eq!(encoder_size(1280, 720), (42, 1184, 624));
        assert_eq!(encoder_size(4000, 3000), (180, 3632, 2640));
        for (w, h) in [(0, 0), (-5, 100), (1, 1), (15, 15), (i32::MIN, i32::MAX)] {
            let (m, ew, eh) = encoder_size(w, h);
            assert!(m >= 0 && ew >= 0 && eh >= 0, "{w}x{h}");
        }
        // the crop window always fits: offset ≤ 2×margin and width + 2×margin ≤ frame
        for w in (16..2000).step_by(37) {
            for h in (16..2000).step_by(53) {
                let (m, ew, eh) = encoder_size(w, h);
                assert!(ew + 2 * m <= w && eh + 2 * m <= h && m % 2 == 0 && ew % 16 == 0);
            }
        }
    }

    #[test]
    fn copies_interleaved_chroma_at_exact_capacity() {
        // camera U/V with pixel stride 2: one buffer, U ends one byte before the interleaved row
        let (cw, ch, row) = (6usize, 4usize, 16usize);
        let full: Vec<u8> = (0..(ch - 1) * row + cw * 2).map(|i| i as u8).collect();
        let u = &full[..full.len() - 1];
        let v = &full[1..];
        // encoder side NV12 with stride 14: U plane also one byte short
        let mut nv = vec![0u8; (ch - 1) * 14 + cw * 2];
        let n = nv.len();
        copy_plane(u, row, 2, &mut nv[..n - 1], 14, 2, cw, ch, 0, 0, None);
        copy_plane(v, row, 2, &mut nv[1..], 14, 2, cw, ch, 0, 0, None);
        for y in 0..ch {
            for x in 0..cw {
                assert_eq!(nv[y * 14 + x * 2], full[y * row + x * 2]);
                assert_eq!(nv[y * 14 + x * 2 + 1], full[y * row + x * 2 + 1]);
            }
        }
        // window offset and planar destination; the last sample is the last byte of U
        let mut planar = vec![0u8; 3 * 2];
        copy_plane(u, row, 2, &mut planar, 3, 1, 3, 2, 3, 2, None);
        assert_eq!(planar, vec![38, 40, 42, 54, 56, 58]);
        assert_eq!(*u.last().unwrap(), 58);
    }

    #[test]
    fn copy_paths_agree_and_stay_in_bounds() {
        let src: Vec<u8> = (0..200u32).map(|i| (i * 7 % 256) as u8).collect();
        let mut lut = [0u8; 256];
        for (i, v) in lut.iter_mut().enumerate() {
            *v = 255 - i as u8;
        }
        for (pw, ph, sx, sy) in [(5, 5, 0, 0), (10, 10, 5, 5), (20, 30, 0, 0), (3, 3, 18, 18)] {
            let mut a = vec![0u8; 60];
            let mut b = vec![0u8; 60];
            copy_plane(&src, 20, 1, &mut a, 6, 1, pw, ph, sx, sy, Some(&lut));
            // the general path (pixel stride 1 written as a step) gives the same bytes
            for y in 0..ph {
                for x in 0..pw.min(6) {
                    let si = (y + sy) * 20 + sx + x;
                    let di = y * 6 + x;
                    if si < src.len() && di < b.len() && x < 6 {
                        b[di] = lut[src[si] as usize];
                    }
                }
            }
            // rows of width 6 wrap into the next row when pw > 6; compare only full rows
            if pw <= 6 {
                assert_eq!(a, b, "{pw}x{ph} at {sx},{sy}");
            }
        }
        // zero or huge strides and sizes are ignored, never a panic
        let mut d = vec![0u8; 8];
        copy_plane(&src, 0, 0, &mut d, 0, 0, 4, 4, 0, 0, None);
        copy_plane(&src, usize::MAX, 1, &mut d, 1, 1, 4, 4, 1, 1, None);
        copy_plane(&src, 1, usize::MAX, &mut d, 1, 1, 4, 4, 2, 0, None);
        copy_plane(&[], 4, 1, &mut d, 4, 1, 4, 4, 0, 0, None);
        copy_plane(&src, 4, 2, &mut [], 4, 2, 4, 4, 0, 0, Some(&lut));
    }

    #[test]
    fn deflicker_is_identity_when_steady_and_monotonic() {
        let mut s = Stabiliser::new(0);
        for _ in 0..10 {
            s.deflicker(90.0);
        }
        assert!(s.lut.iter().enumerate().all(|(i, v)| *v as usize == i));
        s.deflicker(30.0);
        assert!(s.lut.windows(2).all(|p| p[1] >= p[0]));
        s.deflicker(2.0); // nearly black: no gain
        assert_eq!(s.lut[100], 100);
    }

    #[test]
    fn low_contrast_noisy_scenes() {
        // a night scene: faint texture under strong noise; small errors are fine, no wandering
        let (w, h) = (1280usize, 720usize);
        for (contrast, noise, slack) in [(0.15f32, 20u64, 0), (0.08, 25, 2), (0.04, 30, 3)] {
            let mut seed = 11u64;
            let mut mk = |dx: i32, dy: i32| -> Vec<u8> {
                (0..w * h)
                    .map(|i| {
                        let (x, y) = ((i % w) as i32 + dx, (i / w) as i32 + dy);
                        let n = (xorshift(&mut seed) % (2 * noise + 1)) as f32 - noise as f32;
                        (texture(x, y) * contrast + 30.0 + n).clamp(0.0, 255.0) as u8
                    })
                    .collect()
            };
            let a = mk(0, 0);
            for (dx, dy) in [(0, 0), (8, -6), (-20, 14), (40, 0)] {
                let b = mk(dx, dy);
                let (mx, my) = motion(&a, &b, w, h, w);
                assert!(
                    (mx + dx / 2).abs() <= slack && (my + dy / 2).abs() <= slack,
                    "contrast {contrast} noise {noise}: ({mx}, {my}) for ({dx}, {dy})"
                );
            }
        }
    }

    #[test]
    fn schedule_keeps_an_even_rhythm() {
        // first frame is always kept
        assert_eq!(due(10_000, 0, 500), (true, 10_000));
        assert_eq!(due(10_300, 10_000, 500), (false, 10_000));
        // a late frame keeps the rhythm (next due at 11 000, not 11 040)
        assert_eq!(due(10_540, 10_000, 500), (true, 10_500));
        // after a long gap the rhythm restarts
        assert_eq!(due(13_000, 10_000, 500), (true, 13_000));
        // clock going backwards never blocks recording
        assert_eq!(due(5_000, 10_000, 500), (true, 5_000));
        assert_eq!(speed(START_INTERVAL_MS), 15);
    }

    #[test]
    fn decimation_halves_the_clip_and_doubles_the_speed() {
        let d = decimate(MAX_FRAMES - 1, MAX_FRAMES, true, 500);
        assert!(!d.drop_odd);
        assert_eq!(d.speed, 15);
        let d = decimate(MAX_FRAMES, MAX_FRAMES, true, 500);
        assert_eq!(
            d,
            Decimate {
                drop_odd: true,
                limit: MAX_FRAMES,
                interval_ms: 1000,
                speed: 30
            }
        );
        // encoder without all key frames: grow the limit instead
        let d = decimate(MAX_FRAMES, MAX_FRAMES, false, 1000);
        assert!(!d.drop_odd);
        assert_eq!(d.limit, 2 * MAX_FRAMES);
        assert_eq!(d.speed, 60);
        // never overflows, however long it runs
        let mut iv = 500;
        for _ in 0..100 {
            iv = decimate(10, 10, true, iv).interval_ms;
        }
        assert_eq!(iv, 3_600_000);
        let d = decimate(i64::MAX, i64::MAX, false, i64::MAX);
        assert!(d.limit > 0 && d.speed > 0);
    }
}

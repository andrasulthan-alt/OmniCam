// SPDX-License-Identifier: GPL-3.0-or-later
//! Night / HDR photo: several frames of the same scene are aligned and averaged, the way Google's
//! HDR+ and Night Sight work. Averaging N frames cuts noise by about √N, so dark scenes can be
//! brightened and shadows lifted without turning into grain, and a slightly darker burst keeps
//! bright skies and lamps from burning out.
//!
//! Steps, per frame after the first (the reference):
//!  1. Global shift: median of 3×3 tile matches at 1/8 size, refined at 1/2 size.
//!  2. Local shift per 64×64 tile (±2 px at 1/2 size around the global shift), kept only when it
//!     matches clearly better, so hand rotation and small parallax are handled.
//!  3. Robust weight per 2×2 cell: pixels that still differ from the reference by more than the
//!     noise (something moved) get little or no weight. Moving people and cars therefore come from
//!     the reference frame alone instead of leaving ghosts.
//!  4. Weighted sums of Y, U and V.
//!
//! [`Merger::finish`] then divides, applies a tone curve (gain to a target brightness in linear
//! light, highlights rolled off instead of clipped), rescales colour to match the new brightness,
//! sharpens lightly and returns an NV21 image for the JPEG encoder.

use crate::lapse::{luma_down, match_region};

/// Most frames one merge accepts (weights are summed in a u8).
pub const MAX_FRAMES: usize = 15;
const FULL: u16 = 16; // weight of a perfectly matching cell
const TILE: usize = 32; // tile size at 1/2 resolution (64 full-resolution pixels)

/// A YUV_420_888 frame as Android delivers it: any row and pixel strides.
pub struct Yuv<'a> {
    pub y: &'a [u8],
    pub y_row: usize,
    pub u: &'a [u8],
    pub v: &'a [u8],
    pub uv_row: usize,
    pub uv_pix: usize,
}

pub struct Merger {
    w: usize,
    h: usize,
    hw: usize,
    hh: usize,
    frames: usize,
    ref_half: Vec<i32>,
    ref_eighth: Vec<i32>,
    acc_y: Vec<u16>,
    acc_u: Vec<u16>,
    acc_v: Vec<u16>,
    wsum: Vec<u8>,
    /// Share of cells (0..1) that matched the reference in the last frame; low = blurry or moving.
    pub last_match: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    /// Exposure compensation used for the burst, in stops (-1 = one stop darker).
    pub ev_shift: f32,
    /// Dark scene: brighten towards a night-photo look.
    pub night: bool,
}

impl Merger {
    /// `w` and `h` are rounded down to even numbers.
    pub fn new(w: usize, h: usize) -> Self {
        let (w, h) = (w & !1, h & !1);
        let (hw, hh) = (w / 2, h / 2);
        Self {
            w,
            h,
            hw,
            hh,
            frames: 0,
            ref_half: Vec::new(),
            ref_eighth: Vec::new(),
            acc_y: vec![0; w * h],
            acc_u: vec![0; hw * hh],
            acc_v: vec![0; hw * hh],
            wsum: vec![0; hw * hh],
            last_match: 1.0,
        }
    }

    pub fn frames(&self) -> usize {
        self.frames
    }

    pub fn size(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    fn eighth_of(half: &[i32], hw: usize, hh: usize) -> (Vec<i32>, usize, usize) {
        let (ew, eh) = (hw / 4, hh / 4);
        let mut e = vec![0i32; ew * eh];
        for y in 0..eh {
            for x in 0..ew {
                let mut s = 0;
                for j in 0..4 {
                    let r = (y * 4 + j) * hw + x * 4;
                    for i in 0..4 {
                        s += half[r + i];
                    }
                }
                e[y * ew + x] = s / 16;
            }
        }
        (e, ew, eh)
    }

    #[inline]
    fn chroma(f: &Yuv, plane_u: bool, cx: usize, cy: usize) -> u8 {
        let p = if plane_u { f.u } else { f.v };
        *p.get(cy * f.uv_row + cx * f.uv_pix).unwrap_or(&128)
    }

    /// Adds a frame. Frames must all have the merger's size (or larger; the top-left part is used).
    /// Returns false when the frame was skipped (too many frames or too small).
    pub fn add(&mut self, f: &Yuv) -> bool {
        if self.frames >= MAX_FRAMES || self.w < 64 || self.h < 64 {
            return false;
        }
        if f.y.len() < (self.h - 1) * f.y_row + self.w {
            return false;
        }
        let (half, hw, hh) = luma_down(f.y, self.w, self.h, f.y_row, 2);
        debug_assert_eq!((hw, hh), (self.hw, self.hh));
        if self.frames == 0 {
            for y in 0..self.h {
                let row = &f.y[y * f.y_row..y * f.y_row + self.w];
                for (x, v) in row.iter().enumerate() {
                    self.acc_y[y * self.w + x] = *v as u16 * FULL;
                }
            }
            for cy in 0..self.hh {
                for cx in 0..self.hw {
                    let i = cy * self.hw + cx;
                    self.acc_u[i] = Self::chroma(f, true, cx, cy) as u16 * FULL;
                    self.acc_v[i] = Self::chroma(f, false, cx, cy) as u16 * FULL;
                    self.wsum[i] = FULL as u8;
                }
            }
            let (e, _, _) = Self::eighth_of(&half, hw, hh);
            self.ref_eighth = e;
            self.ref_half = half;
            self.frames = 1;
            return true;
        }

        let (cur_eighth, ew, eh) = Self::eighth_of(&half, hw, hh);
        let (gx, gy) = self.global_shift(&cur_eighth, ew, eh, &half);
        let offsets = self.tile_shifts(&half, gx, gy);

        // Noise level: median absolute difference at the global shift (2×2-averaged samples)
        let noise = self.noise_level(&half, gx, gy);
        let t = (noise * 3.0).max(4.0);

        let tiles_x = self.hw.div_ceil(TILE);
        let (w, hw, hh) = (self.w, self.hw, self.hh);
        let ref_half = &self.ref_half;
        let half = &half;
        let offsets = &offsets;
        // Rows of 2×2 cells are independent: split them over the CPU cores
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        let band = hh.div_ceil(threads).max(1);
        let matched: usize = std::thread::scope(|sc| {
            let jobs: Vec<_> = self
                .wsum
                .chunks_mut(band * hw)
                .zip(self.acc_u.chunks_mut(band * hw))
                .zip(self.acc_v.chunks_mut(band * hw))
                .zip(self.acc_y.chunks_mut(band * hw * 4))
                .enumerate()
                .map(|(bi, (((ws, au), av), ay))| {
                    sc.spawn(move || {
                        let mut matched = 0usize;
                        let cy0 = bi * band;
                        for (r, cy) in (cy0..(cy0 + band).min(hh)).enumerate() {
                            let ty = cy / TILE;
                            for cx in 0..hw {
                                let (dx, dy) = offsets[ty * tiles_x + cx / TILE];
                                let (sx, sy) = (cx as i32 + dx, cy as i32 + dy);
                                if sx < 0 || sy < 0 || sx >= hw as i32 || sy >= hh as i32 {
                                    continue;
                                }
                                let (sx, sy) = (sx as usize, sy as usize);
                                let d = (ref_half[cy * hw + cx] - half[sy * hw + sx]).abs() as f32;
                                let q = if d <= t {
                                    FULL
                                } else if d >= 2.0 * t {
                                    0
                                } else {
                                    (FULL as f32 * (2.0 * t - d) / t) as u16
                                };
                                if q == 0 {
                                    continue;
                                }
                                if q == FULL {
                                    matched += 1;
                                }
                                let i = r * hw + cx;
                                ws[i] = ws[i].saturating_add(q as u8);
                                au[i] =
                                    au[i].saturating_add(Self::chroma(f, true, sx, sy) as u16 * q);
                                av[i] =
                                    av[i].saturating_add(Self::chroma(f, false, sx, sy) as u16 * q);
                                for j in 0..2 {
                                    let src = &f.y[(sy * 2 + j) * f.y_row + sx * 2..];
                                    let dst = (r * 2 + j) * w + cx * 2;
                                    for (i2, s) in src.iter().take(2).enumerate() {
                                        ay[dst + i2] = ay[dst + i2].saturating_add(*s as u16 * q);
                                    }
                                }
                            }
                        }
                        matched
                    })
                })
                .collect();
            jobs.into_iter().map(|j| j.join().unwrap_or(0)).sum()
        });
        self.last_match = matched as f32 / (self.hw * self.hh).max(1) as f32;
        self.frames += 1;
        true
    }

    /// Global shift (in 1/2-resolution pixels) of the frame against the reference.
    fn global_shift(&self, cur_eighth: &[i32], ew: usize, eh: usize, half: &[i32]) -> (i32, i32) {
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
                    let d = match_region(
                        &self.ref_eighth,
                        cur_eighth,
                        ewi,
                        ehi,
                        (x0, x1, y0, y1),
                        (0, 0),
                        8,
                        1,
                    );
                    dxs.push(d.0);
                    dys.push(d.1);
                }
            }
        } else {
            dxs.push(0);
            dys.push(0);
        }
        dxs.sort_unstable();
        dys.sort_unstable();
        let (mx, my) = (dxs[dxs.len() / 2] * 4, dys[dys.len() / 2] * 4);
        let (hwi, hhi) = (self.hw as i32, self.hh as i32);
        match_region(
            &self.ref_half,
            half,
            hwi,
            hhi,
            (hwi / 4, hwi * 3 / 4, hhi / 4, hhi * 3 / 4),
            (mx, my),
            3,
            2,
        )
    }

    /// Per-tile shift at 1/2 resolution: ±2 around the global shift, used only when it matches
    /// clearly better than the global one.
    fn tile_shifts(&self, half: &[i32], gx: i32, gy: i32) -> Vec<(i32, i32)> {
        let (hwi, hhi) = (self.hw as i32, self.hh as i32);
        let tiles_x = self.hw.div_ceil(TILE);
        let tiles_y = self.hh.div_ceil(TILE);
        let mut out = vec![(gx, gy); tiles_x * tiles_y];
        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                let x0 = (tx * TILE) as i32;
                let y0 = (ty * TILE) as i32;
                let x1 = (x0 + TILE as i32).min(hwi);
                let y1 = (y0 + TILE as i32).min(hhi);
                let sad = |dx: i32, dy: i32| -> Option<i64> {
                    if x0 + dx < 0 || y0 + dy < 0 || x1 + dx > hwi || y1 + dy > hhi {
                        return None;
                    }
                    let mut s = 0i64;
                    let mut y = y0;
                    while y < y1 {
                        let a = (y * hwi) as usize;
                        let b = ((y + dy) * hwi + dx) as usize;
                        let mut x = x0 as usize;
                        while (x as i32) < x1 {
                            s += (self.ref_half[a + x] - half[b + x]).abs() as i64;
                            x += 2;
                        }
                        y += 2;
                    }
                    Some(s)
                };
                let Some(base) = sad(gx, gy) else { continue };
                let mut best = (base, gx, gy);
                for dy in gy - 2..=gy + 2 {
                    for dx in gx - 2..=gx + 2 {
                        if let Some(s) = sad(dx, dy) {
                            if s < best.0 {
                                best = (s, dx, dy);
                            }
                        }
                    }
                }
                // Only a clear improvement: flat tiles (sky, walls) keep the global shift
                if (best.0 as f64) < base as f64 * 0.85 {
                    out[ty * tiles_x + tx] = (best.1, best.2);
                }
            }
        }
        out
    }

    /// Typical difference between two aligned frames where nothing moved (median of a sample).
    fn noise_level(&self, half: &[i32], gx: i32, gy: i32) -> f32 {
        let mut diffs: Vec<i32> = Vec::with_capacity(4096);
        let step = ((self.hw * self.hh) / 4096).max(1);
        let mut i = 0;
        while i < self.hw * self.hh {
            let (cx, cy) = ((i % self.hw) as i32, (i / self.hw) as i32);
            let (sx, sy) = (cx + gx, cy + gy);
            if sx >= 0 && sy >= 0 && sx < self.hw as i32 && sy < self.hh as i32 {
                diffs.push((self.ref_half[i] - half[(sy * self.hw as i32 + sx) as usize]).abs());
            }
            i += step;
        }
        if diffs.is_empty() {
            return 4.0;
        }
        let mid = diffs.len() / 2;
        *diffs.select_nth_unstable(mid).1 as f32
    }

    /// Merged picture as NV21 (Y plane, then V/U interleaved), toned for `look`.
    pub fn finish(&self, look: Look) -> Vec<u8> {
        let (w, h, hw, hh) = (self.w, self.h, self.hw, self.hh);
        let mut out = vec![0u8; w * h + 2 * hw * hh];
        if self.frames == 0 {
            return out;
        }
        // Merged luma in 10-bit precision (0..1023)
        let mut y10 = vec![0u16; w * h];
        let mut hist = vec![0u32; 1024];
        for y in 0..h {
            for x in 0..w {
                let ws = self.wsum[(y / 2) * hw + x / 2].max(1) as u32;
                let v = ((self.acc_y[y * w + x] as u32 * 4 + ws / 2) / ws).min(1023) as u16;
                y10[y * w + x] = v;
                hist[v as usize] += 1;
            }
        }
        let lut = tone_curve(&hist, look);

        // Luma through the curve, then a light unsharp mask (noise is low after merging)
        let amount = if self.frames >= 4 { 0.35 } else { 0.15 };
        for y in 0..h {
            for x in 0..w {
                let c = lut[y10[y * w + x] as usize] as i32;
                let (xl, xr) = (x.saturating_sub(1), (x + 1).min(w - 1));
                let (yu, yd) = (y.saturating_sub(1), (y + 1).min(h - 1));
                let blur = (lut[y10[yu * w + x] as usize] as i32
                    + lut[y10[yd * w + x] as usize] as i32
                    + lut[y10[y * w + xl] as usize] as i32
                    + lut[y10[y * w + xr] as usize] as i32
                    + 4 * c)
                    / 8;
                let d = c - blur;
                let s = if d.abs() > 2 {
                    c as f32 + amount * d as f32
                } else {
                    c as f32
                };
                out[y * w + x] = s.round().clamp(0.0, 255.0) as u8;
            }
        }

        // Colour: scale chroma with the brightness change of its 2×2 cell, a touch more for night
        let sat = if look.night { 1.08 } else { 1.03 };
        let vu = &mut out[w * h..];
        for cy in 0..hh {
            for cx in 0..hw {
                let i = cy * hw + cx;
                let ws = self.wsum[i].max(1) as f32;
                let mut yin = 0f32;
                let mut yout = 0f32;
                for j in 0..2 {
                    for k in 0..2 {
                        let v = y10[(cy * 2 + j) * w + cx * 2 + k];
                        yin += v as f32 / 4.0;
                        yout += lut[v as usize] as f32;
                    }
                }
                let ratio = ((yout + 8.0) / (yin + 8.0)).clamp(0.6, 2.5) * sat;
                let u = self.acc_u[i] as f32 / ws - 128.0;
                let v = self.acc_v[i] as f32 / ws - 128.0;
                vu[i * 2] = (128.0 + v * ratio).round().clamp(0.0, 255.0) as u8;
                vu[i * 2 + 1] = (128.0 + u * ratio).round().clamp(0.0, 255.0) as u8;
            }
        }
        out
    }
}

#[inline]
fn to_lin(v: f32) -> f32 {
    v.max(0.0).powf(2.2)
}

#[inline]
fn to_gamma(v: f32) -> f32 {
    v.max(0.0).powf(1.0 / 2.2)
}

/// Extended Reinhard: maps `white` to 1 and leaves values unchanged when nothing would clip.
#[inline]
fn roll_off(l: f32, white: f32) -> f32 {
    if white <= 1.0 {
        l.min(1.0)
    } else {
        l * (1.0 + l / (white * white)) / (1.0 + l)
    }
}

/// 10-bit merged luma → 8-bit output. Brightness is set in linear light: the burst's exposure
/// shift is undone, a dark scene is brought towards a night-photo brightness (at most 4× more
/// than captured), and whatever would then exceed white is rolled off instead of clipped.
pub fn tone_curve(hist: &[u32], look: Look) -> Vec<u8> {
    let total: u64 = hist.iter().map(|c| *c as u64).sum::<u64>().max(1);
    let pct = |p: f64| -> f32 {
        let target = (total as f64 * p) as u64;
        let mut acc = 0u64;
        for (i, c) in hist.iter().enumerate() {
            acc += *c as u64;
            if acc > target {
                return i as f32 / 1023.0;
            }
        }
        1.0
    };
    let median = to_lin(pct(0.5)).max(1e-4);
    let top = to_lin(pct(0.995)).max(1e-4);

    let restore = 2f32.powf(-look.ev_shift.min(0.0)); // undo a darker burst
    let curve = |g: f32, white: f32, x: f32| roll_off(x * g, white);
    let mut gain = restore;
    if look.night {
        // Night photos look right with the middle of the picture around 30 % grey (not daylight)
        let target = to_lin(0.30);
        let (mut lo, mut hi) = (restore.max(1.0), (restore * 4.0).max(1.0));
        for _ in 0..24 {
            let g = (lo + hi) / 2.0;
            if curve(g, (top * g).max(1.0), median) < target {
                lo = g;
            } else {
                hi = g;
            }
        }
        gain = (lo + hi) / 2.0;
    }
    let white = (top * gain).max(1.0);
    (0..1024)
        .map(|i| {
            let l = to_lin(i as f32 / 1023.0);
            (to_gamma(curve(gain, white, l)) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8
        })
        .collect()
}

/// How to take the burst for a scene whose preview has the given average luma (0..255):
/// (frames, exposure compensation in stops, night look).
pub fn plan(mean_luma: f32, ev_supported: bool) -> (usize, f32, bool) {
    if mean_luma < 40.0 {
        (10, 0.0, true)
    } else if mean_luma < 80.0 {
        (8, 0.0, true)
    } else if ev_supported {
        // Bright scene: one stop darker keeps skies and lamps; merging removes the shadow noise
        (6, -1.0, false)
    } else {
        (5, 0.0, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic noise in -amp..amp
    fn noise(seed: &mut u64, amp: f32) -> f32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        ((*seed % 10_000) as f32 / 5_000.0 - 1.0) * amp
    }

    fn base(x: i32, y: i32) -> f32 {
        60.0 + 50.0 * ((x as f32 / 13.0).sin() * (y as f32 / 17.0).cos())
            + ((x / 23 + y / 19) % 3) as f32 * 20.0
    }

    struct Frame {
        y: Vec<u8>,
        u: Vec<u8>,
        v: Vec<u8>,
    }

    fn frame(w: usize, h: usize, dx: i32, dy: i32, seed: &mut u64, amp: f32) -> Frame {
        let mut y = vec![0u8; w * h];
        for yy in 0..h {
            for xx in 0..w {
                let v = base(xx as i32 + dx, yy as i32 + dy) + noise(seed, amp);
                y[yy * w + xx] = v.clamp(0.0, 255.0) as u8;
            }
        }
        let (hw, hh) = (w / 2, h / 2);
        Frame {
            y,
            u: vec![120; hw * hh],
            v: vec![140; hw * hh],
        }
    }

    fn yuv(f: &Frame, w: usize) -> Yuv<'_> {
        Yuv {
            y: &f.y,
            y_row: w,
            u: &f.u,
            v: &f.v,
            uv_row: w / 2,
            uv_pix: 1,
        }
    }

    fn flat_noise(out: &[u8], w: usize, h: usize, dx: i32, dy: i32, lut: &[u8]) -> f32 {
        // error against the clean scene (as it would come out of the same curve) in the centre
        let mut err = 0f64;
        let mut n = 0f64;
        for yy in h / 4..3 * h / 4 {
            for xx in w / 4..3 * w / 4 {
                let clean = base(xx as i32 + dx, yy as i32 + dy).clamp(0.0, 255.0);
                let expect = lut[((clean / 255.0) * 1023.0) as usize] as f64;
                err += (out[yy * w + xx] as f64 - expect).abs();
                n += 1.0;
            }
        }
        (err / n) as f32
    }

    #[test]
    fn merging_shifted_frames_reduces_noise() {
        let (w, h) = (256usize, 192usize);
        let mut seed = 0x1234_5678_9abc_def1u64;
        let shifts = [(0, 0), (6, -4), (-8, 2), (4, 6), (-2, -6), (10, 0)];
        let frames: Vec<Frame> = shifts
            .iter()
            .map(|(dx, dy)| frame(w, h, *dx, *dy, &mut seed, 18.0))
            .collect();
        let look = Look {
            ev_shift: 0.0,
            night: false,
        };

        let mut one = Merger::new(w, h);
        assert!(one.add(&yuv(&frames[0], w)));
        let single = one.finish(look);

        let mut m = Merger::new(w, h);
        for f in &frames {
            assert!(m.add(&yuv(f, w)));
        }
        assert_eq!(m.frames(), 6);
        let merged = m.finish(look);

        let lut = tone_curve(&[1; 1024], look);
        let e1 = flat_noise(&single, w, h, 0, 0, &lut);
        let e6 = flat_noise(&merged, w, h, 0, 0, &lut);
        assert!(
            e6 < e1 * 0.75,
            "merged error {e6} should be clearly below single {e1}"
        );
        // colour planes stay where they were (no tint)
        let vu = &merged[w * h..];
        assert!((vu[100] as i32 - 140).abs() <= 3 && (vu[101] as i32 - 120).abs() <= 3);
    }

    #[test]
    fn a_moving_object_does_not_ghost() {
        let (w, h) = (192usize, 128usize);
        let mut seed = 42u64;
        let mut frames: Vec<Frame> = (0..4).map(|_| frame(w, h, 0, 0, &mut seed, 4.0)).collect();
        // a bright square only in frame 2
        for yy in 40..80 {
            for xx in 60..100 {
                frames[2].y[yy * w + xx] = 250;
            }
        }
        let mut m = Merger::new(w, h);
        for f in &frames {
            m.add(&yuv(f, w));
        }
        let out = m.finish(Look {
            ev_shift: 0.0,
            night: false,
        });
        let lut = tone_curve(
            &[1; 1024],
            Look {
                ev_shift: 0.0,
                night: false,
            },
        );
        let expect = lut[((base(80, 60) / 255.0) * 1023.0) as usize] as i32;
        assert!(
            (out[60 * w + 80] as i32 - expect).abs() < 25,
            "ghost: {} vs {}",
            out[60 * w + 80],
            expect
        );
    }

    #[test]
    fn tone_curve_brightens_night_and_protects_highlights() {
        // dark scene: most pixels around 10 % grey
        let mut hist = vec![0u32; 1024];
        hist[100] = 9000;
        hist[1000] = 10;
        let night = tone_curve(
            &hist,
            Look {
                ev_shift: 0.0,
                night: true,
            },
        );
        assert!(night[100] > 40, "night midtones lifted: {}", night[100]);
        assert!(night[1023] >= 250);
        assert!(night.windows(2).all(|p| p[1] >= p[0]), "monotonic");
        // a burst one stop darker comes back to normal brightness
        let mut hist2 = vec![0u32; 1024];
        hist2[300] = 9000;
        let hdr = tone_curve(
            &hist2,
            Look {
                ev_shift: -1.0,
                night: false,
            },
        );
        let plain = tone_curve(
            &hist2,
            Look {
                ev_shift: 0.0,
                night: false,
            },
        );
        assert!(hdr[300] > plain[300] + 20);
        assert_eq!(plain[512], 128); // nothing clips: identity
    }

    #[test]
    fn plans() {
        assert_eq!(plan(20.0, true), (10, 0.0, true));
        assert_eq!(plan(60.0, true), (8, 0.0, true));
        assert_eq!(plan(120.0, true), (6, -1.0, false));
        assert_eq!(plan(120.0, false), (5, 0.0, false));
    }

    #[test]
    fn rejects_bad_input() {
        let mut m = Merger::new(32, 32);
        let f = Frame {
            y: vec![0; 32 * 32],
            u: vec![128; 256],
            v: vec![128; 256],
        };
        assert!(!m.add(&yuv(&f, 32)));
        let mut big = Merger::new(128, 128);
        let short = Frame {
            y: vec![0; 10],
            u: vec![],
            v: vec![],
        };
        assert!(!big.add(&yuv(&short, 128)));
    }
}

#[cfg(test)]
mod bench {
    use super::*;

    /// cargo test --release -p omnicam-core -- --ignored --nocapture bench_12mp
    #[test]
    #[ignore]
    fn bench_12mp() {
        let (w, h) = (4000usize, 3000usize);
        let y: Vec<u8> = (0..w * h)
            .map(|i| ((i * 31 + i / w * 17) % 251) as u8)
            .collect();
        let u = vec![128u8; w * h / 4];
        let f = Yuv {
            y: &y,
            y_row: w,
            u: &u,
            v: &u,
            uv_row: w / 2,
            uv_pix: 1,
        };
        let t = std::time::Instant::now();
        let mut m = Merger::new(w, h);
        for _ in 0..8 {
            m.add(&f);
        }
        let added = t.elapsed();
        let out = m.finish(Look {
            ev_shift: 0.0,
            night: true,
        });
        println!(
            "8 frames 12 MP: add {:?}, total {:?}, out {} bytes",
            added,
            t.elapsed(),
            out.len()
        );
    }
}

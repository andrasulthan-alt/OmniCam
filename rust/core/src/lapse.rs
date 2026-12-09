// SPDX-License-Identifier: GPL-3.0-or-later
//! Time-lapse image work: stabilisation (moving crop window that cancels hand shake), deflicker
//! (brightness pulled towards a moving average so auto-exposure steps do not flash) and copying
//! YUV planes into the encoder with the deflicker curve applied.

use std::collections::VecDeque;

/// Share of the shorter side kept in reserve on each edge so the crop can move.
pub const MARGIN: f32 = 0.06;

pub struct Stabiliser {
    margin: i32,
    prev_half: Option<Vec<i32>>,
    prev_eighth: Option<Vec<i32>>,
    path_x: f32,
    path_y: f32,
    smooth_x: f32,
    smooth_y: f32,
    luma_history: VecDeque<f32>,
    pub lut: [u8; 256],
    pub mean_luma: f32,
}

/// Encoder input size for a camera frame: the frame minus the stabilisation margin, rounded down
/// to a multiple of 16 (some encoders accept nothing else). Returns (margin, width, height).
pub fn encoder_size(w: i32, h: i32) -> (i32, i32, i32) {
    let margin = ((w.min(h) as f32 * MARGIN) as i32) & !1;
    ((margin), (w - 2 * margin) & !15, (h - 2 * margin) & !15)
}

/// Box-filtered luma at 1/`s` size from a strided Y plane.
pub(crate) fn luma_down(
    y: &[u8],
    w: usize,
    h: usize,
    stride: usize,
    s: usize,
) -> (Vec<i32>, usize, usize) {
    let (dw, dh) = (w / s, h / s);
    let mut out = vec![0i32; dw * dh];
    for oy in 0..dh {
        for j in 0..s {
            let row = (oy * s + j) * stride;
            let line = &y[row..(row + dw * s).min(y.len())];
            for ox in 0..dw {
                let b = ox * s;
                let mut sum = 0i32;
                for i in 0..s {
                    sum += *line.get(b + i).unwrap_or(&0) as i32;
                }
                out[oy * dw + ox] += sum;
            }
        }
        for ox in 0..dw {
            out[oy * dw + ox] /= (s * s) as i32;
        }
    }
    (out, dw, dh)
}

/// Best (dx, dy) so that cur(x + dx, y + dy) matches prev(x, y) inside the given region.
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
) -> (i32, i32) {
    let mut best = i64::MAX;
    let (mut bx, mut by) = (cx, cy);
    for dy in cy - r..=cy + r {
        for dx in cx - r..=cx + r {
            if x0 + dx < 0 || y0 + dy < 0 || x1 + dx > w || y1 + dy > h {
                continue;
            }
            let mut sad = 0i64;
            let mut y = y0;
            while y < y1 {
                let a = (y * w) as usize;
                let b = ((y + dy) * w + dx) as usize;
                let mut x = x0 as usize;
                while (x as i32) < x1 {
                    sad += (prev[a + x] - cur[b + x]).abs() as i64;
                    x += step as usize;
                }
                y += step;
            }
            if sad < best {
                best = sad;
                bx = dx;
                by = dy;
            }
        }
    }
    (bx, by)
}

impl Stabiliser {
    pub fn new(margin: i32) -> Self {
        let mut lut = [0u8; 256];
        for (i, v) in lut.iter_mut().enumerate() {
            *v = i as u8;
        }
        Self {
            margin,
            prev_half: None,
            prev_eighth: None,
            path_x: 0.0,
            path_y: 0.0,
            smooth_x: 0.0,
            smooth_y: 0.0,
            luma_history: VecDeque::new(),
            lut,
            mean_luma: 128.0,
        }
    }

    /// Estimates the global motion since the previous sampled frame (median of 3×3 tiles at 1/8
    /// size, so people, cars or clouds moving in part of the picture do not fool it, then refined
    /// at 1/2 size), low-passes the accumulated path and returns the crop origin (even numbers,
    /// so the 4:2:0 chroma stays aligned). Also updates the deflicker curve.
    pub fn analyze(&mut self, y: &[u8], w: usize, h: usize, stride: usize) -> (i32, i32) {
        let (half, hw, hh) = luma_down(y, w, h, stride, 2);
        let (ew, eh) = (hw / 4, hh / 4);
        let mut eighth = vec![0i32; ew * eh];
        for yy in 0..eh {
            for xx in 0..ew {
                let mut s = 0;
                for j in 0..4 {
                    let r = (yy * 4 + j) * hw + xx * 4;
                    for i in 0..4 {
                        s += half[r + i];
                    }
                }
                eighth[yy * ew + xx] = s / 16;
            }
        }
        self.mean_luma = if eighth.is_empty() {
            128.0
        } else {
            eighth.iter().map(|v| *v as f64).sum::<f64>() as f32 / eighth.len() as f32
        };
        if let (Some(pe), Some(ph)) = (&self.prev_eighth, &self.prev_half) {
            if pe.len() == eighth.len() && ph.len() == half.len() && ew >= 12 && eh >= 12 {
                let (ewi, ehi) = (ew as i32, eh as i32);
                let mut dxs = Vec::with_capacity(9);
                let mut dys = Vec::with_capacity(9);
                for ty in 0..3 {
                    for tx in 0..3 {
                        let x0 = tx * ewi / 3 + ewi / 12;
                        let x1 = (tx + 1) * ewi / 3 - ewi / 12;
                        let y0 = ty * ehi / 3 + ehi / 12;
                        let y1 = (ty + 1) * ehi / 3 - ehi / 12;
                        let d = match_region(pe, &eighth, ewi, ehi, (x0, x1, y0, y1), (0, 0), 8, 1);
                        dxs.push(d.0);
                        dys.push(d.1);
                    }
                }
                dxs.sort_unstable();
                dys.sort_unstable();
                let (hwi, hhi) = (hw as i32, hh as i32);
                let f = match_region(
                    ph,
                    &half,
                    hwi,
                    hhi,
                    (hwi / 4, hwi * 3 / 4, hhi / 4, hhi * 3 / 4),
                    (dxs[4] * 4, dys[4] * 4),
                    3,
                    2,
                );
                let (dx, dy) = (f.0 as f32 * 2.0, f.1 as f32 * 2.0);
                // Ignore implausible jumps (scene change, lens covered)
                if dx.abs() < w as f32 / 4.0 && dy.abs() < h as f32 / 4.0 {
                    self.path_x += dx;
                    self.path_y += dy;
                }
            }
        }
        self.prev_eighth = Some(eighth);
        self.prev_half = Some(half);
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
/// the destination, with any pixel strides, optionally through a lookup table.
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
    for y in 0..ph {
        let sb = (y + sy) * s_row + sx * s_pix;
        let db = y * d_row;
        if s_pix == 1 && d_pix == 1 && lut.is_none() {
            if sb + pw <= src.len() && db + pw <= dst.len() {
                dst[db..db + pw].copy_from_slice(&src[sb..sb + pw]);
            }
            continue;
        }
        for x in 0..pw {
            let (si, di) = (sb + x * s_pix, db + x * d_pix);
            if si >= src.len() || di >= dst.len() {
                break;
            }
            let v = src[si];
            dst[di] = match lut {
                Some(l) => l[v as usize],
                None => v,
            };
        }
    }
}

#[cfg(test)]
mod tests {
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
}

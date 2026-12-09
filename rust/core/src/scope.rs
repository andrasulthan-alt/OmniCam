// SPDX-License-Identifier: GPL-3.0-or-later
//! PRO mode helpers: luma histogram, zebra stripes on blown highlights and focus peaking.
//! Works on the Y plane sampled every 4th pixel; the overlay is rotated (and mirrored for the
//! front camera) to match the screen.

pub const BINS: usize = 64;
const STEP: usize = 4;
const ZEBRA_LEVEL: i32 = 245;
const PEAK_THRESHOLD: i32 = 40;
pub const ZEBRA_COLOR: u32 = 0xCCFF3B30;
pub const PEAK_COLOR: u32 = 0xDD00E676;

pub struct Luma<'a> {
    pub data: &'a [u8],
    pub width: usize,
    pub height: usize,
    pub row_stride: usize,
    pub pixel_stride: usize,
}

impl<'a> Luma<'a> {
    /// The same plane with its size cut to what the buffer can hold: no more rows than the buffer
    /// reaches and no wider than a row (for a camera plane, nothing changes). A wrong size or
    /// stride then cannot make the loops run for ages; reads stay bounds-checked either way.
    pub fn fitted(&self) -> Luma<'a> {
        let (rs, ps) = (self.row_stride.max(1), self.pixel_stride.max(1));
        let rows = if self.data.is_empty() {
            0
        } else {
            self.data.len().div_ceil(rs)
        };
        let width = self
            .width
            .min((rs / ps).max(1))
            .min(self.data.len().div_ceil(ps));
        Luma {
            data: self.data,
            width,
            height: self.height.min(rows),
            row_stride: rs,
            pixel_stride: ps,
        }
    }

    #[inline]
    fn at(&self, x: usize, y: usize) -> i32 {
        self.data
            .get(y * self.row_stride + x * self.pixel_stride)
            .copied()
            .unwrap_or(0) as i32
    }
}

/// Average brightness (0..255) of a luma plane, sampled every 16th pixel in both directions.
pub fn mean_luma(y: &Luma) -> f32 {
    let y = &y.fitted();
    let (mut sum, mut n) = (0u64, 0u64);
    let mut py = 8;
    while py < y.height {
        let mut px = 8;
        while px < y.width {
            sum += y.at(px, py) as u64;
            n += 1;
            px += 16;
        }
        py += 16;
    }
    if n == 0 {
        128.0
    } else {
        sum as f32 / n as f32
    }
}

/// Overlay size for a frame of `w`×`h` rotated by `rot` degrees.
pub fn overlay_size(w: usize, h: usize, rot: i32) -> (usize, usize) {
    let (cols, rows) = (w / STEP, h / STEP);
    if rot == 90 || rot == 270 {
        (rows, cols)
    } else {
        (cols, rows)
    }
}

/// Fills `hist` (BINS entries) and, when `overlay` is given, writes ARGB colours into it
/// (size from [overlay_size] of the [Luma::fitted] plane, cleared first; a shorter overlay just
/// gets fewer pixels). Returns true if any overlay pixel was set.
pub fn analyze(
    y: &Luma,
    rot: i32,
    zebra: bool,
    peaking: bool,
    mirror: bool,
    hist: &mut [i32],
    mut overlay: Option<&mut [u32]>,
) -> bool {
    let y = &y.fitted();
    hist.iter_mut().for_each(|h| *h = 0);
    let (cols, rows) = (y.width / STEP, y.height / STEP);
    let (out_w, out_h) = overlay_size(y.width, y.height, rot);
    if let Some(o) = overlay.as_deref_mut() {
        let n = (out_w * out_h).min(o.len());
        o[..n].iter_mut().for_each(|p| *p = 0);
    }
    let mut any = false;
    for cy in 0..rows {
        let py = cy * STEP;
        for cx in 0..cols {
            let px = cx * STEP;
            let v = y.at(px, py);
            let bin = (v as usize * BINS / 256).min(BINS - 1);
            if let Some(h) = hist.get_mut(bin) {
                *h += 1;
            }
            let Some(o) = overlay.as_deref_mut() else {
                continue;
            };
            let mut color = 0u32;
            if zebra && v >= ZEBRA_LEVEL && ((cx + cy) & 3) < 2 {
                color = ZEBRA_COLOR;
            }
            if peaking && color == 0 {
                let vx = y.at((px + 2).min(y.width - 1), py);
                let vy = y.at(px, (py + 2).min(y.height - 1));
                if (v - vx).abs() + (v - vy).abs() > PEAK_THRESHOLD {
                    color = PEAK_COLOR;
                }
            }
            if color == 0 {
                continue;
            }
            let (dx, dy) = match rot {
                90 => (rows - 1 - cy, cx),
                180 => (cols - 1 - cx, rows - 1 - cy),
                270 => (cy, cols - 1 - cx),
                _ => (cx, cy),
            };
            let fx = if mirror { out_w - 1 - dx } else { dx };
            if let Some(p) = o.get_mut(dy * out_w + fx) {
                *p = color;
                any = true;
            }
        }
    }
    any
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_and_zebra() {
        let (w, h) = (64usize, 32usize);
        let mut data = vec![20u8; w * h];
        // right half blown out
        for yy in 0..h {
            for xx in w / 2..w {
                data[yy * w + xx] = 255;
            }
        }
        let y = Luma {
            data: &data,
            width: w,
            height: h,
            row_stride: w,
            pixel_stride: 1,
        };
        let mut hist = vec![0; BINS];
        let (ow, oh) = overlay_size(w, h, 90);
        assert_eq!((ow, oh), (8, 16));
        let mut ov = vec![0u32; ow * oh];
        let any = analyze(&y, 90, true, false, false, &mut hist, Some(&mut ov));
        assert!(any);
        assert_eq!(hist.iter().sum::<i32>() as usize, (w / 4) * (h / 4));
        assert_eq!(hist[BINS - 1], 64);
        assert_eq!(hist[20 * BINS / 256], 64);
        // rotated 90°: the right half of the sensor ends up in the bottom half of the overlay
        let top: u32 = ov[..ow * oh / 2].iter().filter(|p| **p != 0).count() as u32;
        let bottom: u32 = ov[ow * oh / 2..].iter().filter(|p| **p != 0).count() as u32;
        assert_eq!(top, 0);
        assert!(bottom > 0);
    }

    #[test]
    fn mean() {
        let data = vec![100u8; 64 * 64];
        let y = Luma {
            data: &data,
            width: 64,
            height: 64,
            row_stride: 64,
            pixel_stride: 1,
        };
        assert_eq!(mean_luma(&y), 100.0);
        let empty = Luma {
            data: &[],
            width: 0,
            height: 0,
            row_stride: 1,
            pixel_stride: 1,
        };
        assert_eq!(mean_luma(&empty), 128.0);
    }

    #[test]
    fn peaking_finds_edges() {
        let (w, h) = (32usize, 32usize);
        let data: Vec<u8> = (0..w * h)
            .map(|i| if (i % w) < 14 { 0 } else { 200 })
            .collect();
        let y = Luma {
            data: &data,
            width: w,
            height: h,
            row_stride: w,
            pixel_stride: 1,
        };
        let mut hist = vec![0; BINS];
        let mut ov = vec![0u32; 64];
        assert!(analyze(&y, 0, false, true, false, &mut hist, Some(&mut ov)));
        assert!(ov.iter().all(|p| *p == 0 || *p == PEAK_COLOR));
    }

    #[test]
    fn camera_planes_and_bad_sizes() {
        // padded rows at exact capacity; every rotation and mirroring stays inside the overlay
        let (w, h, rs) = (203usize, 97usize, 224usize);
        let data: Vec<u8> = (0..(h - 1) * rs + w)
            .map(|i| (i * 37 % 256) as u8)
            .collect();
        let y = Luma {
            data: &data,
            width: w,
            height: h,
            row_stride: rs,
            pixel_stride: 1,
        };
        assert_eq!(y.fitted().width, w);
        assert_eq!(y.fitted().height, h);
        for rot in [0, 90, 180, 270, 45, -90] {
            for mirror in [false, true] {
                let (ow, oh) = overlay_size(w, h, rot);
                let mut ov = vec![0u32; ow * oh];
                let mut hist = vec![0; BINS];
                analyze(&y, rot, true, true, mirror, &mut hist, Some(&mut ov));
                assert_eq!(hist.iter().sum::<i32>() as usize, (w / 4) * (h / 4));
                // a too-short overlay and histogram are fine too
                let mut short = vec![0u32; 7];
                let mut few = vec![0; 3];
                analyze(&y, rot, true, true, mirror, &mut few, Some(&mut short));
            }
        }
        // sizes larger than the buffer: no panic, and no endless loop
        let huge = Luma {
            data: &data,
            width: usize::MAX / 2,
            height: usize::MAX / 2,
            row_stride: 1,
            pixel_stride: 1,
        };
        let f = huge.fitted();
        assert!(f.width <= 1 && f.height <= data.len());
        let mut hist = vec![0; BINS];
        analyze(&huge, 90, true, true, true, &mut hist, None);
        let _ = mean_luma(&huge);
        let tiny = Luma {
            data: &data[..3],
            width: 1,
            height: 1,
            row_stride: 0,
            pixel_stride: 0,
        };
        assert!(!analyze(
            &tiny,
            0,
            true,
            true,
            false,
            &mut hist,
            Some(&mut [])
        ));
    }
}

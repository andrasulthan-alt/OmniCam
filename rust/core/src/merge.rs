// SPDX-License-Identifier: GPL-3.0-or-later
//! Night / HDR photo: several frames of the same scene are aligned and averaged, the way Google's
//! HDR+ and Night Sight work. Averaging N frames cuts noise by about √N, so dark scenes can be
//! brightened and shadows lifted without turning into grain, and a slightly darker burst keeps
//! bright skies and lamps from burning out.
//!
//! Steps, per frame after the first (the reference):
//!  1. Global shift ([crate::lapse::global_motion]): median of the 3×3 tile matches at 1/8 size
//!     that are clearly better than chance, refined at 1/2 size; no shift when nothing can tell
//!     (black or featureless frames).
//!  2. Local shift per 64×64 tile (±2 px at 1/2 size around the global shift), kept only when it
//!     matches clearly better, so hand rotation and small parallax are handled.
//!  3. Robust weight per 2×2 cell: pixels that still differ from the reference by more than the
//!     noise (something moved) get little or no weight. Moving people and cars therefore come from
//!     the reference frame alone instead of leaving ghosts, and a frame whose alignment failed
//!     (the phone swung) is left out instead of blurring the picture.
//!  4. Weighted sums of Y, U and V.
//!
//! [`Merger::finish`] then divides, applies a tone curve (gain to a target brightness in linear
//! light, highlights rolled off instead of clipped), rescales colour to match the new brightness,
//! sharpens lightly and returns an NV21 image for the JPEG encoder.

use crate::lapse::{eighth_of, global_motion, luma_down, match_region};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// Most frames one merge accepts (weights are summed in a u8: 15 × 16 = 240, and the u16 sums
/// stay below 15 × 255 × 16 = 61 200).
pub const MAX_FRAMES: usize = 15;
/// Largest picture a merger takes (the app asks for at most ~17 MP). Bigger requests get an empty
/// merger that refuses every frame instead of risking an allocation the phone cannot satisfy.
pub const MAX_PIXELS: usize = 50_000_000;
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
    ref_y: Vec<u8>,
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
    /// `w` and `h` are rounded down to even numbers. A size over [MAX_PIXELS], or one whose
    /// buffers cannot be allocated, gives a merger that refuses every frame (`add` returns false).
    pub fn new(w: usize, h: usize) -> Self {
        let (w, h) = (w & !1, h & !1);
        let fits = w.checked_mul(h).is_some_and(|n| n <= MAX_PIXELS);
        let (hw, hh) = (w / 2, h / 2);
        let bufs = if fits {
            (|| {
                Some((
                    try_vec(w * h)?,
                    try_vec(hw * hh)?,
                    try_vec(hw * hh)?,
                    try_vec(hw * hh)?,
                ))
            })()
        } else {
            None
        };
        let Some((acc_y, acc_u, acc_v, wsum)) = bufs else {
            return Self::new(0, 0);
        };
        Self {
            w,
            h,
            hw,
            hh,
            frames: 0,
            ref_y: Vec::new(),
            ref_half: Vec::new(),
            ref_eighth: Vec::new(),
            acc_y,
            acc_u,
            acc_v,
            wsum,
            last_match: 1.0,
        }
    }

    pub fn frames(&self) -> usize {
        self.frames
    }

    pub fn size(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    #[inline]
    fn chroma(f: &Yuv, plane_u: bool, cx: usize, cy: usize) -> u8 {
        let p = if plane_u { f.u } else { f.v };
        cy.checked_mul(f.uv_row)
            .and_then(|r| r.checked_add(cx.checked_mul(f.uv_pix)?))
            .and_then(|i| p.get(i))
            .copied()
            .unwrap_or(128)
    }

    /// Adds a frame. Frames must all have the merger's size (or larger; the top-left part is used).
    /// Returns false when the frame was skipped (too many frames, too small, or a Y plane that is
    /// shorter than its size and row stride say). Short U/V planes read as neutral grey.
    pub fn add(&mut self, f: &Yuv) -> bool {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        self.add_with(f, threads)
    }

    fn add_with(&mut self, f: &Yuv, threads: usize) -> bool {
        if self.frames >= MAX_FRAMES || self.w < 64 || self.h < 64 || f.y_row < self.w {
            return false;
        }
        let need = (self.h - 1)
            .checked_mul(f.y_row)
            .and_then(|n| n.checked_add(self.w));
        if need.is_none_or(|n| f.y.len() < n) {
            return false;
        }
        let (half, hw, hh) = luma_down(f.y, self.w, self.h, f.y_row, 2);
        debug_assert_eq!((hw, hh), (self.hw, self.hh));
        if self.frames == 0 {
            // the reference luma at full size, for the 1-pixel alignment and the differences
            let Some(mut ref_y) = try_vec::<u8>(self.w * self.h) else {
                return false;
            };
            for y in 0..self.h {
                let row = &f.y[y * f.y_row..y * f.y_row + self.w];
                ref_y[y * self.w..(y + 1) * self.w].copy_from_slice(row);
                for (x, v) in row.iter().enumerate() {
                    self.acc_y[y * self.w + x] = *v as u16 * FULL;
                }
            }
            self.ref_y = ref_y;
            for cy in 0..self.hh {
                for cx in 0..self.hw {
                    let i = cy * self.hw + cx;
                    self.acc_u[i] = Self::chroma(f, true, cx, cy) as u16 * FULL;
                    self.acc_v[i] = Self::chroma(f, false, cx, cy) as u16 * FULL;
                    self.wsum[i] = FULL as u8;
                }
            }
            let (e, _, _) = eighth_of(&half, hw, hh);
            self.ref_eighth = e;
            self.ref_half = half;
            self.frames = 1;
            return true;
        }

        let (cur_eighth, ew, eh) = eighth_of(&half, hw, hh);
        let (gx, gy) = global_motion(
            &self.ref_eighth,
            &cur_eighth,
            ew,
            eh,
            &self.ref_half,
            &half,
            hw,
            hh,
        );
        // Hand rotation moves the corners of a 12 MP frame by up to ~10 px more than the centre:
        // the tile search starts from a fitted motion model instead of one shift for all tiles
        let model = self.motion_model(&cur_eighth, ew, eh, &half, gx, gy);
        let threads = threads.clamp(1, 8);
        let offsets = self.tile_shifts(f, &half, &cur_eighth, &model, threads);
        let th = self.thresholds(f, &half, gx, gy, &offsets);

        let tiles_x = self.hw.div_ceil(TILE);
        let (w, h, hw, hh) = (self.w, self.h, self.hw, self.hh);
        let ref_y = &self.ref_y;
        let (Some(pu), Some(pv)) = (
            Self::packed_chroma(f, true, hw, hh),
            Self::packed_chroma(f, false, hw, hh),
        ) else {
            return false;
        };
        let (pu, pv) = (&pu[..], &pv[..]);
        let offsets = &offsets;
        let th = &th;
        // One band of whole cell rows starting at cell row `cy0`; returns the fully matched cells
        let band_job =
            |cy0: usize, ws: &mut [u8], au: &mut [u16], av: &mut [u16], ay: &mut [u16]| {
                let rows = ws.len() / hw;
                // Differences (2×2 sums, reference − frame) for the band and one row above and
                // below, and per cell 1 + its brightness bin (0: the frame does not cover it)
                let r0 = cy0.saturating_sub(1);
                let r1 = (cy0 + rows + 1).min(hh);
                let mut d = vec![0i16; (r1 - r0) * hw];
                let mut bin = vec![0u8; (r1 - r0) * hw];
                // the cells of tile column `tx` whose shifted 2×2 block lies inside the frame
                let run = |tx: usize, dx: i32| -> std::ops::Range<usize> {
                    let lo = ((-dx).max(0) as usize).div_ceil(2).max(tx * TILE);
                    let hi = ((w as i32 - dx) / 2).clamp(0, hw as i32) as usize;
                    lo..hi.min((tx + 1) * TILE).max(lo)
                };
                for cy in r0..r1 {
                    let ty = cy / TILE;
                    let ra = &ref_y[2 * cy * w..(2 * cy + 1) * w];
                    let rb = &ref_y[(2 * cy + 1) * w..(2 * cy + 2) * w];
                    let o = (cy - r0) * hw;
                    for tx in 0..tiles_x {
                        let (dx, dy) = offsets[ty * tiles_x + tx];
                        let sy = 2 * cy as i32 + dy;
                        if sy < 0 || sy + 2 > h as i32 {
                            continue;
                        }
                        // in bounds: rows sy and sy + 1 exist and every 2×2 block of the run
                        // lies within the first w pixels of them
                        let fa = &f.y[sy as usize * f.y_row..sy as usize * f.y_row + w];
                        let fb = &f.y[(sy as usize + 1) * f.y_row..(sy as usize + 1) * f.y_row + w];
                        for cx in run(tx, dx) {
                            let sx = (2 * cx as i32 + dx) as usize;
                            let cur = fa[sx] as i32
                                + fa[sx + 1] as i32
                                + fb[sx] as i32
                                + fb[sx + 1] as i32;
                            let rf = ra[2 * cx] as i32
                                + ra[2 * cx + 1] as i32
                                + rb[2 * cx] as i32
                                + rb[2 * cx + 1] as i32;
                            d[o + cx] = (rf - cur) as i16;
                            bin[o + cx] = 1 + (rf >> 7) as u8;
                        }
                    }
                }
                let mut vs = vec![0i32; hw];
                let mut vn = vec![0u8; hw];
                let mut matched = 0usize;
                for (r, cy) in (cy0..cy0 + rows).enumerate() {
                    // 3×3 sums of the differences, as column sums of 3 rows then 3 columns
                    let (ya, yb) = (cy.saturating_sub(1).max(r0), (cy + 1).min(r1 - 1));
                    vs.fill(0);
                    vn.fill(0);
                    for yy in ya..=yb {
                        let o = (yy - r0) * hw;
                        for (x, (s, n)) in vs.iter_mut().zip(vn.iter_mut()).enumerate() {
                            *s += d[o + x] as i32;
                            *n += (bin[o + x] > 0) as u8;
                        }
                    }
                    let ty = cy / TILE;
                    let o = (cy - r0) * hw;
                    for tx in 0..tiles_x {
                        let (dx, dy) = offsets[ty * tiles_x + tx];
                        let sy = 2 * cy as i32 + dy;
                        if sy < 0 || sy + 2 > h as i32 {
                            continue;
                        }
                        let fa = &f.y[sy as usize * f.y_row..sy as usize * f.y_row + w];
                        let fb = &f.y[(sy as usize + 1) * f.y_row..(sy as usize + 1) * f.y_row + w];
                        for cx in run(tx, dx) {
                            let t = &th[bin[o + cx] as usize - 1];
                            let (xa, xb) = (cx.saturating_sub(1), (cx + 1).min(hw - 1));
                            let s: i32 = vs[xa..=xb].iter().sum();
                            let n: u32 = vn[xa..=xb].iter().map(|v| *v as u32).sum();
                            // the cell itself (catches small bright things) and its 3×3 mean (whose
                            // noise is ~2× lower, so a dim moving object stands out of it)
                            let q = ramp(d[o + cx].unsigned_abs() as f32, t.cell)
                                .min(ramp(s.unsigned_abs() as f32 / n as f32, t.mean));
                            if q == 0 {
                                continue;
                            }
                            if q == FULL {
                                matched += 1;
                            }
                            let sx = (2 * cx as i32 + dx) as usize;
                            let i = r * hw + cx;
                            ws[i] = ws[i].saturating_add(q as u8);
                            au[i] = au[i]
                                .saturating_add(Self::chroma_at(pu, sx, sy as usize, hw, hh) * q);
                            av[i] = av[i]
                                .saturating_add(Self::chroma_at(pv, sx, sy as usize, hw, hh) * q);
                            let (a0, a1) = (r * 2 * w + cx * 2, (r * 2 + 1) * w + cx * 2);
                            ay[a0] = ay[a0].saturating_add(fa[sx] as u16 * q);
                            ay[a0 + 1] = ay[a0 + 1].saturating_add(fa[sx + 1] as u16 * q);
                            ay[a1] = ay[a1].saturating_add(fb[sx] as u16 * q);
                            ay[a1 + 1] = ay[a1 + 1].saturating_add(fb[sx + 1] as u16 * q);
                        }
                    }
                }
                matched
            };
        // Rows of cells are independent: bands of them go to the CPU cores from a shared queue, so
        // fast and slow cores (big.LITTLE) all stay busy. The result does not depend on the split,
        // and if no helper thread can be started this thread does all the bands itself.
        let band = hh.div_ceil(threads * 4).max(8);
        let bands: Vec<_> = self
            .wsum
            .chunks_mut(band * hw)
            .zip(self.acc_u.chunks_mut(band * hw))
            .zip(self.acc_v.chunks_mut(band * hw))
            .zip(self.acc_y.chunks_mut(band * hw * 4))
            .enumerate()
            .map(|(bi, (((ws, au), av), ay))| Mutex::new(Some((bi * band, ws, au, av, ay))))
            .collect();
        let next = AtomicUsize::new(0);
        let matched = AtomicUsize::new(0);
        let work = || {
            while let Some(slot) = bands.get(next.fetch_add(1, Ordering::Relaxed)) {
                let job = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some((cy0, ws, au, av, ay)) = job {
                    matched.fetch_add(band_job(cy0, ws, au, av, ay), Ordering::Relaxed);
                }
            }
        };
        std::thread::scope(|sc| {
            for _ in 1..threads.min(bands.len()) {
                // a thread that cannot be started just leaves more bands for the others
                let _ = std::thread::Builder::new().spawn_scoped(sc, work);
            }
            work();
        });
        let matched = matched.into_inner();
        self.last_match = matched as f32 / (self.hw * self.hh).max(1) as f32;
        self.frames += 1;
        true
    }

    /// Chroma for the 2×2 cell whose top-left full-resolution pixel is (sx, sy), from a packed
    /// `hw`×`hh` plane: the sample under it, or the average of the 2 or 4 around it when the
    /// alignment shift is odd.
    #[inline]
    fn chroma_at(p: &[u8], sx: usize, sy: usize, hw: usize, hh: usize) -> u16 {
        let (x0, y0) = (sx / 2, sy / 2);
        let a = y0 * hw + x0;
        if sx & 1 == 0 && sy & 1 == 0 {
            return p[a] as u16;
        }
        let dx = (sx & 1 == 1 && x0 + 1 < hw) as usize;
        let dy = if sy & 1 == 1 && y0 + 1 < hh { hw } else { 0 };
        (p[a] as u16 + p[a + dx] as u16 + p[a + dy] as u16 + p[a + dx + dy] as u16 + 2) / 4
    }

    /// The frame's U or V samples packed into `hw`×`hh` (missing samples read as grey).
    fn packed_chroma(f: &Yuv, plane_u: bool, hw: usize, hh: usize) -> Option<Vec<u8>> {
        let mut p = try_vec::<u8>(hw * hh)?;
        for cy in 0..hh {
            for cx in 0..hw {
                p[cy * hw + cx] = Self::chroma(f, plane_u, cx, cy);
            }
        }
        Some(p)
    }

    /// Affine motion (1/2-size pixels): dx = m0 + m1·x + m2·y, dy = m3 + m4·x + m5·y with x, y
    /// from the picture centre, fitted to the shifts of the 3×3 regions that can tell (each found
    /// at 1/8 size near the global shift and refined at 1/2 size); the worst region is dropped
    /// while any is more than 1.5 px off (something moving there). Just the global shift when
    /// fewer than 5 regions remain or the fit is not plausible hand motion (over ~0.7° or 1 %).
    fn motion_model(
        &self,
        cur_eighth: &[i32],
        ew: usize,
        eh: usize,
        half: &[i32],
        gx: i32,
        gy: i32,
    ) -> [f32; 6] {
        let global = [gx as f32, 0.0, 0.0, gy as f32, 0.0, 0.0];
        if ew < 12 || eh < 12 {
            return global;
        }
        let (ewi, ehi, hwi, hhi) = (ew as i32, eh as i32, self.hw as i32, self.hh as i32);
        let (ccx, ccy) = (hwi as f32 / 2.0, hhi as f32 / 2.0);
        let mut pts: Vec<[f32; 4]> = Vec::with_capacity(9);
        for ty in 0..3 {
            for tx in 0..3 {
                let x0 = tx * ewi / 3 + ewi / 12;
                let x1 = (tx + 1) * ewi / 3 - ewi / 12;
                let y0 = ty * ehi / 3 + ehi / 12;
                let y1 = (ty + 1) * ehi / 3 - ehi / 12;
                let start = (gx.div_euclid(4), gy.div_euclid(4));
                let r8 = (x0, x1, y0, y1);
                let Some((ex, ey)) =
                    match_region(&self.ref_eighth, cur_eighth, ewi, ehi, r8, start, 3, 1)
                else {
                    continue;
                };
                let r2 = (x0 * 4, x1 * 4, y0 * 4, y1 * 4);
                let (dx, dy) =
                    match_region(&self.ref_half, half, hwi, hhi, r2, (ex * 4, ey * 4), 3, 4)
                        .unwrap_or((ex * 4, ey * 4));
                pts.push([
                    (r2.0 + r2.1) as f32 / 2.0 - ccx,
                    (r2.2 + r2.3) as f32 / 2.0 - ccy,
                    dx as f32,
                    dy as f32,
                ]);
            }
        }
        while pts.len() >= 5 {
            let Some(m) = fit_affine(&pts) else {
                return global;
            };
            let err = |p: &[f32; 4]| {
                let ex = m[0] + m[1] * p[0] + m[2] * p[1] - p[2];
                let ey = m[3] + m[4] * p[0] + m[5] * p[1] - p[3];
                ex.abs().max(ey.abs())
            };
            let (worst, e) = pts
                .iter()
                .enumerate()
                .map(|(i, p)| (i, err(p)))
                .fold((0, 0.0), |a, b| if b.1 > a.1 { b } else { a });
            if e <= 1.5 {
                let plausible = [m[1], m[2], m[4], m[5]].iter().all(|v| v.abs() <= 0.012);
                return if plausible { m } else { global };
            }
            pts.remove(worst);
        }
        global
    }

    /// Full-resolution shift of every 64×64 tile: ±2 px at 1/2 size around the motion model
    /// (used only when that matches clearly better, so flat tiles keep the model), then ±1 px at
    /// full size, so the frames line up to the pixel rather than to 2 pixels.
    fn tile_shifts(
        &self,
        f: &Yuv,
        half: &[i32],
        eighth: &[i32],
        m: &[f32; 6],
        threads: usize,
    ) -> Vec<(i32, i32)> {
        let tiles_x = self.hw.div_ceil(TILE);
        let tiles_y = self.hh.div_ceil(TILE);
        let mut out = vec![(0, 0); tiles_x * tiles_y];
        // rows of tiles from a shared queue, like the merge bands below
        let rows: Vec<_> = out
            .chunks_mut(tiles_x)
            .enumerate()
            .map(|r| Mutex::new(Some(r)))
            .collect();
        let next = AtomicUsize::new(0);
        let work = || {
            while let Some(slot) = rows.get(next.fetch_add(1, Ordering::Relaxed)) {
                if let Some((ty, row)) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    for (tx, o) in row.iter_mut().enumerate() {
                        *o = self.tile_shift(f, half, eighth, m, tx, ty);
                    }
                }
            }
        };
        std::thread::scope(|sc| {
            for _ in 1..threads.min(rows.len()) {
                let _ = std::thread::Builder::new().spawn_scoped(sc, work);
            }
            work();
        });
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn tile_shift(
        &self,
        f: &Yuv,
        half: &[i32],
        eighth: &[i32],
        m: &[f32; 6],
        tx: usize,
        ty: usize,
    ) -> (i32, i32) {
        let (hwi, hhi) = (self.hw as i32, self.hh as i32);
        let x0 = (tx * TILE) as i32;
        let y0 = (ty * TILE) as i32;
        let x1 = (x0 + TILE as i32).min(hwi);
        let y1 = (y0 + TILE as i32).min(hhi);
        let (xc, yc) = (
            (x0 + x1) as f32 / 2.0 - hwi as f32 / 2.0,
            (y0 + y1) as f32 / 2.0 - hhi as f32 / 2.0,
        );
        let px = (m[0] + m[1] * xc + m[2] * yc).round() as i32;
        let py = (m[3] + m[4] * xc + m[5] * yc).round() as i32;
        let sad = |dx: i32, dy: i32| -> Option<i64> {
            if x0 + dx < 0 || y0 + dy < 0 || x1 + dx > hwi || y1 + dy > hhi {
                return None;
            }
            let len = (x1 - x0) as usize;
            let mut s = 0i64;
            for y in (y0..y1).step_by(2) {
                // in bounds: the region shifted by (dx, dy) lies inside the picture
                let a = (y * hwi + x0) as usize;
                let b = ((y + dy) * hwi + x0 + dx) as usize;
                let row: i32 = self.ref_half[a..a + len]
                    .iter()
                    .step_by(2)
                    .zip(half[b..b + len].iter().step_by(2))
                    .map(|(p, c)| (p - c).abs())
                    .sum();
                s += row as i64;
            }
            Some(s)
        };
        let Some(base) = sad(px, py) else {
            return (px * 2, py * 2);
        };
        // Something moving on its own (a person, a branch) can be further away than ±2: a
        // confident match of the 128×128 area around the tile at 1/8 size, ±3 there (±24 px),
        // becomes the centre of the search when it matches better than the model
        let (mut sx, mut sy) = (px, py);
        let (ewi, ehi) = ((self.hw / 4) as i32, (self.hh / 4) as i32);
        let (ex, ey) = ((x0 + x1) / 8, (y0 + y1) / 8);
        let r8 = (
            (ex - 8).max(0),
            (ex + 8).min(ewi),
            (ey - 8).max(0),
            (ey + 8).min(ehi),
        );
        let start = (px.div_euclid(4), py.div_euclid(4));
        if let Some((cx, cy)) = match_region(&self.ref_eighth, eighth, ewi, ehi, r8, start, 3, 1) {
            let (cx, cy) = (cx * 4, cy * 4);
            if (cx - px).abs() > 2 || (cy - py).abs() > 2 {
                if let Some(s) = sad(cx, cy) {
                    if s < base {
                        (sx, sy) = (cx, cy);
                    }
                }
            }
        }
        let mut best = (base, px, py);
        for dy in sy - 2..=sy + 2 {
            for dx in sx - 2..=sx + 2 {
                if let Some(s) = sad(dx, dy) {
                    if s < best.0 {
                        best = (s, dx, dy);
                    }
                }
            }
        }
        // Only a clear improvement: flat tiles (sky, walls) keep the model's shift
        let (hx, hy) = if (best.0 as f64) < base as f64 * 0.85 {
            (best.1, best.2)
        } else {
            (px, py)
        };
        // ±1 px at full size (every second pixel of every second row of the tile)
        let (w, h) = (self.w as i32, self.h as i32);
        let (fx0, fy0, fx1, fy1) = (x0 * 2, y0 * 2, x1 * 2, y1 * 2);
        let sad_full = |dx: i32, dy: i32| -> Option<i64> {
            if fx0 + dx < 0 || fy0 + dy < 0 || fx1 + dx > w || fy1 + dy > h {
                return None;
            }
            let len = (fx1 - fx0) as usize;
            let mut s = 0i64;
            for y in (fy0..fy1).step_by(2) {
                let a = y as usize * self.w + fx0 as usize;
                let b = (y + dy) as usize * f.y_row + (fx0 + dx) as usize;
                let row: i32 = self.ref_y[a..a + len]
                    .iter()
                    .step_by(2)
                    .zip(f.y[b..b + len].iter().step_by(2))
                    .map(|(p, c)| (*p as i32 - *c as i32).abs())
                    .sum();
                s += row as i64;
            }
            Some(s)
        };
        let (cx, cy) = (hx * 2, hy * 2);
        let Some(base) = sad_full(cx, cy) else {
            return (cx, cy);
        };
        let mut best = (base, cx, cy);
        for dy in cy - 1..=cy + 1 {
            for dx in cx - 1..=cx + 1 {
                if let Some(s) = sad_full(dx, dy) {
                    if s < best.0 {
                        best = (s, dx, dy);
                    }
                }
            }
        }
        (best.1, best.2)
    }

    /// Robust-weight thresholds per brightness bin (32 levels each) from what aligned frames
    /// typically differ by where nothing moved: the median difference of single 2×2 cells and of
    /// 3×3-cell means, sampled with the tile shifts. Darker and brighter parts of a picture have
    /// different noise (shot noise, the gamma curve), so one value for all would be too strict in
    /// the shadows and too lenient in the highlights. When the differences are far above what the
    /// reference frame's own noise predicts (median second difference of neighbouring pixels,
    /// which smooth picture content hardly moves; camera noise is a little blurred by the ISP,
    /// hence the 3× slack) the alignment failed (the phone swung too far) and the difference is
    /// picture content: using it would let the misaligned frame through as "noise", so the
    /// thresholds are scaled down to that prediction instead.
    fn thresholds(
        &self,
        f: &Yuv,
        half: &[i32],
        gx: i32,
        gy: i32,
        offsets: &[(i32, i32)],
    ) -> [Thresholds; 8] {
        let (w, hw, hh) = (self.w, self.hw, self.hh);
        let tiles_x = hw.div_ceil(TILE);
        let r = &self.ref_half;
        let cell = |img: &[u8], row: usize, sx: usize, sy: usize| -> i32 {
            let a = &img[sy * row + sx..];
            let b = &img[(sy + 1) * row + sx..];
            a[0] as i32 + a[1] as i32 + b[0] as i32 + b[1] as i32
        };
        let mut single: Vec<Vec<i32>> = vec![Vec::new(); 8];
        let mut mean: Vec<Vec<i32>> = vec![Vec::new(); 8];
        let mut spatial: Vec<i32> = Vec::with_capacity(8192);
        let mut temporal: Vec<i32> = Vec::with_capacity(4096);
        let (step_x, step_y) = ((hw / 64).max(1), (hh / 64).max(1));
        for cy in (2..hh.saturating_sub(2)).step_by(step_y) {
            for cx in (2..hw.saturating_sub(2)).step_by(step_x) {
                let i = cy * hw + cx;
                spatial.push((r[i - 1] - 2 * r[i] + r[i + 1]).abs());
                spatial.push((r[i - hw] - 2 * r[i] + r[i + hw]).abs());
                let (sx, sy) = (cx as i32 + gx, cy as i32 + gy);
                if sx >= 0 && sy >= 0 && sx < hw as i32 && sy < hh as i32 {
                    temporal.push((r[i] - half[sy as usize * hw + sx as usize]).abs());
                }
                let (dx, dy) = offsets[(cy / TILE) * tiles_x + cx / TILE];
                let (x0, y0) = (2 * cx as i32 - 2 + dx, 2 * cy as i32 - 2 + dy);
                if x0 < 0 || y0 < 0 || x0 + 6 > w as i32 || y0 + 6 > self.h as i32 {
                    continue;
                }
                let (mut s, mut d0) = (0i32, 0i32);
                for j in 0..3 {
                    for k in 0..3 {
                        let (rx, ry) = (2 * (cx + k - 1), 2 * (cy + j - 1));
                        let d = cell(&self.ref_y, w, rx, ry)
                            - cell(
                                f.y,
                                f.y_row,
                                (x0 + 2 * k as i32) as usize,
                                (y0 + 2 * j as i32) as usize,
                            );
                        if j == 1 && k == 1 {
                            d0 = d;
                        }
                        s += d;
                    }
                }
                let b = (cell(&self.ref_y, w, 2 * cx, 2 * cy) >> 7).clamp(0, 7) as usize;
                single[b].push(d0.abs());
                mean[b].push((s.abs() + 4) / 9);
            }
        }
        let median = |v: &mut [i32]| -> Option<f32> {
            let mid = v.len() / 2;
            (!v.is_empty()).then(|| *v.select_nth_unstable(mid).1 as f32)
        };
        let mut all_single: Vec<i32> = single.concat();
        let mut all_mean: Vec<i32> = mean.concat();
        let g_single = median(&mut all_single).unwrap_or(16.0).max(5.0);
        let g_mean = median(&mut all_mean).unwrap_or(6.0).max(2.0);
        // For Gaussian noise σ: median |a − b| ≈ 0.95 σ, median |a − 2b + c| ≈ 1.65 σ
        let t = median(&mut temporal).unwrap_or(g_single / 4.0);
        let scale = match median(&mut spatial) {
            Some(s) if t > 3.0 * (s * 0.58).max(1.0) => (s * 0.58).max(1.0) / t,
            _ => 1.0,
        };
        let mut out = [Thresholds {
            cell: (0.0, 0.0),
            mean: (0.0, 0.0),
        }; 8];
        for (b, o) in out.iter_mut().enumerate() {
            // too few samples in a bin (few such pixels): the picture-wide value
            let ms = if single[b].len() >= 64 {
                median(&mut single[b]).unwrap_or(g_single)
            } else {
                g_single
            };
            let mm = if mean[b].len() >= 64 {
                median(&mut mean[b]).unwrap_or(g_mean)
            } else {
                g_mean
            };
            let (ms, mm) = (ms.max(5.0) * scale, mm.max(2.0) * scale);
            *o = Thresholds {
                cell: (4.0 * ms, 8.0 * ms),
                mean: (3.0 * mm, 6.0 * mm),
            };
        }
        out
    }

    /// Merged picture as NV21 (Y plane, then V/U interleaved), toned for `look`.
    ///
    /// Empty when no frame was added or the memory for the result is not available.
    pub fn finish(&self, look: Look) -> Vec<u8> {
        let (w, h, hw, hh) = (self.w, self.h, self.hw, self.hh);
        if self.frames == 0 {
            return Vec::new();
        }
        let (Some(mut out), Some(mut y10)) = (try_vec::<u8>(w * h + 2 * hw * hh), try_vec(w * h))
        else {
            return Vec::new();
        };
        // Merged luma in 10-bit precision: 0..255 mapped onto 0..1023 (white stays white)
        let mut hist = vec![0u32; 1024];
        for y in 0..h {
            for x in 0..w {
                let ws = self.wsum[(y / 2) * hw + x / 2].max(1) as u32 * 255;
                let v = ((self.acc_y[y * w + x] as u32 * 1023 + ws / 2) / ws).min(1023) as u16;
                y10[y * w + x] = v;
                hist[v as usize] += 1;
            }
        }
        // more frames, less noise: a dark scene may be brightened further (4× up to 4 frames,
        // 6× from 9), keeping the noise of the result about the same
        let max_gain = (2.0 * (self.frames as f32).sqrt()).clamp(4.0, 6.0);
        let lut = tone_curve_with(&hist, look, max_gain);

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

        // Colour: merged chroma, lightly denoised (what averaging leaves is soft, blotchy colour
        // noise, most visible in the dark parts of night shots), then scaled with the brightness
        // change of its 2×2 cell, a touch more for night
        let (Some(mut cu), Some(mut cv)) = (try_vec::<f32>(hw * hh), try_vec::<f32>(hw * hh))
        else {
            return Vec::new();
        };
        for i in 0..hw * hh {
            let ws = self.wsum[i].max(1) as f32;
            cu[i] = self.acc_u[i] as f32 / ws - 128.0;
            cv[i] = self.acc_v[i] as f32 / ws - 128.0;
        }
        chroma_denoise(&mut cu, hw, hh);
        chroma_denoise(&mut cv, hw, hh);
        let sat = if look.night { 1.08 } else { 1.03 };
        let vu = &mut out[w * h..];
        for cy in 0..hh {
            for cx in 0..hw {
                let i = cy * hw + cx;
                let mut yin = 0f32;
                let mut yout = 0f32;
                for j in 0..2 {
                    for k in 0..2 {
                        let v = y10[(cy * 2 + j) * w + cx * 2 + k];
                        yin += v as f32 * (255.0 / 1023.0);
                        yout += lut[v as usize] as f32;
                    }
                }
                let ratio = ((yout + 8.0) / (yin + 8.0)).clamp(0.6, 2.5) * sat;
                vu[i * 2] = (128.0 + cv[i] * ratio).round().clamp(0.0, 255.0) as u8;
                vu[i * 2 + 1] = (128.0 + cu[i] * ratio).round().clamp(0.0, 255.0) as u8;
            }
        }
        out
    }
}

/// Robust-weight ramps (in 2×2-sum units): full weight up to the first value, none from the
/// second, for a single cell's difference and for the 3×3-cell mean difference.
#[derive(Debug, Clone, Copy)]
struct Thresholds {
    cell: (f32, f32),
    mean: (f32, f32),
}

#[inline]
fn ramp(d: f32, (lo, hi): (f32, f32)) -> u16 {
    if d <= lo {
        FULL
    } else if d >= hi {
        0
    } else {
        (FULL as f32 * (hi - d) / (hi - lo)) as u16
    }
}

/// Least-squares affine fit of [x, y, dx, dy] points: [a0, a1, a2, b0, b1, b2] with
/// dx = a0 + a1·x + a2·y and dy = b0 + b1·x + b2·y. None when the points do not span both axes.
fn fit_affine(pts: &[[f32; 4]]) -> Option<[f32; 6]> {
    let mut a = [[0f64; 3]; 3];
    let (mut bx, mut by) = ([0f64; 3], [0f64; 3]);
    for p in pts {
        let v = [1.0, p[0] as f64, p[1] as f64];
        for i in 0..3 {
            for j in 0..3 {
                a[i][j] += v[i] * v[j];
            }
            bx[i] += v[i] * p[2] as f64;
            by[i] += v[i] * p[3] as f64;
        }
    }
    let sx = solve3(a, bx)?;
    let sy = solve3(a, by)?;
    Some([sx[0], sx[1], sx[2], sy[0], sy[1], sy[2]].map(|v| v as f32))
}

/// 3×3 linear system by Gauss-Jordan elimination with partial pivoting.
fn solve3(mut a: [[f64; 3]; 3], mut b: [f64; 3]) -> Option<[f64; 3]> {
    for c in 0..3 {
        let p = (c..3).max_by(|&i, &j| a[i][c].abs().total_cmp(&a[j][c].abs()))?;
        if a[p][c].abs() < 1e-6 {
            return None;
        }
        a.swap(c, p);
        b.swap(c, p);
        let (pivot, pb) = (a[c], b[c]);
        for (r, (row, br)) in a.iter_mut().zip(b.iter_mut()).enumerate() {
            if r != c {
                let k = row[c] / pivot[c];
                row.iter_mut().zip(pivot).for_each(|(x, p)| *x -= k * p);
                *br -= k * pb;
            }
        }
    }
    Some([b[0] / a[0][0], b[1] / a[1][1], b[2] / a[2][2]])
}

/// Light chroma denoise: every sample moves towards the 7×7 box mean around it, fully when it is
/// within the plane's noise of that mean and not at all from 5σ on (a colour edge), so edges keep
/// their colour while blotches fade. σ: median absolute 4-neighbour high-pass of the plane.
/// Works in place; leaves the plane as it is when it is tiny or the memory is not available.
fn chroma_denoise(c: &mut [f32], w: usize, h: usize) {
    const R: usize = 3;
    if w < 3 || h < 3 || c.len() < w * h {
        return;
    }
    let mut hp: Vec<f32> = Vec::with_capacity(8192);
    let step = (w * h / 8192).max(1) | 1;
    for i in (w + 1..w * h - w - 1).step_by(step) {
        hp.push((c[i] - 0.25 * (c[i - 1] + c[i + 1] + c[i - w] + c[i + w])).abs());
    }
    let mid = hp.len() / 2;
    let mad = *hp.select_nth_unstable_by(mid, |a, b| a.total_cmp(b)).1;
    // σ of white noise: MAD·1.4826, and that 4-neighbour high-pass has √1.25 σ
    let t = 5.0 * (mad * 1.4826 / 1.118).max(0.5);
    // box mean by running sums: rows, then columns (edges: the samples that exist)
    let (Some(mut tmp), Some(mut s)) = (try_vec::<f32>(w * h), try_vec::<f32>(w)) else {
        return;
    };
    for (row, out) in c.chunks_exact(w).zip(tmp.chunks_exact_mut(w)) {
        let (mut s, mut n) = (0f32, 0f32);
        for v in &row[..R.min(w)] {
            s += v;
            n += 1.0;
        }
        for x in 0..w {
            if x + R < w {
                s += row[x + R];
                n += 1.0;
            }
            if x > R {
                s -= row[x - R - 1];
                n -= 1.0;
            }
            out[x] = s / n;
        }
    }
    // tmp holds the row sums of the original plane, so the rows can be updated in place
    let mut n = 0f32;
    for y in 0..R.min(h) {
        s.iter_mut()
            .zip(&tmp[y * w..(y + 1) * w])
            .for_each(|(a, b)| *a += b);
        n += 1.0;
    }
    for y in 0..h {
        if y + R < h {
            s.iter_mut()
                .zip(&tmp[(y + R) * w..(y + R + 1) * w])
                .for_each(|(a, b)| *a += b);
            n += 1.0;
        }
        if y > R {
            s.iter_mut()
                .zip(&tmp[(y - R - 1) * w..(y - R) * w])
                .for_each(|(a, b)| *a -= b);
            n -= 1.0;
        }
        for (o, m) in c[y * w..(y + 1) * w].iter_mut().zip(&s) {
            let d = m / n - *o;
            *o += (1.0 - d.abs() / t).max(0.0) * d;
        }
    }
}

/// A zeroed buffer, or None when the memory is not available (instead of aborting the app).
fn try_vec<T: Copy + Default>(n: usize) -> Option<Vec<T>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).ok()?;
    v.resize(n, T::default());
    Some(v)
}

#[inline]
fn to_lin(v: f32) -> f32 {
    v.max(0.0).powf(2.2)
}

#[inline]
fn to_gamma(v: f32) -> f32 {
    v.max(0.0).powf(1.0 / 2.2)
}

/// Highlight roll-off: unchanged up to a knee at 60 % (linear), then a curve that leaves the knee
/// with slope 1 and reaches 1 exactly at `white`, flat there; unchanged when nothing would clip.
/// (Extended Reinhard, used before, also darkened the mid-tones by ~0.1–0.4 stop.)
#[inline]
fn roll_off(l: f32, white: f32) -> f32 {
    const KNEE: f32 = 0.6;
    if white <= 1.0 {
        return l.min(1.0);
    }
    if l <= KNEE {
        return l;
    }
    let x = ((l - KNEE) / (white - KNEE)).min(1.0);
    let s = (white - KNEE) / (1.0 - KNEE);
    KNEE + (1.0 - KNEE) * (1.0 - (1.0 - x).powf(s))
}

/// 10-bit merged luma → 8-bit output. Brightness is set in linear light: the burst's exposure
/// shift is undone, a dark scene is brought towards a night-photo brightness (at most 4× more
/// than captured), and whatever would then exceed white is rolled off instead of clipped.
pub fn tone_curve(hist: &[u32], look: Look) -> Vec<u8> {
    tone_curve_with(hist, look, 4.0)
}

/// [tone_curve] with the night look allowed up to `max_gain`× brighter than captured.
fn tone_curve_with(hist: &[u32], look: Look, max_gain: f32) -> Vec<u8> {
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

    // undo a darker burst (at most 4 stops; nonsense values count as none)
    let ev = if look.ev_shift.is_finite() {
        look.ev_shift.clamp(-4.0, 0.0)
    } else {
        0.0
    };
    let restore = 2f32.powf(-ev);
    let curve = |g: f32, white: f32, x: f32| roll_off(x * g, white);
    let mut gain = restore;
    if look.night {
        // Night photos look right with the middle of the picture around 30 % grey (not daylight)
        let target = to_lin(0.30);
        let (mut lo, mut hi) = (restore.max(1.0), (restore * max_gain).max(1.0));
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
    fn camera_like_correlated_noise_is_still_averaged() {
        // phone ISPs blur the noise a little (demosaicing, noise reduction): 3×3 box-filtered noise
        let (w, h) = (256usize, 192usize);
        let mut seed = 0x5eed_u64;
        let look = PLAIN;
        let mk = |dx: i32, dy: i32, seed: &mut u64| -> Frame {
            let n: Vec<f32> = (0..w * h).map(|_| noise(seed, 40.0)).collect();
            let mut f = frame(w, h, dx, dy, seed, 0.0);
            for y in 1..h - 1 {
                for x in 1..w - 1 {
                    let mut s = 0.0;
                    for j in 0..3 {
                        for i in 0..3 {
                            s += n[(y + j - 1) * w + x + i - 1];
                        }
                    }
                    let v = base(x as i32 + dx, y as i32 + dy) + s / 9.0;
                    f.y[y * w + x] = v.clamp(0.0, 255.0) as u8;
                }
            }
            f
        };
        let shifts = [(0, 0), (6, -4), (-8, 2), (4, 6), (-2, -6), (10, 0)];
        let frames: Vec<Frame> = shifts
            .iter()
            .map(|(dx, dy)| mk(*dx, *dy, &mut seed))
            .collect();
        let mut one = Merger::new(w, h);
        one.add(&yuv(&frames[0], w));
        let mut m = Merger::new(w, h);
        for f in &frames {
            assert!(m.add(&yuv(f, w)));
            assert!(m.last_match > 0.7, "match {}", m.last_match);
        }
        let lut = tone_curve(&[1; 1024], look);
        let e1 = flat_noise(&one.finish(look), w, h, 0, 0, &lut);
        let e6 = flat_noise(&m.finish(look), w, h, 0, 0, &lut);
        assert!(
            e6 < e1 * 0.75,
            "merged error {e6} should be clearly below single {e1}"
        );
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

    /// A camera-like frame: Y with row padding, chroma with the given pixel stride (2: U and V
    /// interleaved in one buffer, each view one byte short), every buffer at exact capacity.
    struct Cam {
        y: Vec<u8>,
        uv: Vec<u8>,
        u_planar: Vec<u8>,
        y_row: usize,
        uv_row: usize,
        pix: usize,
    }

    impl Cam {
        #[allow(clippy::too_many_arguments)]
        fn new(
            w: usize,
            h: usize,
            y_row: usize,
            uv_row: usize,
            pix: usize,
            dx: i32,
            dy: i32,
            seed: &mut u64,
            amp: f32,
        ) -> Self {
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
            let mut y = vec![0u8; (h - 1) * y_row + w];
            for yy in 0..h {
                for xx in 0..w {
                    let v = base(xx as i32 + dx, yy as i32 + dy) + noise(seed, amp);
                    y[yy * y_row + xx] = v.clamp(0.0, 255.0) as u8;
                }
            }
            let u_at = |x: usize, y: usize| (90 + (x * 3 + y) % 50) as u8;
            let v_at = |x: usize, y: usize| (150 + (x + y * 5) % 60) as u8;
            let (uv, u_planar) = if pix == 2 {
                let mut uv = vec![0u8; (ch - 1) * uv_row + cw * 2];
                for cy in 0..ch {
                    for cx in 0..cw {
                        uv[cy * uv_row + cx * 2] = u_at(cx, cy);
                        uv[cy * uv_row + cx * 2 + 1] = v_at(cx, cy);
                    }
                }
                (uv, Vec::new())
            } else {
                let mut u = vec![0u8; (ch - 1) * uv_row + cw];
                let mut v = u.clone();
                for cy in 0..ch {
                    for cx in 0..cw {
                        u[cy * uv_row + cx] = u_at(cx, cy);
                        v[cy * uv_row + cx] = v_at(cx, cy);
                    }
                }
                (v, u)
            };
            Cam {
                y,
                uv,
                u_planar,
                y_row,
                uv_row,
                pix,
            }
        }

        fn yuv(&self) -> Yuv<'_> {
            let (u, v) = if self.pix == 2 {
                (&self.uv[..self.uv.len() - 1], &self.uv[1..])
            } else {
                (&self.u_planar[..], &self.uv[..])
            };
            Yuv {
                y: &self.y,
                y_row: self.y_row,
                u,
                v,
                uv_row: self.uv_row,
                uv_pix: self.pix,
            }
        }
    }

    const PLAIN: Look = Look {
        ev_shift: 0.0,
        night: false,
    };

    #[test]
    fn camera_layouts_with_padding_and_interleaved_chroma() {
        // odd size, padded rows, both chroma layouts; the merger uses the even 202×130 part
        let (w, h) = (203usize, 131usize);
        let mut outs = Vec::new();
        for (pix, uv_row) in [(2usize, 224usize), (1, 112), (1, 102)] {
            let mut seed = 99u64;
            let frames: Vec<Cam> = (0..3)
                .map(|_| Cam::new(w, h, 224, uv_row, pix, 0, 0, &mut seed, 0.0))
                .collect();
            let mut m = Merger::new(w, h);
            assert_eq!(m.size(), (202, 130));
            for f in &frames {
                assert!(m.add(&f.yuv()));
            }
            let out = m.finish(PLAIN);
            assert_eq!(out.len(), 202 * 130 * 3 / 2);
            // NV21: V then U; colour kept (×1.03 saturation, the brightness is unchanged)
            let vu = &out[202 * 130..];
            for cy in [0usize, 7, 64] {
                for cx in [0usize, 13, 100] {
                    let i = cy * 101 + cx;
                    let u = (90 + (cx * 3 + cy) % 50) as f32;
                    let v = (150 + (cx + cy * 5) % 60) as f32;
                    let expect = |c: f32| 128.0 + (c - 128.0) * 1.03;
                    assert!(
                        (vu[i * 2] as f32 - expect(v)).abs() <= 2.0,
                        "V at {cx},{cy}"
                    );
                    assert!(
                        (vu[i * 2 + 1] as f32 - expect(u)).abs() <= 2.0,
                        "U at {cx},{cy}"
                    );
                }
            }
            outs.push(out);
        }
        assert_eq!(outs[0], outs[1]);
        assert_eq!(outs[1], outs[2]);
    }

    #[test]
    fn parallel_split_matches_single_thread() {
        // 101 rows of cells: no thread count divides it evenly
        let (w, h) = (300usize, 202usize);
        let mut seed = 7u64;
        let mut frames: Vec<Cam> = [(0, 0), (5, -3), (-7, 4), (2, 9)]
            .iter()
            .map(|(dx, dy)| Cam::new(w, h, 320, 320, 2, *dx, *dy, &mut seed, 12.0))
            .collect();
        for yy in 50..120 {
            for xx in 100..160 {
                frames[2].y[yy * 320 + xx] = 240; // something moved
            }
        }
        let run = |threads: usize| {
            let mut m = Merger::new(w, h);
            for f in &frames {
                assert!(m.add_with(&f.yuv(), threads));
            }
            m
        };
        let one = run(1);
        for threads in [2, 3, 5, 8, 64] {
            let m = run(threads);
            assert!(m.acc_y == one.acc_y && m.acc_u == one.acc_u && m.acc_v == one.acc_v);
            assert!(
                m.wsum == one.wsum && m.last_match == one.last_match,
                "{threads} threads"
            );
            assert_eq!(m.finish(PLAIN), one.finish(PLAIN));
        }
    }

    #[test]
    fn identical_frames_merge_to_the_same_picture() {
        let (w, h) = (160usize, 120usize);
        let mut seed = 1u64;
        let f = frame(w, h, 0, 0, &mut seed, 10.0);
        let mut one = Merger::new(w, h);
        one.add(&yuv(&f, w));
        let mut three = Merger::new(w, h);
        for _ in 0..3 {
            assert!(three.add(&yuv(&f, w)));
        }
        assert_eq!(three.last_match, 1.0);
        for look in [
            PLAIN,
            Look {
                ev_shift: -1.0,
                night: false,
            },
            Look {
                ev_shift: 0.0,
                night: true,
            },
        ] {
            assert_eq!(one.finish(look), three.finish(look));
        }
    }

    #[test]
    fn black_white_and_flat_frames() {
        let (w, h) = (128usize, 96usize);
        for (level, expect) in [(0u8, 0u8), (255, 255), (128, 128)] {
            let f = Frame {
                y: vec![level; w * h],
                u: vec![128; w * h / 4],
                v: vec![128; w * h / 4],
            };
            let mut m = Merger::new(w, h);
            for k in 0..MAX_FRAMES {
                assert!(m.add(&yuv(&f, w)), "frame {k}");
            }
            assert!(!m.add(&yuv(&f, w)), "a 16th frame is refused");
            assert_eq!(m.frames(), MAX_FRAMES);
            let out = m.finish(PLAIN);
            assert!(out[..w * h].iter().all(|v| *v == expect), "level {level}");
            assert!(out[w * h..].iter().all(|v| *v == 128));
            // the night look brightens black only as far as there is something to brighten
            let night = m.finish(Look {
                ev_shift: 0.0,
                night: true,
            });
            assert!(night[..w * h].iter().all(|v| *v >= expect));
        }
    }

    #[test]
    fn a_frame_with_large_motion_is_left_out() {
        use crate::lapse::tests::texture;
        let (w, h) = (256usize, 192usize);
        let mut seed = 3u64;
        let mut tex = |dx: i32, dy: i32| -> Frame {
            let mut f = frame(w, h, 0, 0, &mut seed, 6.0);
            for (i, v) in f.y.iter_mut().enumerate() {
                let (x, y) = ((i % w) as i32 + dx, (i / w) as i32 + dy);
                *v = (texture(x, y) * 0.8 + 20.0 + (*v as f32 - base(x - dx, y - dy)))
                    .clamp(0.0, 255.0) as u8;
            }
            f
        };
        let frames: Vec<Frame> = (0..4).map(|_| tex(0, 0)).collect();
        let swung = tex(150, 90); // the phone swung: far outside the search range
        let mut m = Merger::new(w, h);
        let mut plain = Merger::new(w, h);
        for (k, f) in frames.iter().enumerate() {
            assert!(m.add(&yuv(f, w)) && plain.add(&yuv(f, w)));
            if k == 1 {
                assert!(m.add(&yuv(&swung, w)));
                assert!(m.last_match < 0.3, "match {}", m.last_match);
            }
        }
        let (a, b) = (m.finish(PLAIN), plain.finish(PLAIN));
        let diff = a[..w * h]
            .iter()
            .zip(&b[..w * h])
            .map(|(x, y)| (*x as f64 - *y as f64).abs())
            .sum::<f64>()
            / (w * h) as f64;
        assert!(
            diff < 1.5,
            "the swung frame changed the picture by {diff} on average"
        );
    }

    #[test]
    fn tone_curves_are_monotonic_and_finite() {
        let looks = [
            PLAIN,
            Look {
                ev_shift: -1.0,
                night: false,
            },
            Look {
                ev_shift: -2.0,
                night: true,
            },
            Look {
                ev_shift: 0.0,
                night: true,
            },
            Look {
                ev_shift: 3.0,
                night: false,
            },
            Look {
                ev_shift: f32::NAN,
                night: true,
            },
            Look {
                ev_shift: f32::NEG_INFINITY,
                night: false,
            },
        ];
        let mut hists = vec![vec![0u32; 1024], vec![1u32; 1024]];
        for peak in [0usize, 20, 300, 700, 1023] {
            let mut hh = vec![0u32; 1024];
            hh[peak] = 1000;
            hh[1023] = 3;
            hists.push(hh);
        }
        for hist in &hists {
            for look in looks {
                let lut = tone_curve(hist, look);
                assert_eq!(lut.len(), 1024);
                assert!(lut.windows(2).all(|p| p[1] >= p[0]), "{look:?}");
                assert_eq!(lut[0], 0, "{look:?}");
                assert!(lut[1023] >= 250, "{look:?}");
            }
            // nonsense exposure shifts count as none
            assert_eq!(tone_curve(hist, looks[5]), tone_curve(hist, looks[3]));
            assert_eq!(tone_curve(hist, looks[6]).len(), 1024);
        }
        // night: a dark scene (luma 15) ends up about twice as bright (gain at most 4× in linear
        // light), not daylight-bright
        let mut dark = vec![0u32; 1024];
        dark[60] = 5000;
        let lut = tone_curve(
            &dark,
            Look {
                ev_shift: 0.0,
                night: true,
            },
        );
        assert!(lut[60] >= 2 * 15 - 3 && lut[60] < 110, "{}", lut[60]);
    }

    #[test]
    fn bad_layouts_are_refused_without_panic() {
        let (w, h) = (128usize, 64usize);
        let mut seed = 5u64;
        let f = Cam::new(w, h, 128, 128, 2, 0, 0, &mut seed, 3.0);
        let mut m = Merger::new(w, h);
        // row stride below the width, Y cut short by one byte
        let mut bad = f.yuv();
        bad.y_row = 100;
        assert!(!m.add(&bad));
        let short = Yuv {
            y: &f.y[..f.y.len() - 1],
            ..f.yuv()
        };
        assert!(!m.add(&short));
        let huge_row = Yuv {
            y_row: usize::MAX / 2,
            ..f.yuv()
        };
        assert!(!m.add(&huge_row));
        // missing or tiny chroma reads as grey, still merges
        let grey = Yuv {
            u: &[],
            v: &[1],
            uv_pix: usize::MAX / 4,
            uv_row: usize::MAX / 4,
            ..f.yuv()
        };
        assert!(m.add(&grey));
        assert!(m.add(&f.yuv()));
        assert_eq!(m.finish(PLAIN).len(), w * h * 3 / 2);
        // sizes nobody can allocate give a merger that refuses everything
        for (bw, bh) in [(usize::MAX, 3), (100_000, 100_000), (0, 0), (63, 1000)] {
            let mut big = Merger::new(bw, bh);
            assert!(!big.add(&f.yuv()));
            assert!(big.finish(PLAIN).is_empty());
        }
        assert!(
            Merger::new(w, h).finish(PLAIN).is_empty(),
            "no frames: no picture"
        );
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
        use crate::lapse::tests::texture;
        let (w, h) = (4000usize, 3000usize);
        // hand-held burst: textured scene, a few pixels of shake per frame, sensor noise
        let mut seed = 1u64;
        let frames: Vec<Vec<u8>> = (0..8)
            .map(|k| {
                let (dx, dy): (i32, i32) = (k * 7 % 11 - 5, k * 5 % 9 - 4);
                (0..w * h)
                    .map(|i| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        let (x, y) = ((i % w) as i32 + dx, (i / w) as i32 + dy);
                        (texture(x / 3, y / 3) * 0.6 + 30.0 + (seed % 17) as f32 - 8.0) as u8
                    })
                    .collect()
            })
            .collect();
        let u = vec![128u8; w * h / 4];
        let t = std::time::Instant::now();
        let mut m = Merger::new(w, h);
        for y in &frames {
            let f = Yuv {
                y,
                y_row: w,
                u: &u,
                v: &u,
                uv_row: w / 2,
                uv_pix: 1,
            };
            assert!(m.add(&f));
        }
        let added = t.elapsed();
        let out = m.finish(Look {
            ev_shift: 0.0,
            night: true,
        });
        println!(
            "8 frames 12 MP: add {:?} ({:?} per frame), total {:?}, last match {:.2}, out {} bytes",
            added,
            added / 8,
            t.elapsed(),
            m.last_match,
            out.len()
        );
    }
}

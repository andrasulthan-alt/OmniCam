// SPDX-License-Identifier: GPL-3.0-or-later
//! QR and barcode scanning with rxing (a Rust port of ZXing, Apache-2.0). No Google Play
//! Services, nothing leaves the phone.

use rxing::common::HybridBinarizer;
use rxing::{
    BarcodeFormat, BinaryBitmap, DecodeHints, MultiFormatReader, PlanarYUVLuminanceSource,
};
use std::collections::HashSet;

pub struct Scanner {
    reader: MultiFormatReader,
    /// Cheap pass: QR and the common 1D codes, no extra effort.
    fast: DecodeHints,
    /// Thorough pass: every format, harder search, white-on-black codes too.
    full: DecodeHints,
    rotated: Vec<u8>,
    frame: u32,
}

impl Default for Scanner {
    fn default() -> Self {
        Self::new()
    }
}

/// One thorough attempt in this many frames; the others are fast. A thorough pass on a noisy
/// 1280×960 frame takes ~10× longer than a fast one; doing it every frame made scanning sluggish.
const FULL_EVERY: u32 = 3;

impl Scanner {
    pub fn new() -> Self {
        let common = [
            BarcodeFormat::QR_CODE,
            BarcodeFormat::EAN_13,
            BarcodeFormat::EAN_8,
            BarcodeFormat::UPC_A,
            BarcodeFormat::CODE_128,
            BarcodeFormat::CODE_39,
        ];
        let fast = DecodeHints {
            PossibleFormats: Some(common.iter().cloned().collect::<HashSet<_>>()),
            ..Default::default()
        };
        let mut all: HashSet<BarcodeFormat> = common.into_iter().collect();
        all.extend([
            BarcodeFormat::DATA_MATRIX,
            BarcodeFormat::AZTEC,
            BarcodeFormat::PDF_417,
        ]);
        let full = DecodeHints {
            TryHarder: Some(true),
            // White-on-black codes (dark-mode screens) scan too (GrapheneOS and Aperture do this)
            AlsoInverted: Some(true),
            PossibleFormats: Some(all),
            ..Default::default()
        };
        Self {
            reader: MultiFormatReader::default(),
            fast,
            full,
            rotated: Vec::new(),
            frame: 0,
        }
    }

    /// Tries to read a code from a luma frame (`data` is `w`×`h`, tightly packed). Returns
    /// (format name, text). Every [`FULL_EVERY`]th frame gets the thorough pass, the others a
    /// fast one. 1D barcodes are only read along image rows and the sensor buffer is landscape,
    /// so on a sideways frame every other attempt uses a copy turned by 90°. The two cycles
    /// (3 and 2 frames) cover every combination within 6 frames.
    pub fn scan(
        &mut self,
        data: &[u8],
        w: usize,
        h: usize,
        sideways: bool,
    ) -> Option<(String, String)> {
        let n = w.checked_mul(h)?;
        if n == 0 || data.len() < n {
            return None;
        }
        let frame = self.frame;
        self.frame = self.frame.wrapping_add(1);
        let flip = sideways && frame % 2 == 1;
        let (buf, bw, bh) = if flip {
            self.rotated.resize(n, 0);
            for (y, row) in data[..n].chunks_exact(w).enumerate() {
                let col = h - 1 - y;
                for (x, v) in row.iter().enumerate() {
                    self.rotated[x * h + col] = *v;
                }
            }
            (self.rotated.clone(), h, w)
        } else {
            (data[..n].to_vec(), w, h)
        };
        let hints = if frame % FULL_EVERY == FULL_EVERY - 1 {
            &self.full
        } else {
            &self.fast
        };
        // set before every decode: also keeps the reader's state from the last frame small
        self.reader.set_hints(hints);
        let source =
            PlanarYUVLuminanceSource::new_with_all(buf, bw, bh, 0, 0, bw, bh, false, false).ok()?;
        let mut bitmap = BinaryBitmap::new(HybridBinarizer::new(source));
        let r = self.reader.decode_with_state(&mut bitmap).ok()?;
        Some((
            format!("{:?}", r.getBarcodeFormat()),
            r.getText().to_string(),
        ))
    }
}

/// Copies a strided luma plane into a tightly packed buffer. Returns false (and leaves `out`
/// alone) when `src` cannot hold a `w`×`h` plane with that row stride, so a wrong size can neither
/// read past the buffer nor make a huge allocation.
pub fn pack_luma(src: &[u8], w: usize, h: usize, row_stride: usize, out: &mut Vec<u8>) -> bool {
    let need = h
        .checked_sub(1)
        .and_then(|r| r.checked_mul(row_stride))
        .and_then(|n| n.checked_add(w));
    if w == 0 || row_stride < w || need.is_none_or(|n| n > src.len()) {
        return false;
    }
    out.resize(w * h, 0);
    for (y, row) in out.chunks_exact_mut(w).enumerate() {
        let s = y * row_stride;
        row.copy_from_slice(&src[s..s + w]);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_frame_has_no_code() {
        let mut s = Scanner::new();
        let data = vec![128u8; 64 * 48];
        assert!(s.scan(&data, 64, 48, false).is_none());
        assert!(s.scan(&data, 64, 48, true).is_none());
        assert!(s.scan(&data, 0, 0, false).is_none());
    }

    #[test]
    fn reads_a_qr_code() {
        // Encode with rxing's writer, render to luma, decode again (also turned sideways)
        use rxing::Writer;
        let bits = rxing::qrcode::QRCodeWriter
            .encode("https://omnicam.app/test", &BarcodeFormat::QR_CODE, 0, 0)
            .unwrap();
        let (bw, bh) = (bits.getWidth() as usize, bits.getHeight() as usize);
        let scale = 4;
        let (w, h) = (bw * scale + 40, bh * scale + 40);
        let mut img = vec![255u8; w * h];
        for y in 0..bh {
            for x in 0..bw {
                if bits.get(x as u32, y as u32) {
                    for j in 0..scale {
                        for i in 0..scale {
                            img[(y * scale + j + 20) * w + x * scale + i + 20] = 0;
                        }
                    }
                }
            }
        }
        let mut s = Scanner::new();
        // a clean QR code reads in every frame, fast or thorough, straight or turned
        for sideways in [false, false, false, true, true, true] {
            let (fmt, text) = s.scan(&img, w, h, sideways).expect("decoded");
            assert_eq!(text, "https://omnicam.app/test");
            assert!(fmt.to_lowercase().contains("qr"));
        }
        // white-on-black is found by the thorough pass, at the latest on the third frame
        let inv: Vec<u8> = img.iter().map(|v| 255 - v).collect();
        let hits = (0..FULL_EVERY)
            .filter(|_| s.scan(&inv, w, h, false).is_some())
            .count();
        assert!(hits >= 1);
    }

    #[test]
    fn data_matrix_reads_within_one_cycle() {
        use rxing::Writer;
        let bits = rxing::datamatrix::DataMatrixWriter
            .encode("OmniCam 42", &BarcodeFormat::DATA_MATRIX, 0, 0)
            .unwrap();
        let (bw, bh) = (bits.getWidth() as usize, bits.getHeight() as usize);
        let scale = 6;
        let (w, h) = (bw * scale + 60, bh * scale + 60);
        let mut img = vec![255u8; w * h];
        for y in 0..bh * scale {
            for x in 0..bw * scale {
                if bits.get((x / scale) as u32, (y / scale) as u32) {
                    img[(y + 30) * w + x + 30] = 0;
                }
            }
        }
        let mut s = Scanner::new();
        let hit = (0..FULL_EVERY)
            .find_map(|_| s.scan(&img, w, h, false))
            .expect("thorough pass reads Data Matrix");
        assert_eq!(hit.1, "OmniCam 42");
        assert!(hit.0.contains("DATA_MATRIX"));
    }

    #[test]
    #[ignore]
    fn bench_noisy_1280x960() {
        let (w, h) = (1280usize, 960usize);
        let mut seed = 7u64;
        let img: Vec<u8> = (0..w * h)
            .map(|_| (xorshift(&mut seed) & 0xff) as u8)
            .collect();
        let mut s = Scanner::new();
        for f in 0..6 {
            let t = std::time::Instant::now();
            let _ = s.scan(&img, w, h, f >= 3);
            eprintln!("frame {f}: {:?}", t.elapsed());
        }
    }

    #[test]
    fn packs_strided_planes() {
        let src: Vec<u8> = (0..20u8).collect(); // 4 rows of stride 5, width 3
        let mut out = Vec::new();
        assert!(pack_luma(&src, 3, 4, 5, &mut out));
        assert_eq!(out, vec![0, 1, 2, 5, 6, 7, 10, 11, 12, 15, 16, 17]);
        // exact capacity of a camera plane: (h - 1) × stride + w
        assert!(pack_luma(&src[..18], 3, 4, 5, &mut out));
        assert!(!pack_luma(&src[..17], 3, 4, 5, &mut out));
        // nonsense sizes are refused before allocating anything
        let mut fresh = Vec::new();
        assert!(!pack_luma(&src, 3, 4, 2, &mut fresh));
        assert!(!pack_luma(&src, 0, 4, 5, &mut fresh));
        assert!(!pack_luma(&src, 46_341, 46_341, 46_341, &mut fresh));
        assert!(!pack_luma(&src, usize::MAX, 2, usize::MAX, &mut fresh));
        assert!(fresh.is_empty());
        assert!(!pack_luma(&src, 3, 0, 5, &mut fresh));
    }

    fn xorshift(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    #[test]
    fn odd_and_hostile_frames_never_panic() {
        let mut s = Scanner::new();
        let mut seed = 1u64;
        let sizes = [
            (1usize, 1usize),
            (2, 50),
            (50, 2),
            (7, 7),
            (31, 17),
            (64, 48),
            (320, 240),
        ];
        for (w, h) in sizes {
            for kind in 0..8 {
                let img: Vec<u8> = (0..w * h)
                    .map(|i| {
                        let (x, y) = (i % w, i / w);
                        let dark = match kind {
                            0 => return (xorshift(&mut seed) & 0xff) as u8,
                            1 => (x / 3) % 2 == 0,
                            2 => (y / 5) % 2 == 0,
                            3 => ((x / 4) + (y / 4)) % 2 == 0,
                            4 => true,
                            5 => false,
                            6 => xorshift(&mut seed).is_multiple_of(3),
                            _ => (x * x + y * 7) % 11 < 5,
                        };
                        if dark {
                            8
                        } else {
                            247
                        }
                    })
                    .collect();
                for sideways in [false, true, true] {
                    // stripes may well read as a 1D code; what matters is no panic
                    let _ = s.scan(&img, w, h, sideways);
                }
            }
        }
        // a buffer shorter than w × h is refused
        assert!(s.scan(&[0; 10], 4, 4, false).is_none());
    }

    #[test]
    fn reads_a_barcode_in_a_sideways_frame() {
        use rxing::Writer;
        let bits = rxing::oned::EAN13Writer
            .encode("4006381333931", &BarcodeFormat::EAN_13, 0, 0)
            .unwrap();
        let (bw, scale) = (bits.getWidth() as usize, 3);
        // bars run across the sensor's rows: the phone is held upright, the sensor is landscape
        let (w, h) = (200usize, bw * scale + 40);
        let mut img = vec![255u8; w * h];
        for (i, y) in (20..20 + bw * scale).enumerate() {
            if bits.get((i / scale) as u32, 0) {
                img[y * w + 30..y * w + 170].iter_mut().for_each(|p| *p = 0);
            }
        }
        let mut s = Scanner::new();
        let first = s.scan(&img, w, h, true);
        let second = s.scan(&img, w, h, true);
        let hit = first
            .or(second)
            .expect("one of two sideways attempts turns the frame");
        assert_eq!(hit.1, "4006381333931");
        assert!(hit.0.contains("EAN"));
        // nothing stale from the last frame
        assert!(s.scan(&vec![255u8; w * h], w, h, false).is_none());
    }
}

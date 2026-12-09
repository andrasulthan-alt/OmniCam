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
    hints: DecodeHints,
    rotated: Vec<u8>,
    flip: bool,
}

impl Default for Scanner {
    fn default() -> Self {
        Self::new()
    }
}

impl Scanner {
    pub fn new() -> Self {
        let formats: HashSet<BarcodeFormat> = [
            BarcodeFormat::QR_CODE,
            BarcodeFormat::DATA_MATRIX,
            BarcodeFormat::AZTEC,
            BarcodeFormat::PDF_417,
            BarcodeFormat::EAN_13,
            BarcodeFormat::EAN_8,
            BarcodeFormat::UPC_A,
            BarcodeFormat::CODE_128,
            BarcodeFormat::CODE_39,
        ]
        .into_iter()
        .collect();
        let hints = DecodeHints {
            TryHarder: Some(true),
            // White-on-black codes (dark-mode screens) scan too (GrapheneOS and Aperture do this)
            AlsoInverted: Some(true),
            PossibleFormats: Some(formats),
            ..Default::default()
        };
        let mut reader = MultiFormatReader::default();
        reader.set_hints(&hints);
        Self {
            reader,
            hints,
            rotated: Vec::new(),
            flip: false,
        }
    }

    /// Tries to read a code from a luma frame (`data` is `w`×`h`, tightly packed). Returns
    /// (format name, text). 1D barcodes are only read along image rows and the sensor buffer is
    /// landscape, so on a sideways frame every other attempt uses a copy turned by 90°.
    pub fn scan(
        &mut self,
        data: &[u8],
        w: usize,
        h: usize,
        sideways: bool,
    ) -> Option<(String, String)> {
        if w == 0 || h == 0 || data.len() < w * h {
            return None;
        }
        self.flip = sideways && !self.flip;
        let (buf, bw, bh) = if self.flip {
            self.rotated.resize(w * h, 0);
            for y in 0..h {
                let row = &data[y * w..y * w + w];
                let col = h - 1 - y;
                for (x, v) in row.iter().enumerate() {
                    self.rotated[x * h + col] = *v;
                }
            }
            (self.rotated.clone(), h, w)
        } else {
            (data[..w * h].to_vec(), w, h)
        };
        let source =
            PlanarYUVLuminanceSource::new_with_all(buf, bw, bh, 0, 0, bw, bh, false, false).ok()?;
        let mut bitmap = BinaryBitmap::new(HybridBinarizer::new(source));
        let result = self.reader.decode_with_state(&mut bitmap);
        // keep the reader's state small between frames
        self.reader.set_hints(&self.hints);
        let r = result.ok()?;
        Some((
            format!("{:?}", r.getBarcodeFormat()),
            r.getText().to_string(),
        ))
    }
}

/// Copies a strided luma plane into a tightly packed buffer.
pub fn pack_luma(src: &[u8], w: usize, h: usize, row_stride: usize, out: &mut Vec<u8>) {
    out.resize(w * h, 0);
    for y in 0..h {
        let s = y * row_stride;
        if s + w <= src.len() {
            out[y * w..y * w + w].copy_from_slice(&src[s..s + w]);
        }
    }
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
        let (fmt, text) = s.scan(&img, w, h, false).expect("decoded");
        assert_eq!(text, "https://omnicam.app/test");
        assert!(fmt.to_lowercase().contains("qr"));
        // white-on-black
        let inv: Vec<u8> = img.iter().map(|v| 255 - v).collect();
        assert!(s.scan(&inv, w, h, false).is_some());
        // sideways frames alternate between straight and turned; a QR code reads either way
        assert!(s.scan(&img, w, h, true).is_some());
        assert!(s.scan(&img, w, h, true).is_some());
    }

    #[test]
    fn packs_strided_planes() {
        let src: Vec<u8> = (0..20u8).collect(); // 4 rows of stride 5, width 3
        let mut out = Vec::new();
        pack_luma(&src, 3, 4, 5, &mut out);
        assert_eq!(out, vec![0, 1, 2, 5, 6, 7, 10, 11, 12, 15, 16, 17]);
    }
}

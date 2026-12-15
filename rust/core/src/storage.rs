// SPDX-License-Identifier: GPL-3.0-or-later
//! Names of the files OmniCam saves. The Android side passes the local date and time (Rust has no
//! time-zone database here) and writes the file through MediaStore.

use serde::Deserialize;

/// Local date and time of a capture.
#[derive(Deserialize, Default, Clone, Copy)]
#[serde(default)]
pub struct When {
    pub y: i32,
    pub mo: u32,
    pub d: u32,
    pub h: u32,
    pub mi: u32,
    pub s: u32,
    pub ms: u32,
}

impl When {
    fn clamped(self) -> Self {
        Self {
            y: self.y.clamp(0, 9999),
            mo: self.mo.clamp(1, 12),
            d: self.d.clamp(1, 31),
            h: self.h.min(23),
            mi: self.mi.min(59),
            s: self.s.min(60),
            ms: self.ms.min(999),
        }
    }
}

/// `20261215_102730_123`: sorts by time, unique enough for burst shots.
pub fn stamp(w: When) -> String {
    let w = w.clamped();
    format!(
        "{:04}{:02}{:02}_{:02}{:02}{:02}_{:03}",
        w.y, w.mo, w.d, w.h, w.mi, w.s, w.ms
    )
}

/// EXIF DateTime format: `2026:12:15 10:27:30`.
pub fn exif_time(w: When) -> String {
    let w = w.clamped();
    format!(
        "{:04}:{:02}:{:02} {:02}:{:02}:{:02}",
        w.y, w.mo, w.d, w.h, w.mi, w.s
    )
}

/// File name: `IMG_<stamp>.jpg`, `IMG_<stamp>_NIGHT.jpg`, `VID_<stamp>_SLOWMO.mp4`, or without an
/// extension when MediaStore adds it. Anything that is not a letter, digit or `_` is dropped from
/// the parts, so a file name can never contain a path.
pub fn file_name(prefix: &str, stamp: &str, suffix: &str, ext: &str) -> String {
    fn clean(s: &str) -> String {
        s.chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .take(40)
            .collect()
    }
    let mut n = clean(prefix);
    if n.is_empty() {
        n.push_str("IMG");
    }
    n.push('_');
    n.push_str(&clean(stamp));
    let suffix = clean(suffix);
    if !suffix.is_empty() {
        n.push('_');
        n.push_str(&suffix);
    }
    let ext = clean(ext);
    if !ext.is_empty() {
        n.push('.');
        n.push_str(&ext.to_ascii_lowercase());
    }
    n
}

/// EXIF Orientation tag for a picture that must be turned clockwise by `rotation_deg` to stand
/// upright and then, for mirrored selfies, flipped left-right.
pub fn exif_orientation(rotation_deg: i32, mirror: bool) -> i32 {
    match (rotation_deg.rem_euclid(360), mirror) {
        (90, false) => 6,  // ROTATE_90
        (180, false) => 3, // ROTATE_180
        (270, false) => 8, // ROTATE_270
        (_, false) => 1,   // NORMAL
        (90, true) => 5,   // TRANSPOSE
        (180, true) => 4,  // FLIP_VERTICAL
        (270, true) => 7,  // TRANSVERSE
        (_, true) => 2,    // FLIP_HORIZONTAL
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let w = When {
            y: 2026,
            mo: 12,
            d: 5,
            h: 9,
            mi: 7,
            s: 3,
            ms: 42,
        };
        assert_eq!(stamp(w), "20261205_090703_042");
        assert_eq!(exif_time(w), "2026:12:05 09:07:03");
        assert_eq!(
            file_name("IMG", &stamp(w), "", "jpg"),
            "IMG_20261205_090703_042.jpg"
        );
        assert_eq!(
            file_name("IMG", "20261205_090703_042", "NIGHT", "JPG"),
            "IMG_20261205_090703_042_NIGHT.jpg"
        );
        assert_eq!(file_name("VID", "x", "", ""), "VID_x");
        assert_eq!(file_name("", "../../etc", "a/b", "m.p4"), "IMG_etc_ab.mp4");
        assert_eq!(exif_orientation(90, false), 6);
        assert_eq!(exif_orientation(-90, false), 8);
        assert_eq!(exif_orientation(450, true), 5);
        assert_eq!(exif_orientation(0, true), 2);
        assert_eq!(exif_orientation(45, false), 1);
        // nonsense dates still give a well-formed stamp
        assert_eq!(stamp(When::default()), "00000101_000000_000");
    }
}

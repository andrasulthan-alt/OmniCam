// SPDX-License-Identifier: GPL-3.0-or-later
//! OmniCam core: the camera app's decisions and image processing, written in Rust and independent
//! of Android, so it can be tested on any computer. The Android side (Kotlin) keeps only what needs
//! Android itself: CameraX/Camera2, the encoders, MediaStore and the screens.

pub mod device;
pub mod format;
pub mod inspect;
pub mod lapse;
pub mod manual;
pub mod merge;
pub mod ops;
pub mod orient;
pub mod privacy;
pub mod qr;
pub mod scope;
pub mod storage;
pub mod video;

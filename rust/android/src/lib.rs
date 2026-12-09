// SPDX-License-Identifier: GPL-3.0-or-later
//! JNI bridge between OmniCam's Kotlin side (`app.omnicam.core.Native`) and the Rust core.
//!
//! * `call(op, json)`: every decision and text in one entry point.
//! * Pixel work gets plain functions that read camera planes straight from direct ByteBuffers,
//!   without copies through Java arrays: scope overlay, QR scanning, time-lapse stabilisation and
//!   plane copies, and the Night/HDR merge. Long-lived state (QR reader, stabiliser, merger) lives
//!   behind an opaque handle that Kotlin frees.
//!
//! No call may bring the app down: panics are caught and turned into "nothing found" results.

use jni::objects::{JByteArray, JByteBuffer, JClass, JIntArray, JString};
use jni::sys::{jboolean, jfloat, jint, jlong, jstring, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;
use omnicam_core::{lapse, merge, ops, qr, scope};
use std::panic::{catch_unwind, AssertUnwindSafe};

fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

/// Bytes of a direct ByteBuffer (camera planes and encoder inputs are direct).
fn buffer<'a>(env: &JNIEnv, buf: &JByteBuffer) -> Option<&'a mut [u8]> {
    if buf.is_null() {
        return None;
    }
    let ptr = env.get_direct_buffer_address(buf).ok()?;
    let len = env.get_direct_buffer_capacity(buf).ok()?;
    if ptr.is_null() || len == 0 {
        return None;
    }
    // SAFETY: the buffer stays alive for the duration of the JNI call (Kotlin holds it).
    Some(unsafe { std::slice::from_raw_parts_mut(ptr, len) })
}

/// Read-only view of a direct ByteBuffer, for camera planes (U and V may share memory).
fn buffer_ref<'a>(env: &JNIEnv, buf: &JByteBuffer) -> Option<&'a [u8]> {
    if buf.is_null() {
        return None;
    }
    let ptr = env.get_direct_buffer_address(buf).ok()?;
    let len = env.get_direct_buffer_capacity(buf).ok()?;
    if ptr.is_null() || len == 0 {
        return None;
    }
    // SAFETY: the buffer stays alive for the duration of the JNI call (Kotlin holds it); only read.
    Some(unsafe { std::slice::from_raw_parts(ptr, len) })
}

fn jstr(env: &mut JNIEnv, s: &JString) -> String {
    env.get_string(s).map(|s| s.into()).unwrap_or_default()
}

fn new_jstring(env: &mut JNIEnv, s: &str) -> jstring {
    env.new_string(s)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

fn b(v: bool) -> jboolean {
    if v {
        JNI_TRUE
    } else {
        JNI_FALSE
    }
}

// ───────────────────────── JSON ops ─────────────────────────

#[no_mangle]
pub extern "system" fn Java_app_omnicam_core_Native_call<'l>(
    mut env: JNIEnv<'l>,
    _c: JClass<'l>,
    op: JString<'l>,
    args: JString<'l>,
) -> jstring {
    let op = jstr(&mut env, &op);
    let args = jstr(&mut env, &args);
    let out = guard(r#"{"error":"panic"}"#.to_string(), || ops::call(&op, &args));
    new_jstring(&mut env, &out)
}

// ───────────────────────── PRO scope overlay ─────────────────────────

/// flags: 1 = zebra, 2 = focus peaking, 4 = mirror. `hist` gets 64 bins; `overlay` (may be null)
/// gets ARGB pixels of the size Kotlin computed. Returns true when the overlay has something on it.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_app_omnicam_core_Native_scope<'l>(
    env: JNIEnv<'l>,
    _c: JClass<'l>,
    y: JByteBuffer<'l>,
    row_stride: jint,
    pixel_stride: jint,
    width: jint,
    height: jint,
    rotation: jint,
    flags: jint,
    hist: JIntArray<'l>,
    overlay: JIntArray<'l>,
) -> jboolean {
    let Some(data) = buffer_ref(&env, &y) else {
        return JNI_FALSE;
    };
    let luma = scope::Luma {
        data,
        width: width.max(0) as usize,
        height: height.max(0) as usize,
        row_stride: row_stride.max(1) as usize,
        pixel_stride: pixel_stride.max(1) as usize,
    };
    let mut h = vec![0i32; scope::BINS];
    let want = !overlay.is_null();
    let (ow, oh) = scope::overlay_size(luma.width, luma.height, rotation);
    let mut px = if want {
        vec![0u32; ow * oh]
    } else {
        Vec::new()
    };
    let any = guard(false, || {
        scope::analyze(
            &luma,
            rotation,
            flags & 1 != 0,
            flags & 2 != 0,
            flags & 4 != 0,
            &mut h,
            if want { Some(&mut px) } else { None },
        )
    });
    let _ = env.set_int_array_region(&hist, 0, &h);
    if want {
        let len = env.get_array_length(&overlay).unwrap_or(0) as usize;
        let n = len.min(px.len());
        // SAFETY: u32 and i32 have the same size and alignment
        let as_i32 = unsafe { std::slice::from_raw_parts(px.as_ptr() as *const i32, n) };
        let _ = env.set_int_array_region(&overlay, 0, as_i32);
    }
    b(any)
}

/// Average brightness (0..255) of a camera luma plane (sparse sample, cheap enough per frame).
#[no_mangle]
pub extern "system" fn Java_app_omnicam_core_Native_lumaMean<'l>(
    env: JNIEnv<'l>,
    _c: JClass<'l>,
    y: JByteBuffer<'l>,
    row_stride: jint,
    pixel_stride: jint,
    width: jint,
    height: jint,
) -> jfloat {
    let Some(data) = buffer_ref(&env, &y) else {
        return 128.0;
    };
    let luma = scope::Luma {
        data,
        width: width.max(0) as usize,
        height: height.max(0) as usize,
        row_stride: row_stride.max(1) as usize,
        pixel_stride: pixel_stride.max(1) as usize,
    };
    guard(128.0, || scope::mean_luma(&luma))
}

// ───────────────────────── QR / barcodes ─────────────────────────

#[no_mangle]
pub extern "system" fn Java_app_omnicam_core_Native_qrNew<'l>(
    _env: JNIEnv<'l>,
    _c: JClass<'l>,
) -> jlong {
    guard(0, || {
        Box::into_raw(Box::new((qr::Scanner::new(), Vec::<u8>::new()))) as jlong
    })
}

#[no_mangle]
pub extern "system" fn Java_app_omnicam_core_Native_qrFree<'l>(
    _env: JNIEnv<'l>,
    _c: JClass<'l>,
    handle: jlong,
) {
    if handle != 0 {
        // SAFETY: created by qrNew and freed once by Kotlin
        drop(unsafe { Box::from_raw(handle as *mut (qr::Scanner, Vec<u8>)) });
    }
}

/// Returns "FORMAT\ntext" or null.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_app_omnicam_core_Native_qrScan<'l>(
    mut env: JNIEnv<'l>,
    _c: JClass<'l>,
    handle: jlong,
    y: JByteBuffer<'l>,
    row_stride: jint,
    width: jint,
    height: jint,
    sideways: jboolean,
) -> jstring {
    if handle == 0 {
        return std::ptr::null_mut();
    }
    let Some(data) = buffer_ref(&env, &y) else {
        return std::ptr::null_mut();
    };
    // SAFETY: handle from qrNew, used from one analysis thread
    let (scanner, packed) = unsafe { &mut *(handle as *mut (qr::Scanner, Vec<u8>)) };
    let (w, h) = (width.max(0) as usize, height.max(0) as usize);
    let found = guard(None, || {
        qr::pack_luma(data, w, h, row_stride.max(1) as usize, packed);
        scanner.scan(packed, w, h, sideways != JNI_FALSE)
    });
    match found {
        Some((fmt, text)) => new_jstring(&mut env, &format!("{fmt}\n{text}")),
        None => std::ptr::null_mut(),
    }
}

// ───────────────────────── time-lapse ─────────────────────────

#[no_mangle]
pub extern "system" fn Java_app_omnicam_core_Native_lapseNew<'l>(
    _env: JNIEnv<'l>,
    _c: JClass<'l>,
    margin: jint,
) -> jlong {
    guard(0, || {
        Box::into_raw(Box::new(lapse::Stabiliser::new(margin.max(0)))) as jlong
    })
}

#[no_mangle]
pub extern "system" fn Java_app_omnicam_core_Native_lapseFree<'l>(
    _env: JNIEnv<'l>,
    _c: JClass<'l>,
    handle: jlong,
) {
    if handle != 0 {
        // SAFETY: created by lapseNew and freed once by Kotlin
        drop(unsafe { Box::from_raw(handle as *mut lapse::Stabiliser) });
    }
}

/// Crop origin for this frame, packed as (x << 32) | y. Also updates the deflicker curve.
#[no_mangle]
pub extern "system" fn Java_app_omnicam_core_Native_lapseAnalyze<'l>(
    env: JNIEnv<'l>,
    _c: JClass<'l>,
    handle: jlong,
    y: JByteBuffer<'l>,
    row_stride: jint,
    width: jint,
    height: jint,
) -> jlong {
    if handle == 0 {
        return 0;
    }
    let Some(data) = buffer_ref(&env, &y) else {
        return 0;
    };
    // SAFETY: handle from lapseNew, used from the time-lapse executor only
    let st = unsafe { &mut *(handle as *mut lapse::Stabiliser) };
    let (ox, oy) = guard((0, 0), || {
        st.analyze(
            data,
            width.max(0) as usize,
            height.max(0) as usize,
            row_stride.max(1) as usize,
        )
    });
    ((ox as i64) << 32) | (oy as i64 & 0xffff_ffff)
}

/// Copies one plane window into an encoder input plane; `useLut` applies the deflicker curve.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_app_omnicam_core_Native_lapseCopyPlane<'l>(
    env: JNIEnv<'l>,
    _c: JClass<'l>,
    handle: jlong,
    src: JByteBuffer<'l>,
    s_row: jint,
    s_pix: jint,
    dst: JByteBuffer<'l>,
    d_row: jint,
    d_pix: jint,
    pw: jint,
    ph: jint,
    sx: jint,
    sy: jint,
    use_lut: jboolean,
) {
    let (Some(s), Some(d)) = (buffer_ref(&env, &src), buffer(&env, &dst)) else {
        return;
    };
    let lut = if handle != 0 && use_lut != JNI_FALSE {
        // SAFETY: handle from lapseNew
        Some(unsafe { &(*(handle as *const lapse::Stabiliser)).lut })
    } else {
        None
    };
    let u = |v: jint| v.max(0) as usize;
    guard((), || {
        lapse::copy_plane(
            s,
            u(s_row).max(1),
            u(s_pix).max(1),
            d,
            u(d_row).max(1),
            u(d_pix).max(1),
            u(pw),
            u(ph),
            u(sx),
            u(sy),
            lut,
        )
    });
}

// ───────────────────────── Night / HDR merge ─────────────────────────

#[no_mangle]
pub extern "system" fn Java_app_omnicam_core_Native_mergeNew<'l>(
    _env: JNIEnv<'l>,
    _c: JClass<'l>,
    width: jint,
    height: jint,
) -> jlong {
    guard(0, || {
        Box::into_raw(Box::new(merge::Merger::new(
            width.max(0) as usize,
            height.max(0) as usize,
        ))) as jlong
    })
}

#[no_mangle]
pub extern "system" fn Java_app_omnicam_core_Native_mergeFree<'l>(
    _env: JNIEnv<'l>,
    _c: JClass<'l>,
    handle: jlong,
) {
    if handle != 0 {
        // SAFETY: created by mergeNew and freed once by Kotlin
        drop(unsafe { Box::from_raw(handle as *mut merge::Merger) });
    }
}

#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub extern "system" fn Java_app_omnicam_core_Native_mergeAdd<'l>(
    env: JNIEnv<'l>,
    _c: JClass<'l>,
    handle: jlong,
    y: JByteBuffer<'l>,
    y_row: jint,
    u: JByteBuffer<'l>,
    v: JByteBuffer<'l>,
    uv_row: jint,
    uv_pix: jint,
) -> jboolean {
    if handle == 0 {
        return JNI_FALSE;
    }
    let (Some(y), Some(u), Some(v)) = (
        buffer_ref(&env, &y),
        buffer_ref(&env, &u),
        buffer_ref(&env, &v),
    ) else {
        return JNI_FALSE;
    };
    // SAFETY: handle from mergeNew, used from one thread
    let m = unsafe { &mut *(handle as *mut merge::Merger) };
    let frame = merge::Yuv {
        y,
        y_row: y_row.max(1) as usize,
        u,
        v,
        uv_row: uv_row.max(1) as usize,
        uv_pix: uv_pix.max(1) as usize,
    };
    b(guard(false, || m.add(&frame)))
}

#[no_mangle]
pub extern "system" fn Java_app_omnicam_core_Native_mergeFrames<'l>(
    _env: JNIEnv<'l>,
    _c: JClass<'l>,
    handle: jlong,
) -> jint {
    if handle == 0 {
        return 0;
    }
    // SAFETY: handle from mergeNew
    unsafe { &*(handle as *const merge::Merger) }.frames() as jint
}

/// Writes the merged picture as NV21 into `out` (width × height × 3 / 2 bytes).
#[no_mangle]
pub extern "system" fn Java_app_omnicam_core_Native_mergeFinish<'l>(
    env: JNIEnv<'l>,
    _c: JClass<'l>,
    handle: jlong,
    ev_shift: jfloat,
    night: jboolean,
    out: JByteArray<'l>,
) -> jboolean {
    if handle == 0 || out.is_null() {
        return JNI_FALSE;
    }
    // SAFETY: handle from mergeNew
    let m = unsafe { &*(handle as *const merge::Merger) };
    let look = merge::Look {
        ev_shift,
        night: night != JNI_FALSE,
    };
    let Some(nv21) = guard(None, || Some(m.finish(look))) else {
        return JNI_FALSE;
    };
    let len = env.get_array_length(&out).unwrap_or(0) as usize;
    if len < nv21.len() {
        return JNI_FALSE;
    }
    // SAFETY: u8 and i8 have the same layout
    let as_i8 = unsafe { std::slice::from_raw_parts(nv21.as_ptr() as *const i8, nv21.len()) };
    b(env.set_byte_array_region(&out, 0, as_i8).is_ok())
}

// SPDX-License-Identifier: GPL-3.0-or-later
//! JNI bridge between OmniCam's Kotlin side (`app.omnicam.core.Native`) and the Rust core.
//!
//! * `call(op, json)`: every decision and text in one entry point.
//! * Pixel work gets plain functions that read camera planes straight from direct ByteBuffers,
//!   without copies through Java arrays: scope overlay, QR scanning, time-lapse stabilisation and
//!   plane copies, and the Night/HDR merge. Long-lived state (QR reader, stabiliser, merger) lives
//!   behind an opaque handle that Kotlin frees.
//!
//! No call may bring the app down: panics are caught and turned into "nothing found" results
//! (this needs `panic = "unwind"`, Cargo's default, which the release profile keeps), sizes and
//! strides from Kotlin are checked against the buffers before anything is read or allocated, and
//! no JNI function is called again once one has left a Java exception pending.

use jni::objects::{JByteArray, JByteBuffer, JClass, JIntArray, JString};
use jni::sys::{jboolean, jdouble, jfloat, jint, jlong, jstring, JNI_FALSE, JNI_TRUE};
use jni::JNIEnv;
use omnicam_core::{device, lapse, merge, ops, qr, scope};
use std::panic::{catch_unwind, AssertUnwindSafe};

fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

/// Address and capacity of a direct ByteBuffer (camera planes and encoder inputs are direct;
/// a heap buffer gives None).
fn direct(env: &JNIEnv, buf: &JByteBuffer) -> Option<(*mut u8, usize)> {
    if buf.is_null() {
        return None;
    }
    let ptr = env.get_direct_buffer_address(buf).ok()?;
    let len = env.get_direct_buffer_capacity(buf).ok()?;
    if ptr.is_null() || len == 0 || len > isize::MAX as usize {
        return None;
    }
    Some((ptr, len))
}

/// Read-only view of a direct ByteBuffer, for camera planes (U and V may share memory, which is
/// fine for shared views). Borrowed from the local reference, so it cannot outlive the call.
fn buffer_ref<'a>(env: &JNIEnv, buf: &'a JByteBuffer) -> Option<&'a [u8]> {
    let (ptr, len) = direct(env, buf)?;
    // SAFETY: the buffer's memory stays alive while Kotlin holds the ByteBuffer, i.e. for this
    // call; it is only read here.
    Some(unsafe { std::slice::from_raw_parts(ptr, len) })
}

/// A source and a destination ByteBuffer for a copy, or None when either is unusable or their
/// memory overlaps (a mutable view next to a shared one of the same bytes is not allowed). The
/// lifetime only ties the views to the call's local references; the bytes belong to Java.
#[allow(clippy::mut_from_ref)]
fn src_dst<'a>(
    env: &JNIEnv,
    src: &'a JByteBuffer,
    dst: &'a JByteBuffer,
) -> Option<(&'a [u8], &'a mut [u8])> {
    let (sp, sl) = direct(env, src)?;
    let (dp, dl) = direct(env, dst)?;
    let (s0, d0) = (sp as usize, dp as usize);
    if s0 < d0.saturating_add(dl) && d0 < s0.saturating_add(sl) {
        return None;
    }
    // SAFETY: both stay alive for this call (Kotlin holds them) and do not overlap; Kotlin does not
    // touch the encoder's input buffer while this call writes it.
    Some(unsafe {
        (
            std::slice::from_raw_parts(sp, sl),
            std::slice::from_raw_parts_mut(dp, dl),
        )
    })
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
    if env.exception_check().unwrap_or(true) {
        return std::ptr::null_mut(); // e.g. out of memory reading the strings: Kotlin sees it
    }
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
    // Array sizes first, so no write below can raise an exception
    let hist_len = if hist.is_null() {
        0
    } else {
        env.get_array_length(&hist).unwrap_or(0).max(0) as usize
    };
    let overlay_len = if overlay.is_null() {
        None
    } else {
        Some(env.get_array_length(&overlay).unwrap_or(0).max(0) as usize)
    };
    let result = guard(None, || {
        let mut h = vec![0i32; scope::BINS];
        // Never larger than the plane's overlay nor than Kotlin's array
        let mut px = overlay_len.map(|len| {
            let f = luma.fitted();
            let (ow, oh) = scope::overlay_size(f.width, f.height, rotation);
            vec![0u32; len.min(ow.saturating_mul(oh))]
        });
        let any = scope::analyze(
            &luma,
            rotation,
            flags & 1 != 0,
            flags & 2 != 0,
            flags & 4 != 0,
            &mut h,
            px.as_deref_mut(),
        );
        Some((h, px, any))
    });
    let Some((h, px, any)) = result else {
        return JNI_FALSE;
    };
    let n = hist_len.min(h.len());
    if n > 0 && env.set_int_array_region(&hist, 0, &h[..n]).is_err() {
        return JNI_FALSE; // an exception is pending: no more JNI calls
    }
    if let Some(px) = px.filter(|p| !p.is_empty()) {
        // SAFETY: u32 and i32 have the same size and alignment; ARGB goes over as its bit pattern
        let as_i32 = unsafe { std::slice::from_raw_parts(px.as_ptr() as *const i32, px.len()) };
        if env.set_int_array_region(&overlay, 0, as_i32).is_err() {
            return JNI_FALSE;
        }
    }
    b(any)
}

/// Time-lapse rhythm for one camera frame (see `lapse::due`): no JSON, it runs for every frame.
/// Returns the new reference time when the frame is kept, or -1 when it is skipped.
#[no_mangle]
pub extern "system" fn Java_app_omnicam_core_Native_lapseDue<'l>(
    _env: JNIEnv<'l>,
    _c: JClass<'l>,
    now_ms: jlong,
    last_ms: jlong,
    interval_ms: jlong,
) -> jlong {
    guard(now_ms, || match lapse::due(now_ms, last_ms, interval_ms) {
        (true, last) => last,
        (false, _) => -1,
    })
}

/// One gyroscope sample for the tap-to-focus hold (see `device::scene_step`): no JSON, it runs for
/// every sensor event. Returns the turning so far, or infinity once the phone faces a new scene.
#[no_mangle]
pub extern "system" fn Java_app_omnicam_core_Native_sceneStep<'l>(
    _env: JNIEnv<'l>,
    _c: JClass<'l>,
    turned: jdouble,
    dt_ns: jlong,
    x: jfloat,
    y: jfloat,
    z: jfloat,
) -> jdouble {
    guard(0.0, || {
        device::scene_step(turned, dt_ns as f64 / 1e9, x, y, z)
    })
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
        let owned = unsafe { Box::from_raw(handle as *mut (qr::Scanner, Vec<u8>)) };
        guard((), move || drop(owned));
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
    // SAFETY: handle from qrNew, not yet freed, used from one analysis thread
    let (scanner, packed) = unsafe { &mut *(handle as *mut (qr::Scanner, Vec<u8>)) };
    let (w, h) = (width.max(0) as usize, height.max(0) as usize);
    let found = guard(None, || {
        if !qr::pack_luma(data, w, h, row_stride.max(1) as usize, packed) {
            return None;
        }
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
        let owned = unsafe { Box::from_raw(handle as *mut lapse::Stabiliser) };
        guard((), move || drop(owned));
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
    // SAFETY: handle from lapseNew, not yet freed, used from the time-lapse executor only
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
    let Some((s, d)) = src_dst(&env, &src, &dst) else {
        return;
    };
    let lut = if handle != 0 && use_lut != JNI_FALSE {
        // SAFETY: handle from lapseNew, not yet freed, used from the time-lapse executor only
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
        let owned = unsafe { Box::from_raw(handle as *mut merge::Merger) };
        guard((), move || drop(owned));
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
    // SAFETY: handle from mergeNew, not yet freed, used from one thread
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
    // SAFETY: handle from mergeNew, not yet freed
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
    // SAFETY: handle from mergeNew, not yet freed, used from one thread
    let m = unsafe { &*(handle as *const merge::Merger) };
    let look = merge::Look {
        ev_shift,
        night: night != JNI_FALSE,
    };
    // Empty when no frame was merged or memory ran out: no picture rather than a grey one
    let nv21 = guard(Vec::new(), || m.finish(look));
    if nv21.is_empty() {
        return JNI_FALSE;
    }
    let Ok(len) = env.get_array_length(&out) else {
        return JNI_FALSE;
    };
    if (len.max(0) as usize) < nv21.len() {
        return JNI_FALSE;
    }
    // SAFETY: u8 and i8 have the same layout
    let as_i8 = unsafe { std::slice::from_raw_parts(nv21.as_ptr() as *const i8, nv21.len()) };
    b(env.set_byte_array_region(&out, 0, as_i8).is_ok())
}

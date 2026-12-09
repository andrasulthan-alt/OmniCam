// SPDX-License-Identifier: GPL-3.0-or-later
// OmniCam — kamera Android gabungan. Kode asli; lihat NOTICE.

package app.omnicam.camera

import android.Manifest
import android.app.Application
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.content.pm.PackageManager
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraMetadata
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.CaptureResult
import android.hardware.camera2.TotalCaptureResult
import android.media.MediaActionSound
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Range
import android.util.Size
import android.view.OrientationEventListener
import android.view.Surface
import androidx.camera.camera2.interop.Camera2CameraControl
import androidx.camera.camera2.interop.Camera2CameraInfo
import androidx.camera.camera2.interop.Camera2Interop
import androidx.camera.camera2.interop.CaptureRequestOptions
import androidx.camera.camera2.interop.ExperimentalCamera2Interop
import androidx.camera.core.Camera
import androidx.camera.core.CameraFilter
import androidx.camera.core.CameraSelector
import androidx.camera.core.CameraState
import androidx.camera.core.DynamicRange
import androidx.camera.core.FocusMeteringAction
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageCapture
import androidx.camera.core.ImageCaptureException
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.core.UseCase
import androidx.camera.core.ZoomState
import androidx.camera.core.resolutionselector.AspectRatioStrategy
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.video.FallbackStrategy
import androidx.camera.video.HighSpeedVideoSessionConfig
import androidx.camera.video.Quality
import androidx.camera.video.QualitySelector
import androidx.camera.video.Recorder
import androidx.camera.video.Recording
import androidx.camera.video.VideoCapture
import androidx.camera.video.VideoRecordEvent
import androidx.camera.view.PreviewView
import androidx.core.content.ContextCompat
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LiveData
import androidx.lifecycle.Observer
import app.omnicam.core.Core
import app.omnicam.model.CamUi
import app.omnicam.model.FocusRing
import app.omnicam.model.LensOption
import app.omnicam.model.ManualRanges
import app.omnicam.model.Mode
import app.omnicam.model.PhotoFormat
import app.omnicam.model.QrHit
import app.omnicam.model.Readout
import app.omnicam.model.ScopeSettings
import app.omnicam.model.SlowMoUi
import app.omnicam.model.qualityName
import app.omnicam.model.qualityOf
import app.omnicam.storage.MediaOutput
import app.omnicam.storage.Prefs
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull
import java.io.ByteArrayOutputStream
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import kotlin.coroutines.resume
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt


/** Largest default photo size, matching stock apps' binned 12 MP output (16:9 / 4:3 / 12.5 MP variants fit). */
private const val STOCK_PHOTO_MAX_PIXELS = 16_800_000L

/** Tap-to-focus: longest hold, and how far the phone must turn (radians, ~17°) to count as a new scene. */
private const val TAP_HOLD_MAX_S = 60L
private const val SCENE_TURN_RAD = 0.3
private const val GYRO_NOISE_RAD_S = 0.05

/** Slow motion: gap after CameraX releases the camera, and the delay before an automatic retry. */
private const val HS_OPEN_GAP_MS = 600L
private const val HS_RETRY_DELAY_MS = 900L

/**
 * Satu-satunya pemilik sesi kamera.
 *
 * Arsitektur: CameraX (stabil, kompatibel banyak perangkat) + Camera2Interop untuk kontrol
 * manual (ISO/rana/fokus/WB). Binding dibuat per-mode seperti GrapheneOS Camera:
 *  FOTO/PRO : Preview + ImageCapture (+ ImageAnalysis di PRO)
 *  VIDEO    : Preview + VideoCapture
 *  QR       : Preview + ImageAnalysis
 *  NIGHT    : Preview + ImageAnalysis (full-size frames for the multi-frame merge)
 * Decisions and pixel work are done by the Rust core (app.omnicam.core / rust/).
 */
@OptIn(ExperimentalCamera2Interop::class)
class CameraEngine(private val app: Application, private val prefs: Prefs) {

    val ui = MutableStateFlow(CamUi())
    val readout = MutableStateFlow(Readout())
    val scopeFrame = MutableStateFlow<ScopeFrame?>(null)
    /** True for the brief moment the screen should show full white as a substitute flash. */
    val screenFlashActive = MutableStateFlow(false)

    private val mainExec = ContextCompat.getMainExecutor(app)
    private val mainHandler = Handler(Looper.getMainLooper())
    private val io: ExecutorService = Executors.newSingleThreadExecutor()
    private val analysisExec: ExecutorService = Executors.newSingleThreadExecutor()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)

    // Camera2 slow-motion fallback (CameraX lacks high-speed profiles on some ROMs)
    private val hs by lazy { HighSpeedRecorder(app) }
    private var hsCaps: HighSpeedCaps? = null
    private var hsSurface: android.view.Surface? = null
    private var hsSurfaceSize: Size? = null
    private var hsTicker: kotlinx.coroutines.Job? = null
    private var hsWatchdog: kotlinx.coroutines.Job? = null
    // Samsung and some other vendors officially do not support high-speed capture for third-party
    // apps, and results differ per model, region and firmware. OmniCam tries, retries once, falls
    // back to a lower frame rate, and otherwise remembers that SLO-MO does not work on that phone.
    private var cameraXReleasedAt = 0L
    private var hsOpenRetried = false
    private var hsStartRetried = false
    private var hsTransientFails = 0

    // Automatic (iPhone-style) time-lapse
    private val lapse by lazy { TimelapseRecorder(app) }
    private var lapseTicker: kotlinx.coroutines.Job? = null
    private var lifecycleObserver: androidx.lifecycle.LifecycleEventObserver? = null

    /**
     * Per-device quirks learned at runtime. A camera whose high-speed mode delivers no frames is
     * remembered so the SLO-MO tab is hidden next time; the flag is keyed by app version so every
     * update retries once.
     */
    private val quirks by lazy { app.getSharedPreferences("omnicam_quirks", android.content.Context.MODE_PRIVATE) }
    private val appVersion by lazy {
        runCatching { app.packageManager.getPackageInfo(app.packageName, 0).longVersionCode }.getOrDefault(0L)
    }
    private fun slowMoBrokenKey(cameraId: String) = "slowmo_broken_${cameraId}_v$appVersion"
    private fun slowMoCompatKey(cameraId: String) = "slowmo_compat_${cameraId}_v$appVersion"

    private val soundLazy = lazy {
        MediaActionSound().also {
            it.load(MediaActionSound.SHUTTER_CLICK)
            it.load(MediaActionSound.START_VIDEO_RECORDING)
            it.load(MediaActionSound.STOP_VIDEO_RECORDING)
        }
    }
    private val sound by soundLazy
    @Volatile private var released = false

    /** Plays a camera sound; never after [release] (MediaActionSound then throws and crashes the app). */
    private fun play(id: Int) {
        if (released || !prefs.settings.value.shutterSound) return
        runCatching { sound.play(id) }
    }

    private var started = false
    private var provider: ProcessCameraProvider? = null
    private var owner: LifecycleOwner? = null
    private var previewView: PreviewView? = null
    private var camera: Camera? = null
    private var imageCapture: ImageCapture? = null
    private var videoCapture: VideoCapture<Recorder>? = null
    private var recording: Recording? = null
    private var captureJob: Job? = null
    private var zoomLive: LiveData<ZoomState>? = null
    private var zoomObserver: Observer<ZoomState>? = null
    private var rotation = Surface.ROTATION_0
    private var activeFormat = PhotoFormat.JPEG
    private var lapseAnalysis: ImageAnalysis? = null
    /** NIGHT: full-size frames for the multi-frame merge (rust/core/src/merge.rs). */
    private var nightAnalysis: ImageAnalysis? = null
    private val night = NightCapture { p -> ui.update { it.copy(nightProgress = p) } }
    /** Use cases this engine bound. A second OmniCam window (a photo request from another app) can unbind them. */
    private var boundCases: List<UseCase> = emptyList()
    /** RAW / RAW+JPEG chosen in PRO; PHOTO cannot save RAW, so visiting PHOTO must not forget it. */
    private var proFormat = PhotoFormat.JPEG
    /** A settings change skipped while recording; applied once the recording has ended. */
    private var rebindPending = false
    private var rebindQueued = false
    private var openQueued = false
    /** The last settings that the camera accepted, restored when a new combination is rejected. */
    private var lastGood: CamUi? = null

    private val scopeAnalyzer = ScopeAnalyzer { scopeFrame.value = it }
    @Volatile private var lastQrText: String? = null
    @Volatile private var lastQrTime = 0L
    private val qrAnalyzer = QrAnalyzer { text, fmt -> onQr(text, fmt) }

    private val orientation = object : OrientationEventListener(app) {
        override fun onOrientationChanged(o: Int) {
            if (o == OrientationEventListener.ORIENTATION_UNKNOWN) return
            // Switches only once clearly past the diagonal (45° + 20°), so a slightly tilted phone does
            // not flip photos between portrait and landscape (decided in the Rust core, orient.rs)
            val r = Core.rotationFor(o, rotation) ?: return
            if (r != rotation) {
                rotation = r
                imageCapture?.targetRotation = r
                videoCapture?.targetRotation = r
                // The recorder locks the rotation at its first frame, so only update it between clips
                if (!lapse.isRecording) lapseAnalysis?.targetRotation = r
                if (captureJob?.isActive != true) nightAnalysis?.targetRotation = r
            }
        }
    }

    /** Membaca ISO/rana/fokus otomatis dari setiap ±250ms untuk HUD dan nilai awal mode manual. */
    private val captureCb = object : CameraCaptureSession.CaptureCallback() {
        private var last = 0L
        override fun onCaptureCompleted(
            session: CameraCaptureSession,
            request: CaptureRequest,
            result: TotalCaptureResult,
        ) {
            val now = SystemClock.elapsedRealtime()
            if (now - last < 250) return
            last = now
            readout.value = Readout(
                iso = result.get(CaptureResult.SENSOR_SENSITIVITY) ?: 0,
                expNs = result.get(CaptureResult.SENSOR_EXPOSURE_TIME) ?: 0L,
                focusDiopter = result.get(CaptureResult.LENS_FOCUS_DISTANCE) ?: 0f,
                aperture = result.get(CaptureResult.LENS_APERTURE) ?: 0f,
            )
        }
    }

    // ───────────────────────── lifecycle ─────────────────────────

    fun start() {
        if (started) return
        started = true
        val f = ProcessCameraProvider.getInstance(app)
        f.addListener({
            val p = try {
                f.get()
            } catch (e: Exception) {
                toast("Camera unavailable: ${e.message}")
                return@addListener
            }
            provider = p
            if (released) return@addListener   // the screen was closed before the camera was ready
            // Vendor extensions (HDR/Night/Portrait) were removed in 0.4.3: on tested Samsung phones they froze
            // the camera even with the phone's own settings. PHOTO uses the phone's normal processing.
            ui.update { it.copy(ready = true, lenses = buildLenses(p)) }
            rebind()
            loadLatestThumb()
            runCatching { io.execute { runCatching { MediaOutput.deleteStalePending(app) } } }
            watchThermal()
            scope.launch {
                prefs.settings.map { it.geotag }.distinctUntilChanged().collect { on ->
                    if (on) startLocation() else { stopLocation(); freshLoc = null }
                }
            }
            scope.launch {
                prefs.settings.map { it.fullResolution to it.qualityFirst }.distinctUntilChanged().drop(1).collect {
                    // Photo-only settings: never cut a slow-motion or video take; other modes pick them up on their next bind
                    if (ui.value.mode == Mode.PHOTO || ui.value.mode == Mode.PRO) rebind()
                }
            }
        }, mainExec)
    }

    /** The thumbnail shows OmniCam's newest photo or video right away, not only after the first shot. */
    private fun loadLatestThumb() = refreshThumb()

    /**
     * Reloads the newest saved item, e.g. after returning from the gallery where it may have been deleted
     * (GrapheneOS reloads it on every resume). lastUri is left alone: it signals a new capture.
     */
    private fun refreshThumb() {
        if (released) return
        runCatching {
            io.execute {
                val uri = runCatching { MediaOutput.latestOwn(app) }.getOrNull()
                // A newer capture shown in the thumbnail stays, unless it was deleted in the gallery meanwhile
                val last = ui.value.lastUri
                val lastGone = last != null && runCatching {
                    app.contentResolver.query(last, arrayOf(android.provider.BaseColumns._ID), null, null, null)
                        ?.use { c -> c.count == 0 } ?: true
                }.getOrDefault(false)
                ui.update { it.copy(thumbUri = uri, lastUri = if (lastGone && it.lastUri == last) null else it.lastUri) }
            }
        }
    }

    private var thermalListener: android.os.PowerManager.OnThermalStatusChangedListener? = null

    /**
     * A phone that is too hot shuts the camera down by itself. Stop recordings cleanly first so the
     * file is saved (Aperture watches the thermal status the same way).
     */
    private fun watchThermal() {
        val pm = app.getSystemService(android.os.PowerManager::class.java) ?: return
        var last = -1   // the first call only reports the current status: warn only when it rises
        val l = android.os.PowerManager.OnThermalStatusChangedListener { status ->
            val rose = last >= 0 && status > last
            last = status
            if (released || !rose) return@OnThermalStatusChangedListener
            if (status >= android.os.PowerManager.THERMAL_STATUS_SEVERE) {
                val wasRecording = recording != null || lapse.isRecording || hs.isRecording
                recording?.stop()
                if (lapse.isRecording) stopTimelapse()
                if (hs.isRecording && !ui.value.busy) toggleHighSpeedRecording()
                if (wasRecording) toast("The phone is too hot. Recording stopped and saved.")
            } else if (status == android.os.PowerManager.THERMAL_STATUS_MODERATE) {
                toast("The phone is getting hot. Long 4K or slow-motion recordings may stop.")
            }
        }
        runCatching { pm.addThermalStatusListener(mainExec, l); thermalListener = l }
    }

    /** True for a one-off request from another app: no location, single shot. */
    var external = false
        private set

    @Volatile private var freshLoc: android.location.Location? = null
    private var locListener: androidx.core.location.LocationListenerCompat? = null

    /** Live location while the camera is on screen and geotagging is on (GrapheneOS and Aperture do the same). */
    @android.annotation.SuppressLint("MissingPermission")
    fun startLocation() {
        if (!prefs.settings.value.geotag || locListener != null || external) return
        val fine = ContextCompat.checkSelfPermission(app, Manifest.permission.ACCESS_FINE_LOCATION) == PackageManager.PERMISSION_GRANTED
        val coarse = ContextCompat.checkSelfPermission(app, Manifest.permission.ACCESS_COARSE_LOCATION) == PackageManager.PERMISSION_GRANTED
        if (!fine && !coarse) return
        val lm = app.getSystemService(android.location.LocationManager::class.java) ?: return
        val provider = when {
            android.os.Build.VERSION.SDK_INT >= 31 && lm.hasProvider(android.location.LocationManager.FUSED_PROVIDER) ->
                android.location.LocationManager.FUSED_PROVIDER
            fine && lm.isProviderEnabled(android.location.LocationManager.GPS_PROVIDER) -> android.location.LocationManager.GPS_PROVIDER
            else -> android.location.LocationManager.NETWORK_PROVIDER
        }
        val l = androidx.core.location.LocationListenerCompat { freshLoc = it }
        runCatching {
            androidx.core.location.LocationManagerCompat.requestLocationUpdates(
                lm, provider,
                androidx.core.location.LocationRequestCompat.Builder(5_000)
                    .setQuality(androidx.core.location.LocationRequestCompat.QUALITY_BALANCED_POWER_ACCURACY).build(),
                l, Looper.getMainLooper(),
            )
            locListener = l
        }
    }

    fun stopLocation() {
        val l = locListener ?: return
        locListener = null
        val lm = app.getSystemService(android.location.LocationManager::class.java) ?: return
        runCatching { androidx.core.location.LocationManagerCompat.removeUpdates(lm, l) }
    }

    /** The newest known position, if it is less than 15 minutes old. */
    private fun currentLocation(): android.location.Location? =
        listOfNotNull(freshLoc, MediaOutput.lastLocation(app)).maxByOrNull { it.elapsedRealtimeNanos }
            ?.takeIf { SystemClock.elapsedRealtimeNanos() - it.elapsedRealtimeNanos < 15 * 60 * 1_000_000_000L }

    /** Another app asked for one photo or one video: plain single shot, no timer or burst left over. */
    fun prepareExternal(m: Mode) {
        setExternal(true)
        ui.update { it.copy(burst = 1, timer = 0) }
        setMode(m)
    }

    fun setExternal(on: Boolean) {
        if (external == on) return
        external = on
        if (on) stopLocation() else startLocation()
    }

    fun attach(o: LifecycleOwner, v: PreviewView) {
        owner = o
        previewView = v
        orientation.enable()
        // A time-lapse must be finished properly when the app goes to the background
        lifecycleObserver?.let { runCatching { o.lifecycle.removeObserver(it) } }
        boundCases = emptyList()   // bound to the previous screen, which is gone; the rebind below binds again
        lifecycleObserver = androidx.lifecycle.LifecycleEventObserver { _, e ->
            when (e) {
                androidx.lifecycle.Lifecycle.Event.ON_START -> {
                    orientation.enable()
                    startLocation()
                    refreshThumb()
                    // A photo/video request from another app runs a second OmniCam window that takes the
                    // camera over; when it closes, our use cases are gone: bind again (GrapheneOS rebinds on resume)
                    val p = provider
                    val c2SlowMo = ui.value.mode == Mode.SLOWMO && ui.value.slowMo.camera2
                    if (p != null && ui.value.ready && !c2SlowMo && boundCases.isNotEmpty() &&
                        boundCases.none { runCatching { p.isBound(it) }.getOrDefault(true) }
                    ) rebind()
                    else if (ui.value.mode == Mode.QR && camera != null) startQrFocusLoop()
                }
                androidx.lifecycle.Lifecycle.Event.ON_STOP -> {
                    // The camera is closed in the background: finish recordings properly (instead of the
                    // closing camera cutting them), drop a countdown or the rest of a burst, and stop the
                    // sensors (tap hold, orientation, location) that only matter on screen
                    recording?.stop()
                    if (lapse.isRecording) stopTimelapse()
                    // NIGHT: stop a burst still collecting frames; one already merging is finished and saved
                    if (ui.value.countdown > 0 || burstRunning || (ui.value.mode == Mode.NIGHT && ui.value.nightProgress < 1f)) {
                        if (captureJob?.isActive == true) cancelCapture()
                    }
                    releaseTapMetering(force = true)
                    orientation.disable()
                    stopLocation()
                    qrFocusJob?.cancel()
                }
                else -> {}
            }
        }.also { o.lifecycle.addObserver(it) }
        if (ui.value.ready) rebind()
    }

    fun detach() {
        orientation.disable()
        releaseTapMetering(force = true)
        // The old screen is gone: never bind to its destroyed lifecycle or view
        lifecycleObserver?.let { l -> runCatching { owner?.lifecycle?.removeObserver(l) } }
        lifecycleObserver = null
        owner = null
        previewView = null
    }

    fun release() {
        released = true
        orientation.disable()
        stopSceneWatch()
        recording?.stop()
        zoomObserver?.let { zoomLive?.removeObserver(it) }
        stateObserver?.let { stateLive?.removeObserver(it) }
        // Through closeHighSpeed(): late callbacks of a take in progress are then ignored
        if (hs.isActive) runCatching { closeHighSpeed() }
        scope.cancel()
        io.shutdown()
        runCatching { analysisExec.execute { qrAnalyzer.release() } }
        analysisExec.shutdown()
        runCatching { lapse.release() }
        runCatching { night.release() }
        // Only our own use cases: another OmniCam window may be using the camera right now
        runCatching { provider?.unbind(*boundCases.toTypedArray()) }
        cameraReturn?.let { cb ->
            runCatching { app.getSystemService(android.hardware.camera2.CameraManager::class.java).unregisterAvailabilityCallback(cb) }
        }
        thermalListener?.let { l -> runCatching { app.getSystemService(android.os.PowerManager::class.java).removeThermalStatusListener(l) } }
        stopLocation()
        if (soundLazy.isInitialized()) runCatching { sound.release() }
    }

    // ───────────────────────── enumerasi ─────────────────────────

    private fun buildLenses(p: ProcessCameraProvider): List<LensOption> =
        p.availableCameraInfos.mapNotNull { info ->
            runCatching {
                val c = Camera2CameraInfo.from(info)
                val caps = c.getCameraCharacteristic(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES) ?: IntArray(0)
                // Depth-only auxiliary sensors (ToF, etc.) lack BACKWARD_COMPATIBLE and cannot do normal
                // photo/video; some devices expose them as extra camera IDs, so they must be filtered out
                // here rather than assumed to already be excluded.
                if (!caps.contains(CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_BACKWARD_COMPATIBLE)) return@mapNotNull null
                val facing = c.getCameraCharacteristic(CameraCharacteristics.LENS_FACING)
                val fl = c.getCameraCharacteristic(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS)
                    ?.firstOrNull()
                val sensor = c.getCameraCharacteristic(CameraCharacteristics.SENSOR_INFO_PHYSICAL_SIZE)
                val eq = if (fl != null && sensor != null) {
                    fl * 43.27f / hypot(sensor.width, sensor.height)
                } else 0f
                LensOption(c.cameraId, facing == CameraMetadata.LENS_FACING_FRONT, eq)
            }.getOrNull()
        }

    private fun baseSelector(s: CamUi): CameraSelector {
        // QR always uses the main rear camera unless flipped to the front (GrapheneOS does the same)
        if (s.mode == Mode.QR && !s.front) return CameraSelector.DEFAULT_BACK_CAMERA
        val id = s.lensId
        return if (id != null) {
            CameraSelector.Builder()
                .addCameraFilter(CameraFilter { infos ->
                    infos.filter { runCatching { Camera2CameraInfo.from(it).cameraId == id }.getOrDefault(false) }
                })
                .build()
        } else if (s.front) CameraSelector.DEFAULT_FRONT_CAMERA else CameraSelector.DEFAULT_BACK_CAMERA
    }

    private fun selectorKey(s: CamUi) = "${s.front}|${s.lensId}"

    // ───────────────────────── binding ─────────────────────────

    fun rebind() {
        if (recording != null || lapse.isRecording || hs.isRecording) { rebindPending = true; return }
        // A photo being saved would be lost by rebinding now: rebind as soon as it is saved
        if (captureJob?.isActive == true && ui.value.countdown == 0) { rebindPending = true; return }
        rebindPending = false
        // Leaving (or re-configuring) Camera2 slow motion: CameraX may only open the camera once
        // OmniCam's own high-speed session has fully released it. Opening earlier leaves some phones
        // (e.g. Huawei) with a black viewfinder.
        if (hs.isActive) {
            closeHighSpeed()
            // Several quick changes must open the camera once, not once per change
            if (!rebindQueued) { rebindQueued = true; hs.whenClosed { rebindQueued = false; rebind() } }
            return
        }
        val p = provider ?: return
        val o = owner ?: return
        val v = previewView ?: return
        if (tryBind(p, o, v, withAnalysis = true) || tryBind(p, o, v, withAnalysis = false)) return
        // Some devices reject stabilized configurations; retry once without stabilization.
        if (ui.value.mode == Mode.VIDEO && ui.value.video.stab && ui.value.video.stabOk) {
            ui.update { it.copy(video = it.video.copy(stab = false)) }
            if (tryBind(p, o, v, withAnalysis = false)) { toast("Stabilization is not supported with these settings"); return }
            ui.update { it.copy(video = it.video.copy(stab = true)) }   // stabilization was not the cause
        }
        // The camera rejected this combination (e.g. HDR with 60 fps): go back to the last settings that
        // worked instead of leaving a black viewfinder with the rejected option still selected.
        val good = lastGood ?: return
        val cur = ui.value
        // The mic switch does not rebind, so the saved settings may hold an old mic value: keep the current one
        val goodVideo = good.video.copy(mic = cur.video.mic)
        if (good.mode == cur.mode && good.front == cur.front && good.lensId == cur.lensId &&
            (goodVideo != cur.video || good.format != cur.format || good.slowMo != cur.slowMo)
        ) {
            if (cur.mode == Mode.PRO) proFormat = good.format
            ui.update { it.copy(video = good.video.copy(mic = it.video.mic), format = good.format, slowMo = good.slowMo) }
            if (tryBind(p, o, v, withAnalysis = true) || tryBind(p, o, v, withAnalysis = false)) {
                toast("Not supported on this camera with these settings")
            }
        }
    }

    /** Applies a settings change that had to wait for the end of a recording. */
    private fun rebindIfPending() { if (rebindPending) rebind() }

    private fun tryBind(p: ProcessCameraProvider, o: LifecycleOwner, v: PreviewView, withAnalysis: Boolean): Boolean {
        val s = ui.value
        var unbound = false
        try {
            val base = baseSelector(s)
            val selector = base
            val info = p.getCameraInfo(selector)

            // Any previous Camera2 slow-motion session must release the camera before CameraX binds again
            closeHighSpeed()
            // Slow motion: OmniCam's own Camera2 high-speed recorder is preferred on every device. It closes
            // the camera cleanly when leaving SLO-MO. CameraX's HighSpeedVideoSessionConfig is only a
            // fallback: on a Huawei P50 Pro, binding it left the viewfinder black in every other mode
            // afterwards (and SLO-MO then reported "not supported") until the app was restarted.
            val c2Id = runCatching { Camera2CameraInfo.from(info).cameraId }.getOrNull()
            val slowMoBroken = c2Id != null && quirks.getBoolean(slowMoBrokenKey(c2Id), false)
            val c2Caps = if (c2Id != null && !slowMoBroken) {
                HighSpeedRecorder.query(app.getSystemService(android.hardware.camera2.CameraManager::class.java), c2Id)
            } else null
            // A camera already known to fail high speed is not retried through CameraX either
            val cameraXSlowMo = c2Caps == null && !slowMoBroken &&
                runCatching { Recorder.getHighSpeedVideoCapabilities(info) != null }.getOrDefault(false)
            val slowMoOk = c2Caps != null || cameraXSlowMo
            if (s.mode == Mode.SLOWMO) {
                if (c2Caps != null) { enterCamera2SlowMo(p, c2Caps); return true }
                if (cameraXSlowMo && runCatching { bindSlowMo(p, o, v, selector, info) }.getOrDefault(false)) return true
                toast("Slow motion is not supported by this camera")
                ui.update { it.copy(mode = Mode.VIDEO, slowMoOk = false) }
                return tryBind(p, o, v, withAnalysis)
            }

            val ratio = if (s.mode == Mode.VIDEO || s.mode == Mode.TIMELAPSE) {
                AspectRatioStrategy.RATIO_16_9_FALLBACK_AUTO_STRATEGY
            } else AspectRatioStrategy.RATIO_4_3_FALLBACK_AUTO_STRATEGY

            // Video stabilization (on by default, like stock camera apps). Preferred: preview stabilization, which stabilizes the
            // viewfinder and the recording with the same crop. Fallback: video-only EIS.
            val videoCaps = if (s.mode == Mode.VIDEO) Recorder.getVideoCapabilities(info) else null
            val previewStabOk = s.mode == Mode.VIDEO &&
                runCatching { Preview.getPreviewCapabilities(info).isStabilizationSupported }.getOrDefault(false)
            val videoStabOk = videoCaps?.isStabilizationSupported == true
            // Stabilization is outside the guaranteed stream combinations at 4K (GrapheneOS CamConfig):
            // requesting it there kills the preview or silently lowers the quality. Same for 60 fps.
            val q0 = videoCaps?.let { c ->
                val hdr0 = s.video.hdr && DynamicRange.HLG_10_BIT in c.supportedDynamicRanges
                val qs = c.getSupportedQualities(if (hdr0) DynamicRange.HLG_10_BIT else DynamicRange.SDR)
                s.video.quality?.takeIf { it in qs } ?: qs.firstOrNull()
            }
            val fps0 = if (s.video.fps == 60 && info.supportedFrameRateRanges.any { it.upper >= 60 }) 60 else 30
            val stabSafe = s.mode == Mode.VIDEO && Core.stabilizationSafe(qualityName(q0), fps0)
            val usePreviewStab = s.video.stab && previewStabOk && stabSafe
            val useVideoStab = s.video.stab && !previewStabOk && videoStabOk && stabSafe

            val previewBuilder = Preview.Builder()
                .setResolutionSelector(ResolutionSelector.Builder().setAspectRatioStrategy(ratio).build())
            Camera2Interop.Extender(previewBuilder).setSessionCaptureCallback(captureCb)
            if (s.mode == Mode.NIGHT) nightFpsRange(info)?.let {
                // Longer exposures per frame in the dark: let auto-exposure drop the frame rate
                Camera2Interop.Extender(previewBuilder).setCaptureRequestOption(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, it)
            }
            if (usePreviewStab) previewBuilder.setPreviewStabilizationEnabled(true)
            else if (s.mode != Mode.VIDEO) previewBuilder.setPreviewStabilizationEnabled(false)   // full photo field of view

            val preview = previewBuilder.build().also { it.setSurfaceProvider(v.surfaceProvider) }

            val cases = mutableListOf<UseCase>(preview)
            imageCapture = null
            videoCapture = null
            lapseAnalysis = null
            nightAnalysis = null
            var newFormats = ui.value.formats
            var newFormat = s.format
            var newVideo = s.video

            when (s.mode) {
                Mode.PHOTO, Mode.PRO -> {
                    val supported = ImageCapture.getImageCaptureCapabilities(info).supportedOutputFormats
                    val allowed = PhotoFormat.entries.filter { f ->
                        f.outputFormat in supported && (s.mode == Mode.PRO || !f.hasRaw)
                    }.ifEmpty { listOf(PhotoFormat.JPEG) }
                    newFormats = allowed
                    val want = if (s.mode == Mode.PRO) proFormat else s.format
                    newFormat = if (want in allowed) want else PhotoFormat.JPEG
                    activeFormat = newFormat

                    // Stock camera apps save ~12 MP by default even on 48/50/108 MP sensors: those sensors
                    // combine 4 or 9 pixels into one (binning), which gives far less noise and better
                    // dynamic range than the full-size readout. OmniCam does the same unless the user
                    // turns on "Full sensor resolution" in Settings.
                    val fullRes = prefs.settings.value.fullResolution
                    val highRes = ResolutionSelector.Builder()
                        .setAspectRatioStrategy(ratio)
                        .setResolutionStrategy(ResolutionStrategy.HIGHEST_AVAILABLE_STRATEGY)
                        .apply {
                            // The sensor's full size (e.g. 12000×9000 on 108 MP sensors) is only listed among
                            // the high-resolution sizes, which CameraX skips unless asked to allow them.
                            if (fullRes) setAllowedResolutionMode(ResolutionSelector.PREFER_HIGHER_RESOLUTION_OVER_CAPTURE_RATE)
                            else setResolutionFilter { sizes, _ ->
                                sizes.filter { it.width.toLong() * it.height <= STOCK_PHOTO_MAX_PIXELS }.ifEmpty { sizes }
                            }
                        }
                        .build()
                    val ic = ImageCapture.Builder()
                        .setCaptureMode(
                            if (prefs.settings.value.qualityFirst) ImageCapture.CAPTURE_MODE_MAXIMIZE_QUALITY
                            else ImageCapture.CAPTURE_MODE_MINIMIZE_LATENCY
                        )
                        .setOutputFormat(newFormat.outputFormat)
                        .setResolutionSelector(highRes)
                        .setFlashMode(s.flash)
                        .setTargetRotation(rotation)
                        .build()
                    imageCapture = ic
                    cases += ic
                    if (s.mode == Mode.PRO && withAnalysis) {
                        cases += buildAnalysis(scopeAnalyzer, Size(640, 480))
                    }
                }

                Mode.VIDEO -> {
                    val caps = videoCaps ?: Recorder.getVideoCapabilities(info)
                    val hdrOk = DynamicRange.HLG_10_BIT in caps.supportedDynamicRanges
                    val range = if (s.video.hdr && hdrOk) DynamicRange.HLG_10_BIT else DynamicRange.SDR
                    val qualities = caps.getSupportedQualities(range)
                    val q: Quality? = s.video.quality?.takeIf { it in qualities } ?: qualities.firstOrNull()
                    val fps60 = info.supportedFrameRateRanges.any { it.upper >= 60 }
                    val fps = if (s.video.fps == 60 && fps60) 60 else 30
                    val recorder = Recorder.Builder().apply {
                        if (q != null) setQualitySelector(
                            QualitySelector.from(q, FallbackStrategy.lowerQualityOrHigherThan(q))
                        )
                        targetBitrate(q, fps, range != DynamicRange.SDR)?.let { setTargetVideoEncodingBitRate(it) }
                    }.build()
                    val vc = VideoCapture.Builder(recorder)
                        .setDynamicRange(range)
                        .setVideoStabilizationEnabled(useVideoStab)
                        .setTargetFrameRate(Range(fps, fps))
                        .setTargetRotation(rotation)
                        .build()
                    videoCapture = vc
                    cases += vc
                    newVideo = s.video.copy(
                        qualities = qualities, quality = q, fps = fps, fps60Ok = fps60,
                        hdrOk = hdrOk, hdr = s.video.hdr && hdrOk, stabOk = (previewStabOk || videoStabOk) && stabSafe,
                    )
                }

                Mode.NIGHT -> {
                    // Full-size YUV frames next to the viewfinder (guaranteed for LIMITED and better
                    // cameras), at most ~12 MP like PHOTO: binned sensor output is the cleanest base.
                    cases += ImageAnalysis.Builder()
                        .setTargetRotation(rotation)
                        .setResolutionSelector(
                            ResolutionSelector.Builder()
                                .setAspectRatioStrategy(ratio)
                                .setResolutionStrategy(ResolutionStrategy.HIGHEST_AVAILABLE_STRATEGY)
                                .setResolutionFilter { sizes, _ ->
                                    sizes.filter { it.width.toLong() * it.height <= STOCK_PHOTO_MAX_PIXELS }.ifEmpty { sizes }
                                }
                                .build()
                        )
                        .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                        .setOutputImageFormat(ImageAnalysis.OUTPUT_IMAGE_FORMAT_YUV_420_888)
                        .build()
                        .also { nightAnalysis = it; it.setAnalyzer(night.executor, night) }
                }
                Mode.QR -> cases += buildAnalysis(qrAnalyzer, Size(1280, 960))
                Mode.SLOWMO -> {} // bound separately in bindSlowMo()
                Mode.TIMELAPSE -> {
                    // Time-lapse samples frames from a 16:9 YUV stream (up to 1080p); see TimelapseRecorder
                    cases += ImageAnalysis.Builder()
                        .setTargetRotation(rotation)   // landscape time-lapses must be saved upright
                        .setResolutionSelector(
                            ResolutionSelector.Builder()
                                .setAspectRatioStrategy(AspectRatioStrategy.RATIO_16_9_FALLBACK_AUTO_STRATEGY)
                                .setResolutionStrategy(
                                    ResolutionStrategy(Size(1920, 1080), ResolutionStrategy.FALLBACK_RULE_CLOSEST_LOWER_THEN_HIGHER)
                                )
                                .build()
                        )
                        .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
                        .setOutputImageFormat(ImageAnalysis.OUTPUT_IMAGE_FORMAT_YUV_420_888)
                        .build()
                        .also { lapseAnalysis = it; it.setAnalyzer(lapse.executor, lapse) }
                }
            }

            p.unbindAll()
            unbound = true
            val cam = p.bindToLifecycle(o, selector, *cases.toTypedArray())
            camera = cam
            boundCases = cases.toList()

            observeZoom(cam)
            observeCameraState(cam)
            val ranges = readRanges(cam)
            ui.update {
                it.copy(
                    formats = newFormats, format = newFormat, video = newVideo,
                    ranges = ranges, hasFlash = cam.cameraInfo.hasFlashUnit(),
                    qr = if (s.mode == Mode.QR) it.qr else null,
                    slowMoOk = slowMoOk,
                    slowMo = it.slowMo.copy(camera2 = false),
                )
            }
            scopeAnalyzer.histogram = s.scope.histogram
            scopeAnalyzer.zebra = s.scope.zebra
            scopeAnalyzer.peaking = s.scope.peaking
            scopeAnalyzer.mirror = cam.cameraInfo.lensFacing == CameraSelector.LENS_FACING_FRONT
            lastGood = ui.value
            // Senter menyala terus hanya di VIDEO/QR; di FOTO/PRO memakai flash mode
            // enableTorch on a camera with no flash unit (e.g. most front cameras) fails silently; guard it.
            if (cam.cameraInfo.hasFlashUnit()) {
                cam.cameraControl.enableTorch(s.torch && (s.mode.isVideo || s.mode == Mode.QR))
            }
            applyManual()
            qrAnalyzer.paused = ui.value.qr != null
            if (s.mode == Mode.QR) startQrFocusLoop() else qrFocusJob?.cancel()
            return true
        } catch (e: IllegalArgumentException) {
            if (unbound) dropHandles()
            if (withAnalysis && s.mode == Mode.PRO) {
                toast("This format + overlay combination is not supported; histogram/zebra turned off.")
            } else toast("Camera configuration not supported: ${e.message}")
            return false
        } catch (e: Exception) {
            if (unbound) dropHandles()
            toast("Failed to open camera: ${e.message}")
            return true // jangan coba ulang
        }
    }

    /** Nothing is bound after a failed bind: never record or zoom through the previous camera's objects. */
    private fun dropHandles() {
        boundCases = emptyList()
        camera = null
        imageCapture = null
        videoCapture = null
        lapseAnalysis = null
        nightAnalysis = null
    }

    private var stateLive: LiveData<CameraState>? = null
    private var stateObserver: Observer<CameraState>? = null

    /**
     * CameraX turns the torch off and resets exposure compensation whenever the camera closes (app in
     * the background, screen off). Reapply them each time the camera opens again, so what the controls
     * show is what the camera does.
     */
    private fun observeCameraState(cam: Camera) {
        stateObserver?.let { stateLive?.removeObserver(it) }
        // Only a real reopen counts (the observer also gets the current state right away)
        var wasOpen = cam.cameraInfo.cameraState.value?.type == CameraState.Type.OPEN
        val obs = Observer<CameraState> { st ->
            val open = st.type == CameraState.Type.OPEN
            if (open && wasOpen.not() && camera === cam) {
                val s = ui.value
                if (lapse.isRecording) lockForTimelapse(true) else applyManual()
                if (cam.cameraInfo.hasFlashUnit()) {
                    cam.cameraControl.enableTorch(s.torch && (s.mode.isVideo || s.mode == Mode.QR))
                }
            }
            wasOpen = open
            val err = st.error
            if (err == null) {
                if (st.type == CameraState.Type.OPEN) { streamFallbacks = 0; lostRetries = 0; lastErrorCode = null }
            } else if (camera === cam && err.code != lastErrorCode &&
                // A camera error while OmniCam is in the background comes from another OmniCam window
                owner?.lifecycle?.currentState?.isAtLeast(androidx.lifecycle.Lifecycle.State.STARTED) == true
            ) { lastErrorCode = err.code; onCameraStateError(cam, err) }
        }
        stateObserver = obs
        stateLive = cam.cameraInfo.cameraState.also { it.observeForever(obs) }
    }

    private var lastErrorCode: Int? = null
    private var cameraReturn: android.hardware.camera2.CameraManager.AvailabilityCallback? = null

    /** Tells the user why the viewfinder is black instead of failing silently (as Aperture and GrapheneOS do). */
    private fun onCameraStateError(cam: Camera, err: CameraState.StateError) {
        when (err.code) {
            CameraState.ERROR_CAMERA_IN_USE, CameraState.ERROR_MAX_CAMERAS_IN_USE ->
                toast("Another app is using the camera. OmniCam reconnects when it is free.")
            CameraState.ERROR_CAMERA_DISABLED -> toast("Camera access is turned off (privacy switch or device policy).")
            CameraState.ERROR_DO_NOT_DISTURB_MODE_ENABLED -> toast("The camera is blocked while Do Not Disturb is on.")
            CameraState.ERROR_STREAM_CONFIG -> onStreamConfigRejected()
            CameraState.ERROR_CAMERA_FATAL_ERROR -> onCameraLost(cam)
            else -> if (err.type == CameraState.ErrorType.CRITICAL) toast("Camera error ${err.code}. Reopening…")
        }
    }

    /** The camera service restarted or the camera died: stop what is running and rebind once it is back. */
    private var lostRetries = 0

    private fun onCameraLost(cam: Camera) {
        recording?.stop()
        if (++lostRetries > 3) { toast("The camera keeps failing. Please restart the phone."); return }
        if (lapse.isRecording) stopTimelapse()
        if (captureJob?.isActive == true) cancelCapture()
        toast("The camera stopped responding. Reconnecting…")
        val id = runCatching { Camera2CameraInfo.from(cam.cameraInfo).cameraId }.getOrNull()
        val cm = app.getSystemService(android.hardware.camera2.CameraManager::class.java) ?: return
        cameraReturn?.let { runCatching { cm.unregisterAvailabilityCallback(it) } }
        cameraReturn = object : android.hardware.camera2.CameraManager.AvailabilityCallback() {
            override fun onCameraAvailable(cameraId: String) {
                if (id != null && cameraId != id) return
                runCatching { cm.unregisterAvailabilityCallback(this) }
                cameraReturn = null
                // A SurfaceView keeps its old surface on a same-size rebind; the restarted service can't use it
                // (shown again one frame later, then bound, so the view really gets a new surface)
                val sv = previewView?.let { v -> (0 until v.childCount).map { v.getChildAt(it) }.filterIsInstance<android.view.SurfaceView>() }
                    .orEmpty()
                if (sv.isEmpty()) { rebind(); return }
                sv.forEach { it.visibility = android.view.View.INVISIBLE }
                sv.first().post {
                    sv.forEach { it.visibility = android.view.View.VISIBLE }
                    rebind()
                }
            }
        }.also { runCatching { cm.registerAvailabilityCallback(mainExec, it) } }
    }

    private var streamFallbacks = 0

    /** The camera accepted the configuration at bind time but then rejected it: step video settings down. */
    private fun onStreamConfigRejected() {
        val s = ui.value
        val v = s.video
        val next = if (s.mode != Mode.VIDEO) null else Core.streamFallback(
            v.stab, v.stabOk, v.fps, v.hdr, qualityName(v.quality), v.qualities.mapNotNull { qualityName(it) }, streamFallbacks,
        )
        streamFallbacks++
        if (next != null) {
            val q = if (next.isNull("quality")) v.quality else qualityOf(next.optString("quality")) ?: v.quality
            ui.update {
                it.copy(video = v.copy(stab = next.optBoolean("stab", v.stab), fps = next.optInt("fps", v.fps), hdr = next.optBoolean("hdr", v.hdr), quality = q))
            }
            toast("Not supported on this camera with these settings; adjusted.")
            rebind()
        } else toast("The camera rejected these settings.")
    }


    /**
     * Video bitrate targets at or slightly above flagship stock camera apps (measured on the Galaxy S20
     * stock app: ~14 Mbps at 1080p30, ~21 at 1080p60, ~38 at 4K30, ~69 at 4K60). Without this, CameraX
     * falls back to the device's encoder profile, which on some phones and custom ROMs is lower.
     * More bits = fewer compression artifacts (blocky shadows, smeared fine detail), larger files.
     */
    private fun targetBitrate(q: Quality?, fps: Int, tenBit: Boolean): Int? =
        Core.targetBitrate(qualityName(q), fps, tenBit)

    // ───────────────────────── Camera2 slow motion ─────────────────────────

    private fun qualityFor(s: Size): Quality = qualityOf(Core.qualityForSize(s.width, s.height)) ?: Quality.SD

    /** Switches from CameraX to OmniCam's own Camera2 high-speed recorder. The UI then shows a SurfaceView. */
    private fun enterCamera2SlowMo(p: ProcessCameraProvider, caps: HighSpeedCaps) {
        // Only wait for CameraX to let go of the camera if it actually had it (not when changing fps)
        if (camera != null) cameraXReleasedAt = SystemClock.elapsedRealtime()
        p.unbindAll()
        boundCases = emptyList()
        hsOpenRetried = false
        hsStartRetried = false
        camera = null
        imageCapture = null
        videoCapture = null
        hsCaps = caps
        val s = ui.value
        val byQuality = LinkedHashMap<Quality, Size>()
        caps.sizes.forEach { sz -> byQuality.putIfAbsent(qualityFor(sz), sz) }
        // Default to 720p like Google's official Camera2 slow-motion sample: it is the high-speed size
        // most devices support at their top frame rate. The user can still pick 1080p.
        val q = s.slowMo.quality?.takeIf { it in byQuality }
            ?: byQuality.keys.firstOrNull { it == Quality.HD } ?: byQuality.keys.first()
        val size = byQuality.getValue(q)
        val rates = caps.ratesBySize[size].orEmpty()
        val fps = s.slowMo.fps.takeIf { it in rates } ?: rates.last()
        ui.update {
            it.copy(
                slowMo = SlowMoUi(byQuality.keys.toList(), q, rates, fps, camera2 = true, size = size),
                slowMoOk = true, ranges = null, hasFlash = false, qr = null,
            )
        }
        scopeFrame.value = null
        openHighSpeedIfReady()
    }

    /** Called by the UI when the slow-motion SurfaceView (sized exactly to the stream) is ready or gone. */
    fun onSlowMoSurface(surface: android.view.Surface?, width: Int = 0, height: Int = 0) {
        // A repeated surfaceChanged for the same surface must not queue a second open
        if (surface != null && surface === hsSurface && hsSurfaceSize == Size(width, height) && hs.isActive) return
        hsSurface = surface
        hsSurfaceSize = if (surface != null) Size(width, height) else null
        if (surface == null) closeHighSpeed() else openHighSpeedIfReady()
    }

    private fun openHighSpeedIfReady() {
        val s = ui.value
        val caps = hsCaps ?: return
        val surface = hsSurface ?: return
        val size = s.slowMo.size ?: return
        if (s.mode != Mode.SLOWMO || !s.slowMo.camera2) return
        // High-speed sessions require the preview surface to match the stream size exactly
        if (hsSurfaceSize != size) return
        if (openQueued) return
        openQueued = true
        hs.whenClosed {
            openQueued = false
            // Use the latest camera and size: they may have changed while the previous session closed
            val c = hsCaps ?: return@whenClosed
            val sz = ui.value.slowMo.size ?: return@whenClosed
            // CameraX closes the camera asynchronously after unbindAll(); opening it again right away
            // makes some drivers (Samsung) fail with "camera in use" or a device error. Wait briefly.
            val wait = HS_OPEN_GAP_MS - (SystemClock.elapsedRealtime() - cameraXReleasedAt)
            if (wait > 0) scope.launch { delay(wait); openHighSpeedNow(c, sz) }
            else openHighSpeedNow(c, sz)
        }
    }

    private fun openHighSpeedNow(caps: HighSpeedCaps, size: Size) {
        // Re-check: the mode, surface or size may have changed while the previous session closed
        val now = ui.value
        val surf = hsSurface ?: return
        if (now.mode != Mode.SLOWMO || !now.slowMo.camera2 || now.slowMo.size != size || hsSurfaceSize != size) return
        hs.compatRecorder = quirks.getBoolean(slowMoCompatKey(caps.cameraId), false)
        hs.onTakeInterrupted = { why ->
            if (hs.isRecording) {
                toast("Slow motion stopped: $why")
                toggleHighSpeedRecording()
            }
        }
        hs.open(caps.cameraId, size, now.slowMo.fps, surf,
            onReady = {
                hsOpenRetried = false
                scope.launch { startHighSpeedWatchdog(caps.cameraId) }
            },
            onError = { msg, permanent ->
                scope.launch {
                    if (!hsOpenRetried) {
                        // One quiet retry: the first open often races the camera being released
                        hsOpenRetried = true
                        closeHighSpeed()
                        hs.whenClosed { scope.launch { delay(HS_RETRY_DELAY_MS); openHighSpeedIfReady() } }
                    } else if (!permanent && ++hsTransientFails < 2) {
                        // Camera busy (another app, a call, the privacy switch): go to video for now,
                        // but keep offering slow motion. Failing the same way again on the next visit
                        // means this phone drops high-speed cameras (some Samsung firmwares): hide it then.
                        hsOpenRetried = false
                        closeHighSpeed()
                        toast("Slow motion could not open the camera ($msg). Switched to video.")
                        ui.update { it.copy(mode = Mode.VIDEO, slowMo = it.slowMo.copy(camera2 = false)) }
                        hs.whenClosed { rebind() }
                    } else {
                        // Never leave the user on a black screen, and do not offer it again on this phone
                        slowMoUnsupported(caps.cameraId, msg)
                    }
                }
            },
        )
    }

    /** Remembers that high-speed capture does not work on this camera, hides SLO-MO, goes to VIDEO. */
    private fun slowMoUnsupported(cameraId: String, why: String?) {
        quirks.edit().putBoolean(slowMoBrokenKey(cameraId), true).apply()
        val detail = if (why.isNullOrBlank()) "" else " ($why)"
        toast("Slow motion is not available to other apps on this phone's camera$detail. Switched to video.")
        ui.update { it.copy(mode = Mode.VIDEO, slowMoOk = false, slowMo = it.slowMo.copy(camera2 = false)) }
        rebind()
    }

    /**
     * Some drivers accept a high-speed session but never deliver frames (frozen viewfinder, recordings
     * fail). If nothing arrives within 2.5 s, try the next lower frame rate; if even the lowest fails,
     * remember the quirk, hide SLO-MO and return to normal video.
     */
    private fun startHighSpeedWatchdog(cameraId: String) {
        hsWatchdog?.cancel()
        hsWatchdog = scope.launch {
            // Frames must keep arriving: a driver that delivers one frame and then stalls shows a
            // frozen viewfinder just like one that delivers none.
            delay(1500)
            val before = hs.framesSeen
            delay(1500)
            val s = ui.value
            val progressed = hs.framesSeen - before
            if (progressed >= 15) hsTransientFails = 0   // frames flow: earlier failures were temporary
            if (s.mode != Mode.SLOWMO || !s.slowMo.camera2 || !hs.isActive || hs.isRecording || s.busy || progressed >= 15) return@launch
            val lower = s.slowMo.rates.filter { it < s.slowMo.fps }.maxOrNull()
            if (lower != null) {
                toast("${s.slowMo.fps} fps is not working on this phone, trying $lower fps")
                ui.update { it.copy(slowMo = it.slowMo.copy(fps = lower)) }
                rebind()
            } else {
                slowMoUnsupported(cameraId, "no frames from the camera")
            }
        }
    }

    private var hsEpoch = 0   // bumped on every close; callbacks of an older take are ignored
    private var hsStartedAt = 0L

    private fun closeHighSpeed() {
        hsEpoch++
        hsWatchdog?.cancel()
        hsWatchdog = null
        hsTicker?.cancel()
        hsTicker = null
        if (hs.isRecording || (hs.isActive && ui.value.busy)) {
            ui.update { it.copy(recording = false, busy = false, recordedMs = 0) }
        }
        hs.close()?.let { uri -> ui.update { it.copy(lastUri = uri) } }   // finalizes a running take; show it

    }

    private fun toggleHighSpeedRecording() {
        if (hs.isRecording) {
            if (ui.value.busy) return   // a stop is already in progress
            // A quick tap-tap still gives a clip: record at least 1 s (8 s of slow motion at 240 fps),
            // as in Google's earlier official sample
            val minLeft = 1000 - (SystemClock.elapsedRealtime() - hsStartedAt)
            if (minLeft > 0) {
                ui.update { it.copy(busy = true) }
                val ep = hsEpoch
                val takeStart = hsStartedAt
                scope.launch {
                    delay(minLeft)
                    if (ep != hsEpoch || takeStart != hsStartedAt) return@launch   // that take already ended
                    ui.update { it.copy(busy = false) }
                    if (hs.isRecording) toggleHighSpeedRecording()
                }
                return
            }
            hsTicker?.cancel()
            hsTicker = null
            play(MediaActionSound.STOP_VIDEO_RECORDING)
            ui.update { it.copy(busy = true) }
            val epoch = hsEpoch
            // Only a take that really received camera frames says anything about the encoder
            val realTake = hs.recordFrames >= 15
            hs.stopRecording { uri ->
                ui.update { it.copy(recording = false, busy = false, recordedMs = 0, lastUri = uri ?: it.lastUri) }
                if (epoch != hsEpoch) return@stopRecording   // close() already finalized this take
                val camId = hsCaps?.cameraId
                if (uri == null && !realTake) {
                    toast("Slow motion recorded no frames from the camera. Please try again.")
                } else if (uri == null && !hs.compatRecorder && camId != null) {
                    // Frames arrive but the encoder rejected the retimed file: switch to the settings of
                    // Google's official sample and let the user try again.
                    hs.compatRecorder = true
                    quirks.edit().putBoolean(slowMoCompatKey(camId), true).apply()
                    toast("Recording failed. Switched to compatibility mode, please record again.")
                } else if (uri == null) {
                    toast("Slow-motion recording failed")
                }
                // Some drivers freeze when the preview restarts after a take: watch for that too
                if (camId != null && hs.isActive) startHighSpeedWatchdog(camId)
                rebindIfPending()
            }
            return
        }
        if (ui.value.busy) return
        if (!hs.previewRunning) { toast("Slow motion is getting ready, try again in a moment"); return }
        ui.update { it.copy(busy = true) }
        val epoch = hsEpoch
        hs.deviceRotationDegrees = Core.surfaceDegrees(rotation)
        hs.startRecording { err ->
            ui.update { it.copy(busy = false) }
            if (epoch != hsEpoch) return@startRecording   // slow motion was closed meanwhile
            if (err != null) {
                onHighSpeedStartFailed(err)
                return@startRecording
            }
            hsStartRetried = false
            play(MediaActionSound.START_VIDEO_RECORDING)
            val t0 = SystemClock.elapsedRealtime()
            hsStartedAt = t0
            ui.update { it.copy(recording = true, paused = false, recordedMs = 0) }
            hsTicker = scope.launch {
                while (true) {
                    ui.update { it.copy(recordedMs = SystemClock.elapsedRealtime() - t0) }
                    delay(250)
                }
            }
        }
    }

    /**
     * Recording could not start. In order: retry once automatically with the encoder settings of
     * Google's official sample; then drop to the next lower frame rate; then give up on this phone.
     */
    private fun onHighSpeedStartFailed(step: String) {
        val camId = hsCaps?.cameraId ?: return
        val s = ui.value
        // Which fallback fits which failure is decided in the Rust core (video.rs)
        val plan = Core.slowMoStartFailed(step, hsStartRetried, hs.compatRecorder, s.slowMo.fps, s.slowMo.rates)
        when (plan.optString("action")) {
            "compat" -> {
                hsStartRetried = true
                hs.compatRecorder = true
                quirks.edit().putBoolean(slowMoCompatKey(camId), true).apply()
                toast("Retrying slow motion in compatibility mode…")
                scope.launch {
                    delay(HS_RETRY_DELAY_MS)   // let the preview session come back first
                    if (ui.value.mode == Mode.SLOWMO && ui.value.slowMo.camera2 && hs.isActive && !hs.isRecording) {
                        toggleHighSpeedRecording()
                    }
                }
            }
            "lower" -> {
                hsStartRetried = false
                toast(plan.optString("message"))
                ui.update { it.copy(slowMo = it.slowMo.copy(fps = plan.optInt("fps", it.slowMo.fps))) }
                rebind()
            }
            "unsupported" -> {
                hsStartRetried = false
                slowMoUnsupported(camId, "recording failed at the $step step")
            }
            else -> toast(plan.optString("message", "Slow motion could not start, please try again"))
        }
    }

    /**
     * High-speed session (e.g. 120/240 fps on the Galaxy S9 main camera). With slow motion enabled,
     * CameraX encodes the file at 30 fps, so it plays back 4x/8x slower. No audio in this mode.
     */
    private fun bindSlowMo(
        p: ProcessCameraProvider, o: LifecycleOwner, v: PreviewView, selector: CameraSelector,
        info: androidx.camera.core.CameraInfo,
    ): Boolean {
        val s = ui.value
        val hs = Recorder.getHighSpeedVideoCapabilities(info) ?: return false
        val qualities = hs.getSupportedQualities(DynamicRange.SDR)
        val q: Quality? = s.slowMo.quality?.takeIf { it in qualities } ?: qualities.firstOrNull()
        val recorder = Recorder.Builder().apply {
            if (q != null) setQualitySelector(QualitySelector.from(q))
        }.build()
        val vc = VideoCapture.Builder(recorder).setTargetRotation(rotation).build()
        val preview = Preview.Builder().build().also { it.setSurfaceProvider(v.surfaceProvider) }

        val supported = info.getSupportedFrameRateRanges(HighSpeedVideoSessionConfig(vc, preview))
        val rates = supported.map { it.upper }.filter { it >= 120 }.distinct().sorted()
        val fps = s.slowMo.fps.takeIf { it in rates } ?: rates.lastOrNull() ?: return false
        val range = supported.filter { it.upper == fps }.maxByOrNull { it.lower } ?: Range(fps, fps)
        val config = HighSpeedVideoSessionConfig(vc, preview, range, true)

        imageCapture = null
        videoCapture = vc
        p.unbindAll()
        val cam = p.bindToLifecycle(o, selector, config)
        camera = cam
        boundCases = listOf(preview, vc)
        observeZoom(cam)
        observeCameraState(cam)
        ui.update {
            it.copy(
                slowMo = SlowMoUi(qualities = qualities, quality = q, rates = rates, fps = fps),
                slowMoOk = true, ranges = readRanges(cam), hasFlash = cam.cameraInfo.hasFlashUnit(), qr = null,
            )
        }
        scopeFrame.value = null
        cam.cameraControl.enableTorch(s.torch)
        return true
    }

    private fun buildAnalysis(analyzer: ImageAnalysis.Analyzer, size: Size): ImageAnalysis =
        ImageAnalysis.Builder()
            .setResolutionSelector(
                ResolutionSelector.Builder()
                    .setAspectRatioStrategy(AspectRatioStrategy.RATIO_4_3_FALLBACK_AUTO_STRATEGY)
                    .setResolutionStrategy(
                        ResolutionStrategy(size, ResolutionStrategy.FALLBACK_RULE_CLOSEST_LOWER_THEN_HIGHER)
                    )
                    .build()
            )
            .setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST)
            .setOutputImageFormat(ImageAnalysis.OUTPUT_IMAGE_FORMAT_YUV_420_888)
            .build()
            .also { it.setAnalyzer(analysisExec, analyzer) }

    private fun observeZoom(cam: Camera) {
        val old = zoomObserver
        if (old != null) zoomLive?.removeObserver(old)
        val obs = Observer<ZoomState> { z ->
            ui.update { it.copy(zoom = z.zoomRatio, minZoom = z.minZoomRatio, maxZoom = z.maxZoomRatio) }
        }
        zoomObserver = obs
        zoomLive = cam.cameraInfo.zoomState.also { it.observeForever(obs) }
    }

    private fun readRanges(cam: Camera): ManualRanges {
        val c = Camera2CameraInfo.from(cam.cameraInfo)
        val iso = c.getCameraCharacteristic(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE)
        val exp = c.getCameraCharacteristic(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE)
        val minFocus = c.getCameraCharacteristic(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE) ?: 0f
        val caps = c.getCameraCharacteristic(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES) ?: IntArray(0)
        val awb = c.getCameraCharacteristic(CameraCharacteristics.CONTROL_AWB_AVAILABLE_MODES) ?: IntArray(0)
        val ois = c.getCameraCharacteristic(CameraCharacteristics.LENS_INFO_AVAILABLE_OPTICAL_STABILIZATION)
            ?.contains(CameraMetadata.LENS_OPTICAL_STABILIZATION_MODE_ON) == true
        val apertures = c.getCameraCharacteristic(CameraCharacteristics.LENS_INFO_AVAILABLE_APERTURES)
            ?.toList()?.distinct()?.sorted() ?: emptyList()
        val es = cam.cameraInfo.exposureState
        return ManualRanges(
            manualSensor = iso != null && exp != null &&
                caps.contains(CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_MANUAL_SENSOR),
            isoMin = iso?.lower ?: 100,
            isoMax = iso?.upper ?: 100,
            expMinNs = exp?.lower ?: 1_000_000L,
            // Batasi 1 dtk agar preview tetap lancar
            expMaxNs = min(exp?.upper ?: 1_000_000_000L, 1_000_000_000L),
            minFocusDiopter = minFocus,
            evMin = es.exposureCompensationRange.lower,
            evMax = es.exposureCompensationRange.upper,
            evStep = es.exposureCompensationStep.toFloat(),
            evSupported = es.isExposureCompensationSupported,
            awbModes = awb.toList(),
            apertures = apertures,
            ois = ois,
        )
    }

    // ───────────────────────── kontrol manual ─────────────────────────

    private fun applyManual() {
        val cam = camera ?: return
        val s = ui.value
        val c2 = Camera2CameraControl.from(cam.cameraControl)
        val r = s.ranges
        if (s.mode == Mode.SLOWMO) return
        if (s.mode != Mode.PRO || r == null) {
            if (r?.ois == true) {
                // Keep optical stabilization explicitly on (photo and video)
                c2.setCaptureRequestOptions(
                    CaptureRequestOptions.Builder().setCaptureRequestOption(
                        CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE, CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE_ON,
                    ).build()
                )
            } else c2.clearCaptureRequestOptions()
            val q = if (r != null) Core.clampEv(s.ev, r.evMin, r.evMax, r.evSupported) else 0
            cam.cameraControl.setExposureCompensationIndex(q)
            return
        }
        val m = s.manual
        val b = CaptureRequestOptions.Builder()
        if (r.ois) {
            b.setCaptureRequestOption(CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE, CaptureRequest.LENS_OPTICAL_STABILIZATION_MODE_ON)
        }
        if (m.exposureManual && r.manualSensor) {
            b.setCaptureRequestOption(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_OFF)
            b.setCaptureRequestOption(CaptureRequest.SENSOR_SENSITIVITY, m.iso.coerceIn(r.isoMin, r.isoMax))
            b.setCaptureRequestOption(
                CaptureRequest.SENSOR_EXPOSURE_TIME, m.exposureNs.coerceIn(r.expMinNs, r.expMaxNs)
            )
            // Aperture is only honoured with AE off; in auto exposure the camera picks it itself.
            if (r.variableAperture && m.aperture in r.apertures) {
                b.setCaptureRequestOption(CaptureRequest.LENS_APERTURE, m.aperture)
            }
        }
        if (m.focusManual && r.manualFocus) {
            b.setCaptureRequestOption(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_OFF)
            b.setCaptureRequestOption(
                CaptureRequest.LENS_FOCUS_DISTANCE, m.focusDiopter.coerceIn(0f, r.minFocusDiopter)
            )
        }
        if (m.awbMode != CaptureRequest.CONTROL_AWB_MODE_AUTO) {
            b.setCaptureRequestOption(CaptureRequest.CONTROL_AWB_MODE, m.awbMode)
        }
        c2.setCaptureRequestOptions(b.build())
        // With manual exposure (AE off) the flash cannot fire and only delays the shot
        imageCapture?.flashMode = if (m.exposureManual && r.manualSensor) ImageCapture.FLASH_MODE_OFF else s.flash
        // Each camera has its own range: an index from another lens would be rejected silently
        val ev = Core.clampEv(m.evIndex, r.evMin, r.evMax, r.evSupported)
        if (ev != m.evIndex) ui.update { it.copy(manual = it.manual.copy(evIndex = ev)) }
        cam.cameraControl.setExposureCompensationIndex(if (m.exposureManual) 0 else ev)
    }

    fun setExposureManual(on: Boolean) {
        val r = ui.value.ranges ?: return
        val ro = readout.value
        ui.update {
            val seedIso = if (ro.iso > 0) ro.iso else it.manual.iso
            val seedExp = if (ro.expNs > 0) ro.expNs else it.manual.exposureNs
            val seedAp = when {
                !r.variableAperture -> 0f
                it.manual.aperture in r.apertures -> it.manual.aperture
                else -> r.apertures.minByOrNull { a -> kotlin.math.abs(a - ro.aperture) } ?: r.apertures.first()
            }
            it.copy(
                manual = it.manual.copy(
                    exposureManual = on,
                    iso = seedIso.coerceIn(r.isoMin, r.isoMax),
                    exposureNs = seedExp.coerceIn(r.expMinNs, r.expMaxNs),
                    aperture = seedAp,
                )
            )
        }
        applyManual()
    }

    fun setIso(iso: Int) { ui.update { it.copy(manual = it.manual.copy(iso = iso)) }; applyManual() }
    fun setExposureNs(ns: Long) { ui.update { it.copy(manual = it.manual.copy(exposureNs = ns)) }; applyManual() }
    fun setEv(index: Int) { ui.update { it.copy(manual = it.manual.copy(evIndex = index)) }; applyManual() }

    /** iPhone-style brightness for PHOTO/VIDEO/SLO-MO: exposure compensation on top of auto exposure. */
    fun setQuickEv(index: Int) {
        val r = ui.value.ranges ?: return
        if (!r.evSupported) return
        val i = index.coerceIn(r.evMin, r.evMax)
        if (i == ui.value.ev) return
        ui.update { it.copy(ev = i) }
        camera?.cameraControl?.setExposureCompensationIndex(i)
    }
    fun setAwb(mode: Int) { ui.update { it.copy(manual = it.manual.copy(awbMode = mode)) }; applyManual() }
    fun setAperture(f: Float) { ui.update { it.copy(manual = it.manual.copy(aperture = f)) }; applyManual() }

    fun setFocusManual(on: Boolean) {
        val ro = readout.value
        ui.update {
            it.copy(manual = it.manual.copy(focusManual = on, focusDiopter = if (on) ro.focusDiopter else it.manual.focusDiopter))
        }
        applyManual()
    }

    fun setFocusDiopter(d: Float) { ui.update { it.copy(manual = it.manual.copy(focusDiopter = d)) }; applyManual() }

    fun setScope(sc: ScopeSettings) {
        ui.update { it.copy(scope = sc) }
        scopeAnalyzer.histogram = sc.histogram
        scopeAnalyzer.zebra = sc.zebra
        scopeAnalyzer.peaking = sc.peaking
        if (!sc.histogram && !sc.zebra && !sc.peaking) scopeFrame.value = null
    }

    // ───────────────────────── kontrol umum ─────────────────────────

    fun setMode(m: Mode) {
        if (recording != null || hs.isRecording || lapse.isRecording || m == ui.value.mode) return
        if (captureJob?.isActive == true) { if (ui.value.countdown > 0) cancelCapture() else return }
        releaseTapMetering(force = true)
        qrAnalyzer.paused = false
        ui.update { it.copy(mode = m, torch = false, qr = null, manual = if (m == Mode.PRO) it.manual else it.manual.copy(exposureManual = false, focusManual = false, awbMode = CaptureRequest.CONTROL_AWB_MODE_AUTO, evIndex = 0)) }
        scopeFrame.value = null
        rebind()
    }

    fun flip() {
        if (recording != null || hs.isRecording || lapse.isRecording) return
        if (captureJob?.isActive == true) { if (ui.value.countdown > 0) cancelCapture() else return }
        releaseTapMetering(force = true)
        // The front-camera screen light must not turn into the rear LED torch
        ui.update { it.copy(front = !it.front, lensId = null, ev = 0, focusRing = null, torch = false) }
        rebind()
    }

    fun selectLens(id: String) {
        if (recording != null || hs.isRecording || lapse.isRecording) return
        if (captureJob?.isActive == true) { if (ui.value.countdown > 0) cancelCapture() else return }
        releaseTapMetering(force = true)
        ui.update {
            val front = it.lenses.firstOrNull { l -> l.id == id }?.front ?: it.front
            it.copy(lensId = id, front = front, torch = if (front != it.front) false else it.torch)
        }
        rebind()
    }

    fun setFormat(f: PhotoFormat) {
        if (captureJob?.isActive == true) return   // a photo is being saved with the current format
        if (ui.value.mode == Mode.PRO) proFormat = f
        ui.update { it.copy(format = f) }
        rebind()
    }

    fun setVideoQuality(q: Quality) { ui.update { it.copy(video = it.video.copy(quality = q)) }; rebind() }
    fun setVideoFps(fps: Int) { ui.update { it.copy(video = it.video.copy(fps = fps)) }; rebind() }
    fun setVideoHdr(on: Boolean) { ui.update { it.copy(video = it.video.copy(hdr = on)) }; rebind() }
    fun setVideoStab(on: Boolean) { ui.update { it.copy(video = it.video.copy(stab = on)) }; rebind() }
    fun setSlowMoQuality(q: Quality) { ui.update { it.copy(slowMo = it.slowMo.copy(quality = q)) }; rebind() }
    fun setSlowMoFps(fps: Int) { ui.update { it.copy(slowMo = it.slowMo.copy(fps = fps)) }; rebind() }
    fun setMic(on: Boolean) { ui.update { it.copy(video = it.video.copy(mic = on)) } }

    fun cycleFlash() {
        val next = when (ui.value.flash) {
            ImageCapture.FLASH_MODE_OFF -> ImageCapture.FLASH_MODE_AUTO
            ImageCapture.FLASH_MODE_AUTO -> ImageCapture.FLASH_MODE_ON
            else -> ImageCapture.FLASH_MODE_OFF
        }
        ui.update { it.copy(flash = next) }
        imageCapture?.flashMode = next
    }

    fun toggleTorch() {
        val on = !ui.value.torch
        ui.update { it.copy(torch = on) }
        if (camera?.cameraInfo?.hasFlashUnit() == true) camera?.cameraControl?.enableTorch(on)
    }

    /** Cameras with no physical flash (typically front cameras) get a screen-as-flash toggle instead. */
    fun toggleScreenFlash() { ui.update { it.copy(screenFlash = !it.screenFlash) } }

    fun cycleTimer() { ui.update { it.copy(timer = when (it.timer) { 0 -> 3; 3 -> 10; else -> 0 }) } }
    fun cycleBurst() { ui.update { it.copy(burst = when (it.burst) { 1 -> 3; 3 -> 5; 5 -> 10; else -> 1 }) } }

    fun setZoom(ratio: Float) {
        val z = ui.value
        camera?.cameraControl?.setZoomRatio(ratio.coerceIn(z.minZoom, z.maxZoom))
    }

    fun zoomBy(scale: Float) = setZoom(ui.value.zoom * scale)

    fun focusAt(x: Float, y: Float) {
        val cam = camera ?: return
        val v = previewView ?: return
        if (ui.value.manual.focusManual && ui.value.mode == Mode.PRO) return
        if (lapse.isRecording) return   // time-lapse keeps its own focus/white-balance lock
        val point = v.meteringPointFactory.createPoint(x, y)
        // Like stock camera apps: the tapped point holds focus and brightness until the phone is turned to a
        // new scene, then everything goes back to fully automatic (see watchSceneChange). Without a gyroscope
        // the tap is released after 5 s instead.
        val hasGyro = gyro != null
        cam.cameraControl.startFocusAndMetering(
            FocusMeteringAction.Builder(point)
                .setAutoCancelDuration(if (hasGyro) TAP_HOLD_MAX_S else 5L, TimeUnit.SECONDS).build()
        )
        ui.update { it.copy(focusRing = FocusRing(x, y, System.nanoTime())) }
        if (hasGyro) watchSceneChange()
        // When the hold ends on its own, hide the focus box and go back to automatic brightness too
        tapTimeout?.cancel()
        tapTimeout = scope.launch {
            delay((if (hasGyro) TAP_HOLD_MAX_S else 5L) * 1000)
            releaseTapMetering(force = true)
        }
    }

    private var tapTimeout: Job? = null

    // ── Auto brightness after a tap: release the tapped focus/exposure when the scene changes ──
    private val sensors by lazy { app.getSystemService(android.hardware.SensorManager::class.java) }
    private val gyro by lazy { sensors?.getDefaultSensor(android.hardware.Sensor.TYPE_GYROSCOPE) }
    private var sceneListener: android.hardware.SensorEventListener? = null

    private fun watchSceneChange() {
        stopSceneWatch()
        val sm = sensors ?: return
        val g = gyro ?: return
        var turned = 0.0
        var lastNs = 0L
        val l = object : android.hardware.SensorEventListener {
            override fun onSensorChanged(e: android.hardware.SensorEvent) {
                if (lastNs != 0L) {
                    val dt = (e.timestamp - lastNs) / 1e9
                    val w = kotlin.math.sqrt((e.values[0] * e.values[0] + e.values[1] * e.values[1] + e.values[2] * e.values[2]).toDouble())
                    if (w > GYRO_NOISE_RAD_S) turned += w * dt   // ignore sensor noise and hand tremor
                }
                lastNs = e.timestamp
                if (turned >= SCENE_TURN_RAD) {
                    val me = this
                    mainHandler.post { if (sceneListener === me) releaseTapMetering() }
                }
            }
            override fun onAccuracyChanged(s: android.hardware.Sensor?, a: Int) {}
        }
        sceneListener = l
        sm.registerListener(l, g, android.hardware.SensorManager.SENSOR_DELAY_GAME)
    }

    private fun stopSceneWatch() {
        sceneListener?.let { runCatching { sensors?.unregisterListener(it) } }
        sceneListener = null
    }

    /**
     * The phone was turned to a new scene (or the hold timed out, or the mode changed): back to continuous
     * autofocus and auto exposure, focus box hidden, brightness reset.
     */
    private fun releaseTapMetering(force: Boolean = false) {
        if (!force && sceneListener == null) return
        stopSceneWatch()
        tapTimeout?.cancel()
        tapTimeout = null
        if (ui.value.focusRing == null && ui.value.ev == 0) return
        if (!lapse.isRecording) camera?.cameraControl?.cancelFocusAndMetering()
        if (ui.value.mode != Mode.PRO && ui.value.ev != 0) setQuickEv(0)
        ui.update { it.copy(focusRing = null) }
    }

    fun clearFocusRing() { ui.update { it.copy(focusRing = null) } }
    fun clearMessage() { ui.update { it.copy(message = null) } }
    // The same code stays hidden while it is still in view; it shows again once it was away for 3 s
    fun clearQr() {
        ui.update { it.copy(qr = null) }
        lastQrTime = SystemClock.elapsedRealtime()
        qrAnalyzer.paused = false
    }

    private var qrFocusJob: Job? = null

    /** Codes held close are often out of focus: refocus the centre every 2 s while scanning (GrapheneOS). */
    private fun startQrFocusLoop() {
        qrFocusJob?.cancel()
        qrFocusJob = scope.launch {
            while (true) {
                delay(2000)
                if (ui.value.mode != Mode.QR) break
                if (ui.value.focusRing != null) continue   // the user tapped to focus: leave it
                val cam = camera ?: continue
                val pt = androidx.camera.core.SurfaceOrientedMeteringPointFactory(1f, 1f).createPoint(0.5f, 0.5f, 0.3f)
                runCatching {
                    cam.cameraControl.startFocusAndMetering(
                        FocusMeteringAction.Builder(pt, FocusMeteringAction.FLAG_AF).disableAutoCancel().build()
                    )
                }
            }
        }
    }
    private fun toast(msg: String) { ui.update { it.copy(message = msg) } }

    private fun onQr(text: String, format: String) {
        val now = SystemClock.elapsedRealtime()
        if (text == lastQrText && now - lastQrTime < 3000) { lastQrTime = now; return }
        lastQrText = text
        qrAnalyzer.paused = true   // no decoding under the result card
        lastQrTime = now
        ui.update { it.copy(qr = QrHit(text, format)) }
    }

    // ───────────────────────── pengambilan gambar/video ─────────────────────────

    private fun toggleTimelapse() {
        if (lapse.isRecording) { stopTimelapse(); return }
        if (ui.value.busy) return
        play(MediaActionSound.START_VIDEO_RECORDING)
        lapse.start()
        lockForTimelapse(true)
        val t0 = SystemClock.elapsedRealtime()
        ui.update { it.copy(recording = true, paused = false, recordedMs = 0, lapseSpeed = lapse.speed, lapseFrames = 0) }
        lapseTicker = scope.launch {
            while (true) {
                ui.update {
                    it.copy(recordedMs = SystemClock.elapsedRealtime() - t0, lapseSpeed = lapse.speed, lapseFrames = lapse.keptFrames)
                }
                // The encoder failed: stop now and save what was captured, instead of "recording" nothing
                if (lapse.hasFailed) { stopTimelapse(); break }
                delay(500)
            }
        }
    }

    private fun currentCameraId(): String? =
        runCatching { camera?.cameraInfo?.let { Camera2CameraInfo.from(it).cameraId } }.getOrNull()

    /**
     * During a time-lapse, focus and white balance are locked: refocusing and colour shifts are the
     * main causes of "pumping" in phone time-lapses. Exposure stays automatic (light changes over
     * long recordings) and is smoothed by the recorder's deflicker instead.
     */
    private fun lockForTimelapse(lock: Boolean) {
        val cam = camera ?: return
        if (lock) releaseTapMetering(force = true)   // also cancels the tap timeout: no brightness jump mid-clip
        runCatching {
            if (lock) {
                val centre = androidx.camera.core.SurfaceOrientedMeteringPointFactory(1f, 1f).createPoint(0.5f, 0.5f)
                cam.cameraControl.startFocusAndMetering(
                    FocusMeteringAction.Builder(centre, FocusMeteringAction.FLAG_AF).disableAutoCancel().build()
                )
                Camera2CameraControl.from(cam.cameraControl).setCaptureRequestOptions(
                    CaptureRequestOptions.Builder().setCaptureRequestOption(CaptureRequest.CONTROL_AWB_LOCK, true).build()
                )
            } else {
                cam.cameraControl.cancelFocusAndMetering()
                applyManual()   // restores the normal request options (clears the AWB lock)
            }
        }
    }

    private fun stopTimelapse() {
        lockForTimelapse(false)
        lapseTicker?.cancel()
        lapseTicker = null
        play(MediaActionSound.STOP_VIDEO_RECORDING)
        ui.update { it.copy(busy = true) }
        lapse.stop { uri, err ->
            ui.update { it.copy(recording = false, busy = false, recordedMs = 0, lastUri = uri ?: it.lastUri) }
            if (uri != null) toast("Time-lapse saved") else if (err != null) toast("Time-lapse: $err")
            rebindIfPending()
        }
    }

    fun onShutter() {
        when (ui.value.mode) {
            Mode.PHOTO, Mode.PRO -> capturePhoto()
            Mode.NIGHT -> captureNight()
            Mode.VIDEO, Mode.SLOWMO -> toggleRecording()
            Mode.TIMELAPSE -> toggleTimelapse()
            Mode.QR -> {}
        }
    }

    private fun capturePhoto() {
        imageCapture ?: return
        if (captureJob?.isActive == true) {
            // Tap again during the countdown or a burst = stop. A second tap while a single photo is
            // being saved is ignored: cancelling then would lose that photo.
            if (ui.value.countdown > 0 || burstRunning) cancelCapture()
            return
        }
        captureJob = scope.launch {
            val s0 = ui.value
            // The front camera on most phones has no physical flash; light the subject with the
            // screen instead. Only offered/used when the bound camera truly lacks a flash unit.
            val useScreenFlash = s0.screenFlash && !s0.hasFlash
            ui.update { it.copy(busy = true) }
            try {
                for (t in s0.timer downTo 1) {
                    ui.update { it.copy(countdown = t) }
                    delay(1000)
                }
                ui.update { it.copy(countdown = 0) }
                if (useScreenFlash) {
                    screenFlashActive.value = true
                    delay(250) // let the screen reach full brightness and auto-exposure adjust
                }
                burstRunning = s0.burst > 1
                repeat(s0.burst) {
                    // The camera may have been flipped or changed during the countdown: use the current capture
                    val ic = imageCapture ?: return@repeat
                    play(MediaActionSound.SHUTTER_CLICK)
                    // A save that never reports back must not lock the camera controls forever
                    withTimeoutOrNull(15_000) { takeOne(ic, activeFormat) } ?: toast("Saving the photo took too long")
                }
            } finally {
                burstRunning = false
                screenFlashActive.value = false
                ui.update { it.copy(busy = false, countdown = 0) }
                if (rebindPending) mainHandler.post { rebindIfPending() }
            }
        }
    }

    private var burstRunning = false

    private fun cancelCapture() {
        night.cancel()
        captureJob?.cancel()
        burstRunning = false
        screenFlashActive.value = false
        ui.update { it.copy(countdown = 0, busy = false) }
    }

    /** Frame-rate range for NIGHT: the one that allows the slowest frames (longest exposure). */
    private fun nightFpsRange(info: androidx.camera.core.CameraInfo): Range<Int>? = runCatching {
        Camera2CameraInfo.from(info)
            .getCameraCharacteristic(android.hardware.camera2.CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES)
            ?.filter { it.upper >= 15 }
            ?.minWithOrNull(compareBy<Range<Int>> { it.lower }.thenByDescending { it.upper })
    }.getOrNull()

    /**
     * NIGHT shot: plan the burst from the scene's brightness (Rust core), darken it a stop for
     * bright scenes so highlights survive, collect and merge the frames, save the JPEG.
     */
    private fun captureNight() {
        if (captureJob?.isActive == true) {
            if (ui.value.countdown > 0) cancelCapture()   // a running burst finishes; it only takes ~2 s
            return
        }
        val cam = camera ?: return
        if (nightAnalysis == null) return
        captureJob = scope.launch {
            val s0 = ui.value
            val r = s0.ranges
            var evChanged = false
            ui.update { it.copy(busy = true, nightProgress = 0f) }
            try {
                for (t in s0.timer downTo 1) {
                    ui.update { it.copy(countdown = t) }
                    delay(1000)
                }
                ui.update { it.copy(countdown = 0) }
                val plan = Core.nightPlan(night.meanLuma, r?.evSupported == true)
                val ev0 = ui.value.ev   // brightness as set when the burst starts (after the countdown)
                var shift = 0f
                var settle = 0L
                if (plan.ev != 0f && r != null && r.evSupported && r.evStep > 0f) {
                    val idx = Core.clampEv(ev0 + kotlin.math.round(plan.ev / r.evStep).toInt(), r.evMin, r.evMax, true)
                    shift = (idx - ev0) * r.evStep
                    if (idx != ev0) {
                        runCatching { cam.cameraControl.setExposureCompensationIndex(idx) }
                        evChanged = true
                        settle = 600   // let auto-exposure reach the new level before collecting
                    }
                }
                play(MediaActionSound.SHUTTER_CLICK)
                val result = withTimeoutOrNull(15_000) {
                    suspendCancellableCoroutine<NightCapture.Result?> { cont ->
                        night.capture(plan.frames, shift, plan.night, settle) { res -> if (cont.isActive) cont.resume(res) }
                        cont.invokeOnCancellation { night.cancel() }
                    }
                }
                if (result == null) {
                    night.cancel()
                    toast("Night photo failed. Hold the phone still and try again.")
                    return@launch
                }
                val st = prefs.settings.value
                val loc = if (st.geotag && !external) currentLocation() else null
                val mirror = st.mirrorFront && s0.front
                val uri = withContext(Dispatchers.IO) {
                    MediaOutput.saveJpeg(app, result.jpeg, MediaOutput.stamp(), "NIGHT", result.rotationDegrees, loc, mirror)
                }
                if (uri != null) ui.update { it.copy(lastUri = uri) } else toast("Could not save the night photo")
            } finally {
                if (evChanged) runCatching { cam.cameraControl.setExposureCompensationIndex(ui.value.ev) }
                ui.update { it.copy(busy = false, countdown = 0, nightProgress = 0f) }
                if (rebindPending) mainHandler.post { rebindIfPending() }
            }
        }
    }

    private suspend fun takeOne(ic: ImageCapture, format: PhotoFormat) = suspendCancellableCoroutine<Unit> { cont ->
        val st = prefs.settings.value
        val stamp = MediaOutput.stamp()
        // Never send a position to another app's one-off request, and never use an old fix
        val loc = if (st.geotag && !external) currentLocation() else null
        val mirror = st.mirrorFront && ui.value.front
        var remaining = if (format == PhotoFormat.RAW_JPEG) 2 else 1

        val cb = object : ImageCapture.OnImageSavedCallback {
            override fun onImageSaved(results: ImageCapture.OutputFileResults) {
                val uri = results.savedUri
                if (uri != null) {
                    val mime = app.contentResolver.getType(uri).orEmpty()
                    if (st.stripMetadata && mime == "image/jpeg" && format != PhotoFormat.ULTRA_HDR) {
                        // "Save location" was turned on on purpose: keep the GPS position, strip the rest
                        MediaOutput.scrub(app, uri, keepGps = st.geotag && loc != null)
                    }
                    if (!mime.contains("dng") || format == PhotoFormat.RAW) {
                        ui.update { it.copy(lastUri = uri) }
                    }
                }
                if (--remaining <= 0 && cont.isActive) cont.resume(Unit)
            }

            override fun onError(exception: ImageCaptureException) {
                toast("Failed to save photo: ${exception.message}")
                if (cont.isActive) cont.resume(Unit)
            }
        }

        try {
            when (format) {
                PhotoFormat.RAW_JPEG -> ic.takePicture(
                    MediaOutput.imageOptions(app, "image/x-adobe-dng", "dng", stamp, loc, false),
                    MediaOutput.imageOptions(app, "image/jpeg", "jpg", stamp, loc, mirror),
                    io, cb,
                )
                PhotoFormat.RAW -> ic.takePicture(
                    MediaOutput.imageOptions(app, "image/x-adobe-dng", "dng", stamp, loc, false), io, cb,
                )
                else -> ic.takePicture(
                    MediaOutput.imageOptions(app, "image/jpeg", "jpg", stamp, loc, mirror), io, cb,
                )
            }
        } catch (e: Exception) {
            toast("Failed to take photo: ${e.message}")
            if (cont.isActive) cont.resume(Unit)
        }
    }

    private fun toggleRecording() {
        if (ui.value.mode == Mode.SLOWMO && ui.value.slowMo.camera2) { toggleHighSpeedRecording(); return }
        val cur = recording
        if (cur != null) {
            cur.stop()
            return
        }
        val vc = videoCapture ?: return
        val s = ui.value
        var pending = vc.output.prepareRecording(app, MediaOutput.videoOptions(app, MediaOutput.stamp()))
        val micGranted = ContextCompat.checkSelfPermission(app, Manifest.permission.RECORD_AUDIO) ==
            PackageManager.PERMISSION_GRANTED
        // High-speed sessions record without audio (a slowed-down soundtrack would be unusable)
        if (s.video.mic && micGranted && s.mode != Mode.SLOWMO) pending = pending.withAudioEnabled()
        play(MediaActionSound.START_VIDEO_RECORDING)

        recording = pending.start(mainExec) { ev ->
            when (ev) {
                is VideoRecordEvent.Start -> ui.update { it.copy(recording = true, paused = false) }
                is VideoRecordEvent.Status ->
                    ui.update { it.copy(recordedMs = ev.recordingStats.recordedDurationNanos / 1_000_000) }
                is VideoRecordEvent.Pause -> ui.update { it.copy(paused = true) }
                is VideoRecordEvent.Resume -> ui.update { it.copy(paused = false) }
                is VideoRecordEvent.Finalize -> {
                    recording = null
                    play(MediaActionSound.STOP_VIDEO_RECORDING)
                    ui.update { it.copy(recording = false, paused = false, recordedMs = 0) }
                    rebindIfPending()
                    if (ev.hasError()) {
                        val reason = when (ev.error) {
                            VideoRecordEvent.Finalize.ERROR_INSUFFICIENT_STORAGE -> "storage full"
                            VideoRecordEvent.Finalize.ERROR_SOURCE_INACTIVE -> "camera stopped"
                            VideoRecordEvent.Finalize.ERROR_INVALID_OUTPUT_OPTIONS -> "could not create the video file"
                            VideoRecordEvent.Finalize.ERROR_ENCODING_FAILED -> "encoder failed; try a lower resolution"
                            VideoRecordEvent.Finalize.ERROR_NO_VALID_DATA -> "recording too short"
                            else -> "error"
                        }
                        toast("Recording stopped: $reason (code ${ev.error})")
                        // These stops still leave a playable file (CameraX docs): keep it. Only other errors
                        // leave an empty or broken file, which is removed from the gallery.
                        // An encoder failure near the end can still leave a playable clip: check before
                        // deleting (GrapheneOS VideoCapturer). An empty file is never kept.
                        val out = ev.outputResults.outputUri.takeIf { it != android.net.Uri.EMPTY }
                        val bytes = ev.recordingStats.numBytesRecorded
                        val stopKeepsFile = ev.error == VideoRecordEvent.Finalize.ERROR_SOURCE_INACTIVE ||
                            ev.error == VideoRecordEvent.Finalize.ERROR_INSUFFICIENT_STORAGE ||
                            ev.error == VideoRecordEvent.Finalize.ERROR_DURATION_LIMIT_REACHED ||
                            ev.error == VideoRecordEvent.Finalize.ERROR_FILE_SIZE_LIMIT_REACHED
                        val maybePlayable = ev.error == VideoRecordEvent.Finalize.ERROR_ENCODING_FAILED ||
                            ev.error == VideoRecordEvent.Finalize.ERROR_RECORDER_ERROR ||
                            ev.error == VideoRecordEvent.Finalize.ERROR_UNKNOWN
                        when {
                            out == null -> {}
                            stopKeepsFile && bytes > 0 -> ui.update { it.copy(lastUri = out) }
                            maybePlayable && bytes > 0 -> runCatching {
                                io.execute {
                                    if (isPlayable(out)) ui.update { it.copy(lastUri = out) }
                                    else runCatching { app.contentResolver.delete(out, null, null) }
                                }
                            }
                            else -> runCatching { app.contentResolver.delete(out, null, null) }
                        }
                    }
                    else ui.update { it.copy(lastUri = ev.outputResults.outputUri) }
                }
                else -> {}
            }
        }
    }

    private fun isPlayable(uri: android.net.Uri): Boolean = runCatching {
        app.contentResolver.openFileDescriptor(uri, "r")?.use { pfd ->
            val r = android.media.MediaMetadataRetriever()
            try {
                r.setDataSource(pfd.fileDescriptor)
                r.extractMetadata(android.media.MediaMetadataRetriever.METADATA_KEY_HAS_VIDEO) != null
            } finally { runCatching { r.release() } }
        } ?: false
    }.getOrDefault(false)

    fun pauseResume() {
        val r = recording ?: return
        if (ui.value.paused) r.resume() else r.pause()
    }
}

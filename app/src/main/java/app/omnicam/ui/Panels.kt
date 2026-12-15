// SPDX-License-Identifier: GPL-3.0-or-later
// OmniCam — privacy-first open-source camera. Original code; see NOTICE.

package app.omnicam.ui

import android.hardware.camera2.CaptureRequest
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.clickable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.omnicam.camera.CameraEngine
import app.omnicam.model.CamUi
import app.omnicam.model.Readout
import app.omnicam.model.awbLabel
import app.omnicam.model.formatAperture
import app.omnicam.model.formatShutter
import app.omnicam.model.qualityLabel
import kotlin.math.roundToInt

@Composable
private fun ChipRow(content: @Composable () -> Unit) {
    Row(
        Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) { content() }
}

/** PHOTO mode row: Ultra HDR (where the phone supports it). */
@Composable
fun ExtensionRow(ui: CamUi, engine: CameraEngine) {
    if (ui.formats.none { it.name == "ULTRA_HDR" }) return
    ChipRow {
        ui.formats.filter { it.name == "ULTRA_HDR" }.forEach { f ->
            Chip(f.label, ui.format == f, enabled = !ui.busy) {
                engine.setFormat(if (ui.format == f) app.omnicam.model.PhotoFormat.JPEG else f)
            }
        }
    }
}

@Composable
fun ProPanel(ui: CamUi, readout: Readout, engine: CameraEngine) {
    val r = ui.ranges
    val m = ui.manual
    var section by rememberSaveable { mutableStateOf(ProSection.EXPOSURE) }
    // One section at a time (like stock "Pro" modes): the panel stays short on every screen size
    // instead of stacking every control and covering the viewfinder.
    Column(
        Modifier.fillMaxWidth().padding(horizontal = 12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        // Spread evenly when the tabs fit; scroll sideways with large font sizes instead of clipping "EXPOSURE"
        BoxWithConstraints(Modifier.fillMaxWidth()) {
        Row(
            Modifier.horizontalScroll(rememberScrollState()).widthIn(min = maxWidth),
            horizontalArrangement = Arrangement.SpaceEvenly,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            ProSection.entries.forEach { sec ->
                val on = section == sec
                Text(
                    sec.label,
                    color = if (on) Accent else Color.White.copy(alpha = 0.55f),
                    fontSize = 12.sp,
                    fontFamily = Dot,
                    maxLines = 1,
                    softWrap = false,
                    overflow = TextOverflow.Clip,
                    textAlign = TextAlign.Center,
                    modifier = Modifier.clickable { section = sec }.padding(horizontal = 8.dp, vertical = 6.dp),
                )
            }
        }
        }

        when (section) {
            ProSection.EXPOSURE -> {
                if (r == null) return@Column
                ChipRow {
                    Chip("Auto", !m.exposureManual) { engine.setExposureManual(false) }
                    Chip("Manual", m.exposureManual, enabled = r.manualSensor) { engine.setExposureManual(true) }
                }
                if (m.exposureManual && r.manualSensor) {
                    LabeledSlider("ISO", "${m.iso}", r.isoFrac(m.iso)) { engine.setIso(r.isoAt(it)) }
                    LabeledSlider("Shutter", formatShutter(m.exposureNs), r.expFrac(m.exposureNs)) { engine.setExposureNs(r.expAt(it)) }
                    if (r.variableAperture) {
                        ChipRow {
                            Text("Aperture", color = Color.White.copy(alpha = 0.8f), fontSize = 12.sp)
                            r.apertures.forEach { a -> Chip(formatAperture(a), m.aperture == a) { engine.setAperture(a) } }
                        }
                    }
                } else {
                    if (r.evSupported && r.evMax > r.evMin) {
                        LabeledSlider(
                            label = "EV compensation",
                            valueText = "%+.1f".format(java.util.Locale.US, m.evIndex * r.evStep),
                            value = m.evIndex.toFloat(),
                            valueRange = r.evMin.toFloat()..r.evMax.toFloat(),
                            steps = (r.evMax - r.evMin - 1).coerceAtLeast(0),
                        ) { engine.setEv(it.roundToInt()) }
                    }
                    if (readout.iso > 0) {
                        val ap = if (r.variableAperture && readout.aperture > 0f) " · ${formatAperture(readout.aperture)}" else ""
                        Text(
                            "Auto: ISO ${readout.iso} · ${formatShutter(readout.expNs)}$ap",
                            color = Color.White.copy(alpha = 0.6f), fontSize = 11.sp,
                        )
                    }
                }
                if (!r.manualSensor) {
                    Text("This camera does not allow manual ISO/shutter for other apps.", color = Color.Gray, fontSize = 11.sp)
                }
            }
            ProSection.FOCUS -> {
                if (r == null) return@Column
                ChipRow {
                    Chip("Autofocus", !m.focusManual) { engine.setFocusManual(false) }
                    Chip("Manual", m.focusManual, enabled = r.manualFocus) { engine.setFocusManual(true) }
                }
                if (m.focusManual && r.manualFocus) {
                    val d = m.focusDiopter
                    LabeledSlider(
                        label = "Focus distance",
                        valueText = if (d < 0.05f) "∞" else "${(100f / d).roundToInt()} cm",
                        value = d / r.minFocusDiopter,
                    ) { engine.setFocusDiopter(it * r.minFocusDiopter) }
                } else if (!r.manualFocus) {
                    Text("This camera has fixed focus or no manual focus.", color = Color.Gray, fontSize = 11.sp)
                }
            }
            ProSection.WB -> {
                val awbs = r?.awbModes?.filter { it != CaptureRequest.CONTROL_AWB_MODE_OFF }.orEmpty()
                if (awbs.size > 1) {
                    ChipRow { awbs.forEach { a -> Chip(awbLabel(a), m.awbMode == a) { engine.setAwb(a) } } }
                } else {
                    Text("White balance is automatic on this camera.", color = Color.Gray, fontSize = 11.sp)
                }
            }
            ProSection.FILE -> {
                ChipRow { ui.formats.forEach { f -> Chip(f.label, ui.format == f, enabled = !ui.busy) { engine.setFormat(f) } } }
            }
            ProSection.TOOLS -> {
                ChipRow {
                    Chip("Histogram", ui.scope.histogram) { engine.setScope(ui.scope.copy(histogram = !ui.scope.histogram)) }
                    Chip("Zebra", ui.scope.zebra) { engine.setScope(ui.scope.copy(zebra = !ui.scope.zebra)) }
                    Chip("Peaking", ui.scope.peaking) { engine.setScope(ui.scope.copy(peaking = !ui.scope.peaking)) }
                }
            }
        }
    }
}

enum class ProSection(val label: String) {
    EXPOSURE("EXPOSURE"), FOCUS("FOCUS"), WB("WB"), FILE("FILE"), TOOLS("TOOLS")
}

@Composable
fun VideoPanel(ui: CamUi, engine: CameraEngine, onMicToggle: (Boolean) -> Unit) {
    val v = ui.video
    ChipRow {
        v.qualities.forEach { q -> Chip(qualityLabel(q), v.quality == q, enabled = !ui.recording) { engine.setVideoQuality(q) } }
    }
    ChipRow {
        Chip("30 fps", v.fps == 30, enabled = !ui.recording) { engine.setVideoFps(30) }
        Chip("60 fps", v.fps == 60, enabled = v.fps60Ok && !ui.recording) { engine.setVideoFps(60) }
        Chip("HDR10 HLG", v.hdr, enabled = v.hdrOk && !ui.recording) { engine.setVideoHdr(!v.hdr) }
        Chip("Stabilize", v.stab && v.stabOk, enabled = v.stabOk && !ui.recording) { engine.setVideoStab(!v.stab) }
        Chip(if (v.mic) "Mic on" else "Mic off", v.mic, enabled = !ui.recording) { onMicToggle(!v.mic) }
    }
}

/** SLO-MO mode: resolution and capture frame rate. Playback is 30 fps, so 240 fps = 8x slower. */
@Composable
fun SlowMoPanel(ui: CamUi, engine: CameraEngine) {
    val sm = ui.slowMo
    if (sm.qualities.size > 1) {
        ChipRow {
            sm.qualities.forEach { q -> Chip(qualityLabel(q), sm.quality == q, enabled = !ui.recording) { engine.setSlowMoQuality(q) } }
        }
    }
    if (sm.rates.isNotEmpty()) {
        ChipRow {
            sm.rates.forEach { r -> Chip("$r fps", sm.fps == r, enabled = !ui.recording) { engine.setSlowMoFps(r) } }
        }
    }
    if (sm.fps > 0) {
        Text(
            "Plays back ${sm.fps / 30}× slower · no audio",
            color = Color.White.copy(alpha = 0.6f), fontSize = 11.sp,
        )
    }
}

/** NIGHT mode: no settings; the burst size and exposure are chosen from the scene. */
@Composable
fun NightPanel() {
    Text(
        "Night & HDR · several frames are merged · hold still for about 2 s",
        color = Color.White.copy(alpha = 0.65f), fontSize = 12.sp,
    )
}

/** TIME-LAPSE mode: no settings, like the iPhone. Speed adapts automatically. */
@Composable
fun TimelapsePanel(ui: CamUi) {
    Text(
        if (ui.recording) "Speed rises automatically the longer you record"
        else "Auto speed · the finished clip stays about 20–40 s",
        color = Color.White.copy(alpha = 0.65f), fontSize = 12.sp,
    )
}

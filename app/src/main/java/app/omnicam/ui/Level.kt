// SPDX-License-Identifier: GPL-3.0-or-later
// OmniCam — privacy-first open-source camera. Original code; see NOTICE.

package app.omnicam.ui

import android.content.Context
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import androidx.compose.foundation.Canvas
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import kotlin.math.abs

/**
 * Horizon level. The app is locked to portrait, so the accelerometer is enough:
 * roll = atan2(x, y). The line is turned by the roll (Compose: positive = clockwise), so it stays
 * parallel to the real horizon. Hidden when the phone lies almost flat or tilts more than 30°.
 */
@Composable
fun LevelOverlay(modifier: Modifier = Modifier) {
    val ctx = LocalContext.current
    var roll by remember { mutableFloatStateOf(0f) }
    var valid by remember { mutableStateOf(false) }

    DisposableEffect(Unit) {
        val sm = ctx.getSystemService(Context.SENSOR_SERVICE) as? SensorManager
        val sensor = sm?.getDefaultSensor(Sensor.TYPE_ACCELEROMETER)
        var smooth = 0f
        val listener = object : SensorEventListener {
            override fun onSensorChanged(e: SensorEvent) {
                // Roll, smoothing and visibility (hidden flat or past 30°) come from the Rust core
                val (next, ok) = app.omnicam.core.Core.level(e.values[0], e.values[1], smooth)
                smooth = next
                valid = ok
                if (abs(smooth - roll) > 0.15f) roll = smooth
            }
            override fun onAccuracyChanged(s: Sensor?, accuracy: Int) {}
        }
        if (sm != null && sensor != null) sm.registerListener(listener, sensor, SensorManager.SENSOR_DELAY_UI)
        onDispose { sm?.unregisterListener(listener) }
    }

    if (!valid) return
    Canvas(modifier) {
        val level = abs(roll) < 1f
        val color = if (level) Color(0xFF4CD964) else Color(0xFFFFCC00)
        val cx = size.width / 2f; val cy = size.height / 2f
        val half = size.width * 0.14f
        val gap = 14.dp.toPx()
        val sw = 2.dp.toPx()
        rotate(roll, Offset(cx, cy)) {
            drawLine(color, Offset(cx - gap - half, cy), Offset(cx - gap, cy), sw)
            drawLine(color, Offset(cx + gap, cy), Offset(cx + gap + half, cy), sw)
        }
        // fixed reference (parallel to the screen)
        drawLine(Color.White.copy(alpha = 0.6f), Offset(cx - gap, cy), Offset(cx + gap, cy), 1.dp.toPx())
    }
}

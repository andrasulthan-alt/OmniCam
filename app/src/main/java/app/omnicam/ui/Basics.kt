// SPDX-License-Identifier: GPL-3.0-or-later
// OmniCam — privacy-first open-source camera. Original code; see NOTICE.

package app.omnicam.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.animateDpAsState
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.IndicationNodeFactory
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.horizontalDrag
import androidx.compose.foundation.interaction.InteractionSource
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.progressSemantics
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.material.ripple.RippleAlpha
import androidx.compose.material.ripple.createRippleModifierNode
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.node.DelegatableNode
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.setProgress
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.LineHeightStyle
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.Velocity
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlin.math.roundToInt

/*
 * The few building blocks OmniCam needs, made from Compose foundation only, so the app does not ship
 * the whole Material 3 library for six components. Colours, sizes and touch feedback follow what
 * Material 3 drew with OmniCam's dark theme before, so the screens look the same.
 */

/** Text colour when none is given (white on OmniCam's black UI). */
val LocalContentColor = compositionLocalOf { Color.White }

private val SheetBg = Color(0xFF1D1B20)
private val Track = Color(0xFF2A2A2A)
private val Outline = Color(0xFF938F99)
private val SwitchOffTrack = Color(0xFF36343B)

/** Default text style: the 16 sp / 24 sp body style text had before. */
private val BodyStyle = TextStyle(
    fontSize = 16.sp,
    lineHeight = 24.sp,
    letterSpacing = 0.5.sp,
    fontWeight = FontWeight.Normal,
    lineHeightStyle = LineHeightStyle(LineHeightStyle.Alignment.Center, LineHeightStyle.Trim.None),
)

@Composable
fun Text(
    text: String,
    modifier: Modifier = Modifier,
    color: Color = Color.Unspecified,
    fontSize: TextUnit = TextUnit.Unspecified,
    fontStyle: FontStyle? = null,
    fontWeight: FontWeight? = null,
    fontFamily: FontFamily? = null,
    letterSpacing: TextUnit = TextUnit.Unspecified,
    textDecoration: TextDecoration? = null,
    textAlign: TextAlign? = null,
    lineHeight: TextUnit = TextUnit.Unspecified,
    overflow: TextOverflow = TextOverflow.Clip,
    softWrap: Boolean = true,
    maxLines: Int = Int.MAX_VALUE,
    minLines: Int = 1,
    onTextLayout: ((TextLayoutResult) -> Unit)? = null,
    style: TextStyle = BodyStyle,
) {
    val c = color.takeOrElse { style.color.takeOrElse { LocalContentColor.current } }
    BasicText(
        text = text,
        modifier = modifier,
        style = style.merge(
            TextStyle(
                color = c,
                fontSize = fontSize,
                fontWeight = fontWeight,
                textAlign = textAlign ?: style.textAlign,
                lineHeight = lineHeight,
                fontFamily = fontFamily,
                textDecoration = textDecoration,
                fontStyle = fontStyle,
                letterSpacing = letterSpacing,
            )
        ),
        onTextLayout = onTextLayout,
        overflow = overflow,
        softWrap = softWrap,
        maxLines = maxLines,
        minLines = minLines,
    )
}

private inline fun Color.takeOrElse(block: () -> Color): Color = if (this != Color.Unspecified) this else block()

/** Touch feedback: the same white ripple Material drew on OmniCam's dark UI. */
object OmniRipple : IndicationNodeFactory {
    private val alpha = RippleAlpha(draggedAlpha = 0.16f, focusedAlpha = 0.1f, hoveredAlpha = 0.08f, pressedAlpha = 0.1f)
    override fun create(interactionSource: InteractionSource): DelegatableNode =
        createRippleModifierNode(interactionSource, bounded = true, radius = Dp.Unspecified, color = { Color.White }, rippleAlpha = { alpha })
    override fun equals(other: Any?) = other === this
    override fun hashCode() = 7
}

/**
 * Slider: red handle and filled track on a dark track, dots for the steps. Tap or drag anywhere on
 * it; TalkBack can read and set the value.
 */
@Composable
fun Slider(
    value: Float,
    onValueChange: (Float) -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    valueRange: ClosedFloatingPointRange<Float> = 0f..1f,
    steps: Int = 0,
) {
    val lo = valueRange.start
    val hi = valueRange.endInclusive
    val span = (hi - lo).takeIf { it > 0f } ?: 1f
    val onChange by rememberUpdatedState(onValueChange)
    fun snap(v: Float): Float {
        val c = v.coerceIn(lo, hi)
        if (steps <= 0) return c
        val n = steps + 1
        return lo + ((c - lo) / span * n).roundToInt().toFloat() / n * span
    }
    val frac = ((value.coerceIn(lo, hi) - lo) / span)
    val active = if (enabled) Accent else Color.White.copy(alpha = 0.38f)
    val inactive = if (enabled) Track else Track.copy(alpha = 0.5f)
    Canvas(
        modifier
            .fillMaxWidth()
            .height(44.dp)
            .progressSemantics(value.coerceIn(lo, hi), valueRange, steps)
            .semantics {
                if (enabled) setProgress { v -> onChange(snap(v)); true }
            }
            .pointerInput(enabled, lo, hi, steps) {
                if (!enabled) return@pointerInput
                val pad = 2.dp.toPx()
                fun at(x: Float) = snap(lo + ((x - pad) / (size.width - 2 * pad)).coerceIn(0f, 1f) * span)
                awaitEachGesture {
                    val down = awaitFirstDown()
                    down.consume()
                    onChange(at(down.position.x))
                    horizontalDrag(down.id) { change ->
                        change.consume()
                        onChange(at(change.position.x))
                    }
                }
            },
    ) {
        val pad = 2.dp.toPx()
        val w = size.width - 2 * pad
        val cy = size.height / 2
        val th = 16.dp.toPx()
        val gap = 6.dp.toPx()
        val handleW = 4.dp.toPx()
        val x = pad + w * frac
        val r = CornerRadius(th / 2)
        val inner = CornerRadius(2.dp.toPx())
        // filled part, gap, handle, gap, empty part
        val leftEnd = x - handleW / 2 - gap
        if (leftEnd > pad) {
            drawRoundRect(active, Offset(pad, cy - th / 2), Size(leftEnd - pad, th), if (leftEnd - pad > th) r else inner)
        }
        val rightStart = x + handleW / 2 + gap
        if (rightStart < pad + w) {
            drawRoundRect(inactive, Offset(rightStart, cy - th / 2), Size(pad + w - rightStart, th), if (pad + w - rightStart > th) r else inner)
        }
        // step dots (and the end stop), like Material's
        val dot = 2.dp.toPx()
        if (steps > 0) {
            for (i in 0..steps + 1) {
                val dx = pad + w * i / (steps + 1)
                if (kotlin.math.abs(dx - x) < handleW / 2 + gap + dot) continue
                drawCircle(if (dx < x) Color.White.copy(alpha = 0.6f) else active, dot, Offset(dx.coerceIn(pad + th / 2, pad + w - th / 2), cy))
            }
        } else if (pad + w - rightStart > th) {
            drawCircle(active, dot, Offset(pad + w - th / 2, cy))
        }
        drawRoundRect(active, Offset(x - handleW / 2, cy - 22.dp.toPx()), Size(handleW, 44.dp.toPx()), CornerRadius(handleW / 2))
    }
}

/** On/off switch: red track with a white knob when on, outlined grey when off. */
@Composable
fun Switch(checked: Boolean, onCheckedChange: (Boolean) -> Unit, modifier: Modifier = Modifier, enabled: Boolean = true) {
    val knob by animateDpAsState(if (checked) 24.dp else 16.dp, tween(150), label = "knob")
    val pos by animateFloatAsState(if (checked) 1f else 0f, tween(150), label = "pos")
    Box(
        modifier
            .size(52.dp, 32.dp)
            .clip(CircleShape)
            .background(if (checked) Accent else SwitchOffTrack)
            .border(2.dp, if (checked) Accent else Outline, CircleShape)
            .toggleable(
                value = checked,
                enabled = enabled,
                role = Role.Switch,
                interactionSource = remember { MutableInteractionSource() },
                indication = OmniRipple,
                onValueChange = onCheckedChange,
            ),
    ) {
        // knob centre travels from 16 dp to 36 dp
        val centre = 16.dp + 20.dp * pos
        Box(
            Modifier
                .align(Alignment.CenterStart)
                .padding(start = centre - knob / 2)
                .size(knob)
                .clip(CircleShape)
                .background(if (checked) Color.White else Outline),
        )
    }
}

/**
 * Bottom sheet: slides up over a dimmed screen, closes with Back, a tap above it or a drag down
 * (also from the top of its scrolled content).
 */
@Composable
fun BottomSheet(onDismiss: () -> Unit, content: @Composable ColumnScope.() -> Unit) {
    val scope = rememberCoroutineScope()
    val offset = remember { Animatable(0f) }
    var height by remember { mutableIntStateOf(0) }
    var shown by remember { mutableStateOf(false) }
    var closing by remember { mutableStateOf(false) }
    val dismiss by rememberUpdatedState(onDismiss)
    fun close() {
        if (closing) return
        closing = true
        scope.launch {
            offset.animateTo(height.toFloat().coerceAtLeast(1f), tween(180))
            dismiss()
        }
    }
    fun settle(velocity: Float) {
        if (offset.value > height * 0.25f || velocity > 1500f) close()
        else scope.launch { offset.animateTo(0f, tween(180)) }
    }
    val nested = remember {
        object : NestedScrollConnection {
            // dragging up first pulls a half-closed sheet back up, then scrolls the content
            override fun onPreScroll(available: Offset, source: NestedScrollSource): Offset {
                if (available.y < 0 && offset.value > 0f) {
                    val used = maxOf(available.y, -offset.value)
                    scope.launch { offset.snapTo(offset.value + used) }
                    return Offset(0f, used)
                }
                return Offset.Zero
            }
            // dragging down past the top of the content moves the sheet
            override fun onPostScroll(consumed: Offset, available: Offset, source: NestedScrollSource): Offset {
                if (available.y > 0 && source == NestedScrollSource.UserInput) {
                    scope.launch { offset.snapTo(offset.value + available.y) }
                    return Offset(0f, available.y)
                }
                return Offset.Zero
            }
            override suspend fun onPreFling(available: Velocity): Velocity {
                if (offset.value > 0f) { settle(available.y); return available }
                return Velocity.Zero
            }
        }
    }
    Dialog(
        onDismissRequest = { close() },
        properties = DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false),
    ) {
        (LocalView.current.parent as? DialogWindowProvider)?.window?.let { w -> SideEffect { w.setDimAmount(0.32f) } }
        Box(
            // the sheet never goes under the status bar; a tap on the dimmed area closes it
            Modifier.fillMaxSize().pointerInput(Unit) { detectTapGestures { close() } }.statusBarsPadding(),
            contentAlignment = Alignment.BottomCenter,
        ) {
            Column(
                Modifier
                    .widthIn(max = 640.dp)
                    .fillMaxWidth()
                    .onSizeChanged {
                        height = it.height
                        if (!shown && it.height > 0) {
                            shown = true
                            scope.launch { offset.snapTo(it.height.toFloat()); offset.animateTo(0f, tween(250)) }
                        }
                    }
                    .graphicsLayer {
                        translationY = offset.value
                        alpha = if (shown) 1f else 0f
                    }
                    .clip(RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp))
                    .background(SheetBg)
                    .pointerInput(Unit) { detectTapGestures { } }   // taps on the sheet do not close it
                    .nestedScroll(nested),
            ) {
                // drag handle; dragging here moves the sheet directly
                Box(
                    Modifier
                        .fillMaxWidth()
                        .pointerInput(Unit) {
                            awaitEachGesture {
                                val down = awaitFirstDown()
                                var last = down.position.y
                                var lastT = down.uptimeMillis
                                var v = 0f
                                do {
                                    val ev = awaitPointerEvent()
                                    val ch = ev.changes.firstOrNull { it.id == down.id } ?: break
                                    val dy = ch.position.y - last
                                    val dt = (ch.uptimeMillis - lastT).coerceAtLeast(1L)
                                    v = dy / dt * 1000f
                                    last = ch.position.y; lastT = ch.uptimeMillis
                                    ch.consume()
                                    scope.launch { offset.snapTo((offset.value + dy).coerceAtLeast(0f)) }
                                } while (ch.pressed)
                                settle(v)
                            }
                        }
                        .padding(vertical = 22.dp),
                    contentAlignment = Alignment.Center,
                ) {
                    Box(Modifier.size(32.dp, 4.dp).clip(CircleShape).background(Color(0x66CAC4D0)))
                }
                content()
            }
        }
    }
}

/** Short message at the top of the screen for 4 s, like a snackbar. [onDone] runs after it hides. */
@Composable
fun MessageHost(message: String?, onDone: () -> Unit, modifier: Modifier = Modifier) {
    var text by remember { mutableStateOf("") }
    var visible by remember { mutableStateOf(false) }
    val done by rememberUpdatedState(onDone)
    LaunchedEffect(message) {
        if (message == null) return@LaunchedEffect
        text = message
        visible = true
        delay(4000)
        visible = false
        delay(150)
        done()
    }
    AnimatedVisibility(visible, modifier, enter = fadeIn(tween(150)), exit = fadeOut(tween(150))) {
        Box(
            Modifier
                .padding(12.dp)
                .fillMaxWidth()
                .heightIn(min = 48.dp)
                .clip(RoundedCornerShape(4.dp))
                .background(Color(0xFFE6E0E9))
                .padding(horizontal = 16.dp, vertical = 14.dp),
            contentAlignment = Alignment.CenterStart,
        ) {
            Text(text, color = Color(0xFF322F35), fontSize = 14.sp, lineHeight = 20.sp, letterSpacing = 0.25.sp)
        }
    }
}

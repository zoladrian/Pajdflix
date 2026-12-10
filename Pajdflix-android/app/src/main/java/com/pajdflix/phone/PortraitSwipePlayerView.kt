package com.pajdflix.phone

import android.content.Context
import android.graphics.Rect
import android.os.SystemClock
import android.view.GestureDetector
import android.view.MotionEvent
import android.view.View
import android.view.ViewConfiguration
import android.view.ViewGroup
import androidx.media3.ui.PlayerView
import kotlin.math.abs

/**
 * YouTube-like gestures on the video surface, while Media3 keeps exclusive ownership of
 * real chrome (play/pause, time bar, buttons). Video taps never go to Media3, so show/hide
 * and double-tap seek cannot fight the controller.
 */
@androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)
internal class PortraitSwipePlayerView(
    context: Context,
    private val gestures: PlayerGestureCallbacks,
) : PlayerView(context) {
    var swipeToMinimize = false
    var gesturesEnabled = true
        set(value) {
            if (field == value) return
            field = value
            if (!value) {
                cancelLongPressArm()
                endBoost()
                resetTouch()
                cancelTapDetection()
            }
        }

    private enum class Drag { NONE, WATCH, IGNORE, BRIGHTNESS, VOLUME, SCRUB, MINIMIZE, BOOST }

    private var drag = Drag.NONE
    private var downX = 0f
    private var downY = 0f
    private var lastY = 0f
    private var lastX = 0f
    private var longPressArmed = false
    private var boostActive = false
    private var gestureOwned = false
    private var passThrough = false
    private val slop = ViewConfiguration.get(context).scaledTouchSlop
    private val minimizeDistance = 64 * resources.displayMetrics.density
    private val longPressTimeout = ViewConfiguration.getLongPressTimeout().toLong()
    private val longPress = Runnable {
        if (!gesturesEnabled || drag != Drag.WATCH || !longPressArmed) return@Runnable
        longPressArmed = false
        boostActive = true
        gestureOwned = true
        drag = Drag.BOOST
        cancelTapDetection()
        gestures.onSpeedBoost(true)
    }

    private val detector = GestureDetector(context, object : GestureDetector.SimpleOnGestureListener() {
        override fun onDown(e: MotionEvent): Boolean = true

        override fun onSingleTapConfirmed(e: MotionEvent): Boolean {
            if (!gesturesEnabled || passThrough || gestureOwned) return false
            if (isControllerFullyVisible) hideController() else showController()
            return true
        }

        override fun onDoubleTap(e: MotionEvent): Boolean {
            if (!gesturesEnabled || passThrough) return false
            val width = width.coerceAtLeast(1)
            when {
                e.x < width / 3f -> gestures.onSeekDoubleTap(forward = false)
                e.x > width * 2f / 3f -> gestures.onSeekDoubleTap(forward = true)
                else -> {
                    // Center double-tap toggles playback like YouTube.
                    val current = player ?: return false
                    if (current.isPlaying) current.pause() else current.play()
                }
            }
            return true
        }
    }).apply { setIsLongpressEnabled(false) }

    override fun dispatchTouchEvent(event: MotionEvent): Boolean {
        if (!gesturesEnabled || inPictureInPictureModeCompat()) {
            endBoost()
            cancelLongPressArm()
            resetTouch()
            return super.dispatchTouchEvent(event)
        }
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                resetTouch()
                downX = event.x
                downY = event.y
                lastX = event.x
                lastY = event.y
                passThrough = hitsChrome(event.x, event.y)
                if (passThrough) return super.dispatchTouchEvent(event)
                drag = Drag.WATCH
                longPressArmed = true
                postDelayed(longPress, longPressTimeout)
                detector.onTouchEvent(event)
                return true
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                if (passThrough) return super.dispatchTouchEvent(event)
                cancelLongPressArm()
                endBoost()
                if (drag == Drag.BRIGHTNESS || drag == Drag.VOLUME || drag == Drag.SCRUB) {
                    gestures.onGestureFinished()
                }
                resetTouch()
                gestureOwned = true
                cancelTapDetection()
                return true
            }
            MotionEvent.ACTION_MOVE -> {
                if (passThrough) return super.dispatchTouchEvent(event)
                val dx = event.x - downX
                val dy = event.y - downY
                if (!gestureOwned && drag == Drag.WATCH && (abs(dx) > slop || abs(dy) > slop)) {
                    cancelLongPressArm()
                    drag = classifyDrag(dx, dy)
                    if (drag != Drag.WATCH) {
                        gestureOwned = true
                        cancelTapDetection()
                        when (drag) {
                            Drag.BRIGHTNESS -> gestures.onBrightnessDelta(0f)
                            Drag.VOLUME -> gestures.onVolumeDelta(0f)
                            Drag.SCRUB -> gestures.onScrubDelta(0f)
                            else -> Unit
                        }
                    }
                }
                when (drag) {
                    Drag.BRIGHTNESS, Drag.VOLUME -> {
                        val delta = adjustmentSwipeDelta(lastY, event.y, height)
                        if (delta != 0f) {
                            if (drag == Drag.BRIGHTNESS) gestures.onBrightnessDelta(delta)
                            else gestures.onVolumeDelta(delta)
                        }
                    }
                    Drag.SCRUB ->
                        gestures.onScrubDelta((event.x - lastX) / width.coerceAtLeast(1))
                    else -> Unit
                }
                lastY = event.y
                lastX = event.x
                if (!gestureOwned) detector.onTouchEvent(event)
                return true
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                if (passThrough) {
                    resetTouch()
                    return super.dispatchTouchEvent(event)
                }
                cancelLongPressArm()
                val wasMinimize = drag == Drag.MINIMIZE
                val vertical = event.y - downY
                val horizontal = abs(event.x - downX)
                if (event.actionMasked == MotionEvent.ACTION_UP &&
                    wasMinimize &&
                    swipeToMinimize &&
                    vertical >= minimizeDistance &&
                    vertical > horizontal * 1.25f
                ) {
                    gestures.onSwipeMinimize()
                }
                if (drag == Drag.BRIGHTNESS || drag == Drag.VOLUME || drag == Drag.SCRUB) {
                    gestures.onGestureFinished()
                }
                endBoost()
                val owned = gestureOwned
                resetTouch()
                // Swallow the tap confirmation if a drag/boost already owned the gesture.
                if (!owned) detector.onTouchEvent(event)
                return true
            }
        }
        return if (passThrough) super.dispatchTouchEvent(event) else true
    }

    private fun resetTouch() {
        drag = Drag.NONE
        gestureOwned = false
        passThrough = false
        longPressArmed = false
    }

    private fun classifyDrag(dx: Float, dy: Float): Drag {
        if (abs(dy) > abs(dx) * 1.25f) {
            if (swipeToMinimize && dy > slop && downY < adjustmentEdge(height)) {
                return Drag.MINIMIZE
            }
            if (!canStartAdjustmentSwipe(downY, height)) return Drag.IGNORE
            return if (downX < width / 2f) Drag.BRIGHTNESS else Drag.VOLUME
        }
        if (abs(dx) > slop) return Drag.SCRUB
        return Drag.WATCH
    }

    private fun cancelTapDetection() {
        val now = SystemClock.uptimeMillis()
        val cancel = MotionEvent.obtain(now, now, MotionEvent.ACTION_CANCEL, 0f, 0f, 0)
        detector.onTouchEvent(cancel)
        cancel.recycle()
    }

    private fun cancelLongPressArm() {
        longPressArmed = false
        removeCallbacks(longPress)
    }

    private fun endBoost() {
        if (!boostActive) return
        boostActive = false
        gestures.onSpeedBoost(false)
    }

    private fun hitsChrome(x: Float, y: Float): Boolean {
        if (!isControllerFullyVisible) return false
        val controller = findViewById<View>(androidx.media3.ui.R.id.exo_controller) ?: return false
        return hitsClickable(controller, x, y, Rect())
    }

    private fun hitsClickable(view: View, x: Float, y: Float, bounds: Rect): Boolean {
        if (view.visibility != View.VISIBLE || view.alpha <= 0f) return false
        view.getDrawingRect(bounds)
        offsetDescendantRectToMyCoords(view, bounds)
        if (view.id == androidx.media3.ui.R.id.exo_progress) {
            // Slightly taller hit target — YouTube’s scrubber is easier to grab than the thin bar.
            bounds.inset(0, (-12 * resources.displayMetrics.density).toInt())
        }
        if (!bounds.contains(x.toInt(), y.toInt())) return false
        if (view.isClickable || view is android.widget.SeekBar ||
            view.id == androidx.media3.ui.R.id.exo_progress
        ) {
            return true
        }
        if (view is ViewGroup) {
            for (index in 0 until view.childCount) {
                if (hitsClickable(view.getChildAt(index), x, y, Rect())) return true
            }
        }
        return false
    }

    private fun inPictureInPictureModeCompat(): Boolean =
        (context as? android.app.Activity)?.isInPictureInPictureMode == true
}

private fun adjustmentEdge(height: Int): Float = height * 15 / 100f

internal fun canStartAdjustmentSwipe(y: Float, height: Int): Boolean {
    val edge = adjustmentEdge(height)
    return y >= edge && y < height - edge
}

internal fun adjustmentSwipeDelta(previousY: Float, currentY: Float, height: Int): Float {
    if (height <= 0) return 0f
    val top = adjustmentEdge(height)
    val bottom = height - top
    return (previousY.coerceIn(top, bottom) - currentY.coerceIn(top, bottom)) / height
}

internal interface PlayerGestureCallbacks {
    fun onSeekDoubleTap(forward: Boolean)
    fun onBrightnessDelta(fraction: Float)
    fun onVolumeDelta(fraction: Float)
    fun onScrubDelta(fraction: Float)
    fun onSpeedBoost(active: Boolean)
    fun onSwipeMinimize()
    fun onGestureFinished()
}

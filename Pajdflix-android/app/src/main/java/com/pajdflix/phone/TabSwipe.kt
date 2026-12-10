package com.pajdflix.phone

import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.unit.dp
import kotlin.math.abs

/** Apply to the fixed header only, so gestures starting on a list belong to that list. */
@Composable
internal fun tabSwipeHeader(onSwipe: (Int) -> Unit): Modifier {
    val swipe by rememberUpdatedState(onSwipe)
    return Modifier.pointerInput(Unit) {
        val distanceThreshold = 64.dp.toPx()
        val touchSlop = viewConfiguration.touchSlop
        awaitEachGesture {
            val down = awaitFirstDown(requireUnconsumed = false)
            var horizontal = false
            while (true) {
                val event = awaitPointerEvent()
                val pointer = event.changes.singleOrNull() ?: break
                if (pointer.id != down.id || pointer.isConsumed) break

                val delta = pointer.position - down.position
                val mostlyHorizontal = abs(delta.x) > abs(delta.y) * 1.25f
                if (!horizontal) {
                    if (abs(delta.y) > touchSlop && !mostlyHorizontal) break
                    horizontal = mostlyHorizontal && abs(delta.x) > touchSlop
                }

                if (!pointer.pressed) {
                    if (horizontal && mostlyHorizontal && abs(delta.x) >= distanceThreshold) {
                        swipe(if (delta.x < 0f) 1 else -1)
                    }
                    break
                }
                if (horizontal) pointer.consume()
            }
        }
    }
}

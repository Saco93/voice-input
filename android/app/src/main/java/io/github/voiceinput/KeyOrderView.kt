package io.github.voiceinput

import android.animation.ValueAnimator
import android.content.Context
import android.view.HapticFeedbackConstants
import android.view.MotionEvent
import android.widget.ImageButton
import android.widget.ImageView
import android.widget.LinearLayout
import kotlin.math.roundToInt

/** Non-clickable copies let the user drag the same icons without triggering the keys. */
internal class KeyOrderView(context: Context, private val move: (Int, Int) -> Unit) : LinearLayout(context) {
    private var source = -1
    private var destination = -1
    private var downY = 0f

    init {
        orientation = VERTICAL
        visibility = GONE
    }

    fun show(keys: List<ImageButton>, size: Int, gap: Int) {
        reset()
        removeAllViews()
        keys.forEachIndexed { index, key ->
            val row = ImageView(context).apply {
                contentDescription = key.contentDescription
                scaleType = key.scaleType
                setImageDrawable(key.drawable.constantState?.newDrawable(resources)?.mutate())
                colorFilter = key.colorFilter
                background = key.background.constantState?.newDrawable(resources)?.mutate()
            }
            addView(row, LayoutParams(size, size).apply {
                if (index > 0) topMargin = gap
            })
        }
        visibility = VISIBLE
    }

    fun close() {
        reset()
        visibility = GONE
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (visibility != VISIBLE || childCount < 2) return false
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                source = (0 until childCount).firstOrNull { index ->
                    val child = getChildAt(index)
                    event.y >= child.top && event.y < child.bottom
                } ?: return false
                destination = source
                downY = event.y
                getChildAt(source).apply {
                    translationZ = dp(6).toFloat()
                    isPressed = true
                }
            }
            MotionEvent.ACTION_MOVE -> {
                if (source < 0) return true
                val stride = getChildAt(1).top - getChildAt(0).top
                if (stride <= 0) return true
                val delta = (event.y - downY).coerceIn(-source * stride.toFloat(), (childCount - 1 - source) * stride.toFloat())
                getChildAt(source).translationY = delta
                val next = source + (delta / stride).roundToInt()
                if (next == destination) return true
                destination = next
                performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK)
                for (i in 0 until childCount) {
                    if (i == source) continue
                    val offset = when {
                        i > source && i <= destination -> -stride
                        i < source && i >= destination -> stride
                        else -> 0
                    }.toFloat()
                    val row = getChildAt(i)
                    if (isShown && ValueAnimator.areAnimatorsEnabled()) {
                        row.animate().translationY(offset).setDuration(110).start()
                    } else row.translationY = offset
                }
            }
            MotionEvent.ACTION_UP -> {
                val from = source
                val to = destination
                reset()
                if (from >= 0 && from != to) move(from, to)
            }
            MotionEvent.ACTION_CANCEL, MotionEvent.ACTION_POINTER_DOWN -> reset()
        }
        return true
    }

    private fun reset() {
        source = -1
        destination = -1
        for (i in 0 until childCount) {
            getChildAt(i).apply {
                animate().cancel()
                isPressed = false
                translationY = 0f
                translationZ = 0f
            }
        }
    }

    override fun onDetachedFromWindow() {
        reset()
        super.onDetachedFromWindow()
    }
}

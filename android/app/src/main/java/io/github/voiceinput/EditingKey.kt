package io.github.voiceinput

import android.content.Context
import android.icu.text.BreakIterator
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.InputType
import android.view.HapticFeedbackConstants
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.ViewConfiguration
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.ExtractedTextRequest
import android.view.inputmethod.InputConnection
import android.widget.ImageButton
import kotlin.math.abs
import kotlin.math.sign

/** Enter stays a line break in chat and never dispatches an explicit Send action. */
internal class EditorActions(info: EditorInfo, chat: Boolean) {
    private val action = info.imeOptions and EditorInfo.IME_MASK_ACTION
    private val multiline = info.inputType and InputType.TYPE_MASK_CLASS == InputType.TYPE_CLASS_TEXT &&
        info.inputType and InputType.TYPE_TEXT_FLAG_MULTI_LINE != 0
    private val noEnterAction = info.imeOptions and EditorInfo.IME_FLAG_NO_ENTER_ACTION != 0
    val insertNewline = action == EditorInfo.IME_ACTION_SEND ||
        (chat && (action <= EditorInfo.IME_ACTION_NONE || action == EditorInfo.IME_ACTION_DONE)) ||
        (multiline && (noEnterAction || action <= EditorInfo.IME_ACTION_NONE))
    val enterId = action.takeUnless { insertNewline || noEnterAction || it <= EditorInfo.IME_ACTION_NONE }
}

/** A press belongs to the editor that was active when the finger went down. */
internal class EditingKey(
    context: Context,
    val kind: Kind,
    private val activeEditor: () -> InputConnection?,
) : ImageButton(context, null, 0) {
    enum class Kind(val icon: Int, val label: String) {
        SPACE(R.drawable.ic_space_bar, "空格，长按后左右滑动可移动光标"),
        BACKSPACE(R.drawable.ic_backspace, "退格，长按连续删除"),
        ENTER(R.drawable.ic_keyboard_return, "回车"),
    }
    var actions: EditorActions? = null

    private val main = Handler(Looper.getMainLooper())
    private val step = 10f * resources.displayMetrics.density
    private val slop = ViewConfiguration.get(context).scaledTouchSlop
    private var pressedEditor: InputConnection? = null
    private var held = false
    private var anchorX = 0f
    private var edgeDirection = 0

    init {
        isClickable = true
        isFocusable = true
        isSaveEnabled = false
        contentDescription = kind.label
        setImageResource(kind.icon)
        setCursorMode(false)
    }

    private fun setCursorMode(active: Boolean) {
        val ink = context.getColor(if (active) R.color.keyboard_on_primary else R.color.keyboard_on_surface)
        val fill = context.getColor(if (active) R.color.keyboard_primary else R.color.keyboard_key)
        styleKey(fill, ink)
    }

    private val hold = object : Runnable {
        override fun run() {
            val editor = pressedEditor ?: return
            if (editor !== activeEditor()) return release()
            if (!held) {
                held = true
                performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
            }
            if (kind == Kind.SPACE) {
                parent?.requestDisallowInterceptTouchEvent(true)
                setCursorMode(true)
            } else if (kind == Kind.BACKSPACE && sendKey(editor, KeyEvent.KEYCODE_DEL)) {
                main.postDelayed(this, 80L)
            }
        }
    }

    fun setAvailable(available: Boolean) {
        if (!available) release()
        isEnabled = available
        alpha = if (available) 1f else 0.38f
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (!isEnabled) return false
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                val editor = activeEditor() ?: return false
                pressedEditor = editor
                drawableHotspotChanged(event.x, event.y)
                isPressed = true
                anchorX = event.x
                if (kind == Kind.SPACE || kind == Kind.BACKSPACE) {
                    main.postDelayed(hold, ViewConfiguration.getLongPressTimeout().toLong())
                }
            }
            MotionEvent.ACTION_MOVE -> {
                val editor = pressedEditor ?: return true
                if (editor !== activeEditor()) {
                    release()
                } else if (held && kind == Kind.SPACE) {
                    scrub(editor, event.x)
                } else if (event.x < -slop || event.x > width + slop ||
                    event.y < -slop || event.y > height + slop
                ) {
                    release()
                } else {
                    anchorX = event.x
                }
            }
            MotionEvent.ACTION_UP -> {
                val tap = !held && pressedEditor != null && pressedEditor === activeEditor()
                release()
                if (tap) performClick()
            }
            MotionEvent.ACTION_CANCEL, MotionEvent.ACTION_POINTER_DOWN -> release()
        }
        return true
    }

    override fun performClick(): Boolean {
        if (!isEnabled) return false
        val editor = activeEditor() ?: return false
        super.performClick()
        performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
        val current = actions
        return try {
            when (kind) {
                Kind.SPACE -> editor.commitText(" ", 1)
                Kind.BACKSPACE -> sendKey(editor, KeyEvent.KEYCODE_DEL)
                Kind.ENTER -> when {
                    current?.insertNewline == true -> editor.commitText("\n", 1)
                    current?.enterId != null -> editor.performEditorAction(current.enterId)
                    else -> sendKey(editor, KeyEvent.KEYCODE_ENTER)
                }
            }
        } catch (_: RuntimeException) {
            false
        }
    }

    // Arrow keys can transfer focus to another view at either edge. Move only the selection.
    private fun scrub(editor: InputConnection, x: Float) {
        val delta = x - anchorX
        if (delta * edgeDirection > 0) {
            // Discard even a fraction of a step of overshoot so reversal starts here.
            anchorX = x
            return
        }
        val steps = (delta / step).toInt()
        if (steps == 0) return
        try {
            val window = maxOf(64, abs(steps) * 2)
            val nearby = if (Build.VERSION.SDK_INT >= 31) editor.getSurroundingText(window, window, 0) else null
            val text: CharSequence
            val offset: Int
            val start: Int
            val end: Int
            if (nearby != null && nearby.offset >= 0) {
                text = nearby.text
                offset = nearby.offset
                start = nearby.selectionStart
                end = nearby.selectionEnd
            } else {
                // Older editors can return surrounding text without an absolute offset.
                val request = ExtractedTextRequest().apply { hintMaxChars = window * 2 }
                val extracted = editor.getExtractedText(request, 0) ?: return
                text = extracted.text ?: return
                offset = extracted.startOffset
                start = extracted.selectionStart
                end = extracted.selectionEnd
            }
            if (offset < 0 || start !in 0..text.length || end !in 0..text.length) return

            // The first step collapses a selection. Subsequent steps follow whole graphemes.
            val left = steps < 0
            val edge = if (left) 0 else text.length
            var cursor = if (left) minOf(start, end) else maxOf(start, end)
            val characters = BreakIterator.getCharacterInstance()
            characters.setText(text.toString())
            val moves = abs(steps) - if (start == end) 0 else 1
            for (i in 0 until moves) {
                if (cursor == edge) break
                cursor = if (left) characters.preceding(cursor) else characters.following(cursor)
            }
            if (editor !== activeEditor()) return
            val position = offset + cursor
            if ((start != cursor || end != cursor) && !editor.setSelection(position, position)) return
            edgeDirection = if (cursor == edge) steps.sign else 0
            anchorX = if (cursor == edge) x else anchorX + steps * step
        } catch (_: RuntimeException) {
            // The editor may have closed while the gesture was in progress.
            release()
        }
    }

    private fun release() {
        main.removeCallbacks(hold)
        edgeDirection = 0
        if (held && kind == Kind.SPACE) {
            parent?.requestDisallowInterceptTouchEvent(false)
            setCursorMode(false)
        }
        held = false
        pressedEditor = null
        isPressed = false
    }

    override fun onDetachedFromWindow() {
        release()
        super.onDetachedFromWindow()
    }

    // Let the editor handle hardware-style Enter and backspace over selections and emoji.
    private fun sendKey(editor: InputConnection, code: Int): Boolean {
        val now = SystemClock.uptimeMillis()
        val down = KeyEvent(now, now, KeyEvent.ACTION_DOWN, code, 0, 0,
            KeyCharacterMap.VIRTUAL_KEYBOARD, 0, KeyEvent.FLAG_SOFT_KEYBOARD or KeyEvent.FLAG_KEEP_TOUCH_MODE)
        return try {
            // The editor can consume DOWN and ignore UP after it has already edited the text.
            val accepted = editor.sendKeyEvent(down)
            editor.sendKeyEvent(KeyEvent.changeAction(down, KeyEvent.ACTION_UP))
            accepted
        } catch (_: RuntimeException) {
            false
        }
    }
}

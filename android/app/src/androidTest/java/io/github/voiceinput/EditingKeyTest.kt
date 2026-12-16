package io.github.voiceinput

import android.os.SystemClock
import android.text.InputType
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.ViewConfiguration
import android.view.ViewGroup
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputConnectionWrapper
import android.widget.EditText
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class EditingKeyTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context = instrumentation.targetContext
    private val density = context.resources.displayMetrics.density
    private val holdMillis = ViewConfiguration.getLongPressTimeout().toLong()

    // Dispatch to an isolated in-memory EditText, never the foreground app's editor.
    private class Editor(val field: EditText) : InputConnectionWrapper(
        field.onCreateInputConnection(EditorInfo()), false,
    ) {
        // EditText can return false on key-up even after applying the key-down.
        override fun sendKeyEvent(event: KeyEvent): Boolean = field.dispatchKeyEvent(event)
    }

    private fun editor(value: String): Editor {
        val field = EditText(context)
        field.layoutParams = ViewGroup.LayoutParams(1000, 300)
        field.setText(value)
        field.measure(View.MeasureSpec.makeMeasureSpec(1000, View.MeasureSpec.EXACTLY),
            View.MeasureSpec.makeMeasureSpec(300, View.MeasureSpec.EXACTLY))
        field.layout(0, 0, 1000, 300)
        field.setSelection(value.length)
        return Editor(field)
    }

    private fun key(kind: EditingKey.Kind, active: () -> InputConnection?): EditingKey =
        EditingKey(context, kind, active).apply { layout(0, 0, dp(52), dp(52)) }

    private fun EditingKey.touch(action: Int, offset: Int = 0) {
        val now = SystemClock.uptimeMillis()
        val event = MotionEvent.obtain(now, now, action, width / 2f + offset * density, height / 2f, 0)
        try { dispatchTouchEvent(event) } finally { event.recycle() }
    }

    private fun EditingKey.tap() {
        touch(MotionEvent.ACTION_DOWN)
        touch(MotionEvent.ACTION_UP)
    }

    @Test fun enterInChatInsertsNewlineEvenWhenEditorRequestsSend() = instrumentation.runOnMainSync {
        val connection = editor("甲乙")
        val requests = mutableListOf<Int>()
        val host = object : InputConnectionWrapper(connection, false) {
            override fun performEditorAction(editorAction: Int): Boolean {
                requests.add(editorAction)
                return false
            }
            override fun sendKeyEvent(event: KeyEvent): Boolean = error("Unexpected physical key")
        }
        val info = EditorInfo().apply {
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE
            imeOptions = EditorInfo.IME_ACTION_SEND or EditorInfo.IME_FLAG_NO_ENTER_ACTION
        }
        val enter = key(EditingKey.Kind.ENTER) { host }
        connection.field.setSelection(1)
        enter.actions = EditorActions(info, chat = false)
        enter.tap()
        info.imeOptions = EditorInfo.IME_ACTION_SEND
        enter.actions = EditorActions(info, chat = true)
        enter.tap()
        assertEquals("甲\n\n乙", connection.field.text.toString())
        assertTrue(requests.isEmpty())
        enter.touch(MotionEvent.ACTION_DOWN)
        enter.setAvailable(false)
        enter.setAvailable(true)
        enter.touch(MotionEvent.ACTION_UP)
        assertEquals("甲\n\n乙", connection.field.text.toString())
    }

    @Test fun multilineDoneWithNoEnterActionInsertsNewline() {
        val info = EditorInfo().apply {
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES or
                InputType.TYPE_TEXT_FLAG_MULTI_LINE
            imeOptions = EditorInfo.IME_ACTION_DONE or EditorInfo.IME_FLAG_NO_ENTER_ACTION
        }
        for (chat in listOf(true, false)) {
            val actions = EditorActions(info, chat)
            assertTrue(actions.insertNewline)
            assertEquals(null, actions.enterId)
        }
    }

    @Test fun enterUsesRequestedActionOrAnEnterKeyPair() = instrumentation.runOnMainSync {
        val events = mutableListOf<Int>()
        val requests = mutableListOf<Int>()
        val host = object : InputConnectionWrapper(editor(""), false) {
            override fun performEditorAction(editorAction: Int) = requests.add(editorAction)
            override fun sendKeyEvent(event: KeyEvent): Boolean {
                assertEquals(KeyEvent.KEYCODE_ENTER, event.keyCode)
                return events.add(event.action)
            }
        }
        val enter = key(EditingKey.Kind.ENTER) { host }
        val info = EditorInfo().apply { imeOptions = EditorInfo.IME_ACTION_SEARCH }
        enter.actions = EditorActions(info, chat = true)
        enter.tap()
        assertEquals(listOf(EditorInfo.IME_ACTION_SEARCH), requests)
        assertTrue(events.isEmpty())
        info.imeOptions = EditorInfo.IME_ACTION_NONE
        enter.actions = EditorActions(info, chat = false)
        enter.tap()
        assertEquals(listOf(KeyEvent.ACTION_DOWN, KeyEvent.ACTION_UP), events)
    }

    @Test fun tapEditsSelectionsAndDeletesWholeEmoji() = instrumentation.runOnMainSync {
        val connection = editor("甲😀乙")
        val delete = key(EditingKey.Kind.BACKSPACE) { connection }
        val space = key(EditingKey.Kind.SPACE) { connection }
        connection.field.setSelection(3)
        delete.tap()
        assertEquals("甲乙", connection.field.text.toString())
        space.tap()
        assertEquals("甲 乙", connection.field.text.toString())
        connection.field.setSelection(0, 2)
        delete.tap()
        assertEquals("乙", connection.field.text.toString())
    }

    @Test fun longPressScrubsBothWaysWithoutInsertingSpace() {
        lateinit var connection: Editor
        lateinit var space: EditingKey
        instrumentation.runOnMainSync {
            connection = editor("今天去公园")
            space = key(EditingKey.Kind.SPACE) { connection }
            space.touch(MotionEvent.ACTION_DOWN)
        }
        SystemClock.sleep(holdMillis + 80)
        instrumentation.runOnMainSync {
            assertTrue(space.drawable != null)
            space.touch(MotionEvent.ACTION_MOVE, -4)
            assertEquals(5, connection.field.selectionStart)
            space.touch(MotionEvent.ACTION_MOVE, -31)
            assertEquals(2, connection.field.selectionStart)
            space.touch(MotionEvent.ACTION_MOVE, -19)
            assertEquals(3, connection.field.selectionStart)
            space.touch(MotionEvent.ACTION_UP, -19)
            assertEquals("今天去公园", connection.field.text.toString())
            key(EditingKey.Kind.BACKSPACE) { connection }.tap()
            connection.commitText("逛", 1)
            assertEquals("今天逛公园", connection.field.text.toString())
        }
    }

    @Test fun overshootingEitherEdgeKeepsFocusAndReversesOnTheSamePress() {
        lateinit var connection: Editor
        lateinit var space: EditingKey
        var focused = true
        instrumentation.runOnMainSync {
            connection = editor("甲😀乙")
            // Model a host that moves focus when an arrow escapes the text field.
            val host = object : InputConnectionWrapper(connection, false) {
                override fun sendKeyEvent(event: KeyEvent): Boolean {
                    val field = connection.field
                    if (event.action == KeyEvent.ACTION_DOWN &&
                        ((event.keyCode == KeyEvent.KEYCODE_DPAD_LEFT && field.selectionStart == 0) ||
                            (event.keyCode == KeyEvent.KEYCODE_DPAD_RIGHT && field.selectionEnd == field.length()))
                    ) focused = false
                    return super.sendKeyEvent(event)
                }
            }
            space = key(EditingKey.Kind.SPACE) { if (focused) host else null }
            space.touch(MotionEvent.ACTION_DOWN)
        }
        SystemClock.sleep(holdMillis + 80)
        instrumentation.runOnMainSync {
            space.touch(MotionEvent.ACTION_MOVE, -67)
            assertEquals(0, connection.field.selectionStart)
            assertTrue("Left overshoot must not move focus", focused)
            space.touch(MotionEvent.ACTION_MOVE, -71)
            space.touch(MotionEvent.ACTION_MOVE, -61)
            assertEquals(1, connection.field.selectionStart)
            space.touch(MotionEvent.ACTION_MOVE, -51)
            assertEquals(3, connection.field.selectionStart)
            space.touch(MotionEvent.ACTION_MOVE, 26)
            assertEquals(4, connection.field.selectionStart)
            space.touch(MotionEvent.ACTION_MOVE, 42)
            assertTrue("Right overshoot must not move focus", focused)
            space.touch(MotionEvent.ACTION_MOVE, 32)
            assertEquals(3, connection.field.selectionStart)
            space.touch(MotionEvent.ACTION_UP, 32)
            assertEquals("甲😀乙", connection.field.text.toString())
        }
    }

    @Test fun cancelOrChangeOfEditorStopsDeletion() {
        lateinit var current: Editor
        lateinit var delete: EditingKey
        instrumentation.runOnMainSync {
            current = editor("abcdefghij")
            delete = key(EditingKey.Kind.BACKSPACE) { current }
            delete.touch(MotionEvent.ACTION_DOWN)
        }
        SystemClock.sleep(holdMillis + 180)
        instrumentation.runOnMainSync {
            assertTrue(current.field.length() <= 8)
            current = editor("新的输入框")
        }
        SystemClock.sleep(120)
        instrumentation.runOnMainSync {
            delete.touch(MotionEvent.ACTION_UP)
            delete.touch(MotionEvent.ACTION_DOWN)
            delete.touch(MotionEvent.ACTION_CANCEL)
            delete.touch(MotionEvent.ACTION_DOWN)
            delete.setAvailable(false)
            delete.setAvailable(true)
            delete.touch(MotionEvent.ACTION_UP)
        }
        SystemClock.sleep(holdMillis + 80)
        instrumentation.runOnMainSync { assertEquals("新的输入框", current.field.text.toString()) }
    }
}

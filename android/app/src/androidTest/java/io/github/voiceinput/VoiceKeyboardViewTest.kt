package io.github.voiceinput

import android.animation.ValueAnimator
import android.content.Context
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Rect
import android.os.Build
import android.os.SystemClock
import android.text.Spanned
import android.text.TextPaint
import android.text.style.CharacterStyle
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputConnectionWrapper
import android.widget.EditText
import android.widget.ImageView
import android.widget.ScrollView
import android.widget.TextView
import androidx.test.platform.app.InstrumentationRegistry
import io.github.voiceinput.VoiceInputService.Phase
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.UUID

class VoiceKeyboardViewTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val preferenceName = "keyboard-test-${UUID.randomUUID()}"
    private val chat = EditorActions(EditorInfo(), chat = true)

    @After fun clearTestLayout() {
        instrumentation.targetContext.deleteSharedPreferences(preferenceName)
    }

    private fun keyboard(width: Int, landscape: Boolean = false, editor: InputConnection? = null): VoiceKeyboardView {
        val base = instrumentation.targetContext
        val config = Configuration(base.resources.configuration).apply {
            screenWidthDp = width
            screenHeightDp = if (landscape) 410 else 820
            orientation = if (landscape) Configuration.ORIENTATION_LANDSCAPE else Configuration.ORIENTATION_PORTRAIT
        }
        val preferences = base.getSharedPreferences(preferenceName, Context.MODE_PRIVATE)
        return VoiceKeyboardView(base.createConfigurationContext(config), preferences) { editor }
    }

    private fun VoiceKeyboardView.layoutAtWidth() {
        measure(View.MeasureSpec.makeMeasureSpec(dp(resources.configuration.screenWidthDp), View.MeasureSpec.EXACTLY),
            View.MeasureSpec.makeMeasureSpec(dp(resources.configuration.screenHeightDp), View.MeasureSpec.AT_MOST))
        layout(0, 0, measuredWidth, measuredHeight)
    }

    private fun VoiceKeyboardView.bounds(child: View) = Rect().apply {
        // The visible rectangle starts at scrollY in a scrolled view's own coordinates.
        child.getDrawingRect(this)
        offsetDescendantRectToMyCoords(child, this)
    }

    private fun View.descendants(): List<View> {
        if (this !is ViewGroup) return listOf(this)
        return (0 until childCount).flatMap { getChildAt(it).descendants() }
    }

    private fun VoiceKeyboardView.field(text: String) = descendants().filterIsInstance<TextView>().single {
        it.text.toString() == text
    }

    private fun VoiceKeyboardView.key(kind: EditingKey.Kind) = descendants().filterIsInstance<EditingKey>().single {
        it.kind == kind
    }

    private fun VoiceKeyboardView.startSorting() {
        more.performClick()
        layoutAtWidth()
        assertEquals(View.VISIBLE, (customize.parent as View).visibility)
        customize.performClick()
        layoutAtWidth()
        assertEquals(View.VISIBLE, sorter.visibility)
        assertEquals(View.GONE, swap.visibility)
    }

    @Test fun iconKeysStayCompactAcrossDictationAndLongPreviews() = instrumentation.runOnMainSync {
        for (view in listOf(keyboard(320), keyboard(412), keyboard(780, landscape = true))) {
            view.render(Phase.IDLE, true, chat, false, false, "", "")
            view.layoutAtWidth()
            val height = view.height
            val landscape = view.resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE
            val keySize = view.dp(if (landscape) 48 else 52)
            assertEquals(4 * keySize + 3 * view.dp(6) + 2 * view.dp(if (landscape) 4 else 8), height)
            val keys = view.descendants().filterIsInstance<EditingKey>()
            assertEquals(3, keys.size)
            val positions = (keys + view.action).map { view.bounds(it) }
            assertEquals(1, positions.map { it.centerX() }.distinct().size)
            assertTrue(positions.sortedBy { it.top }.zipWithNext().all { (a, b) -> a.bottom < b.top })
            assertTrue(view.descendants().filterIsInstance<TextView>().none { it.text == "聊天输入" })
            for (phase in listOf(Phase.STARTING, Phase.RECORDING, Phase.FINISHING, Phase.IDLE)) {
                val text = "转录预览。".repeat(80)
                view.render(phase, true, chat, false, true, "", text)
                view.layoutAtWidth()
                assertEquals(height, view.height)
                assertEquals(positions, (keys + view.action).map { view.bounds(it) })
                val preview = view.bounds(view.field(text).parent as View)
                val divider = view.bounds(view.swap.parent as View)
                assertTrue(preview.width() > view.width / 2)
                assertEquals(divider.top + view.dp(48), preview.top)
                if (phase == Phase.RECORDING) {
                    val timer = view.bounds(view.field("00:00 / 05:00"))
                    assertEquals(divider.top, timer.top)
                    assertEquals(timer.bottom, preview.top)
                }
                assertEquals(preview.right, divider.left)
                assertEquals(divider.right, view.bounds(view.action).left)
                assertEquals(phase == Phase.IDLE, view.swap.visibility == View.VISIBLE)
                assertEquals(phase == Phase.IDLE, (view.recent.parent as View).visibility == View.VISIBLE)
                assertEquals(phase != Phase.FINISHING, view.action.isEnabled)
                assertEquals(phase != Phase.IDLE, (view.cancel.parent as View).visibility == View.VISIBLE)
                assertTrue(keys.all { it.isEnabled && it.alpha == 1f })
                val toolbar = if (phase == Phase.IDLE) listOf(view.recent, view.more) else listOf(view.cancel, view.restart)
                val occupied = mutableListOf<Rect>()
                for (button in keys + view.action + toolbar) {
                    val tool = button in toolbar
                    assertEquals(if (tool) view.dp(48) else keySize, button.width)
                    assertEquals(button.width, button.height)
                    assertFalse(button.contentDescription.isNullOrBlank())
                    if (button !== view.action || phase == Phase.IDLE || phase == Phase.RECORDING) {
                        assertTrue(button.drawable != null)
                        assertEquals(view.dp(24), button.drawable.intrinsicWidth)
                    }
                    val bounds = view.bounds(button)
                    val area = if (tool) Rect(preview.left, 0, preview.right, preview.top)
                        else Rect(divider.right, 0, view.width, height)
                    assertTrue("$phase: ${button.contentDescription} at $bounds outside $area", area.contains(bounds))
                    assertTrue(occupied.none { Rect.intersects(bounds, it) })
                    occupied.add(bounds)
                }
            }
        }
    }

    @Test fun swapKeepsHistoryInTheInnerCornerAndPersistsAcrossRecreation() = instrumentation.runOnMainSync {
        fun create() = keyboard(412).apply {
            render(Phase.IDLE, true, chat, false, false, "", "预览文本")
            layoutAtWidth()
        }
        fun controlsOnRight(view: VoiceKeyboardView): Boolean {
            view.layoutAtWidth()
            val right = view.bounds(view.action).centerX() > view.width / 2
            val divider = view.bounds(view.swap.parent as View)
            val swap = view.bounds(view.swap)
            assertEquals(view.dp(48), swap.width())
            assertEquals(view.dp(48), swap.height())
            assertEquals(divider.centerX(), swap.centerX())
            assertTrue(kotlin.math.abs(divider.centerY() - swap.centerY()) <= 1)
            assertEquals(right, view.bounds(view.action).left > swap.left)
            val history = view.bounds(view.recent)
            val more = view.bounds(view.more)
            assertEquals(divider.top, history.top)
            assertEquals(history.top, more.top)
            if (right) {
                assertEquals(divider.left, history.right)
                assertEquals(history.left, more.right)
            } else {
                assertEquals(divider.right, history.left)
                assertEquals(history.right, more.left)
            }
            assertEquals(!right, view.bounds(view.field("预览文本")).centerX() > view.width / 2)
            for (key in view.descendants().filterIsInstance<EditingKey>()) {
                assertEquals(right, view.bounds(key).centerX() > view.width / 2)
            }
            return right
        }
        val first = create()
        assertTrue(controlsOnRight(first))
        first.swap.performClick()
        assertFalse(controlsOnRight(first))
        val reopened = create()
        assertFalse(controlsOnRight(reopened))
        reopened.swap.performClick()
        assertTrue(controlsOnRight(create()))
    }

    @Test fun moreMenuSharesPreviewSpaceWithHistoryAndClosesOnRecording() = instrumentation.runOnMainSync {
        val view = keyboard(320)
        view.render(Phase.IDLE, true, chat, false, true, "", "原文")
        view.layoutAtWidth()
        val menu = view.settings.parent as View
        val height = view.height
        val content = view.bounds(view.field("原文").parent as View)
        assertEquals(View.GONE, menu.visibility)
        view.more.performClick()
        view.layoutAtWidth()
        assertEquals(View.VISIBLE, menu.visibility)
        assertEquals(height, view.height)
        for (item in listOf(view.customize, view.settings)) {
            assertTrue(content.contains(view.bounds(item)))
            assertTrue(item.height >= view.dp(48))
        }
        view.more.performClick()
        assertEquals(View.GONE, menu.visibility)
        view.toggleHistory(listOf("历史记录")) { error("Unexpected insertion") }
        val stale = view.field("历史记录")
        view.more.performClick()
        assertEquals(View.VISIBLE, menu.visibility)
        stale.performClick()
        view.toggleHistory(listOf("历史记录")) { error("Unexpected insertion") }
        assertEquals(View.GONE, menu.visibility)
        view.more.performClick()
        view.render(Phase.STARTING, true, chat, false, true, "", "")
        assertEquals(View.GONE, menu.visibility)
        assertEquals(View.GONE, view.swap.visibility)
        view.render(Phase.IDLE, true, chat, false, true, "", "转录完成")
        view.layoutAtWidth()
        assertEquals(content, view.bounds(view.field("转录完成").parent as View))
    }

    @Test fun savedLayoutIgnoresRemovedKeyWithoutChangingTheOtherPositions() = instrumentation.runOnMainSync {
        instrumentation.targetContext.getSharedPreferences(preferenceName, Context.MODE_PRIVATE)
            .edit().putString("key_order", "space,send,enter,record,backspace").apply()
        val view = keyboard(412)
        view.render(Phase.IDLE, true, chat, false, false, "", "")
        view.layoutAtWidth()
        val rows = listOf(view.key(EditingKey.Kind.SPACE), view.key(EditingKey.Kind.ENTER),
            view.action, view.key(EditingKey.Kind.BACKSPACE))
        assertTrue(rows.zipWithNext().all { (a, b) -> view.bounds(a).bottom < view.bounds(b).top })
        view.startSorting()
        assertEquals(rows.size, view.sorter.childCount)
        rows.forEachIndexed { index, key ->
            val copy = view.sorter.getChildAt(index) as ImageView
            assertTrue(copy.drawable != null)
            assertEquals(key.contentDescription, copy.contentDescription)
            assertEquals(key.width, copy.width)
            assertEquals(key.height, copy.height)
        }
    }

    @Test fun dragReordersOnlyOnDropAndNeverInvokesAKey() = instrumentation.runOnMainSync {
        fun create() = keyboard(412).apply {
            render(Phase.IDLE, true, chat, false, false, "", "")
            layoutAtWidth()
        }
        val view = create()
        val height = view.height
        view.action.setOnClickListener { error("Drag started recording") }
        view.startSorting()
        assertEquals(height, view.height)
        val sorter = view.sorter
        fun touch(event: Int, index: Int) {
            val row = sorter.getChildAt(index)
            val y = view.bounds(sorter).top + row.top + row.height / 2f
            val now = SystemClock.uptimeMillis()
            val motion = MotionEvent.obtain(now, now, event, view.bounds(sorter).exactCenterX(), y, 0)
            try { assertTrue(view.dispatchTouchEvent(motion)) } finally { motion.recycle() }
        }
        touch(MotionEvent.ACTION_DOWN, 3)
        touch(MotionEvent.ACTION_MOVE, 0)
        touch(MotionEvent.ACTION_CANCEL, 0)
        assertEquals("回车", sorter.getChildAt(3).contentDescription)
        touch(MotionEvent.ACTION_DOWN, 3)
        touch(MotionEvent.ACTION_MOVE, 0)
        touch(MotionEvent.ACTION_UP, 0)
        assertEquals("回车", sorter.getChildAt(0).contentDescription)
        view.done.performClick()
        for (current in listOf(view, create())) {
            current.layoutAtWidth()
            assertTrue(current.bounds(current.key(EditingKey.Kind.ENTER)).bottom < current.bounds(current.action).top)
        }
        view.startSorting()
        view.render(Phase.IDLE, false, null, false, false, "", "")
        assertEquals(View.GONE, sorter.visibility)
        assertTrue(view.descendants().filterIsInstance<EditingKey>().none { it.isEnabled })
    }

    @Test fun historyReusesPreviewSpaceAndClearsWhenSwitchingToPassword() = instrumentation.runOnMainSync {
        val view = keyboard(360)
        view.render(Phase.IDLE, true, null, false, true, "", "最近的输入")
        view.layoutAtWidth()
        val height = view.height
        val edits = mutableListOf<String>()
        val entries = List(100) { "第 ${it + 1} 条记录" }
        view.toggleHistory(entries) { edits.add(it) }
        view.layoutAtWidth()
        assertEquals(height, view.height)
        assertFalse(view.descendants().filterIsInstance<TextView>().any { it.text == "点按再次输入" })
        val last = view.field(entries.last())
        val scroll = last.parent.parent as ScrollView
        assertTrue(scroll.canScrollVertically(1))
        scroll.scrollTo(0, last.bottom)
        assertTrue(view.bounds(scroll).contains(view.bounds(last)))
        last.performClick()
        assertEquals(listOf(entries.last()), edits)
        view.toggleHistory(entries) { edits.add(it) }
        val stale = view.field(entries[1])
        view.render(Phase.IDLE, true, null, true, true, "", "不应显示的内容")
        view.layoutAtWidth()
        assertEquals(height, view.height)
        assertEquals(View.INVISIBLE, view.recent.visibility)
        assertFalse(view.descendants().filterIsInstance<TextView>().any {
            it.text.toString() in entries + listOf("最近的输入", "不应显示的内容")
        })
        stale.performClick()
        assertEquals(listOf(entries.last()), edits)
    }

    @Test fun editingKeysChangeTheEditorButNotTheLivePreview() = instrumentation.runOnMainSync {
        val field = EditText(instrumentation.targetContext)
        val editor = object : InputConnectionWrapper(field.onCreateInputConnection(EditorInfo()), false) {
            override fun sendKeyEvent(event: KeyEvent) = field.dispatchKeyEvent(event)
        }
        val view = keyboard(360, editor = editor)
        for (phase in listOf(Phase.STARTING, Phase.RECORDING, Phase.FINISHING)) {
            field.setText("甲乙")
            field.setSelection(1)
            view.render(phase, true, chat, false, false, "", "转录预览")
            view.layoutAtWidth()
            val preview = view.field("转录预览")
            view.key(EditingKey.Kind.SPACE).performClick()
            assertEquals("甲 乙", field.text.toString())
            view.key(EditingKey.Kind.BACKSPACE).performClick()
            assertEquals("甲乙", field.text.toString())
            view.key(EditingKey.Kind.ENTER).performClick()
            assertEquals("甲\n乙", field.text.toString())
            assertEquals("转录预览", preview.text.toString())
        }
    }

    @Test fun livePreviewHighlightsOnlyNewOrCorrectedTextAndFinishesImmediately() = instrumentation.runOnMainSync {
        val view = keyboard(360)
        view.render(Phase.RECORDING, true, chat, false, false, "", "")
        view.layoutAtWidth()
        val primary = view.context.getColor(R.color.keyboard_primary)
        val darkSurface = Color.luminance(view.context.getColor(R.color.keyboard_surface)) < 0.5f
        fun update(value: String, changed: String): CharacterStyle? {
            view.showText(value)
            val text = view.field(value).text
            if (changed.isEmpty() || !ValueAnimator.areAnimatorsEnabled()) {
                assertFalse(text is Spanned)
                return null
            }
            val styled = text as Spanned
            val spans = styled.getSpans(0, text.length, CharacterStyle::class.java)
            val span = spans.maxBy { styled.getSpanStart(it) }
            assertEquals(changed, value.substring(styled.getSpanStart(span), styled.getSpanEnd(span)))
            val paint = TextPaint()
            span.updateDrawState(paint)
            assertEquals(255, paint.alpha)
            assertEquals(view.dp(2), paint.baselineShift)
            assertEquals(0, paint.bgColor)
            assertEquals(if (darkSurface) Color.WHITE else primary, paint.color)
            assertEquals(Paint.Style.FILL_AND_STROKE, paint.style)
            if (Build.VERSION.SDK_INT >= 29) {
                assertTrue(paint.shadowLayerRadius > 0f)
                assertEquals(primary and 0xffffff, paint.shadowLayerColor and 0xffffff)
                assertTrue(Color.alpha(paint.shadowLayerColor) in 1..127)
            }
            return span
        }
        update("周五见。", "周五见。")
        update("周六见。", "六")
        update("周六下午见。", "下午")
        update("周六见。", "")
        val firstAppend = update("周六见。哈哈", "哈哈")
        update("周六见。哈哈哈", "哈")
        if (firstAppend != null) {
            val text = view.field("周六见。哈哈哈").text as Spanned
            assertEquals(4, text.getSpanStart(firstAppend))
            assertEquals(6, text.getSpanEnd(firstAppend))
            val paint = TextPaint()
            firstAppend.updateDrawState(paint)
            assertEquals(view.dp(2), paint.baselineShift)
        }
        update("周六见。", "")
        update("周日见。别迟到", "日见。别迟到")
        val final = "周日见。别迟到🙂"
        update(final, "🙂")
        view.render(Phase.FINISHING, true, chat, false, false, "", final)
        val text = view.field(final).text as? Spanned
        val ink = view.context.getColor(R.color.keyboard_on_surface)
        val paint = TextPaint().apply { color = ink }
        text?.getSpans(0, text.length, CharacterStyle::class.java)?.forEach { it.updateDrawState(paint) }
        assertEquals(ink, paint.color)
        if (Build.VERSION.SDK_INT >= 29) assertEquals(0f, paint.shadowLayerRadius, 0f)
        assertEquals(255, paint.alpha)
        assertEquals(0, paint.baselineShift)
        assertEquals(0, paint.bgColor)
    }

    @Test fun risingTextDrawsMoreSolidInkWithoutChangingLayout() = instrumentation.runOnMainSync {
        if (!ValueAnimator.areAnimatorsEnabled()) return@runOnMainSync
        val view = keyboard(360)
        val sample = "实时转录"
        view.render(Phase.RECORDING, true, chat, false, false, "", sample)
        view.layoutAtWidth()
        val field = view.field(sample)
        val bitmap = Bitmap.createBitmap(field.width, field.height, Bitmap.Config.ARGB_8888)
        val pixels = IntArray(bitmap.width * bitmap.height)
        fun solidPixels(): Int {
            bitmap.eraseColor(Color.TRANSPARENT)
            field.draw(Canvas(bitmap))
            bitmap.getPixels(pixels, 0, bitmap.width, 0, 0, bitmap.width, bitmap.height)
            return pixels.count { Color.alpha(it) >= 224 }
        }
        val highlighted = solidPixels()
        val lineWidth = field.layout.getLineWidth(0)
        view.render(Phase.FINISHING, true, chat, false, false, "", sample)
        view.layoutAtWidth()
        val settled = solidPixels()
        assertTrue("Highlighted: $highlighted, settled: $settled", settled > 0 && highlighted > settled * 1.15f)
        assertEquals(lineWidth, field.layout.getLineWidth(0), 0f)
    }

    @Test fun livePreviewFollowsLatestLineUnlessScrolledBack() = instrumentation.runOnMainSync {
        val view = keyboard(360)
        view.render(Phase.RECORDING, true, null, false, false, "", "")
        view.layoutAtWidth()
        val text = "转录中的一段话。\n".repeat(12)
        view.showText(text)
        view.layoutAtWidth()
        val scroll = view.field(text).parent as ScrollView
        assertTrue(scroll.scrollY > 0)
        assertFalse(scroll.canScrollVertically(1))
        scroll.scrollTo(0, 0)
        view.showText(text + "接下来的内容。")
        view.layoutAtWidth()
        assertEquals(0, scroll.scrollY)
    }
}

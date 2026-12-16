package io.github.voiceinput

import android.animation.ValueAnimator
import android.content.Context
import android.content.SharedPreferences
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Paint
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.os.Build
import android.text.SpannableString
import android.text.Spanned
import android.text.TextPaint
import android.text.TextUtils
import android.text.style.CharacterStyle
import android.util.TypedValue
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowInsets
import android.view.animation.PathInterpolator
import android.view.inputmethod.InputConnection
import android.widget.FrameLayout
import android.widget.ImageButton
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.ScrollView
import android.widget.TextView
import io.github.voiceinput.VoiceInputService.Phase
import java.util.Locale
import kotlin.math.roundToInt

internal fun View.dp(value: Int) = (value * resources.displayMetrics.density).roundToInt()

internal fun ImageButton.styleKey(fill: Int?, ink: Int) {
    scaleType = ImageView.ScaleType.CENTER
    setColorFilter(ink)
    val circle = GradientDrawable().apply {
        shape = GradientDrawable.OVAL
        setColor(fill ?: Color.WHITE)
    }
    val ripple = ColorStateList.valueOf((ink and 0xffffff) or 0x30000000)
    // Unfilled icons use the circle only to bound touch feedback.
    background = if (fill == null) RippleDrawable(ripple, null, circle) else RippleDrawable(ripple, circle, null)
}

/** Physical left/right placement follows hand preference, not the system language. */
internal class VoiceKeyboardView(
    context: Context,
    private val layoutPreferences: SharedPreferences,
    activeEditor: () -> InputConnection?,
) : LinearLayout(context) {
    private val compact = resources.configuration.run {
        orientation == Configuration.ORIENTATION_LANDSCAPE || screenHeightDp < 480
    }
    private val surface = context.getColor(R.color.keyboard_surface)
    private val primary = context.getColor(R.color.keyboard_primary)
    private val onPrimary = context.getColor(R.color.keyboard_on_primary)
    private val ink = context.getColor(R.color.keyboard_on_surface)
    private val muted = context.getColor(R.color.keyboard_muted)
    private val key = context.getColor(R.color.keyboard_key)
    private val toolSize = dp(48)
    private val gap = dp(6)
    private val keySize = dp(if (compact) 48 else 52)
    private val preview = label(17, ink).apply {
        typeface = android.graphics.Typeface.DEFAULT
        setPadding(dp(4), dp(6), dp(4), dp(6))
        setLineSpacing(dp(2).toFloat(), 1f)
        textDirection = TEXT_DIRECTION_FIRST_STRONG
    }
    private val previewHighlight = if (Color.luminance(surface) < 0.5f) Color.WHITE else primary
    private val previewEasing = PathInterpolator(0.15f, 0f, 0.35f, 1f)
    private val previewAccents = mutableListOf<PreviewAccent>()

    private inner class PreviewAccent(val start: Int, val end: Int) : CharacterStyle() {
        private val rise = dp(2)
        // Hold the highlight through the 120 ms rise, then release it over the next 120 ms.
        val animator = ValueAnimator.ofArgb(previewHighlight, previewHighlight, ink).apply {
            duration = 240
            interpolator = null
            addUpdateListener { preview.invalidate() }
        }

        override fun updateDrawState(paint: TextPaint) {
            if (!animator.isRunning) return
            paint.color = animator.animatedValue as Int
            val progress = animator.animatedFraction * 2f
            val motion = previewEasing.getInterpolation(progress.coerceAtMost(1f))
            paint.baselineShift += (rise * (1f - motion)).roundToInt()
            // Thicken only the drawn strokes so the line never reflows as the accent settles.
            val strength = (2f - progress).coerceAtMost(1f)
            paint.style = Paint.Style.FILL_AND_STROKE
            paint.strokeJoin = Paint.Join.ROUND
            paint.strokeWidth = paint.textSize * 0.045f * strength
            val glowAlpha = (120 * strength).roundToInt()
            paint.setShadowLayer(rise.toFloat(), 0f, 0f, (primary and 0xffffff) or (glowAlpha shl 24))
        }
    }

    private val transcript = ScrollView(context).apply {
        isFillViewport = true
        addView(preview, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }
    private val clock = label(14, muted).apply {
        fontFeatureSettings = "tnum"
        maxLines = 1
        setAutoSizeTextTypeUniformWithConfiguration(10, 14, 1, TypedValue.COMPLEX_UNIT_SP)
    }
    private val history = LinearLayout(context).apply { orientation = VERTICAL }
    private val historyScroll = ScrollView(context).apply {
        visibility = GONE
        addView(history, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }
    private val hint = label(15, muted).apply {
        visibility = GONE
        text = "上下拖动按键\n调整顺序"
        accessibilityLiveRegion = ACCESSIBILITY_LIVE_REGION_POLITE
    }
    private val keys = LinearLayout(context).apply { orientation = VERTICAL }
    val action = iconButton(R.drawable.ic_mic, "开始录音", primary, onPrimary)
    private val progress = ProgressBar(context, null, android.R.attr.progressBarStyleSmall).apply {
        indeterminateTintList = ColorStateList.valueOf(onPrimary)
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        visibility = GONE
    }
    private val recordSlot = FrameLayout(context).apply {
        addView(action, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        addView(progress, FrameLayout.LayoutParams(dp(24), dp(24), Gravity.CENTER))
    }
    val recent = iconButton(R.drawable.ic_history, "临时历史")
    val more = iconButton(R.drawable.ic_more_vert, "更多选项")
    val cancel = iconButton(R.drawable.ic_close, "取消录音")
    val restart = iconButton(R.drawable.ic_replay, "重新录音")
    val swap = iconButton(R.drawable.ic_swap_horiz, "交换预览和按键的位置")
    val done = iconButton(R.drawable.ic_check, "完成排序", tint = primary)
    val customize = menuItem(R.drawable.ic_swap_vert, "调整按键顺序")
    val settings = menuItem(R.drawable.ic_settings, "语音设置")
    private val menu = LinearLayout(context).apply {
        orientation = VERTICAL
        gravity = Gravity.CENTER
        visibility = GONE
        addView(customize, LayoutParams(MATCH_PARENT, toolSize))
        addView(settings, LayoutParams(MATCH_PARENT, toolSize))
    }
    private val tools = LinearLayout(context)
    private val recordingTools = LinearLayout(context).apply { visibility = GONE }
    private val sortingTools = LinearLayout(context).apply { visibility = GONE }
    private val display = LinearLayout(context).apply {
        orientation = VERTICAL
        addView(tools, LayoutParams(MATCH_PARENT, toolSize))
        addView(recordingTools, LayoutParams(MATCH_PARENT, toolSize))
        addView(sortingTools, LayoutParams(MATCH_PARENT, toolSize))
        addView(transcript, LayoutParams(MATCH_PARENT, 0, 1f))
        addView(historyScroll, LayoutParams(MATCH_PARENT, 0, 1f))
        addView(menu, LayoutParams(MATCH_PARENT, 0, 1f))
        addView(hint, LayoutParams(MATCH_PARENT, 0, 1f))
    }
    private val divider = LinearLayout(context).apply {
        orientation = VERTICAL
        gravity = Gravity.CENTER_HORIZONTAL
        setPadding(0, dp(4), 0, dp(4))
        fun line() = View(context).apply {
            setBackgroundColor(muted)
            alpha = 0.2f
        }
        addView(line(), LayoutParams(dp(1), 0, 1f))
        addView(swap, LayoutParams(toolSize, toolSize))
        addView(line(), LayoutParams(dp(1), 0, 1f))
    }
    private val space = EditingKey(context, EditingKey.Kind.SPACE, activeEditor)
    private val backspace = EditingKey(context, EditingKey.Kind.BACKSPACE, activeEditor)
    private val enter = EditingKey(context, EditingKey.Kind.ENTER, activeEditor)
    private val editingKeys = listOf(space, backspace, enter)
    private val buttons = linkedMapOf("record" to action, "backspace" to backspace, "space" to space, "enter" to enter)
    private val order = (layoutPreferences.getString("key_order", "").orEmpty().split(',') + buttons.keys)
        .filter { it in buttons }.distinct().toMutableList()
    val sorter = KeyOrderView(context, ::moveKey)
    private val controls = FrameLayout(context).apply {
        addView(keys)
        addView(sorter)
    }
    private var phase: Phase? = null
    private var followPreview = true
    private val columnHeight = keySize * order.size + gap * (order.size - 1)

    init {
        orientation = HORIZONTAL
        layoutDirection = LAYOUT_DIRECTION_LTR
        setBackgroundColor(surface)
        isSaveFromParentEnabled = false
        importantForAutofill = IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
        val side = dp(16)
        val vertical = dp(if (compact) 4 else 8)
        setPadding(side, vertical, side, vertical)
        if (Build.VERSION.SDK_INT >= 35) {
            setOnApplyWindowInsetsListener { view, insets ->
                val bars = insets.getInsets(WindowInsets.Type.navigationBars() or WindowInsets.Type.displayCutout())
                view.setPadding(side + bars.left, vertical, side + bars.right, vertical + bars.bottom)
                insets
            }
        }
        arrangeKeys()
        val onRight = layoutPreferences.getBoolean("controls_on_right", layoutPreferences.getBoolean("space_on_right", true))
        placeColumns(onRight)
        swap.setOnClickListener {
            if (!swap.isEnabled || editingKeys.any { it.isPressed }) return@setOnClickListener
            val moveRight = getChildAt(0) === controls
            placeColumns(moveRight)
            layoutPreferences.edit().putBoolean("controls_on_right", moveRight).apply()
            swap.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
            controls.reveal()
        }
        more.setOnClickListener {
            if (tools.visibility != VISIBLE || editingKeys.any { it.isPressed }) return@setOnClickListener
            showPanel(if (menu.visibility == VISIBLE) transcript else menu)
        }
        customize.setOnClickListener {
            if (menu.visibility != VISIBLE || editingKeys.any { it.isPressed }) return@setOnClickListener
            showPanel(hint)
            sorter.show(order.map { buttons.getValue(it) }, keySize, gap)
        }
        done.setOnClickListener { showPanel(transcript) }
        preview.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ ->
            if (followPreview) transcript.scrollTo(0, (preview.height - transcript.height).coerceAtLeast(0))
        }
    }

    private fun placeColumns(controlsRight: Boolean) {
        removeAllViews()
        // List header items from the outer edge toward the divider on either side.
        fun LinearLayout.placeHeader(vararg items: View) {
            removeAllViews()
            gravity = if (controlsRight) Gravity.RIGHT else Gravity.LEFT
            for (item in if (controlsRight) items.asList() else items.reversed()) {
                val params = if (item is ImageButton) LayoutParams(toolSize, toolSize)
                    else LayoutParams(0, MATCH_PARENT, 1f)
                addView(item, params)
            }
        }
        tools.placeHeader(more, recent)
        recordingTools.placeHeader(clock, restart, cancel)
        sortingTools.placeHeader(done)
        val keyArea = LayoutParams(keySize, columnHeight)
        val textArea = LayoutParams(0, columnHeight, 1f)
        if (controlsRight) addView(display, textArea) else addView(controls, keyArea)
        addView(divider, LayoutParams(toolSize, columnHeight))
        if (controlsRight) addView(controls, keyArea) else addView(display, textArea)
        swap.contentDescription = if (controlsRight) "将按键移到左侧" else "将按键移到右侧"
        swap.tooltipText = swap.contentDescription
    }

    private fun arrangeKeys() {
        keys.removeAllViews()
        order.forEachIndexed { index, id ->
            val view = if (id == "record") recordSlot else buttons.getValue(id)
            keys.addView(view, LayoutParams(keySize, keySize).apply {
                if (index > 0) topMargin = gap
            })
        }
    }

    private fun moveKey(from: Int, to: Int) {
        order.add(to, order.removeAt(from))
        layoutPreferences.edit().putString("key_order", order.joinToString(",")).apply()
        arrangeKeys()
        sorter.show(order.map { buttons.getValue(it) }, keySize, gap)
    }

    private fun showPanel(panel: View) {
        val sorting = panel === hint
        if (!sorting && sorter.visibility == VISIBLE) sorter.close()
        if (panel !== historyScroll) history.removeAllViews()
        transcript.visibility = if (panel === transcript) VISIBLE else GONE
        historyScroll.visibility = if (panel === historyScroll) VISIBLE else GONE
        menu.visibility = if (panel === menu) VISIBLE else GONE
        hint.visibility = if (sorting) VISIBLE else GONE
        keys.visibility = if (sorting) GONE else VISIBLE
        sortingTools.visibility = hint.visibility
        tools.visibility = if (!sorting && phase == Phase.IDLE) VISIBLE else GONE
        swap.visibility = tools.visibility
        recent.setImageResource(if (panel === historyScroll) R.drawable.ic_close else R.drawable.ic_history)
        recent.contentDescription = if (panel === historyScroll) "关闭临时历史" else "临时历史"
        recent.tooltipText = recent.contentDescription
        more.setImageResource(if (panel === menu) R.drawable.ic_close else R.drawable.ic_more_vert)
        more.contentDescription = if (panel === menu) "关闭选项" else "更多选项"
        more.tooltipText = more.contentDescription
        if (panel !== transcript) panel.reveal()
    }

    fun render(phase: Phase, ready: Boolean, actions: EditorActions?, password: Boolean, hasHistory: Boolean,
               status: String, transcript: String) {
        val idle = phase == Phase.IDLE
        val recording = phase == Phase.RECORDING
        val finishing = phase == Phase.FINISHING
        val changed = phase != this.phase
        this.phase = phase
        if (changed || !ready || (password && historyScroll.visibility == VISIBLE)) showPanel(this.transcript)
        enter.actions = actions
        recordingTools.visibility = if (idle) GONE else VISIBLE
        swap.isEnabled = ready && idle
        recent.visibility = if (password) INVISIBLE else VISIBLE
        recent.isEnabled = ready && idle && hasHistory && !password
        recent.alpha = if (recent.isEnabled) 1f else 0.38f
        clock.visibility = if (recording) VISIBLE else GONE
        if (changed) {
            if (recording) setElapsed(0)
            action.contentDescription = when (phase) {
                Phase.IDLE -> "开始录音"
                Phase.STARTING -> "准备录音，点按停止"
                Phase.RECORDING -> "完成录音并输入"
                Phase.FINISHING -> "识别中"
            }
            action.tooltipText = action.contentDescription
            action.setImageResource(when (phase) {
                Phase.IDLE -> R.drawable.ic_mic
                Phase.RECORDING -> R.drawable.ic_check
                else -> 0
            })
            progress.visibility = if (idle || recording) GONE else VISIBLE
            if (phase == Phase.STARTING) recordingTools.reveal()
        }
        action.isEnabled = ready && !finishing
        action.alpha = if (ready) 1f else 0.38f
        editingKeys.forEach { it.setAvailable(ready) }
        val message = when {
            status.isNotEmpty() -> status
            password -> "密码输入不显示预览，也不保存历史"
            else -> transcript
        }
        showText(message, !password && status.isEmpty())
    }

    fun showText(value: String, isTranscript: Boolean = true) {
        preview.accessibilityLiveRegion = if (isTranscript) ACCESSIBILITY_LIVE_REGION_NONE else ACCESSIBILITY_LIVE_REGION_POLITE
        preview.setTextColor(if (isTranscript) ink else muted)
        preview.gravity = if (isTranscript) Gravity.TOP or Gravity.START else Gravity.CENTER
        val previous = preview.text.toString()
        val live = isTranscript && phase == Phase.RECORDING
        if (!live) finishPreviewAccents()
        if (previous == value) return

        val appearing = previous.isEmpty() && value.isNotEmpty()
        followPreview = appearing || !transcript.canScrollVertically(1)
        if (live && ValueAnimator.areAnimatorsEnabled()) {
            // A partial result can correct earlier words without changing the sentence ending.
            val start = value.commonPrefixWith(previous).length
            val suffix = value.commonSuffixWith(previous).length.coerceAtMost(minOf(previous.length, value.length) - start)
            val end = value.length - suffix
            if (start < end) {
                // Let earlier batches settle at their own pace during rapid appends.
                finishPreviewAccents(keepPrefix = start)
                val change = PreviewAccent(start, end)
                previewAccents.add(change)
                preview.text = SpannableString(value).apply {
                    for (accent in previewAccents) {
                        setSpan(accent, accent.start, accent.end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                    }
                }
                change.animator.start()
                return
            }
        }
        finishPreviewAccents()
        preview.text = value
        if (appearing && !live) transcript.reveal()
    }

    private fun finishPreviewAccents(keepPrefix: Int = 0) {
        previewAccents.removeAll { accent ->
            if (accent.end > keepPrefix && accent.animator.isRunning) accent.animator.end()
            !accent.animator.isRunning
        }
    }

    fun setElapsed(seconds: Long) {
        clock.text = String.format(Locale.ROOT, "%02d:%02d / 05:00", seconds / 60, seconds % 60)
    }

    fun toggleHistory(entries: List<String>, insert: (String) -> Unit) {
        if (historyScroll.visibility == VISIBLE) return showPanel(transcript)
        if (!recent.isEnabled || tools.visibility != VISIBLE) return
        for (entry in entries) {
            val row = TextView(context).apply {
                text = entry
                textSize = 15f
                setTextColor(ink)
                setPadding(dp(10), 0, dp(10), 0)
                gravity = Gravity.CENTER_VERTICAL or Gravity.START
                maxLines = 2
                ellipsize = TextUtils.TruncateAt.END
                isSaveEnabled = false
                isFocusable = true
                val item = GradientDrawable().apply {
                    setColor(key)
                    cornerRadius = dp(14).toFloat()
                }
                background = RippleDrawable(ColorStateList.valueOf((ink and 0xffffff) or 0x30000000), item, null)
                setOnClickListener {
                    if (parent === history) {
                        showPanel(transcript)
                        insert(entry)
                    }
                }
            }
            history.addView(row, LayoutParams(MATCH_PARENT, dp(60)).apply { bottomMargin = dp(4) })
        }
        historyScroll.scrollTo(0, 0)
        showPanel(historyScroll)
    }

    private fun menuItem(icon: Int, title: String) = label(15, ink).apply {
        text = title
        gravity = Gravity.CENTER_VERTICAL or Gravity.START
        setPadding(dp(12), 0, dp(12), 0)
        val symbol = context.getDrawable(icon)?.mutate()?.apply { setTint(muted) }
        setCompoundDrawablesRelativeWithIntrinsicBounds(symbol, null, null, null)
        compoundDrawablePadding = dp(12)
        background = RippleDrawable(ColorStateList.valueOf((ink and 0xffffff) or 0x30000000), null,
            GradientDrawable().apply { setColor(ink); cornerRadius = dp(12).toFloat() })
        isFocusable = true
    }

    private fun iconButton(icon: Int, label: String, fill: Int? = null,
                           tint: Int = muted) = ImageButton(context, null, 0).apply {
        setImageResource(icon)
        styleKey(fill, tint)
        contentDescription = label
        tooltipText = label
        isFocusable = true
    }

    private fun label(size: Int, color: Int) = TextView(context).apply {
        textSize = size.toFloat()
        typeface = android.graphics.Typeface.create("sans-serif-medium", android.graphics.Typeface.NORMAL)
        setTextColor(color)
        gravity = Gravity.CENTER
        isSaveEnabled = false
    }

    private fun View.reveal() {
        if (!isShown || !ValueAnimator.areAnimatorsEnabled()) return
        animate().cancel()
        alpha = 0.45f
        translationY = dp(4).toFloat()
        animate().alpha(1f).translationY(0f).setDuration(180).setInterpolator(PathInterpolator(0.2f, 0f, 0f, 1f)).start()
    }

    override fun onDetachedFromWindow() {
        finishPreviewAccents()
        super.onDetachedFromWindow()
    }
}

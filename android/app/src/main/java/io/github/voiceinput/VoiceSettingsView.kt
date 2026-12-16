package io.github.voiceinput

import android.animation.ValueAnimator
import android.app.AlertDialog
import android.content.Context
import android.content.res.ColorStateList
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.os.Build
import android.os.Bundle
import android.text.Editable
import android.text.InputType
import android.text.Spanned
import android.text.TextWatcher
import android.text.style.TabStopSpan
import android.view.Gravity
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.ImageButton
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Switch
import android.widget.TextView

/** One draft across the settings pages. Only the activity writes it to SettingsStore. */
internal class VoiceSettingsView(
    context: Context,
    private var snapshot: SettingsStore.Snapshot,
    state: Bundle? = null,
) : LinearLayout(context) {
    enum class Page(val title: String) {
        HOME("语音设置"), TERMS("热词"), CLOUD("阿里云服务"), SYSTEM("输入法与权限"),
    }

    private val ink = context.getColor(R.color.keyboard_on_surface)
    private val muted = context.getColor(R.color.keyboard_muted)
    private val primary = context.getColor(R.color.keyboard_primary)
    private val surface = context.getColor(R.color.settings_surface)
    private val container = context.getColor(R.color.settings_container)
    private val languages = linkedMapOf("simplified-chinese" to "简体中文", "traditional-chinese" to "繁体中文",
        "english" to "英语", "japanese" to "日语", "korean" to "韩语")
    private val presets = linkedMapOf("standard" to "标准", "low-latency-dictation" to "低延迟听写",
        "long-form" to "长篇语音", "custom" to "自定义").filterKeys {
        it != "custom" || snapshot.settings.recognitionPreset == it
    }
    private val regions = linkedMapOf("beijing" to "北京", "singapore" to "新加坡")
    private var language = state?.getString("language") ?: snapshot.settings.language
    private var preset = state?.getString("preset") ?: snapshot.settings.recognitionPreset
    private var region = state?.getString("region") ?: snapshot.settings.region
    private var clearKey = false
    private var originalTerms = SettingsStore.formatVocabulary(snapshot.settings.vocabulary)
    private val title = label(22, ink)
    val back = icon(R.drawable.ic_arrow_back, "返回")
    val save = icon(R.drawable.ic_check, "保存设置").apply {
        styleKey(primary, context.getColor(R.color.keyboard_on_primary))
    }
    private val hints = Switch(context).apply {
        isChecked = state?.getBoolean("hints", snapshot.settings.languageHintsEnabled) ?: snapshot.settings.languageHintsEnabled
        contentDescription = "语言提示"
        minimumHeight = dp(48)
        switchMinWidth = dp(48)
        val states = arrayOf(intArrayOf(android.R.attr.state_checked), intArrayOf())
        thumbTintList = ColorStateList(states, intArrayOf(primary, muted))
        trackTintList = ColorStateList(states, intArrayOf((primary and 0xffffff) or 0x66000000,
            (muted and 0xffffff) or 0x44000000))
    }
    private val languageRow = Row(R.drawable.ic_translate, "识别语言")
    val hintsRow = Row(R.drawable.ic_hearing, "语言提示", hints)
    private val presetRow = Row(R.drawable.ic_tune, "识别预设")
    val termsRow = Row(R.drawable.ic_library_books, Page.TERMS.title)
    val cloudRow = Row(R.drawable.ic_cloud, Page.CLOUD.title)
    val systemRow = Row(R.drawable.ic_keyboard, Page.SYSTEM.title)
    val microphone = Row(R.drawable.ic_mic, "麦克风权限")
    val enable = Row(R.drawable.ic_settings, "管理输入法")
    val picker = Row(R.drawable.ic_keyboard, "切换输入法")
    private val regionRow = Row(R.drawable.ic_cloud, "服务区域")
    val workspace = input(1001, snapshot.settings.workspaceId)
    val model = input(1002, snapshot.settings.model).apply {
        setHorizontallyScrolling(false)
        maxLines = 3
    }
    val key = input(1003, "").apply {
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        imeOptions = EditorInfo.IME_ACTION_DONE or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        isSaveEnabled = false
        isSaveFromParentEnabled = false
        importantForAutofill = IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
    }
    val removeKey = textAction("移除密钥")
    val vocabulary = input(1004, originalTerms, multiline = true)
    val insertTab = textAction("插入 Tab")
    private val termCount = label(14, muted)
    private val weightColumn = TabStopSpan.Standard(dp(176))
    private val pages: Map<Page, View>
    var page = Page.HOME
        private set

    init {
        orientation = VERTICAL
        isFocusableInTouchMode = true
        setBackgroundColor(surface)
        val bar = LinearLayout(context).apply {
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(8), dp(8), dp(16), dp(8))
            addView(back, LayoutParams(dp(48), dp(48)))
            addView(title, LayoutParams(0, WRAP_CONTENT, 1f).apply { marginStart = dp(12) })
            addView(save, LayoutParams(dp(48), dp(48)))
        }
        addView(bar, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
        pages = mapOf(Page.HOME to homePage(), Page.CLOUD to cloudPage(), Page.TERMS to termsPage(),
            Page.SYSTEM to scrollPage { group(microphone, enable, picker) })
        for (view in pages.values) addView(view, LayoutParams(MATCH_PARENT, 0, 1f))

        languageRow.setOnClickListener { choose("识别语言", languages, language) { language = it } }
        presetRow.setOnClickListener { choose("识别预设", presets, preset) { preset = it } }
        hintsRow.setOnClickListener { hints.toggle() }
        hints.setOnCheckedChangeListener { _, _ -> refresh() }
        termsRow.setOnClickListener { open(Page.TERMS) }
        cloudRow.setOnClickListener { open(Page.CLOUD) }
        systemRow.setOnClickListener { open(Page.SYSTEM) }
        regionRow.setOnClickListener {
            choose("服务区域", regions, region) {
                if (region != it) {
                    region = it
                    discardKeyInput()
                }
            }
        }
        workspace.watch { discardKeyInput(); refresh() }
        model.watch { updateSave() }
        key.watch { updateSave() }
        removeKey.setOnClickListener {
            clearKey = !clearKey
            key.text.clear()
            refresh()
        }
        vocabulary.watch { updateTerms(); updateSave() }
        insertTab.setOnClickListener {
            vocabulary.requestFocus()
            val start = vocabulary.selectionStart.coerceAtLeast(0)
            val end = vocabulary.selectionEnd.coerceAtLeast(0)
            vocabulary.text.replace(minOf(start, end), maxOf(start, end), "\t")
        }
        updateTerms()
        refresh()
        open(state?.getString("page")?.let { Page.valueOf(it) } ?: Page.HOME)
    }

    private fun homePage() = scrollPage {
        section("语音识别")
        group(languageRow, hintsRow, presetRow, termsRow)
        section("服务与系统")
        group(cloudRow, systemRow)
        note("录音会发送到所选的阿里云业务空间进行转写。")
    }

    private fun cloudPage() = scrollPage {
        group(regionRow)
        field("Workspace ID", workspace)
        workspace.hint = "只填业务空间 ID，不填网址"
        field("API Key", key)
        addView(removeKey, LayoutParams(WRAP_CONTENT, WRAP_CONTENT).apply { gravity = Gravity.END })
        note("密钥由 Android Keystore 加密保存在本机。更换区域或业务空间后需重新填写。")
        field("Message 模型", model)
        note("自定义模型须兼容 Message 协议。")
    }

    private fun termsPage() = LinearLayout(context).apply {
        orientation = VERTICAL
        setPadding(dp(20), 0, dp(20), dp(8))
        val tools = LinearLayout(context).apply {
            gravity = Gravity.CENTER_VERTICAL
            addView(termCount, LayoutParams(0, WRAP_CONTENT, 1f))
            addView(insertTab)
            val help = icon(R.drawable.ic_help_outline, "热词规则")
            help.setOnClickListener {
                AlertDialog.Builder(context).setTitle("热词规则")
                    .setMessage("每行一个热词。默认权重为 1；要指定权重，请在词后插入 Tab，再填 1–5 或 50。\n\n" +
                        "最多 2000 条，共 256 KiB，不可重复。纯 ASCII 词组最多 7 个单词，其他热词最多 15 个字符。权重为 50 的热词最多 50 条。")
                    .setPositiveButton("知道了", null).show()
            }
            addView(help, LayoutParams(dp(48), dp(48)))
        }
        addView(tools)
        vocabulary.hint = "每行输入一个热词"
        vocabulary.contentDescription = "热词列表"
        vocabulary.setLineSpacing(dp(6).toFloat(), 1f)
        addView(vocabulary, LayoutParams(MATCH_PARENT, 0, 1f))
        note("每行一个热词，词后可用 Tab 分隔权重。")
    }

    fun open(destination: Page) {
        if (page != destination && isAttachedToWindow) {
            context.getSystemService(InputMethodManager::class.java).hideSoftInputFromWindow(windowToken, 0)
            requestFocus()
        }
        page = destination
        title.text = destination.title
        for ((id, view) in pages) view.visibility = if (id == destination) VISIBLE else GONE
        val content = pages.getValue(destination)
        if (isShown && ValueAnimator.areAnimatorsEnabled()) {
            content.alpha = 0.55f
            content.animate().alpha(1f).setDuration(140).start()
        }
    }

    fun saveDraft(state: Bundle) {
        // EditText saves non-secret values and selections by ID. Never serialize API key input.
        state.putString("page", page.name)
        state.putString("language", language)
        state.putString("preset", preset)
        state.putString("region", region)
        state.putBoolean("hints", hints.isChecked)
    }

    fun setupStatus(granted: Boolean, enabled: Boolean, selected: Boolean) {
        microphone.summary = if (granted) "已授权" else "未授权"
        enable.summary = if (enabled) "已启用 Voice Input" else "尚未启用 Voice Input"
        picker.summary = if (selected) "当前为 Voice Input" else "当前使用其他输入法"
        systemRow.summary = when {
            !granted -> "需要麦克风权限"
            !enabled -> "尚未启用 Voice Input"
            !selected -> "已启用，尚未切换"
            else -> "麦克风已授权 · 当前输入法"
        }
    }

    private fun discardKeyInput() {
        clearKey = false
        key.text.clear()
    }

    private fun refresh() {
        languageRow.summary = languages[language] ?: language
        presetRow.summary = presets[preset] ?: preset
        hintsRow.summary = if (!hints.isChecked) "不提供语言提示" else when (language) {
            "english" -> "优先识别英语"
            "japanese" -> "优先识别日语和英语"
            "korean" -> "优先识别韩语和英语"
            else -> "优先识别中文和英语"
        }
        regionRow.summary = regions[region] ?: region
        val binding = SettingsStore.alibabaBinding(SettingsStore.Settings(region, workspace.text.toString()))
        val saved = snapshot.keyBindings[SettingsStore.ALIBABA_SLOT] == binding
        key.isEnabled = !clearKey
        key.hint = when {
            clearKey -> "保存后移除密钥"
            saved -> "已保存，留空不更换"
            else -> "填写当前业务空间的密钥"
        }
        removeKey.visibility = if (saved) VISIBLE else GONE
        removeKey.text = if (clearKey) "撤销移除" else "移除密钥"
        updateSave()
    }

    private fun updateTerms() {
        val text = vocabulary.text
        // Align weights visually without changing the tab-delimited text that gets saved.
        if (text.getSpanStart(weightColumn) < 0) {
            text.setSpan(weightColumn, 0, text.length, Spanned.SPAN_INCLUSIVE_INCLUSIVE)
        }
        val count = text.lineSequence().count { it.isNotBlank() }
        termsRow.summary = if (count == 0) "未添加" else "$count 条"
        termCount.text = "$count / 2000"
    }

    private fun updateSave() {
        val saved = snapshot.settings
        val serviceChanged = region != saved.region || !saved.workspaceId.contentEquals(workspace.text) ||
            !saved.model.contentEquals(model.text) || key.text.isNotEmpty() || clearKey
        val status = when {
            serviceChanged -> "待保存"
            snapshot.keyBindings[SettingsStore.ALIBABA_SLOT] == SettingsStore.alibabaBinding(saved) -> "已配置"
            else -> "待配置"
        }
        cloudRow.summary = "${regionRow.summary} · $status"
        val changed = serviceChanged || language != saved.language || preset != saved.recognitionPreset ||
            hints.isChecked != saved.languageHintsEnabled || !originalTerms.contentEquals(vocabulary.text)
        save.visibility = if (changed) VISIBLE else INVISIBLE
    }

    fun settings(): SettingsStore.Settings {
        val terms = try {
            SettingsStore.parseVocabulary(vocabulary.text.toString())
        } catch (error: IllegalArgumentException) {
            open(Page.TERMS)
            throw error
        }
        return SettingsStore.Settings(region, workspace.text.toString(), model.text.toString(),
            preset, hints.isChecked, language, terms)
    }

    fun keyUpdate(): String? = when {
        clearKey -> ""
        key.text.isEmpty() -> null
        else -> key.text.toString()
    }

    fun removesSavedKey(settings: SettingsStore.Settings): Boolean {
        val binding = snapshot.keyBindings[SettingsStore.ALIBABA_SLOT] ?: return false
        return clearKey || (key.text.isEmpty() && binding != SettingsStore.alibabaBinding(settings))
    }

    fun saved(updated: SettingsStore.Snapshot) {
        snapshot = updated
        discardKeyInput()
        workspace.setText(updated.settings.workspaceId)
        model.setText(updated.settings.model)
        originalTerms = SettingsStore.formatVocabulary(updated.settings.vocabulary)
        vocabulary.setText(originalTerms)
        refresh()
        open(Page.HOME)
    }

    private fun choose(title: String, options: Map<String, String>, selected: String, apply: (String) -> Unit) {
        AlertDialog.Builder(context).setTitle(title)
            .setSingleChoiceItems(options.values.toTypedArray(), options.keys.indexOf(selected)) { dialog, index ->
                apply(options.keys.elementAt(index))
                refresh()
                dialog.dismiss()
            }.setNegativeButton("取消", null).show()
    }

    private fun scrollPage(content: LinearLayout.() -> Unit) = ScrollView(context).apply {
        clipToPadding = false
        addView(LinearLayout(context).apply {
            orientation = VERTICAL
            setPadding(dp(16), dp(8), dp(16), dp(24))
            content()
        }, FrameLayout.LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }

    private fun LinearLayout.section(name: String, editor: EditText? = null) {
        addView(label(14, primary).apply {
            text = name
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            if (editor != null) labelFor = editor.id
            else if (Build.VERSION.SDK_INT >= 28) isAccessibilityHeading = true
            setPadding(dp(16), dp(if (childCount == 0) 4 else 24), dp(16), dp(10))
        })
    }

    private fun LinearLayout.note(message: String) {
        addView(label(14, muted).apply {
            text = message
            setPadding(dp(12), dp(10), dp(12), dp(4))
        })
    }

    private fun LinearLayout.group(vararg rows: Row) {
        val group = LinearLayout(context).apply {
            orientation = VERTICAL
            background = rounded(22)
            clipToOutline = true
            rows.forEachIndexed { index, row ->
                if (index > 0) addView(View(context).apply { setBackgroundColor(surface) }, LayoutParams(MATCH_PARENT, dp(1)))
                addView(row, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
            }
        }
        addView(group, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }

    private fun LinearLayout.field(name: String, editor: EditText) {
        section(name, editor)
        addView(editor, LayoutParams(MATCH_PARENT, WRAP_CONTENT))
    }

    inner class Row(icon: Int, name: String, end: View? = null) : LinearLayout(this@VoiceSettingsView.context) {
        private val detail = label(14, muted)
        var summary: String
            get() = detail.text.toString()
            set(value) { detail.text = value }

        init {
            gravity = Gravity.CENTER_VERTICAL
            minimumHeight = dp(72)
            setPadding(dp(18), dp(12), dp(16), dp(12))
            background = ripple(0)
            isFocusable = true
            addView(symbol(icon), LayoutParams(dp(24), dp(24)))
            addView(LinearLayout(context).apply {
                orientation = VERTICAL
                addView(label(17, ink).apply { text = name })
                addView(detail)
            }, LayoutParams(0, WRAP_CONTENT, 1f).apply { setMargins(dp(16), 0, dp(12), 0) })
            addView(end ?: symbol(R.drawable.ic_chevron_right))
        }
    }

    private fun rounded(radius: Int) = GradientDrawable().apply {
        cornerRadius = dp(radius).toFloat()
        setColor(container)
        alpha = 135
    }

    private fun ripple(radius: Int) = RippleDrawable(ColorStateList.valueOf((primary and 0xffffff) or 0x30000000),
        null, rounded(radius))

    private fun label(size: Int, color: Int) = TextView(context).apply {
        textSize = size.toFloat()
        setTextColor(color)
    }

    private fun symbol(icon: Int) = ImageView(context).apply {
        setImageResource(icon)
        setColorFilter(muted)
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    private fun icon(image: Int, name: String) = ImageButton(context, null, 0).apply {
        setImageResource(image)
        contentDescription = name
        tooltipText = name
        styleKey(null, ink)
        isFocusable = true
    }

    private fun textAction(name: String) = label(14, primary).apply {
        text = name
        typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
        background = ripple(24)
        gravity = Gravity.CENTER
        minimumHeight = dp(48)
        setPadding(dp(16), 0, dp(16), 0)
        isFocusable = true
    }

    private fun input(stableId: Int, initial: String, multiline: Boolean = false) = EditText(context).apply {
        id = stableId
        inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS or
            (if (multiline) InputType.TYPE_TEXT_FLAG_MULTI_LINE else 0)
        setSingleLine(!multiline)
        if (multiline) gravity = Gravity.TOP or Gravity.START
        importantForAutofill = IMPORTANT_FOR_AUTOFILL_NO
        val fill = rounded(14)
        background = fill
        setOnFocusChangeListener { _, focused -> fill.setStroke(if (focused) dp(2) else 0, primary) }
        minimumHeight = dp(56)
        textSize = 16f
        setTextColor(ink)
        setHintTextColor(muted)
        setPadding(dp(16), dp(14), dp(16), dp(14))
        setText(initial)
    }

    private fun EditText.watch(action: () -> Unit) {
        addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) = Unit
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) = Unit
            override fun afterTextChanged(s: Editable?) = action()
        })
    }
}

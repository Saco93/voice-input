package io.github.voiceinput

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.graphics.drawable.ColorDrawable
import android.inputmethodservice.InputMethodService
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.InputType
import android.view.HapticFeedbackConstants
import android.view.View
import android.view.WindowInsetsController
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import java.util.concurrent.Executors

class VoiceInputService : InputMethodService() {
    // Identity is deliberately a fresh object for EVERY input lifecycle, including restarting
    // the same editor. Package/field IDs alone cannot distinguish two input connections.
    private class InputTarget(
        val connection: InputConnection,
        val password: Boolean,
        val chat: Boolean,
        val actions: EditorActions,
    )

    private class Attempt(val target: InputTarget, val recording: VoiceRecordingSession)
    internal enum class Phase { IDLE, STARTING, RECORDING, FINISHING }

    private val main = Handler(Looper.getMainLooper())
    private val microphoneExecutor = Executors.newSingleThreadExecutor { task ->
        Thread(task, "voice-input-microphone")
    }
    // These fields, including the in-memory-only history, are accessed on the main thread.
    private var target: InputTarget? = null
    private var attempt: Attempt? = null
    private var viewActive = false
    private var destroyed = false
    private var phase = Phase.IDLE
    private var startedAt = 0L
    private var status = "请选择输入框。"
    private var preview = ""
    private val history = ArrayList<String>()
    private var keyboard: VoiceKeyboardView? = null

    private val timer = object : Runnable {
        override fun run() {
            if (phase != Phase.RECORDING || attempt == null || !viewActive) return
            val elapsed = (SystemClock.elapsedRealtime() - startedAt).coerceIn(0L, VoiceRecordingSession.MAX_DURATION_MS)
            keyboard?.setElapsed(elapsed / 1_000)
            main.postDelayed(this, 1_000)
        }
    }

    override fun onCreateInputView(): View {
        styleNavigationBar()
        val layout = getSharedPreferences("keyboard_layout", MODE_PRIVATE)
        val view = VoiceKeyboardView(this, layout, ::activeEditor)
        keyboard = view
        view.settings.setOnClickListener { openSettings() }
        view.recent.setOnClickListener { toggleHistory() }
        view.action.setOnClickListener {
            it.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP)
            when (phase) {
                Phase.IDLE -> startRecording()
                Phase.STARTING, Phase.RECORDING -> stopRecording()
                Phase.FINISHING -> Unit
            }
        }
        view.cancel.setOnClickListener { cancelRecording() }
        view.restart.setOnClickListener { if (attempt != null) startRecording() }
        render()
        return view
    }

    @Suppress("DEPRECATION") // Older IME windows paint their own navigation bar and use legacy icon flags.
    private fun styleNavigationBar() {
        val ime = window.window ?: return
        val surface = getColor(R.color.keyboard_surface)
        ime.addFlags(WindowManager.LayoutParams.FLAG_DRAWS_SYSTEM_BAR_BACKGROUNDS)
        ime.navigationBarColor = surface
        if (Build.VERSION.SDK_INT >= 28) ime.navigationBarDividerColor = Color.TRANSPARENT
        if (Build.VERSION.SDK_INT >= 29) ime.isNavigationBarContrastEnforced = false
        // With edge-to-edge, the system buttons can sit outside the keyboard view on a transparent bar.
        if (Build.VERSION.SDK_INT >= 35) ime.setBackgroundDrawable(ColorDrawable(surface))

        val darkIcons = Color.luminance(surface) > 0.5f
        if (Build.VERSION.SDK_INT >= 30) {
            val mask = WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
            ime.insetsController?.setSystemBarsAppearance(if (darkIcons) mask else 0, mask)
        } else {
            val mask = View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR
            val flags = ime.decorView.systemUiVisibility
            ime.decorView.systemUiVisibility = if (darkIcons) flags or mask else flags and mask.inv()
        }
    }

    override fun onEvaluateFullscreenMode(): Boolean = false

    override fun onStartInput(attribute: EditorInfo?, restarting: Boolean) {
        invalidateTarget()
        super.onStartInput(attribute, restarting)
        target = createTarget(attribute)
        status = idleStatus()
        render()
    }

    override fun onStartInputView(info: EditorInfo?, restarting: Boolean) {
        // A hidden view may be shown again without onStartInput. Rebind to a fresh identity.
        invalidateTarget()
        super.onStartInputView(info, restarting)
        viewActive = true
        target = createTarget(info)
        status = idleStatus()
        render()
    }

    override fun onFinishInputView(finishingInput: Boolean) {
        invalidateTarget()
        super.onFinishInputView(finishingInput)
    }

    override fun onFinishInput() {
        invalidateTarget()
        super.onFinishInput()
    }

    override fun onWindowHidden() {
        invalidateTarget()
        super.onWindowHidden()
    }

    override fun onDestroy() {
        destroyed = true
        invalidateTarget()
        history.clear()
        keyboard = null
        main.removeCallbacksAndMessages(null)
        microphoneExecutor.shutdown() // Do not wait for audio/native work on the main thread.
        super.onDestroy()
    }

    private fun createTarget(info: EditorInfo?): InputTarget? {
        val connection = currentInputConnection ?: return null
        if (info == null || info.inputType == InputType.TYPE_NULL) return null
        val password = isPassword(info)
        val chat = !password && isChat(info)
        return InputTarget(connection, password, chat, EditorActions(info, chat))
    }

    private fun invalidateTarget() {
        // Invalidate BEFORE requesting asynchronous cleanup. A queued native result is stale
        // immediately, even if native start/finish/close has not returned yet.
        target = null
        viewActive = false
        discardAttempt()
        preview = ""
        status = "请选择输入框。"
        render()
    }

    private fun discardAttempt() {
        val previous = attempt
        attempt = null
        phase = Phase.IDLE
        main.removeCallbacks(timer)
        previous?.recording?.cancel()
    }

    private fun isCurrent(candidate: InputTarget): Boolean =
        !destroyed && viewActive && target === candidate &&
            currentInputConnection === candidate.connection

    private fun activeEditor(): InputConnection? {
        val destination = target ?: return null
        return if (isCurrent(destination)) destination.connection else null
    }

    private fun startRecording() {
        val destination = target ?: return
        if (!isCurrent(destination)) return
        discardAttempt()
        preview = ""
        if (!hasMicrophonePermission()) {
            status = "请先在设置中授予麦克风权限。"
            render()
            return
        }
        val recording = VoiceRecordingSession(
            applicationContext, destination.chat, microphoneExecutor,
        ) { session, event -> onRecordingEvent(session, event) }
        attempt = Attempt(destination, recording)
        phase = Phase.STARTING
        status = ""
        render()
        recording.start()
    }

    private fun stopRecording() {
        val active = attempt ?: return
        if (!isCurrent(active.target)) {
            invalidateTarget()
            return
        }
        phase = Phase.FINISHING
        main.removeCallbacks(timer)
        active.recording.stop()
        render()
    }

    private fun cancelRecording() {
        if (attempt == null) return
        discardAttempt()
        preview = ""
        status = "已取消，未输入文本。"
        render()
    }

    private fun onRecordingEvent(session: VoiceRecordingSession, event: VoiceRecordingSession.Event) {
        val active = attempt ?: return
        if (active.recording !== session) return
        if (!isCurrent(active.target)) {
            invalidateTarget()
            return
        }
        when (event) {
            is VoiceRecordingSession.Event.Recording -> {
                // A queued "started" event must not undo a user's subsequent stop request.
                if (phase != Phase.FINISHING) {
                    phase = Phase.RECORDING
                    startedAt = event.startedAt
                    main.removeCallbacks(timer)
                    main.post(timer)
                }
            }
            is VoiceRecordingSession.Event.Preview -> {
                if (!active.target.password) {
                    preview = event.text
                    if (status.isEmpty()) keyboard?.showText(preview)
                }
                return
            }
            is VoiceRecordingSession.Event.Stopped -> {
                phase = Phase.FINISHING
                if (event.reachedLimit) status = "已达到 5 分钟上限。"
                main.removeCallbacks(timer)
            }
            is VoiceRecordingSession.Event.Failed -> {
                discardAttempt()
                preview = ""
                status = event.message
            }
            is VoiceRecordingSession.Event.Completed -> {
                // Only the connection captured for this attempt is ever used for automatic
                // insertion. Never fetch a new connection and write an old result into it.
                discardAttempt()
                if (event.text.isEmpty()) {
                    preview = ""
                    status = "未识别到语音。"
                } else {
                    // Preserve the final draft before insertion so a rejected commit can be retried.
                    if (!active.target.password) {
                        preview = event.text
                        remember(event.text)
                    }
                    val inserted = commit(active.target, event.text)
                    if (!isCurrent(active.target)) {
                        invalidateTarget()
                        return
                    }
                    status = when {
                        inserted -> ""
                        active.target.password -> "未能输入文本，请重新录音。"
                        else -> "自动输入失败，可从临时历史重试。"
                    }
                }
            }
        }
        render()
    }

    private fun commit(destination: InputTarget, text: String): Boolean {
        if (!isCurrent(destination)) return false
        return try {
            destination.connection.commitText(text, 1)
        } catch (_: RuntimeException) {
            false
        }
    }

    private fun remember(text: String) {
        history.remove(text)
        history.add(0, text)
        if (history.size > HISTORY_LIMIT) history.removeAt(history.lastIndex)
    }

    private fun toggleHistory() {
        val destination = target ?: return
        if (!isCurrent(destination) || destination.password || attempt != null) return
        keyboard?.toggleHistory(history) { entry ->
            // Never send a queued tap from an old list to a new input connection.
            if (attempt == null && isCurrent(destination)) {
                val inserted = commit(destination, entry)
                if (isCurrent(destination)) {
                    preview = if (inserted) entry else ""
                    status = if (inserted) "" else "未能输入文本。"
                    render()
                }
            }
        }
    }

    private fun openSettings() {
        invalidateTarget()
        requestHideSelf(0)
        try {
            startActivity(Intent(this, SettingsActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        } catch (_: RuntimeException) {
            status = "无法打开设置。"
            render()
        }
    }

    private fun hasMicrophonePermission(): Boolean =
        checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED

    private fun idleStatus(): String = when {
        target == null -> "请选择输入框。"
        !hasMicrophonePermission() -> "请先在设置中授予麦克风权限。"
        else -> ""
    }

    private fun render() {
        val destination = target
        keyboard?.render(
            phase = phase,
            ready = destination != null && isCurrent(destination),
            actions = destination?.actions,
            password = destination?.password == true,
            hasHistory = history.isNotEmpty(),
            status = status,
            transcript = preview,
        )
    }

    companion object {
        private const val HISTORY_LIMIT = 100
        private val CHAT_PACKAGES = setOf(
            "com.tencent.mm", "com.tencent.mobileqq", "com.whatsapp", "com.whatsapp.w4b",
            "org.telegram.messenger", "org.telegram.messenger.web", "org.thoughtcrime.securesms",
            "com.facebook.orca", "com.discord", "com.slack", "com.microsoft.teams",
            "com.ss.android.lark", "com.larksuite.suite",
            "jp.naver.line.android", "com.google.android.apps.messaging", "com.android.mms",
            "com.samsung.android.messaging",
        )

        private fun isPassword(info: EditorInfo): Boolean {
            val inputClass = info.inputType and InputType.TYPE_MASK_CLASS
            val variation = info.inputType and InputType.TYPE_MASK_VARIATION
            return (inputClass == InputType.TYPE_CLASS_TEXT && variation in setOf(
                InputType.TYPE_TEXT_VARIATION_PASSWORD,
                InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD,
                InputType.TYPE_TEXT_VARIATION_WEB_PASSWORD,
            )) || (inputClass == InputType.TYPE_CLASS_NUMBER &&
                variation == InputType.TYPE_NUMBER_VARIATION_PASSWORD)
        }

        private fun isChat(info: EditorInfo): Boolean {
            val shortMessage = info.inputType and InputType.TYPE_MASK_CLASS == InputType.TYPE_CLASS_TEXT &&
                info.inputType and InputType.TYPE_MASK_VARIATION == InputType.TYPE_TEXT_VARIATION_SHORT_MESSAGE
            return shortMessage || info.packageName in CHAT_PACKAGES
        }
    }
}

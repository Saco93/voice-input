package io.github.voiceinput

import android.Manifest
import android.app.Activity
import android.app.AlertDialog
import android.content.ComponentName
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.view.View
import android.view.WindowInsets
import android.view.WindowManager
import android.view.inputmethod.InputMethodManager
import android.widget.Toast
import android.window.OnBackInvokedDispatcher
import io.github.voiceinput.VoiceSettingsView.Page

class SettingsActivity : Activity() {
    private lateinit var screen: VoiceSettingsView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        val snapshot = try {
            SettingsStore.load(this)
        } catch (_: Exception) {
            AlertDialog.Builder(this).setTitle("无法读取设置")
                .setMessage("未覆盖原有设置。请检查应用私有存储后重试。")
                .setPositiveButton("关闭") { _, _ -> finish() }.setCancelable(false).show()
            return
        }
        screen = VoiceSettingsView(this, snapshot, savedInstanceState)
        screen.back.setOnClickListener { navigateBack() }
        screen.save.setOnClickListener { saveSettings() }
        screen.microphone.setOnClickListener { microphonePermission(manual = true) }
        screen.enable.setOnClickListener { openSystemSettings(Intent(Settings.ACTION_INPUT_METHOD_SETTINGS)) }
        screen.picker.setOnClickListener { getSystemService(InputMethodManager::class.java).showInputMethodPicker() }
        if (Build.VERSION.SDK_INT >= 33) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT, ::navigateBack)
        }
        // Android 15 enforces edge-to-edge; older versions already resize the content window.
        if (Build.VERSION.SDK_INT >= 35) {
            screen.setOnApplyWindowInsetsListener { view, insets ->
                val safe = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout() or WindowInsets.Type.ime())
                view.setPadding(safe.left, safe.top, safe.right, safe.bottom)
                insets
            }
        }
        setContentView(screen)
        screen.requestApplyInsets()
        if (savedInstanceState == null && !getPreferences(MODE_PRIVATE).getBoolean("microphone_requested", false)) {
            screen.post { if (!isFinishing && !isDestroyed) microphonePermission(manual = false) }
        }
    }

    override fun onSaveInstanceState(outState: Bundle) {
        if (::screen.isInitialized) screen.saveDraft(outState)
        super.onSaveInstanceState(outState)
    }

    @Deprecated("Used by Android 12 and earlier")
    override fun onBackPressed() = navigateBack()

    private fun navigateBack() {
        when {
            screen.page != Page.HOME -> screen.open(Page.HOME)
            screen.save.visibility != View.VISIBLE -> finish()
            else -> AlertDialog.Builder(this).setTitle("保存更改？")
                .setPositiveButton("保存") { _, _ -> saveSettings(exit = true) }
                .setNegativeButton("放弃更改") { _, _ -> finish() }
                .setNeutralButton("取消", null).show()
        }
    }

    private fun saveSettings(exit: Boolean = false) {
        val settings = try {
            screen.settings()
        } catch (error: IllegalArgumentException) {
            showError(error.message ?: "请检查热词格式。")
            return
        }
        fun persist() {
            try {
                SettingsStore.save(this, settings, screen.keyUpdate())
                screen.saved(SettingsStore.load(this))
                Toast.makeText(this, "设置已保存", Toast.LENGTH_SHORT).show()
                if (exit) finish()
            } catch (error: IllegalArgumentException) {
                screen.open(Page.CLOUD)
                showError(error.message ?: "请检查阿里云配置。")
            } catch (_: Exception) {
                showError("设置未能保存。请检查应用存储和设备 Keystore 后重试。")
            }
        }
        if (screen.removesSavedKey(settings)) {
            AlertDialog.Builder(this).setTitle("移除已保存的密钥？")
                .setMessage("保存后，需重新填写 API Key 才能使用语音识别。")
                .setPositiveButton("移除并保存") { _, _ -> persist() }
                .setNegativeButton("取消", null).show()
        } else {
            persist()
        }
    }

    private fun microphonePermission(manual: Boolean) {
        val granted = checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        val requested = getPreferences(MODE_PRIVATE).getBoolean("microphone_requested", false)
        if (granted || (requested && !shouldShowRequestPermissionRationale(Manifest.permission.RECORD_AUDIO))) {
            if (manual) openSystemSettings(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:$packageName")))
            return
        }
        getPreferences(MODE_PRIVATE).edit().putBoolean("microphone_requested", true).apply()
        requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), MICROPHONE_REQUEST)
    }

    override fun onResume() {
        super.onResume()
        if (::screen.isInitialized) updateSetupStatus()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        // The system keyboard picker can change the current IME without pausing the activity.
        if (hasFocus && ::screen.isInitialized) updateSetupStatus()
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == MICROPHONE_REQUEST && ::screen.isInitialized) updateSetupStatus()
    }

    private fun updateSetupStatus() {
        val microphone = checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        val manager = getSystemService(InputMethodManager::class.java)
        val enabled = manager.enabledInputMethodList.any { it.packageName == packageName }
        val selected = Settings.Secure.getString(contentResolver, Settings.Secure.DEFAULT_INPUT_METHOD)
            ?.let { ComponentName.unflattenFromString(it)?.packageName == packageName } == true
        screen.setupStatus(microphone, enabled, selected)
    }

    private fun openSystemSettings(intent: Intent) {
        try { startActivity(intent) } catch (_: Exception) { showError("无法打开系统设置，请在系统设置中手动操作。") }
    }

    private fun showError(message: String) {
        AlertDialog.Builder(this).setTitle("设置提示").setMessage(message).setPositiveButton("确定", null).show()
    }

    private companion object {
        const val MICROPHONE_REQUEST = 41
    }
}

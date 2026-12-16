package io.github.voiceinput

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import java.util.concurrent.Executor
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference

/** Owns one attempt, never an InputConnection. All native/audio calls run off the main thread. */
internal class VoiceRecordingSession(
    private val context: Context,
    private val chat: Boolean,
    private val microphoneExecutor: Executor,
    listener: (VoiceRecordingSession, Event) -> Unit,
) {
    sealed class Event {
        data class Recording(val startedAt: Long) : Event()
        data class Preview(val text: String) : Event()
        data class Stopped(val reachedLimit: Boolean) : Event()
        data class Completed(val text: String) : Event()
        data class Failed(val message: String) : Event()
    }

    private val main = Handler(Looper.getMainLooper())
    private val callback = AtomicReference<((VoiceRecordingSession, Event) -> Unit)?>(listener)
    private val cancelled = AtomicBoolean(false)
    private val stopRequested = AtomicBoolean(false)
    private val handle = AtomicLong(0)
    private val captureDone = AtomicBoolean(false)
    private val captureError = AtomicReference<String?>(null)
    // Bounded buffering: a slow/disconnected server must not accumulate unlimited audio.
    private val audio = LinkedBlockingQueue<ShortArray>(100)

    fun start() {
        Thread({ runRecognition() }, "voice-input-recognition").start()
    }

    fun stop() {
        stopRequested.set(true)
    }

    /** Main-thread safe, including while start/append/finish is blocked in native code. */
    fun cancel() {
        cancelled.set(true)
        stopRequested.set(true)
        callback.set(null)
        audio.clear()
        releaseHandle()
    }

    private fun runRecognition() {
        try {
            if (cancelled.get()) return
            val settings = try {
                SettingsStore.runtime(context)
            } catch (_: Exception) {
                emit(Event.Failed("设置无效，请打开设置检查配置。"), terminal = true)
                return
            }
            if (cancelled.get()) return
            if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) !=
                PackageManager.PERMISSION_GRANTED
            ) {
                emit(Event.Failed("请先在设置中授予麦克风权限。"), terminal = true)
                return
            }
            if (stopRequested.get()) {
                emit(Event.Completed(""), terminal = true)
                return
            }
            val nativeHandle = NativeEngine.start(
                settings.configJson, settings.alibabaKey, chat,
            )
            // Publish even after cancellation: finally takes ownership and closes a late handle.
            handle.set(nativeHandle)
            if (cancelled.get()) return
            if (nativeHandle == 0L) {
                emit(Event.Failed("无法启动识别，请检查设置和网络。"), terminal = true)
                return
            }
            if (stopRequested.get()) {
                emit(Event.Completed(""), terminal = true)
                return
            }
            microphoneExecutor.execute { captureAudio() }
            while (!cancelled.get()) {
                captureError.get()?.let {
                    emit(Event.Failed(it), terminal = true)
                    return
                }
                val samples = audio.poll(100, TimeUnit.MILLISECONDS)
                if (samples != null) {
                    if (cancelled.get()) return
                    if (!NativeEngine.append(nativeHandle, samples, samples.size)) {
                        emit(Event.Failed("语音传输失败，请检查网络后重录。"), terminal = true)
                        return
                    }
                    if (cancelled.get() || captureError.get() != null) return
                    // null means unchanged; an empty preview explicitly clears the UI.
                    NativeEngine.preview(nativeHandle)?.let { emit(Event.Preview(it)) }
                } else if (captureDone.get()) {
                    // captureDone is published after the final queue offer. Recheck the queue
                    // because a producer can finish between poll timing out and this check.
                    if (audio.isNotEmpty()) continue
                    captureError.get()?.let {
                        emit(Event.Failed(it), terminal = true)
                        return
                    }
                    break
                }
            }
            if (cancelled.get()) return
            val result = NativeEngine.finish(nativeHandle)
            if (result == null) {
                emit(Event.Failed("识别失败，请检查网络后重录。"), terminal = true)
            } else {
                emit(Event.Completed(result), terminal = true)
            }
        } catch (_: LinkageError) {
            emit(Event.Failed("无法加载语音引擎。"), terminal = true)
        } catch (_: Exception) {
            emit(Event.Failed("语音识别失败，请重试。"), terminal = true)
        } finally {
            stopRequested.set(true)
            audio.clear()
            releaseHandle()
        }
    }

    private fun captureAudio() {
        var recorder: AudioRecord? = null
        var reachedLimit = false
        try {
            if (cancelled.get() || stopRequested.get()) return
            if (context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) !=
                PackageManager.PERMISSION_GRANTED
            ) {
                captureError.set("请先在设置中授予麦克风权限。")
                return
            }
            val minimum = AudioRecord.getMinBufferSize(
                SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT,
            )
            if (minimum <= 0) {
                captureError.set("设备不支持所需的录音格式。")
                return
            }
            val mic = AudioRecord(
                MediaRecorder.AudioSource.VOICE_RECOGNITION,
                SAMPLE_RATE,
                AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT,
                maxOf(minimum, CHUNK_SAMPLES * 2 * 2),
            )
            recorder = mic
            if (mic.state != AudioRecord.STATE_INITIALIZED) {
                captureError.set("无法打开麦克风，请重试。")
                return
            }
            if (cancelled.get() || stopRequested.get()) return
            mic.startRecording()
            if (mic.recordingState != AudioRecord.RECORDSTATE_RECORDING) {
                captureError.set("无法开始录音，请检查麦克风。")
                return
            }
            val startedAt = SystemClock.elapsedRealtime()
            if (cancelled.get() || stopRequested.get()) return
            emit(Event.Recording(startedAt))
            val buffer = ShortArray(CHUNK_SAMPLES)
            var buffered = 0
            var captured = 0
            while (!cancelled.get() && !stopRequested.get()) {
                if (SystemClock.elapsedRealtime() - startedAt >= MAX_DURATION_MS ||
                    captured >= MAX_SAMPLES
                ) {
                    reachedLimit = true
                    break
                }
                // Nonblocking reads let cancellation/timeout release the mic independently
                // of the network worker, without stop/release racing a blocking read.
                val count = mic.read(
                    buffer, buffered, minOf(buffer.size - buffered, MAX_SAMPLES - captured),
                    AudioRecord.READ_NON_BLOCKING,
                )
                if (count < 0) {
                    captureError.set("录音中断，请检查麦克风后重录。")
                    return
                }
                if (count == 0) {
                    Thread.sleep(10)
                    continue
                }
                captured += count
                buffered += count
                if (cancelled.get()) return
                if (buffered == buffer.size) {
                    if (!audio.offer(buffer.copyOf())) {
                        captureError.set("网络处理过慢，录音已停止，请重录。")
                        return
                    }
                    buffered = 0
                }
            }
            if (buffered > 0 && !cancelled.get() && !audio.offer(buffer.copyOf(buffered))) {
                captureError.set("网络处理过慢，录音已停止，请重录。")
            }
        } catch (_: SecurityException) {
            captureError.set("请先在设置中授予麦克风权限。")
        } catch (_: Exception) {
            captureError.set("录音失败，请检查麦克风后重录。")
        } finally {
            // Only this executor touches AudioRecord. The next attempt cannot acquire the
            // microphone until this one's stop/release has completed, even on fast re-record.
            recorder?.let { mic ->
                try {
                    if (mic.recordingState == AudioRecord.RECORDSTATE_RECORDING) mic.stop()
                } catch (_: Exception) {
                    // release must still run when stop fails (e.g. permission was revoked).
                } finally {
                    try {
                        mic.release()
                    } catch (_: Exception) {
                        captureError.compareAndSet(null, "麦克风释放失败，请重新打开输入法。")
                    }
                }
            }
            emit(Event.Stopped(reachedLimit))
            captureError.get()?.let {
                emit(Event.Failed(it), terminal = true)
                // Capture failures must also abort a blocked append, not wait for it to return.
                releaseHandle()
            }
            captureDone.set(true)
        }
    }

    private fun emit(event: Event, terminal: Boolean = false) {
        if (cancelled.get() || callback.get() == null) return
        main.post {
            if (!cancelled.get()) {
                val target = if (terminal) callback.getAndSet(null) else callback.get()
                target?.invoke(this, event)
            }
        }
    }

    private fun releaseHandle() {
        val owned = handle.getAndSet(0)
        if (owned == 0L) return
        // Never queue abort behind append/finish, and never call close on the UI thread.
        Thread({
            try {
                NativeEngine.close(owned)
            } catch (_: LinkageError) {
                // The library may be unavailable; no exception details or keys reach the UI.
            } catch (_: Exception) {
                // close is best-effort on an already detached handle; never double-close it.
            }
        }, "voice-input-close").start()
    }

    companion object {
        private const val SAMPLE_RATE = 16_000
        private const val CHUNK_SAMPLES = 1_600
        const val MAX_DURATION_MS = 5 * 60 * 1_000L
        private const val MAX_SAMPLES = SAMPLE_RATE * 5 * 60
    }
}

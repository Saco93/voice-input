package io.github.voiceinput

/** One handle belongs to one dictation. No native call refers to a global current editor. */
internal object NativeEngine {
    init { System.loadLibrary("voice_input_android") }
    external fun start(configJson: String, alibabaKey: String, chat: Boolean): Long
    external fun append(handle: Long, pcm: ShortArray, count: Int): Boolean
    external fun preview(handle: Long): String?
    external fun finish(handle: Long): String?
    external fun close(handle: Long)
}

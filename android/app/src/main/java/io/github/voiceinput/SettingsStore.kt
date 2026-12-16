package io.github.voiceinput

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import android.util.Base64
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

// Deliberately not a data class: its generated toString() would disclose credentials.
class RuntimeSettings(val configJson: String, val alibabaKey: String)

object SettingsStore {
    internal val regions = listOf("beijing", "singapore")
    internal val recognitionPresets = listOf("standard", "low-latency-dictation", "long-form", "custom")
    internal val languages = listOf("english", "simplified-chinese", "traditional-chinese", "japanese", "korean")
    internal const val ALIBABA_SLOT = "alibaba"
    internal const val MESSAGE_MODEL = "qwen-audio-3.1-asr-flash-message"
    private const val KEY_ALIAS = "io.github.voiceinput.settings.aes"

    internal data class VocabularyTerm(val term: String, val weight: Int = 1)

    internal data class Settings(
        val region: String = "beijing",
        val workspaceId: String = "",
        val model: String = MESSAGE_MODEL,
        val recognitionPreset: String = "long-form",
        val languageHintsEnabled: Boolean = true,
        val language: String = "simplified-chinese",
        val vocabulary: List<VocabularyTerm> = emptyList()
    )

    internal data class Snapshot(val settings: Settings, val keyBindings: Map<String, String>)

    /** Only this method decrypts stored keys. configJson never contains a key. */
    @Synchronized
    fun runtime(context: Context): RuntimeSettings {
        val document = readDocument(context)
        val settings = settingsFromDocument(document)
        val secrets = document.optJSONObject("secrets") ?: JSONObject()
        val alibabaKey = decrypt(secrets, ALIBABA_SLOT, alibabaBinding(settings))
        return RuntimeSettings(configJson(settings).toString(), alibabaKey)
    }

    @Synchronized
    internal fun load(context: Context): Snapshot {
        val document = readDocument(context)
        val secrets = document.optJSONObject("secrets") ?: JSONObject()
        val bindings = mutableMapOf<String, String>()
        // Retired credential slots are ignored, even if their records are malformed.
        secrets.optJSONObject(ALIBABA_SLOT)?.let {
            bindings[ALIBABA_SLOT] = it.getString("binding")
        }
        return Snapshot(settingsFromDocument(document), bindings)
    }

    /** null retains a matching key; an empty string deletes it; other strings replace it. */
    @Synchronized
    internal fun save(context: Context, settings: Settings, alibabaKey: String?) {
        val normalized = validate(settings)
        val previous = readDocument(context)
        val secrets = JSONObject()
        // Preserve the existing Alibaba ciphertext and AAD binding; never reuse another slot.
        previous.optJSONObject("secrets")?.optJSONObject(ALIBABA_SLOT)?.let {
            secrets.put(ALIBABA_SLOT, it)
        }
        updateSecret(secrets, ALIBABA_SLOT, alibabaBinding(normalized), alibabaKey)
        // Commit supported settings and ciphertext together, dropping retired fields/slots.
        val document = JSONObject().put("config", configJson(normalized)).put("secrets", secrets)
        val file = settingsFile(context)
        val stream = file.startWrite()
        try {
            stream.write(document.toString().toByteArray(Charsets.UTF_8))
            file.finishWrite(stream)
        } catch (failure: Exception) {
            file.failWrite(stream)
            throw failure
        }
    }

    internal fun alibabaBinding(settings: Settings): String =
        "workspace:${settings.region}:${settings.workspaceId.trim()}"

    internal fun configJson(settings: Settings): JSONObject {
        val vocabulary = JSONArray()
        settings.vocabulary.forEach { vocabulary.put(JSONObject().put("term", it.term).put("weight", it.weight)) }
        val audio3 = JSONObject()
            // Explicitly required: shared serde otherwise infers legacy regional routing.
            .put("endpoint_mode", "workspace")
            .put("region", settings.region)
            .put("workspace_id", settings.workspaceId)
            .put("model", settings.model)
            .put("recognition_preset", settings.recognitionPreset)
            .put("language_hints_enabled", settings.languageHintsEnabled)
            .put("vocabulary", vocabulary)
        return JSONObject().put("asr", JSONObject().put("language", settings.language).put("alibaba_audio3", audio3))
    }

    private fun settingsFromDocument(document: JSONObject): Settings {
        if (!document.has("config")) return Settings()
        val config = document.getJSONObject("config")
        val asr = config.getJSONObject("asr")
        val audio3 = asr.getJSONObject("alibaba_audio3")
        val vocabulary = audio3.getJSONArray("vocabulary")
        val savedModel = audio3.getString("model")
        // Only migrate the two shipped IDs; custom Message deployments keep their IDs.
        val model = when (savedModel.trim()) {
            "qwen-audio-3.0-asr-flash-streaming", "qwen-audio-3.0-asr-flash" -> MESSAGE_MODEL
            else -> savedModel
        }
        return Settings(
            region = audio3.getString("region"),
            workspaceId = audio3.getString("workspace_id"),
            model = model,
            recognitionPreset = audio3.getString("recognition_preset"),
            languageHintsEnabled = audio3.getBoolean("language_hints_enabled"),
            language = asr.getString("language"),
            vocabulary = (0 until vocabulary.length()).map {
                val term = vocabulary.getJSONObject(it)
                VocabularyTerm(term.getString("term"), term.getInt("weight"))
            }
        )
    }

    internal fun validate(settings: Settings): Settings {
        require(settings.region in regions) { "请选择有效的 workspace region。" }
        require(settings.recognitionPreset in recognitionPresets) { "请选择有效的识别 preset。" }
        require(settings.language in languages) { "请选择有效的语言。" }
        val workspaceId = settings.workspaceId.trim()
        require(Regex("[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?").matches(workspaceId)) {
            "Workspace ID 必填，最多 63 个字母、数字或内部连字符，不能填写 URL。"
        }
        require(settings.model.isNotBlank()) { "Message 模型不能为空。" }
        require(settings.model.toByteArray(Charsets.UTF_8).size <= 512 &&
            settings.model.none { Character.isISOControl(it) }) {
            "Message 模型最多 512 个 UTF-8 字节，且不能包含控制字符。"
        }
        validateVocabulary(settings.vocabulary)
        return settings.copy(workspaceId = workspaceId, model = settings.model.trim(),
            vocabulary = settings.vocabulary.map { it.copy(term = it.term.trim()) })
    }

    /** One term per line; an optional TAB followed by a weight. Missing weight means 1. */
    internal fun parseVocabulary(text: String): List<VocabularyTerm> {
        val terms = text.lineSequence().filter { it.isNotBlank() }.mapIndexed { index, line ->
            val parts = line.split('\t')
            require(parts.size <= 2) { "词汇表第 ${index + 1} 条只能有一个 Tab 分隔符。" }
            val weight = if (parts.size == 1 || parts[1].isBlank()) 1 else parts[1].trim().toIntOrNull()
            require(weight != null) { "词汇表第 ${index + 1} 条的权重必须为整数。" }
            VocabularyTerm(parts[0], weight)
        }.toList()
        validateVocabulary(terms)
        return terms.map { it.copy(term = it.term.trim()) }
    }

    internal fun formatVocabulary(terms: List<VocabularyTerm>): String =
        terms.joinToString("\n") { if (it.weight == 1) it.term else "${it.term}\t${it.weight}" }

    private fun validateVocabulary(terms: List<VocabularyTerm>) {
        require(terms.size <= 2000) { "词汇表最多 2000 条。" }
        require(terms.sumOf { it.term.toByteArray(Charsets.UTF_8).size.toLong() } <= 262144) {
            "词汇表文本合计最多 262144 个 UTF-8 字节。"
        }
        val seen = HashSet<String>()
        for ((index, entry) in terms.withIndex()) {
            val label = "词汇表第 ${index + 1} 条"
            val term = entry.term.trim()
            require(term.isNotEmpty() && entry.term.none { Character.isISOControl(it) }) { "$label 不能为空或包含控制字符。" }
            if (term.all { it.code < 128 }) {
                require(term.split(Regex("\\s+")).size <= 7) { "$label 的 ASCII 词组最多 7 个词。" }
            } else {
                require(term.codePointCount(0, term.length) <= 15) { "$label 最多 15 个 Unicode 字符。" }
            }
            require(entry.weight in 1..5 || entry.weight == 50) { "$label 的权重只能为 1–5 或 50。" }
            require(seen.add(term)) { "$label 与前面的条目重复。" }
        }
        require(terms.count { it.weight == 50 } <= 50) { "权重为 50 的词汇最多 50 条。" }
    }

    private fun settingsFile(context: Context): AtomicFile =
        // Neither ciphertext nor configuration should be restored without this device's Keystore key.
        AtomicFile(File(context.applicationContext.noBackupFilesDir, "voice-input-settings.json"))

    private fun readDocument(context: Context): JSONObject {
        val file = settingsFile(context)
        if (!file.baseFile.exists() && !File(file.baseFile.path + ".bak").exists()) return JSONObject()
        return file.openRead().use { JSONObject(it.readBytes().toString(Charsets.UTF_8)) }
    }

    private fun encryptionKey(create: Boolean): SecretKey {
        val store = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        if (store.containsAlias(KEY_ALIAS)) return store.getKey(KEY_ALIAS, null) as SecretKey
        check(create) { "设备加密密钥不可用，请重新填写或清除 API key。" }
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").run {
            init(KeyGenParameterSpec.Builder(KEY_ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setKeySize(256)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setRandomizedEncryptionRequired(true)
                .build())
            generateKey()
        }
    }

    private fun updateSecret(secrets: JSONObject, slot: String, binding: String, value: String?) {
        if (value == null) {
            if (secrets.optJSONObject(slot)?.optString("binding") != binding) secrets.remove(slot)
            return
        }
        if (value.isEmpty()) {
            secrets.remove(slot)
            return
        }
        require(value.isNotBlank() && value.none { it.isWhitespace() || Character.isISOControl(it) }) {
            "API key 不能包含空白或控制字符。"
        }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, encryptionKey(create = true))
        cipher.updateAAD("$slot\n$binding".toByteArray(Charsets.UTF_8))
        val plaintext = value.toByteArray(Charsets.UTF_8)
        val ciphertext = try { cipher.doFinal(plaintext) } finally { plaintext.fill(0) }
        secrets.put(slot, JSONObject().put("binding", binding)
            .put("iv", Base64.encodeToString(cipher.iv, Base64.NO_WRAP))
            .put("ciphertext", Base64.encodeToString(ciphertext, Base64.NO_WRAP)))
    }

    private fun decrypt(secrets: JSONObject, slot: String, binding: String): String {
        val record = secrets.optJSONObject(slot) ?: return ""
        if (record.getString("binding") != binding) return ""
        try {
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.DECRYPT_MODE, encryptionKey(create = false),
                GCMParameterSpec(128, Base64.decode(record.getString("iv"), Base64.NO_WRAP)))
            cipher.updateAAD("$slot\n$binding".toByteArray(Charsets.UTF_8))
            val plaintext = cipher.doFinal(Base64.decode(record.getString("ciphertext"), Base64.NO_WRAP))
            return try { plaintext.toString(Charsets.UTF_8) } finally { plaintext.fill(0) }
        } catch (_: Exception) {
            // Never echo ciphertext, credentials or provider exceptions into UI/logs.
            throw IllegalStateException("已保存的 API key 无法解密，请在设置中重新填写或清除。")
        }
    }
}

package io.github.voiceinput

import android.content.Context
import android.content.ContextWrapper
import android.view.inputmethod.InputMethodManager
import androidx.test.platform.app.InstrumentationRegistry
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.io.File
import java.nio.file.Files

class AndroidIntegrationTest {
    @Test fun systemDiscoversVoiceKeyboardAndSettings() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val manager = context.getSystemService(InputMethodManager::class.java)
        val ime = manager.inputMethodList.single { it.packageName == context.packageName }
        assertEquals(SettingsActivity::class.java.name, ime.settingsActivity)
        assertEquals(VoiceInputService::class.java.name, ime.serviceName)
    }

    @Test fun defaultsUseOnlyMessageSettings() = withIsolatedSettings { context ->
        val settings = SettingsStore.load(context).settings
        assertEquals("qwen-audio-3.1-asr-flash-message", settings.model)
        val runtime = SettingsStore.runtime(context)
        assertEquals("", runtime.alibabaKey)
        assertMessageConfig(runtime.configJson, settings)
    }

    @Test fun credentialsRoundTripWithoutWritingPlaintext() = withIsolatedSettings { context ->
        val settings = SettingsStore.Settings(workspaceId = "test-workspace",
            vocabulary = listOf(SettingsStore.VocabularyTerm("Voice Input", 5)))
        SettingsStore.save(context, settings, "fixture-asr-secret")
        val saved = SettingsStore.runtime(context)
        assertEquals("fixture-asr-secret", saved.alibabaKey)
        assertEquals(settings, SettingsStore.load(context).settings)
        assertMessageConfig(saved.configJson, settings)
        assertFalse(settingsFile(context).readText().contains(saved.alibabaKey))
        assertFalse(saved.configJson.contains(saved.alibabaKey))
        assertFalse(saved.toString().contains(saved.alibabaKey))
        val ciphertext = JSONObject(settingsFile(context).readText()).getJSONObject("secrets")
            .getJSONObject(SettingsStore.ALIBABA_SLOT).toString()

        SettingsStore.save(context, settings, null)
        assertEquals("fixture-asr-secret", SettingsStore.runtime(context).alibabaKey)
        assertEquals(ciphertext, JSONObject(settingsFile(context).readText()).getJSONObject("secrets")
            .getJSONObject(SettingsStore.ALIBABA_SLOT).toString())

        SettingsStore.save(context, settings, "fixture-replacement-secret")
        assertEquals("fixture-replacement-secret", SettingsStore.runtime(context).alibabaKey)
        assertFalse(settingsFile(context).readText().contains("fixture-replacement-secret"))
        SettingsStore.save(context, settings, "")
        assertEquals("", SettingsStore.runtime(context).alibabaKey)
        assertTrue(SettingsStore.load(context).keyBindings.isEmpty())
    }

    @Test fun keysStayBoundToBothWorkspaceAndRegion() = withIsolatedSettings { context ->
        val original = SettingsStore.Settings(workspaceId = "test-workspace")
        val destinations = listOf(
            original.copy(workspaceId = "another-workspace"),
            original.copy(region = "singapore"),
        )
        for (destination in destinations) {
            SettingsStore.save(context, original, "fixture-asr-secret")
            // A changed config must not make the old ciphertext usable at the new endpoint.
            val document = JSONObject(settingsFile(context).readText())
            document.put("config", SettingsStore.configJson(destination))
            settingsFile(context).writeText(document.toString())
            assertEquals("", SettingsStore.runtime(context).alibabaKey)

            SettingsStore.save(context, destination, null)
            assertEquals("", SettingsStore.runtime(context).alibabaKey)
            assertTrue(SettingsStore.load(context).keyBindings.isEmpty())
            SettingsStore.save(context, original, null)
            assertEquals("", SettingsStore.runtime(context).alibabaKey)
        }
    }

    @Test fun legacyModelsMigrateWithoutLosingSettingsOrEncryptedAlibabaKey() = withIsolatedSettings { context ->
        val expected = SettingsStore.Settings(
            region = "singapore",
            workspaceId = "test-workspace",
            recognitionPreset = "custom",
            languageHintsEnabled = false,
            language = "korean",
            vocabulary = listOf(SettingsStore.VocabularyTerm("Voice Input", 5),
                SettingsStore.VocabularyTerm("阿里云", 50)),
        )
        val models = listOf(
            "qwen-audio-3.0-asr-flash-streaming",
            "qwen-audio-3.0-asr-flash",
            " qwen-audio-3.0-asr-flash-streaming ",
            "custom-compatible-message-id",
        )
        for (model in models) {
            SettingsStore.save(context, expected, "fixture-asr-secret")
            val file = settingsFile(context)
            val document = JSONObject(file.readText())
            val secrets = document.getJSONObject("secrets")
            val ciphertext = secrets.getJSONObject(SettingsStore.ALIBABA_SLOT).toString()
            val config = document.getJSONObject("config")
            config.getJSONObject("asr").getJSONObject("alibaba_audio3")
                .put("model", model)
                .put("native_model", "custom-retired-native-model")
                .put("native_final_pass_mode", "always")
            config.put("llm", JSONObject().put("enabled", true).put("model", "retired-model")
                .put("api_base_url", "https://retired.invalid/v1")
                .put("endpoint_mode", "custom").put("credential_id", "openrouter-api-key"))
            document.put("refine_provider", "CUSTOM")
            // Undecryptable obsolete credentials must not block Alibaba recognition.
            secrets.put("custom", JSONObject().put("binding", "custom:https://retired.invalid/v1")
                .put("iv", "invalid").put("ciphertext", "invalid"))
            secrets.put("openrouter", JSONObject().put("binding", "openrouter:https://openrouter.ai/api/v1")
                .put("iv", "invalid").put("ciphertext", "invalid"))
            val legacyJson = document.toString()
            file.writeText(legacyJson)

            val migrated = expected.copy(model = if (model == "custom-compatible-message-id") model else expected.model)
            val snapshot = SettingsStore.load(context)
            assertEquals(migrated, snapshot.settings)
            assertEquals(mapOf(SettingsStore.ALIBABA_SLOT to SettingsStore.alibabaBinding(expected)), snapshot.keyBindings)
            val runtime = SettingsStore.runtime(context)
            assertEquals("fixture-asr-secret", runtime.alibabaKey)
            assertMessageConfig(runtime.configJson, migrated)
            assertEquals(legacyJson, file.readText()) // Reading must not rewrite the user's file.

            SettingsStore.save(context, snapshot.settings, null)
            val persisted = JSONObject(file.readText())
            assertEquals(setOf("config", "secrets"), persisted.keys().asSequence().toSet())
            assertEquals(setOf(SettingsStore.ALIBABA_SLOT), persisted.getJSONObject("secrets").keys().asSequence().toSet())
            assertEquals(ciphertext, persisted.getJSONObject("secrets").getJSONObject(SettingsStore.ALIBABA_SLOT).toString())
            assertMessageConfig(persisted.getJSONObject("config").toString(), migrated)
            assertEquals(migrated, SettingsStore.load(context).settings)
            assertEquals("fixture-asr-secret", SettingsStore.runtime(context).alibabaKey)
            assertFalse(file.readText().contains("fixture-asr-secret"))
        }
    }

    @Test fun malformedRetiredFieldsAreIgnoredAndRetiredKeysAreNeverReused() = withIsolatedSettings { context ->
        val settings = SettingsStore.Settings(workspaceId = "test-workspace",
            recognitionPreset = "low-latency-dictation", language = "japanese")
        SettingsStore.save(context, settings, "fixture-retired-secret")
        val file = settingsFile(context)
        val document = JSONObject(file.readText())
        val secrets = document.getJSONObject("secrets")
        val oldKey = secrets.remove(SettingsStore.ALIBABA_SLOT)
        secrets.put("custom", oldKey) // Even an otherwise matching binding is not an Alibaba slot.
        secrets.put("openrouter", "malformed-retired-record")
        document.put("refine_provider", "UNKNOWN_RETIRED_PROVIDER")
        val config = document.getJSONObject("config")
        config.put("llm", "malformed-retired-config")
        config.getJSONObject("asr").getJSONObject("alibaba_audio3")
            .put("native_model", JSONObject.NULL)
            .put("native_final_pass_mode", JSONObject())
        file.writeText(document.toString())

        assertEquals(settings, SettingsStore.load(context).settings)
        assertTrue(SettingsStore.load(context).keyBindings.isEmpty())
        val runtime = SettingsStore.runtime(context)
        assertEquals("", runtime.alibabaKey)
        assertMessageConfig(runtime.configJson, settings)
        SettingsStore.save(context, settings, null)
        assertEquals(0, JSONObject(file.readText()).getJSONObject("secrets").length())
        assertEquals("", SettingsStore.runtime(context).alibabaKey)
    }

    @Test fun nativeEngineLoadsAndRejectsInvalidSettingsAndStaleHandles() {
        // No DNS lookup, microphone or real service key is needed for these calls.
        assertEquals(0L, NativeEngine.start("{}", "", false))
        assertEquals(0L, NativeEngine.start("{}", "", true))
        assertFalse(NativeEngine.append(0L, shortArrayOf(1), 1))
        assertNull(NativeEngine.preview(0L))
        assertNull(NativeEngine.finish(0L))
        NativeEngine.close(0L)
    }

    private fun assertMessageConfig(json: String, settings: SettingsStore.Settings) {
        val config = JSONObject(json)
        assertEquals(setOf("asr"), config.keys().asSequence().toSet())
        val asr = config.getJSONObject("asr")
        assertEquals(setOf("language", "alibaba_audio3"), asr.keys().asSequence().toSet())
        assertEquals(settings.language, asr.getString("language"))
        val audio3 = asr.getJSONObject("alibaba_audio3")
        assertEquals(setOf("endpoint_mode", "region", "workspace_id", "model",
            "recognition_preset", "language_hints_enabled", "vocabulary"), audio3.keys().asSequence().toSet())
        assertEquals("workspace", audio3.getString("endpoint_mode"))
        assertEquals(settings.region, audio3.getString("region"))
        assertEquals(settings.workspaceId, audio3.getString("workspace_id"))
        assertEquals(settings.model, audio3.getString("model"))
        assertEquals(settings.recognitionPreset, audio3.getString("recognition_preset"))
        assertEquals(settings.languageHintsEnabled, audio3.getBoolean("language_hints_enabled"))
        val vocabulary = audio3.getJSONArray("vocabulary")
        assertEquals(settings.vocabulary.size, vocabulary.length())
        settings.vocabulary.forEachIndexed { index, term ->
            assertEquals(term.term, vocabulary.getJSONObject(index).getString("term"))
            assertEquals(term.weight, vocabulary.getJSONObject(index).getInt("weight"))
        }
    }

    private fun settingsFile(context: Context): File = File(context.noBackupFilesDir, "voice-input-settings.json")

    private fun withIsolatedSettings(block: (Context) -> Unit) {
        // Never read/write production settings or delete/replace an existing Keystore key.
        val target = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = Files.createTempDirectory(target.cacheDir.toPath(), "voice-input-settings-test-").toFile()
        val context = object : ContextWrapper(target) {
            override fun getApplicationContext(): Context = this
            override fun getNoBackupFilesDir(): File = directory
        }
        try {
            block(context)
        } finally {
            directory.deleteRecursively()
        }
    }
}

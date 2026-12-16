package io.github.voiceinput

import android.content.res.Configuration
import android.os.Bundle
import android.os.Parcelable
import android.text.InputType
import android.util.SparseArray
import android.view.ContextThemeWrapper
import android.view.View
import androidx.test.platform.app.InstrumentationRegistry
import io.github.voiceinput.VoiceSettingsView.Page
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class VoiceSettingsViewTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val original = SettingsStore.Settings(workspaceId = "sample-workspace", vocabulary = listOf(
        SettingsStore.VocabularyTerm("Voice Input", 5), SettingsStore.VocabularyTerm("转录")))
    private val binding = mapOf(SettingsStore.ALIBABA_SLOT to SettingsStore.alibabaBinding(original))
    private val snapshot = SettingsStore.Snapshot(original, binding)

    private fun screen(state: Bundle? = null, night: Boolean = false): VoiceSettingsView {
        val base = instrumentation.targetContext
        val config = Configuration(base.resources.configuration).apply {
            uiMode = (uiMode and Configuration.UI_MODE_NIGHT_MASK.inv()) or
                (if (night) Configuration.UI_MODE_NIGHT_YES else Configuration.UI_MODE_NIGHT_NO)
        }
        val context = ContextThemeWrapper(base.createConfigurationContext(config), R.style.VoiceSettings)
        return VoiceSettingsView(context, snapshot, state)
    }

    @Test fun homeShowsCommonOptionsAndOnlyOffersSaveForChanges() = instrumentation.runOnMainSync {
        for (night in listOf(false, true)) {
            val view = screen(night = night)
            view.setupStatus(granted = true, enabled = true, selected = true)
            view.measure(View.MeasureSpec.makeMeasureSpec(view.dp(320), View.MeasureSpec.EXACTLY),
                View.MeasureSpec.makeMeasureSpec(view.dp(640), View.MeasureSpec.EXACTLY))
            view.layout(0, 0, view.measuredWidth, view.measuredHeight)
            assertEquals(Page.HOME, view.page)
            assertEquals(original, view.settings())
            assertEquals("2 条", view.termsRow.summary)
            assertEquals("北京 · 已配置", view.cloudRow.summary)
            assertTrue(view.systemRow.summary.contains("已授权"))
            for (item in listOf(view.hintsRow, view.termsRow, view.cloudRow, view.systemRow, view.back)) {
                assertTrue(item.height >= view.dp(48))
            }
            assertEquals(View.INVISIBLE, view.save.visibility)
            view.hintsRow.performClick()
            assertEquals(View.VISIBLE, view.save.visibility)
            assertFalse(view.settings().languageHintsEnabled)
            view.hintsRow.performClick()
            assertEquals(View.INVISIBLE, view.save.visibility)
            view.systemRow.performClick()
            assertEquals(Page.SYSTEM, view.page)
            view.setupStatus(granted = false, enabled = true, selected = true)
            assertTrue(view.systemRow.summary.contains("需要麦克风权限"))
        }
    }

    @Test fun vocabularyEditsSurviveNavigationAndErrorsReturnToTerms() = instrumentation.runOnMainSync {
        val view = screen()
        view.termsRow.performClick()
        assertEquals(Page.TERMS, view.page)
        view.vocabulary.setSelection(view.vocabulary.length())
        view.insertTab.performClick()
        view.vocabulary.append("3")
        view.open(Page.HOME)
        assertEquals(3, view.settings().vocabulary.last().weight)
        assertEquals(View.VISIBLE, view.save.visibility)
        view.vocabulary.append("\n转录")
        assertTrue(runCatching { view.settings() }.exceptionOrNull() is IllegalArgumentException)
        assertEquals(Page.TERMS, view.page)
        view.vocabulary.setText("阿里云\t50")
        view.saved(SettingsStore.Snapshot(view.settings(), binding))
        assertEquals(Page.HOME, view.page)
        assertEquals("1 条", view.termsRow.summary)
        assertEquals(View.INVISIBLE, view.save.visibility)
    }

    @Test fun workspaceChangesDiscardTypedSecretsAndRemovingAKeyIsReversible() = instrumentation.runOnMainSync {
        val view = screen()
        view.cloudRow.performClick()
        assertEquals(Page.CLOUD, view.page)
        assertNull(view.keyUpdate())
        assertFalse(view.removesSavedKey(view.settings()))
        view.removeKey.performClick()
        assertTrue(view.removesSavedKey(view.settings()))
        assertEquals("", view.keyUpdate())
        assertFalse(view.key.isEnabled)
        view.removeKey.performClick()
        assertTrue(view.key.isEnabled)
        assertNull(view.keyUpdate())
        view.key.setText("fixture-key")
        view.workspace.setText("another-id")
        assertEquals(View.GONE, view.removeKey.visibility)
        assertNull(view.keyUpdate())
        assertTrue(view.removesSavedKey(view.settings()))
        view.key.setText("replacement")
        assertFalse(view.removesSavedKey(view.settings()))
        view.workspace.setText(original.workspaceId)
        assertNull(view.keyUpdate())
        assertEquals(View.INVISIBLE, view.save.visibility)
    }

    @Test fun rotationRestoresTheDraftButNeverTheApiKey() = instrumentation.runOnMainSync {
        val before = screen()
        before.hintsRow.performClick()
        before.cloudRow.performClick()
        before.workspace.setText("other-workspace")
        before.model.setText("custom-model")
        before.key.setText("fixture-key")
        assertEquals(InputType.TYPE_TEXT_VARIATION_PASSWORD, before.key.inputType and InputType.TYPE_MASK_VARIATION)
        val state = Bundle()
        val hierarchy = SparseArray<Parcelable>()
        before.saveDraft(state)
        before.saveHierarchyState(hierarchy)
        assertNull(hierarchy[before.key.id])
        val restored = screen(state, night = true)
        restored.restoreHierarchyState(hierarchy)
        assertEquals(Page.CLOUD, restored.page)
        assertEquals(before.settings(), restored.settings())
        assertNull(restored.keyUpdate())
        assertEquals(View.VISIBLE, restored.save.visibility)
    }
}

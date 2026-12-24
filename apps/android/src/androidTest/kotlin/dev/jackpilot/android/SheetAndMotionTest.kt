package dev.jackpilot.android

import android.os.ParcelFileDescriptor
import androidx.activity.compose.setContent
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.v2.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.test.core.app.ActivityScenario
import androidx.test.platform.app.InstrumentationRegistry
import dev.jackpilot.android.gallery.GalleryActivity
import dev.jackpilot.android.ui.components.CodeBlock
import dev.jackpilot.android.ui.components.DecisionButtons
import dev.jackpilot.android.ui.components.JackSheet
import dev.jackpilot.android.ui.theme.JackMotion
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.LocalJackMotion
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

class SheetAndMotionTest {
    @get:Rule
    val compose = createEmptyComposeRule()

    @Test
    fun leavingTheSheetIsNeverAYes() {
        var visible by mutableStateOf(true)
        val answers = mutableListOf<String>()
        fun answer(text: String) {
            answers += text
            visible = false
        }
        show({
            JackSheet(
                visible = visible,
                title = "Question",
                onDismiss = { answer("dismissed") },
                actions = {
                    DecisionButtons("No", { answer("denied") }, "Yes", { answer("approved") })
                },
            ) { CodeBlock("ls") }
        }) {
            compose.onNodeWithText("Question").assertIsDisplayed()
            shell("input keyevent KEYCODE_BACK")
            compose.waitUntil(5_000) { answers.isNotEmpty() }
            compose.waitForIdle()
            compose.onNodeWithText("Question").assertDoesNotExist()
            assertEquals(listOf("dismissed"), answers)

            visible = true
            compose.onNodeWithText("Yes").performClick()
            compose.waitForIdle()
            compose.onNodeWithText("Question").assertDoesNotExist()
            assertEquals(listOf("dismissed", "approved"), answers)
        }
    }

    /** Changes a system setting for a moment, and puts it back. */
    @Test
    fun motionFollowsTheSystemSetting() {
        val before = shell("settings get global animator_duration_scale")
        var motion: JackMotion? = null
        try {
            shell("settings put global animator_duration_scale 1")
            show({ motion = LocalJackMotion.current }) {
                compose.waitUntil(5_000) { motion == JackMotion(reduced = false) }
                shell("settings put global animator_duration_scale 0")
                compose.waitUntil(5_000) { motion == JackMotion(reduced = true) }
            }
        } finally {
            val restore = if (before == "null") "delete" else "put"
            val value = if (before == "null") "" else before
            shell("settings $restore global animator_duration_scale $value")
        }
    }

    private fun show(content: @Composable () -> Unit, check: () -> Unit) {
        ActivityScenario.launch(GalleryActivity::class.java).use { scenario ->
            scenario.onActivity { it.setContent { JackPilotTheme(content) } }
            compose.waitForIdle()
            check()
        }
    }

    private fun shell(command: String): String {
        val output = InstrumentationRegistry.getInstrumentation().uiAutomation
            .executeShellCommand(command)
        return ParcelFileDescriptor.AutoCloseInputStream(output).bufferedReader()
            .use { it.readText().trim() }
    }
}

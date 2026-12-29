package dev.jackpilot.android

import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Text
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.v2.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.dp
import androidx.test.core.app.ActivityScenario
import dev.jackpilot.android.chat.AboveField
import dev.jackpilot.android.gallery.GalleryActivity
import dev.jackpilot.android.ui.components.InputBar
import dev.jackpilot.android.ui.components.JackButton
import dev.jackpilot.android.ui.components.StopButton
import dev.jackpilot.android.ui.theme.JackPilotTheme
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test

class ChatWritingLayoutTest {
    @get:Rule
    val compose = createEmptyComposeRule()

    /** On a small screen with the largest letters. */
    @Test
    fun longWordsLeaveStopOnTheScreen() {
        val taps = mutableListOf<String>()
        ActivityScenario.launch(GalleryActivity::class.java).use { scenario ->
            scenario.onActivity {
                it.setContent {
                    val density = Density(LocalDensity.current.density, fontScale = 2f)
                    JackPilotTheme {
                        CompositionLocalProvider(LocalDensity provides density) {
                            Column(Modifier.size(320.dp, 300.dp)) {
                                AboveField {
                                    Column {
                                        Text("Stop had no effect. ".repeat(30))
                                        JackButton("Close", { taps += "close" })
                                    }
                                }
                                InputBar(
                                    value = "",
                                    onValueChange = {},
                                    onSend = {},
                                    placeholder = "Message",
                                    stop = StopButton.Stop,
                                    onStop = { taps += "stop" },
                                )
                            }
                        }
                    }
                }
            }
            compose.waitForIdle()
            compose.onNodeWithText("Stop").assertIsDisplayed().performClick()
            compose.onNodeWithText("Close").performScrollTo().assertIsDisplayed().performClick()
            compose.onNodeWithText("Stop").assertIsDisplayed()
            compose.waitForIdle()
            assertEquals(listOf("stop", "close"), taps)
        }
    }
}

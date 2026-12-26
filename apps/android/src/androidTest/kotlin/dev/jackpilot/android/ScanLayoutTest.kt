package dev.jackpilot.android

import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.requiredSize
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasScrollAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.DpSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.height
import androidx.compose.ui.unit.width
import androidx.test.core.app.ActivityScenario
import dev.jackpilot.android.gallery.GalleryActivity
import dev.jackpilot.android.pairing.ScanScreen
import dev.jackpilot.android.ui.theme.JackPilotTheme
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

/** With a stand-in for the camera, whose picture is almost as tall as a phone. */
class ScanLayoutTest {
    @get:Rule
    val compose = createEmptyComposeRule()

    @Test
    fun theWayOutIsNeverBelowTheEdge() {
        for (size in listOf(DpSize(411.dp, 914.dp), DpSize(360.dp, 640.dp), DpSize(800.dp, 360.dp))) {
            for (fontScale in listOf(1f, 2f)) for (isForeign in listOf(false, true)) {
                check(size, fontScale, isForeign)
            }
        }
    }

    private fun check(size: DpSize, fontScale: Float, isForeign: Boolean) {
        val name = "$size, text x $fontScale, foreign $isForeign"
        val ratio = if (size.width < size.height) 9f / 16 else 16f / 9
        ActivityScenario.launch(GalleryActivity::class.java).use { scenario ->
            scenario.onActivity {
                it.setContent {
                    // It may be larger than the device. Then it is laid out all the same.
                    val density = Density(LocalDensity.current.density, fontScale)
                    CompositionLocalProvider(LocalDensity provides density) {
                        Box(Modifier.requiredSize(size).testTag("screen")) {
                            JackPilotTheme {
                                ScanScreen(isForeign, onBack = {}) {
                                    Spacer(Modifier.aspectRatio(ratio).testTag("picture"))
                                }
                            }
                        }
                    }
                }
            }
            val screen = compose.onNodeWithTag("screen").getUnclippedBoundsInRoot()
            val button = compose.onNode(hasText("Paste text instead") and hasClickAction())
                .getUnclippedBoundsInRoot()
            val picture = compose.onNodeWithTag("picture").getUnclippedBoundsInRoot()
            // On a low screen with large text it can only be reached by scrolling.
            val scrolls = compose.onAllNodes(hasScrollAction()).fetchSemanticsNodes().isNotEmpty()
            assertEquals(name, size.height < 400.dp && fontScale > 1, scrolls)
            assertTrue("$name: $button is not in $screen", scrolls || button.bottom <= screen.bottom)
            assertTrue("$name: $picture reaches $button", picture.bottom <= button.top)
            assertTrue("$name: $picture is too small", picture.height >= screen.height / 6)
            val shown = picture.width / picture.height
            assertTrue("$name: $picture is not $ratio", shown in ratio * 0.95f..ratio * 1.05f)
        }
    }
}

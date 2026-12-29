package dev.jackpilot.android

import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.requiredSize
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.hasAnyDescendant
import androidx.compose.ui.test.hasScrollAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.junit4.v2.createEmptyComposeRule
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.DpSize
import androidx.compose.ui.unit.dp
import androidx.test.core.app.ActivityScenario
import dev.jackpilot.android.gallery.GalleryActivity
import dev.jackpilot.android.net.Cause
import dev.jackpilot.android.push.PushApp
import dev.jackpilot.android.push.PushScreen
import dev.jackpilot.android.push.PushState
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.OfflineReason
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class PushLayoutTest {
    @get:Rule
    val compose = createEmptyComposeRule()

    private var cause by mutableStateOf<Cause?>(null)

    @Test
    fun noButtonMovesWithTheBanner() {
        for (size in listOf(DpSize(320.dp, 480.dp), DpSize(411.dp, 914.dp), DpSize(800.dp, 360.dp))) {
            for (fontScale in listOf(1f, 2f)) for (last in listOf("Copy the address", "Switch off")) {
                check(size, fontScale, last)
            }
        }
    }

    /** With the page scrolled to the button [to]. */
    private fun check(size: DpSize, fontScale: Float, to: String) {
        cause = null
        // On, but the Mac has no address yet: this state has every button.
        val state = PushState(
            "https://ntfy.example.internal", isOn = true, isRegistered = false,
            problem = null, PushApp(isThere = true),
        )
        ActivityScenario.launch(GalleryActivity::class.java).use { scenario ->
            scenario.onActivity {
                it.setContent {
                    // It may be larger than the device. Then it is laid out all the same.
                    val density = Density(LocalDensity.current.density, fontScale)
                    CompositionLocalProvider(LocalDensity provides density) {
                        Box(Modifier.requiredSize(size)) {
                            JackPilotTheme {
                                val offline = LinkState.Offline(OfflineReason.NoNetwork)
                                val link = if (cause == null) LinkState.Live else offline
                                PushScreen(state, link, cause, {}, {}, {}, {})
                            }
                        }
                    }
                }
            }
            compose.waitForIdle()
            compose.onNodeWithText(to).performScrollTo()
            val before = places()
            for (next in listOf(Cause.VpnNeeded, null, Cause.NoAnswer, Cause.VpnNeeded, null)) {
                scenario.onActivity { cause = next }
                compose.waitForIdle()
                assertEquals("$size, text x $fontScale, at $to, $next", before, places())
            }
            // The end of the page can still be moved out from under the longest banner.
            scenario.onActivity { cause = Cause.VpnNeeded }
            compose.waitForIdle()
            compose.onNode(hasScrollAction() and hasAnyDescendant(hasText("Switch off")))
                .performSemanticsAction(SemanticsActions.ScrollBy) { it(0f, 100_000f) }
            compose.waitForIdle()
            val end = compose.onNodeWithText("Switch off").getUnclippedBoundsInRoot().bottom
            val banner = compose.onNodeWithText("VPN needed", substring = true)
            assertTrue("$size, text x $fontScale", end <= banner.getUnclippedBoundsInRoot().top)
        }
    }

    private fun places() = listOf("Copy the address", "Try again", "Switch off").map {
        compose.onNodeWithText(it).getUnclippedBoundsInRoot()
    }
}

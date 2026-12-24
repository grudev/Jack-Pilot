package dev.jackpilot.android.ui

import androidx.compose.animation.core.SnapSpec
import androidx.compose.animation.core.TweenSpec
import dev.jackpilot.android.ui.components.ShortKey
import dev.jackpilot.android.ui.theme.JackMotion
import dev.jackpilot.android.ui.theme.JackType
import dev.jackpilot.android.ui.theme.MaterialTypography
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue

class ThemeTest {
    @Test
    fun `fades take 350 ms and moves 500 ms`() {
        val motion = JackMotion(reduced = false)
        assertEquals(350, assertIs<TweenSpec<Float>>(motion.fade<Float>()).durationMillis)
        assertEquals(500, assertIs<TweenSpec<Float>>(motion.move<Float>()).durationMillis)
    }

    @Test
    fun `nothing moves with reduced motion`() {
        val motion = JackMotion(reduced = true)
        assertIs<SnapSpec<Float>>(motion.fade<Float>())
        assertIs<SnapSpec<Float>>(motion.move<Float>())
    }

    @Test
    fun `no text is smaller than 15 sp`() {
        val styles = with(MaterialTypography) {
            listOf(
                displayLarge, displayMedium, displaySmall,
                headlineLarge, headlineMedium, headlineSmall,
                titleLarge, titleMedium, titleSmall,
                bodyLarge, bodyMedium, bodySmall,
                labelLarge, labelMedium, labelSmall,
                JackType.Small, JackType.Code, JackType.Key,
            )
        }
        assertTrue(styles.all { it.fontSize.value >= 15f })
        assertEquals(17f, JackType.Body.fontSize.value)
        assertEquals(15f, JackType.Code.fontSize.value)
    }

    @Test
    fun `a key is four groups of four hex digits and nothing else`() {
        val key = ShortKey.parse("4F2A-91C0-7BD3-E865")
        assertEquals(listOf("4F2A", "91C0", "7BD3", "E865"), key?.groups)
        for (wrong in listOf(
            "",
            "4F2A-91C0-7BD3",
            "4F2A-91C0-7BD3-E865-0000",
            "4F2A-91C0-7BD3-E86",
            "4F2A91C07BD3E865",
            "4F2A-91C0-7BD3-E86G",
            "4F2A-91C0-7BD3-E86О",
            "4F2A-91C0-7BD3-E865\n",
        )) {
            assertNull(ShortKey.parse(wrong), "accepted: $wrong")
        }
    }
}

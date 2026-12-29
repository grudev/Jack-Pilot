package dev.jackpilot.android.ui

import androidx.compose.ui.graphics.Color
import dev.jackpilot.android.ui.theme.ColorPair
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.MaterialColors
import kotlin.math.pow
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertTrue

class ContrastTest {
    private val surfaces = mapOf(
        "screen" to JackColors.Screen,
        "top bar" to JackColors.TopBar,
        "tool row" to JackColors.ToolRow,
        "row" to JackColors.Row,
        "bubble" to JackColors.Bubble,
        "sheet" to JackColors.Sheet,
        "code" to JackColors.Code,
    )

    @Test
    fun `formula gives the known values`() {
        assertEquals(21.0, contrast(ColorPair(Color.White, Color.Black)), 0.01)
        assertEquals(1.0, contrast(ColorPair(Color.White, Color.White)), 0.01)
        // The lightest grey that still passes on white.
        assertEquals(4.54, contrast(ColorPair(Color(0xFF767676), Color.White)), 0.01)
    }

    @Test
    fun `text and secondary text are readable on every surface`() {
        for ((name, surface) in surfaces) {
            check("text on $name", ColorPair(JackColors.Text, surface))
            check("secondary text on $name", ColorPair(JackColors.SecondaryText, surface))
        }
    }

    @Test
    fun `filled pairs are readable`() {
        check("amber button and your bubble", JackPairs.You)
        check("approve", JackPairs.Approve)
        check("deny", JackPairs.Deny)
        check("offline banner", JackPairs.Offline)
        check("code", JackPairs.Code)
        check("Jack's bubble", JackPairs.Jack)
        check("disabled", JackPairs.Disabled)
    }

    /** Only where a component puts them: red is too weak on rows, bubbles and sheets. */
    @Test
    fun `coloured words are readable where they are used`() {
        check("connected in the top bar", ColorPair(JackColors.Safe, JackColors.TopBar))
        check("reconnecting in the top bar", ColorPair(JackColors.You, JackColors.TopBar))
        check("offline in the top bar", ColorPair(JackColors.Refused, JackColors.TopBar))
        check("step in a tool row", ColorPair(JackColors.Machine, JackColors.ToolRow))
        check("done in a tool row", ColorPair(JackColors.Safe, JackColors.ToolRow))
        check("refused in a tool row", ColorPair(JackColors.Refused, JackColors.ToolRow))
        check("a sign of ours in a command", ColorPair(JackColors.Machine, JackColors.Code))
        check("the Mac's key", ColorPair(JackColors.Machine, JackColors.Row))
        check("the phone's key", ColorPair(JackColors.You, JackColors.Row))
        check("a matching key", ColorPair(JackColors.Safe, JackColors.Row))
        for (color in listOf(
            JackColors.You,
            JackColors.Machine,
            JackColors.Safe,
            JackColors.Refused,
        )) {
            check("meaning colour on the screen", ColorPair(color, JackColors.Screen))
        }
    }

    @Test
    fun `Material's own parts are readable`() = with(MaterialColors) {
        check("primary", ColorPair(onPrimary, primary))
        check("primary container", ColorPair(onPrimaryContainer, primaryContainer))
        check("secondary", ColorPair(onSecondary, secondary))
        check("tertiary", ColorPair(onTertiary, tertiary))
        check("error", ColorPair(onError, error))
        check("error container", ColorPair(onErrorContainer, errorContainer))
        check("surface", ColorPair(onSurface, surface))
        check("surface variant", ColorPair(onSurfaceVariant, surfaceVariant))
    }

    private fun check(name: String, pair: ColorPair) {
        val ratio = contrast(pair)
        println("%-32s %5.2f:1".format(name, ratio))
        assertTrue(ratio >= 4.5, "$name is only %.2f:1".format(ratio))
    }

    /** WCAG 2 contrast ratio. */
    private fun contrast(pair: ColorPair): Double {
        val a = luminance(pair.content)
        val b = luminance(pair.container)
        return (maxOf(a, b) + 0.05) / (minOf(a, b) + 0.05)
    }

    private fun luminance(color: Color): Double {
        assertEquals(1f, color.alpha, "a see-through colour has no fixed contrast")
        return 0.2126 * linear(color.red) + 0.7152 * linear(color.green) + 0.0722 * linear(color.blue)
    }

    private fun linear(channel: Float): Double =
        if (channel <= 0.04045f) channel / 12.92 else ((channel + 0.055) / 1.055).pow(2.4)
}

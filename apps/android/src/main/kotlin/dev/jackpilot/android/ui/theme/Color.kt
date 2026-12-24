package dev.jackpilot.android.ui.theme

import androidx.compose.runtime.Immutable
import androidx.compose.ui.graphics.Color

/** Colours carry meaning, so a component that uses one also shows a word or an icon. */
object JackColors {
    val You = Color(0xFFFFB13D)
    val Machine = Color(0xFF86A0FF)
    val Safe = Color(0xFF5FF0C2)

    /** Too weak for text on rows, bubbles and sheets (under 4.5:1). Use [JackPairs.Deny] there. */
    val Refused = Color(0xFFFF6482)

    val Text = Color(0xFFF4F1FF)
    val SecondaryText = Color(0xFFB3B9EA)

    val Screen = Color(0xFF151A4A)
    val TopBar = Color(0xFF1B215C)
    val ToolRow = Color(0xFF20276B)
    val Row = Color(0xFF262E79)
    val Bubble = Color(0xFF2A3283)
    val Sheet = Color(0xFF2B3389)
    val Code = Color(0xFF10143C)

    val Scrim = Color(0xBB05071C)
}

/** A text colour and the surface under it. */
@Immutable
data class ColorPair(val content: Color, val container: Color)

/** Components take filled colours from here, so the contrast test covers what is drawn. */
object JackPairs {
    val You = ColorPair(content = Color(0xFF2B1700), container = JackColors.You)
    val Approve = ColorPair(content = Color(0xFF063A30), container = JackColors.Safe)
    val Deny = ColorPair(content = Color(0xFFFFC4D0), container = Color(0xFF4A2352))
    val Offline = ColorPair(content = Color(0xFFFFD3DC), container = Color(0xFF5A2348))
    val Code = ColorPair(content = Color(0xFFFFE0AE), container = JackColors.Code)
    val Jack = ColorPair(content = JackColors.Text, container = JackColors.Bubble)
    val Disabled = ColorPair(content = JackColors.SecondaryText, container = JackColors.Row)
}

package dev.jackpilot.android.approval

import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.text
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.style.TextDirection
import dev.jackpilot.android.ui.theme.JackColors

/** Unicode's left-to-right override. It has no width, and holds up to the end of its line. */
private const val LEFT_TO_RIGHT = "\u202d"

/**
 * Whether a line with this text in it could be shown in another order than the one in which it runs.
 * For a text whose unseen signs are written as numbers already.
 */
internal val String.canTurn: Boolean
    get() = codePoints().anyMatch(::canTurn)

internal val List<Marked>.canTurn: Boolean
    get() = any { it.text.canTurn }

/** Letters and digits of scripts written from right to left. What is too new to be known could be one. */
private fun canTurn(point: Int): Boolean = when (Character.getDirectionality(point)) {
    Character.DIRECTIONALITY_RIGHT_TO_LEFT,
    Character.DIRECTIONALITY_RIGHT_TO_LEFT_ARABIC,
    Character.DIRECTIONALITY_ARABIC_NUMBER,
    Character.DIRECTIONALITY_UNDEFINED,
    -> true
    else -> false
}

/**
 * A text of a request for the layout, and for nothing else: a screen reader and whatever compares
 * get the text without the signs that keep its order.
 */
internal data class InOrder(val text: String, val marks: List<IntRange>)

internal fun inOrder(text: Marked): InOrder {
    if (!text.text.canTurn) return InOrder(text.text, text.marks)
    // One sign more for each line that has begun.
    fun moved(at: Int) = at + 1 + text.text.substring(0, at).count { it == '\n' }
    return InOrder(inOrder(text.text), text.marks.map { moved(it.first)..moved(it.last) })
}

internal fun inOrder(text: String): String =
    if (text.canTurn) text.lineSequence().joinToString("\n") { LEFT_TO_RIGHT + it } else text

/**
 * For a window of Android's own, where the layout isn't ours: letters that could turn a line are
 * written as their numbers, like what can't be seen.
 */
internal fun inNumbers(text: String): String = buildString {
    text.codePoints().forEach {
        if (canTurn(it)) append("\\u{${it.toString(16)}}") else appendCodePoint(it)
    }
}

/**
 * A text of Jack's, from left to right in the order of its characters. The signs that are not in the
 * text itself have a colour of their own.
 */
@Composable
internal fun Written(text: Marked, color: Color, style: TextStyle, modifier: Modifier = Modifier) {
    val drawn = remember(text) {
        val ordered = inOrder(text)
        buildAnnotatedString {
            append(ordered.text)
            for (mark in ordered.marks) {
                addStyle(SpanStyle(color = JackColors.Machine), mark.first, mark.last + 1)
            }
        }
    }
    Text(
        drawn,
        modifier.clearAndSetSemantics { this.text = AnnotatedString(text.spoken) },
        color = color,
        // A command begins at the left, whatever its first letter is.
        style = style.copy(textDirection = TextDirection.Ltr),
    )
}

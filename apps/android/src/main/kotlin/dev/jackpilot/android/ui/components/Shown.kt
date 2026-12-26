package dev.jackpilot.android.ui.components

/**
 * A text from the Mac or from Jack, for the screen: at most [longest] characters, and each sign that
 * can't be seen, or that turns the text around, written as its number. With [keepLines], line breaks
 * and tabs stay.
 */
internal fun shown(text: String, longest: Int = 64, keepLines: Boolean = false): String =
    buildString {
        val whole = if (keepLines) text.replace("\r\n", "\n") else text
        val points = whole.codePoints().iterator()
        var count = 0
        while (points.hasNext()) {
            if (count++ == longest) {
                append('…')
                break
            }
            appendShown(points.nextInt(), keepLines)
        }
    }

/** One character as [shown] writes it. */
internal fun StringBuilder.appendShown(point: Int, keepLines: Boolean) {
    val isLayout = keepLines && (point == '\n'.code || point == '\t'.code)
    if (!isLayout && isUnseen(point)) {
        append("\\u{${point.toString(16)}}")
    } else {
        appendCodePoint(point)
    }
}

/** Control characters, and what the daemon calls unseen in `audit.rs`. */
internal fun isUnseen(point: Int): Boolean =
    Character.isISOControl(point) || Unseen.any { point in it }

private val Unseen = listOf(
    0xad..0xad, 0x34f..0x34f, 0x600..0x605, 0x61c..0x61c, 0x6dd..0x6dd, 0x70f..0x70f,
    0x890..0x891, 0x8e2..0x8e2, 0x115f..0x1160, 0x17b4..0x17b5, 0x180b..0x180f, 0x200b..0x200f,
    0x2028..0x202e, 0x2060..0x206f, 0x3164..0x3164, 0xfe00..0xfe0f, 0xfeff..0xfeff, 0xffa0..0xffa0,
    0xfff0..0xfffb, 0x110bd..0x110bd, 0x110cd..0x110cd, 0x13430..0x1343f, 0x1bca0..0x1bca3,
    0x1d173..0x1d17a, 0xe0000..0xe0fff,
)

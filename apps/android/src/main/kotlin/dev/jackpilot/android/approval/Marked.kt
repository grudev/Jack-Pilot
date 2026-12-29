package dev.jackpilot.android.approval

import dev.jackpilot.android.ui.components.isUnseen

/** The most characters and lines of one piece: a long text is never laid out as one. */
private const val PIECE = 1_000
private const val LINES = 20

/** The widest indentation that is left as it is. */
private const val INDENT = 40

private const val SPACE = "·"
private const val TAB = "⇥"
private const val LINE_BREAK = "↵"

/**
 * A part of a text from Jack, as it is drawn.
 *
 * @property marks where [text] has a sign of ours in place of one that can't be seen. They get a
 * colour of their own, because the same signs can also be typed in a command.
 * @property spoken for a screen reader: with the spaces, tabs and line breaks themselves
 */
internal data class Marked(val text: String, val marks: List<IntRange>, val spoken: String)

/**
 * The whole of [text], with nothing in it that can't be seen: each line break has a sign, and so
 * have tabs, spaces that a reader could miss, and whatever is invisible or turns the text around.
 * Without a sign, a line only goes on below because the screen is narrow.
 */
internal fun marked(text: String): List<Marked> {
    val pieces = MarkedPieces()
    var at = 0
    while (at < text.length) {
        val point = text.codePointAt(at)
        if (point == ' '.code) {
            var end = at
            while (end < text.length && text[end] == ' ') end++
            val isPlain = isPlain(text, at, end)
            repeat(end - at) { if (isPlain) pieces.add(point) else pieces.mark(SPACE, " ") }
            at = end
            continue
        }
        at += Character.charCount(point)
        when {
            point == '\n'.code -> pieces.endLine()
            point == '\t'.code -> pieces.mark(TAB, "\t")
            isHidden(point) -> "\\u{${point.toString(16)}}".let { pieces.mark(it, it) }
            else -> pieces.add(point)
        }
    }
    return pieces.end()
}

/** Whether a reader sees the spaces from [start] to [end] as they are. */
private fun isPlain(text: String, start: Int, end: Int): Boolean {
    if (end == text.length || text[end] == '\n') return false
    val isIndent = start == 0 || text[start - 1] == '\n'
    return end - start == 1 || (isIndent && end - start <= INDENT)
}

/** What can't be seen, half a pair of surrogates, and what looks like a space and is none. */
private fun isHidden(point: Int): Boolean = isUnseen(point) ||
    point in 0xd800..0xdfff ||
    point == BRAILLE_BLANK ||
    Character.getType(point) == Character.SPACE_SEPARATOR.toInt()

private const val BRAILLE_BLANK = 0x2800

private class MarkedPieces {
    private val done = ArrayList<Marked>()
    private val text = StringBuilder()
    private val spoken = StringBuilder()
    private val marks = ArrayList<IntRange>()
    private var lines = 0

    /** The next sign goes on a new line. At the end of a piece it does so anyway. */
    private var isLineOver = false

    fun add(point: Int) {
        begin()
        text.appendCodePoint(point)
        spoken.appendCodePoint(point)
        if (text.length >= PIECE) emit()
    }

    fun mark(sign: String, said: String) {
        begin()
        val start = text.length
        text.append(sign)
        spoken.append(said)
        val last = marks.lastOrNull()
        if (last != null && last.last == start - 1) {
            marks[marks.lastIndex] = last.first..text.lastIndex
        } else {
            marks += start..text.lastIndex
        }
        if (text.length >= PIECE) emit()
    }

    fun endLine() {
        // Its sign stays on the line, also if the line has just filled a piece.
        mark(LINE_BREAK, "")
        isLineOver = true
        lines++
        if (text.length >= PIECE / 2 || lines >= LINES) emit()
    }

    fun end(): List<Marked> {
        emit()
        return done
    }

    private fun begin() {
        if (isLineOver && text.isNotEmpty()) {
            text.append('\n')
            spoken.append('\n')
        }
        isLineOver = false
    }

    private fun emit() {
        if (text.isNotEmpty()) done += Marked(text.toString(), marks.toList(), spoken.toString())
        text.clear()
        spoken.clear()
        marks.clear()
        lines = 0
    }
}

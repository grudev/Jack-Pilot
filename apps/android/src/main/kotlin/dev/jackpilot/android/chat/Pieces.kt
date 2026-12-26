package dev.jackpilot.android.chat

import dev.jackpilot.android.ui.components.appendShown

/** The most characters of one piece: a text of megabytes is never laid out as one. */
internal const val PIECE = 4_000

/**
 * Cuts a text that comes in parts into pieces of at most [PIECE] characters, as they are shown: each
 * sign that can't be seen as its number. A piece ends after a line where that is not too early.
 */
internal class Pieces(private val emit: (String) -> Unit) {
    private val piece = StringBuilder()
    private val sign = StringBuilder()

    /** The end of a part that belongs to what comes next. */
    private var held = ""

    fun add(part: String) {
        val text = held + part
        val last = text.lastOrNull()
        val keep = if (last != null && (last == '\r' || last.isHighSurrogate())) 1 else 0
        held = text.takeLast(keep)
        put(text, text.length - keep)
    }

    fun end() {
        put(held, held.length)
        held = ""
        if (piece.isNotEmpty()) emit(piece.toString())
        piece.clear()
    }

    private fun put(text: String, length: Int) {
        var at = 0
        while (at < length) {
            val point = text.codePointAt(at)
            at += Character.charCount(point)
            if (point == '\r'.code && at < length && text[at] == '\n') continue
            sign.clear()
            sign.appendShown(point, keepLines = true)
            if (piece.length + sign.length > PIECE) cut()
            piece.append(sign)
        }
    }

    private fun cut() {
        val line = piece.lastIndexOf("\n") + 1
        val end = if (line > PIECE / 2) line else piece.length
        emit(piece.substring(0, end))
        piece.delete(0, end)
    }
}

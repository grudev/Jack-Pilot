package dev.jackpilot.android.chat

import dev.jackpilot.android.ui.components.EMOJI_JOINER
import dev.jackpilot.android.ui.components.EMOJI_SELECTOR
import dev.jackpilot.android.ui.components.NO_SIGN
import dev.jackpilot.android.ui.components.SkinTones
import dev.jackpilot.android.ui.components.appendShown
import dev.jackpilot.android.ui.components.isEmojiGlue

/** The most characters of one piece: a text of megabytes is never laid out as one. */
internal const val PIECE = 4_000

/**
 * Cuts a text that comes in parts into pieces of at most [PIECE] characters, as they are shown: each
 * sign that can't be seen as its number. A piece ends after a line where that is not too early.
 * [keepEmoji] is as for [dev.jackpilot.android.ui.components.shown]; then no piece ends inside an
 * emoji.
 */
internal class Pieces(
    private val keepEmoji: Boolean = false,
    private val emit: (String) -> Unit,
) {
    private val piece = StringBuilder()
    private val sign = StringBuilder()

    /** The end of a part that belongs to what comes next. */
    private var held = ""

    private var before = NO_SIGN
    private var beforeLast = NO_SIGN

    fun add(part: String) {
        val text = held + part
        val last = text.lastOrNull()
        var keep = if (last != null && (last == '\r' || last.isHighSurrogate())) 1 else 0
        // What these two are depends on the sign after them.
        val code = text.getOrNull(text.length - keep - 1)?.code
        if (keepEmoji && (code == EMOJI_SELECTOR || code == EMOJI_JOINER)) keep++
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
            val next = if (at < text.length) text.codePointAt(at) else NO_SIGN
            val isEmojiPart = keepEmoji && isEmojiGlue(beforeLast, before, point, next)
            sign.appendShown(point, keepLines = true, isEmojiPart)
            beforeLast = before
            before = point
            if (piece.length + sign.length > PIECE) cut()
            piece.append(sign)
        }
    }

    private fun cut() {
        val line = piece.lastIndexOf("\n") + 1
        var end = if (line > PIECE / 2) line else piece.length
        while (keepEmoji && end > PIECE / 2 && isInEmoji(end)) {
            end -= Character.charCount(piece.codePointBefore(end))
        }
        emit(piece.substring(0, end))
        piece.delete(0, end)
    }

    /** Whether a cut before [at] would take an emoji apart. */
    private fun isInEmoji(at: Int): Boolean {
        val point = if (at < piece.length) piece.codePointAt(at) else sign.codePointAt(0)
        if (point == EMOJI_SELECTOR || point == EMOJI_JOINER || point in SkinTones) return true
        if (point == KEYCAP || piece.codePointBefore(at) == EMOJI_JOINER) return true
        if (point !in FlagLetters) return false
        var start = at
        while (start > 1 && piece.codePointBefore(start) in FlagLetters) start -= 2
        // Two letters make a flag.
        return (at - start) % 4 == 2
    }
}

private const val KEYCAP = 0x20e3
private val FlagLetters = 0x1f1e6..0x1f1ff

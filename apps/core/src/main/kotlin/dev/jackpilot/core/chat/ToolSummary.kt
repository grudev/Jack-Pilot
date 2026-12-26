package dev.jackpilot.core.chat

import dev.jackpilot.core.wire.textOrNull
import kotlinx.serialization.json.JsonObject

/** The most characters of [ChatRow.Tool.verb] and [ChatRow.Tool.detail]. */
private const val LINE = 200

/** What a tool works on, in one line. Empty if its input does not say. */
internal fun toolDetail(name: String, input: JsonObject): String {
    fun field(key: String) = textOrNull(input[key])
    val text = when (name) {
        "Read", "Write", "Edit" -> field("file_path") ?: field("path")
        "Bash" -> field("command")
        "Grep", "Glob" -> field("pattern")
        "Task", "Agent" -> field("description")
        else -> input.values.firstNotNullOfOrNull { value ->
            textOrNull(value)?.takeIf { it.length <= LINE }
        }
    }
    return oneLine(text.orEmpty())
}

/** The whole input, to be read by a person: a text keeps its line breaks. */
internal fun toolInput(input: JsonObject): String =
    input.entries.joinToString("\n") { (key, value) -> "$key: ${textOrNull(value) ?: value}" }

/**
 * The first line of a text from Jack, at most [LINE] characters, with each sign that can't be seen,
 * or that turns the text around, written as its number. An ellipsis says that something is left out.
 */
internal fun oneLine(text: String): String {
    val line = StringBuilder()
    // Where the ellipsis still has room.
    var fits = 0
    var at = 0
    while (at < text.length) {
        val point = text.codePointAt(at)
        if (point == '\n'.code || text.startsWith("\r\n", at)) break
        if (isUnseen(point)) {
            line.append("\\u{${point.toString(16)}}")
        } else {
            line.appendCodePoint(point)
        }
        at += Character.charCount(point)
        if (line.length > LINE) break
        if (line.length < LINE) fits = line.length
    }
    val isWhole = at == text.length && line.length <= LINE
    return if (isWhole) line.toString() else line.substring(0, fits) + "…"
}

/** Control characters, half a pair of surrogates, and what the daemon calls unseen in `audit.rs`. */
private fun isUnseen(point: Int): Boolean =
    Character.isISOControl(point) || point in 0xd800..0xdfff || Unseen.any { point in it }

private val Unseen = listOf(
    0xad..0xad, 0x34f..0x34f, 0x600..0x605, 0x61c..0x61c, 0x6dd..0x6dd, 0x70f..0x70f,
    0x890..0x891, 0x8e2..0x8e2, 0x115f..0x1160, 0x17b4..0x17b5, 0x180b..0x180f, 0x200b..0x200f,
    0x2028..0x202e, 0x2060..0x206f, 0x3164..0x3164, 0xfe00..0xfe0f, 0xfeff..0xfeff, 0xffa0..0xffa0,
    0xfff0..0xfffb, 0x110bd..0x110bd, 0x110cd..0x110cd, 0x13430..0x1343f, 0x1bca0..0x1bca3,
    0x1d173..0x1d17a, 0xe0000..0xe0fff,
)

package dev.jackpilot.core.chat

/** The most characters of one text that a row holds. */
const val ROW_TEXT = 4_000

/** A text in a [TextStore]. [length] is in UTF-16 characters, like [TextStore.read] counts. */
data class Ref(val key: String, val length: Int)

/** Where the parts of large texts go, so that they are not in memory. */
interface TextStore {
    /** The same [key] again replaces the text. A key has only letters, digits and dots. */
    fun put(key: String, text: String): Ref

    fun read(ref: Ref, from: Int, count: Int): String
}

/** The start of a text, and where the [rest] of it is. */
data class Excerpt(val text: String, val rest: Ref? = null)

internal fun TextStore.excerpt(key: String, text: String): Excerpt {
    if (text.length <= ROW_TEXT) return Excerpt(text)
    // A pair of surrogates stays together.
    val cut = if (text[ROW_TEXT - 1].isHighSurrogate()) ROW_TEXT - 1 else ROW_TEXT
    return Excerpt(text.substring(0, cut), put(key, text.substring(cut)))
}

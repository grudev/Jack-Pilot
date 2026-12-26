package dev.jackpilot.android.pairing

/** The longest name that the Mac takes, in characters as it counts them. */
private const val LONGEST = 64

/**
 * A name from outside, for the screen. A code can come from anywhere, so without line breaks and signs
 * that nobody sees, or that turn the text around.
 */
internal fun printable(name: String): String = buildString {
    name.codePoints()
        .filter { !Character.isISOControl(it) && Character.getType(it) !in Unseen }
        .limit(LONGEST.toLong())
        .forEach(::appendCodePoint)
}.trim()

private val Unseen = setOf(
    Character.FORMAT, Character.LINE_SEPARATOR, Character.PARAGRAPH_SEPARATOR,
    Character.SURROGATE, Character.UNASSIGNED,
).map(Byte::toInt)

/** What a Mac calls itself, or a word for it if there is nothing to show. */
internal fun macName(name: String): String = printable(name).ifEmpty { "Mac" }

/** How the Mac shall call a phone of this [model]. No name may start with `@`, which means the Mac. */
internal fun deviceName(model: String?): String =
    printable(printable(model.orEmpty()).trimStart { !it.isLetterOrDigit() }).ifEmpty { "Android" }

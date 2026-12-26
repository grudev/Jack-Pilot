package dev.jackpilot.android.home

import androidx.annotation.StringRes
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.components.isUnseen

/** In code points, as the daemon counts. */
private const val LONGEST = 32

/** A name as it would be sent, which may be empty, and why it can't be, if it can't. */
internal data class CheckedName(val name: String, @StringRes val problem: Int? = null)

/** As `session/name.rs` of the daemon checks, so that a bad name is told at once. It still decides. */
internal fun checkName(wanted: String): CheckedName {
    // A keyboard likes to add spaces around it, also ones that Kotlin does not call whitespace.
    val name = wanted.trim { it.isWhitespace() || Character.isSpaceChar(it) }
    val problem = when {
        // All of it, or a line break at the end would be cut off without a word.
        wanted.codePoints().anyMatch(::isUnseen) -> R.string.home_name_unseen
        name.codePointCount(0, name.length) > LONGEST -> R.string.home_name_long
        // Jack would read it as an option.
        name.startsWith('-') -> R.string.home_name_dash
        else -> null
    }
    return CheckedName(name, problem)
}

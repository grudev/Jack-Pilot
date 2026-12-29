package dev.jackpilot.android.approval

import androidx.annotation.StringRes
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.components.shown
import dev.jackpilot.core.wire.PermissionRequest
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/** The most characters of a request in Android's own question. The sheet has all of it. */
private const val IN_QUESTION = 200

/**
 * What says most about a request, so it comes first. The others follow in the order in which they came.
 * That can be the alphabet's, which would put the new text of an edit above the old one.
 */
private val MainFields = listOf("command", "file_path", "notebook_path", "url", "old_string")

private val Edits = setOf("Write", "Edit", "MultiEdit", "NotebookEdit")

/** One item of the sheet's list. */
internal sealed interface RequestPiece {
    /** Our own word above what follows. */
    data class Heading(@StringRes val text: Int) : RequestPiece

    /** The name of a field, as Jack sent it. */
    data class Name(val name: Marked) : RequestPiece

    data class Exact(val text: Marked) : RequestPiece
    data class Note(@StringRes val text: Int) : RequestPiece

    /** The last one of every request. Whoever has it on the screen has got to the end. */
    data object End : RequestPiece
}

@StringRes
internal fun questionFor(tool: String): Int = when (tool) {
    "Bash" -> R.string.approval_run
    in Edits -> R.string.approval_change
    else -> R.string.approval_allow
}

/** The whole request: the tool, each field of its input whether we know it or not, and the reason. */
internal fun piecesOf(request: PermissionRequest): List<RequestPiece> {
    val pieces = ArrayList<RequestPiece>()
    fun exact(text: String) {
        val parts = marked(text)
        if (parts.canTurn) pieces += RequestPiece.Note(R.string.approval_order)
        parts.mapTo(pieces) { RequestPiece.Exact(it) }
        if (parts.isEmpty()) pieces += RequestPiece.Note(R.string.approval_empty)
    }
    pieces += RequestPiece.Heading(R.string.approval_tool)
    exact(request.tool)
    val input = request.input
    when {
        input !is JsonObject -> {
            pieces += RequestPiece.Heading(R.string.approval_input)
            exact(textOf(input))
        }
        input.isEmpty() -> pieces += RequestPiece.Note(R.string.approval_no_input)
        else -> for ((name, value) in ordered(input)) {
            val names = marked(name.ifEmpty { "\"\"" })
            if (names.canTurn) pieces += RequestPiece.Note(R.string.approval_order)
            names.mapTo(pieces) { RequestPiece.Name(it) }
            exact(textOf(value))
        }
    }
    if (request.reason.isNotEmpty()) {
        pieces += RequestPiece.Heading(R.string.approval_reason)
        exact(request.reason)
    }
    if (pieces.any { it.hasMarks }) pieces += RequestPiece.Note(R.string.approval_marks)
    pieces += RequestPiece.End
    return pieces
}

private val RequestPiece.hasMarks: Boolean
    get() = when (this) {
        is RequestPiece.Name -> name.marks.isNotEmpty()
        is RequestPiece.Exact -> text.marks.isNotEmpty()
        else -> false
    }

/** The start of what the request is about, in one line. */
internal fun startOf(request: PermissionRequest): String {
    val input = request.input
    val first = (input as? JsonObject)?.let { ordered(it).firstOrNull()?.value } ?: input
    return shown(textOf(first), IN_QUESTION)
}

private fun ordered(input: JsonObject): List<Map.Entry<String, JsonElement>> {
    val (main, others) = input.entries.partition { it.key in MainFields }
    return main.sortedBy { MainFields.indexOf(it.key) } + others
}

/** A text as it is, and anything else as JSON. */
private fun textOf(value: JsonElement): String =
    (value as? JsonPrimitive)?.takeIf { it.isString }?.content ?: value.toString()

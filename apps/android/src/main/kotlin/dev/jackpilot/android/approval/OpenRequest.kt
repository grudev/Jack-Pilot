package dev.jackpilot.android.approval

import androidx.annotation.StringRes
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.jackpilot.android.R
import dev.jackpilot.core.wire.PendingRequest
import dev.jackpilot.core.wire.PermissionRequest
import dev.jackpilot.core.wire.Question
import dev.jackpilot.core.wire.QuestionRequest

/** One request on the sheet. Another request, or the same one opened again, gets a new one. */
internal class OpenRequest(val request: PendingRequest) {
    @StringRes
    val title: Int = when (request) {
        is PermissionRequest -> questionFor(request.tool)
        is QuestionRequest -> R.string.approval_question
    }

    /** All of a permission request; empty for questions. */
    val pieces: List<RequestPiece> =
        if (request is PermissionRequest) piecesOf(request) else emptyList()

    /** The questions; empty for a permission request. */
    val choices: List<Choice> =
        if (request is QuestionRequest) request.questions.map(::Choice) else emptyList()

    /** The sheet says what the signs of ours mean. For a permission request, [pieces] have that. */
    val explainsMarks: Boolean = choices.any { choice ->
        val options = choice.options.flatMap { it.label + it.description + it.preview }
        (choice.header + choice.text + options).any { it.marks.isNotEmpty() }
    }

    /** Counts how often the sheet began anew. What it knew of the screen before is over then. */
    var look by mutableIntStateOf(0)
        private set

    /** The end has been on the screen, while the sheet lay still. */
    var isEndSeen by mutableStateOf(false)
        internal set

    /** Since when the sheet is on the screen, or null before that. */
    internal var shownAt: Long? = null

    /** Why there was no yes, although Approve was tapped. */
    var problem by mutableStateOf<Word?>(null)
        internal set

    internal fun lookAnew() {
        look++
        isEndSeen = false
        shownAt = null
    }

    /**
     * Each question has an answer. Two with the same id could not both be answered, so then none is.
     */
    val isAnswered: Boolean
        get() = choices.isNotEmpty() && choices.all { it.answer.isNotEmpty() } &&
            choices.distinctBy { it.question.id }.size == choices.size
}

/** What the person has chosen for one question. Nothing is chosen beforehand. */
internal class Choice(val question: Question) {
    val text: List<Marked> = marked(question.question)
    val header: List<Marked> = marked(question.header)
    val options: List<OptionText> = question.options.map {
        OptionText(marked(it.label), marked(it.description), marked(it.preview.orEmpty()))
    }

    /** One line above the question says that its texts are in the order of their characters. */
    val explainsOrder: Boolean = header.canTurn || text.canTurn ||
        options.any { it.label.canTurn || it.description.canTurn || it.preview.canTurn }

    private val chosen = mutableStateListOf<Int>()

    /** The person's own words. */
    var own by mutableStateOf("")
        private set

    fun isChosen(option: Int) = option in chosen

    internal fun tap(option: Int) {
        if (option !in question.options.indices) return
        if (question.multiSelect) {
            if (!chosen.remove(option)) chosen += option
        } else {
            chosen.clear()
            chosen += option
            own = ""
        }
    }

    internal fun write(text: String) {
        own = text
        if (!question.multiSelect && text.isNotBlank()) chosen.clear()
    }

    /** In the order of the options, and the own words last. Empty if there is no answer yet. */
    val answer: List<String>
        get() = chosen.sorted().map { question.options[it].label } +
            listOf(own).filter { it.isNotBlank() }
}

internal data class OptionText(
    val label: List<Marked>,
    val description: List<Marked>,
    val preview: List<Marked>,
)

/** One sentence of ours. Its [args] are safe to show. */
internal data class Word(@StringRes val text: Int, val args: List<String>) {
    constructor(@StringRes text: Int, vararg args: String) : this(text, args.toList())
}

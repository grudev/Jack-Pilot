package dev.jackpilot.android.chat

import androidx.annotation.StringRes
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.components.shown
import dev.jackpilot.core.chat.ChatRow
import dev.jackpilot.core.chat.ROW_TEXT
import dev.jackpilot.core.chat.Ref
import dev.jackpilot.core.session.Prompt
import dev.jackpilot.core.wire.ResolvedBy

/** The most characters of one line that the Mac or Jack wrote into a text of ours. */
private const val LINE = 300

/** The most characters of a lost or refused prompt on its card. */
internal const val PREVIEW = 200

/** A part of what the sheet shows: [head], and then [rest]. */
internal data class Part(
    @StringRes val heading: Int?,
    val head: String,
    val rest: Ref? = null,
    /** See [shown]. Never for a part of a tool. */
    val keepEmoji: Boolean = false,
)

/** What a tap opens. [verb] and [detail] are safe to show; the [parts] are not yet. */
internal data class Source(
    val parts: List<Part>,
    val verb: String? = null,
    val detail: String? = null,
    val cutBytes: Long? = null,
    @StringRes val noOutput: Int? = null,
    /** The row of the tool, to find what it has become. */
    val key: String? = null,
)

internal enum class Who { Me, Other, Jack }

internal enum class ToolState { Running, Done, Failed, NoResult }

/** One thing in the list, with every text ready to be drawn. */
internal sealed interface ChatItem {
    val key: String

    /** @property more set if [text] is only the start */
    data class Said(
        override val key: String,
        val who: Who,
        val name: String?,
        val text: String,
        val more: Source?,
    ) : ChatItem

    data class Tool(
        override val key: String,
        val verb: String,
        val detail: String,
        val state: ToolState,
        val source: Source,
    ) : ChatItem

    /** @property args texts, and a [Long] for a size in bytes */
    data class Note(
        override val key: String,
        @StringRes val text: Int,
        val args: List<Any> = emptyList(),
        val more: Source? = null,
    ) : ChatItem

    data class Lost(
        override val key: String,
        val prompts: List<LostLine>,
        val mayBeIncomplete: Boolean,
    ) : ChatItem

    /** A prompt that the Mac has not accepted. */
    data class Pending(
        override val key: String,
        val id: String,
        val text: String,
        val more: Source?,
        val isLeftOver: Boolean,
        val mayBeThere: Boolean,
    ) : ChatItem

    data object Working : ChatItem {
        override val key = "working"
    }
}

/** [name] is null for a prompt of this phone. */
internal data class LostLine(val prompt: ChatRow.LostPrompt, val name: String?, val preview: String)

/** After one of these, no tool from before it can get a result any more. */
internal fun ChatRow.endsTools(): Boolean = this is ChatRow.TurnLost ||
    this is ChatRow.Note && when (kind) {
        ChatRow.Kind.Started, ChatRow.Kind.Resumed -> true
        ChatRow.Kind.Stopped, ChatRow.Kind.StoppedByItself -> true
        // One that went on in the background may still get one, and shows it then.
        ChatRow.Kind.Interrupted -> true
        else -> false
    }

internal fun itemOf(row: ChatRow): ChatItem = when (row) {
    is ChatRow.Prompt -> said(
        row.key,
        if (row.isMine) Who.Me else Who.Other,
        row.author?.takeIf { !row.isMine }?.let { shown(it) },
        row.text,
        row.rest,
    )
    is ChatRow.JackText -> said(row.key, Who.Jack, null, row.text, row.rest)
    is ChatRow.Tool -> ChatItem.Tool(
        row.key,
        row.verb,
        row.detail,
        when (row.state) {
            ChatRow.State.Running -> ToolState.Running
            ChatRow.State.Done -> ToolState.Done
            ChatRow.State.Failed -> ToolState.Failed
        },
        sourceOf(row),
    )
    is ChatRow.Note -> noteOf(row.key, row.kind)
    is ChatRow.TurnLost -> ChatItem.Lost(
        row.key,
        row.prompts.map { lost ->
            val name = if (lost.isMine) null else shown(lost.author.orEmpty())
            val preview = shown(lost.text, PREVIEW, keepLines = true, keepEmoji = true)
            LostLine(lost, name, preview)
        },
        row.mayBeIncomplete,
    )
}

internal fun pendingItem(prompt: Prompt, isLeftOver: Boolean, mayBeThere: Boolean) =
    ChatItem.Pending(
        key = (if (isLeftOver) "l." else "w.") + prompt.id,
        id = prompt.id,
        text = shown(prompt.text, ROW_TEXT, keepLines = true, keepEmoji = true),
        more = textSource(prompt.text, null, keepEmoji = true).takeIf { prompt.text.length > ROW_TEXT },
        isLeftOver = isLeftOver,
        mayBeThere = mayBeThere,
    )

private fun textSource(head: String, rest: Ref?, keepEmoji: Boolean = false) =
    Source(listOf(Part(null, head, rest, keepEmoji)))

private fun said(key: String, who: Who, name: String?, text: String, rest: Ref?) = ChatItem.Said(
    key,
    who,
    name,
    shown(text, ROW_TEXT, keepLines = true, keepEmoji = true),
    rest?.let { textSource(text, it, keepEmoji = true) },
)

private fun sourceOf(row: ChatRow.Tool): Source {
    val input = Part(R.string.chat_input, row.input.text, row.input.rest)
    val output = row.output?.let { Part(R.string.chat_output, it.text, it.rest) }
    return Source(
        parts = listOfNotNull(input, output),
        verb = row.verb,
        detail = row.detail,
        cutBytes = row.outputBytes,
        noOutput = when {
            row.state == ChatRow.State.Running -> R.string.chat_still_running
            row.output?.let { it.text.isEmpty() && it.rest == null } != false ->
                R.string.chat_no_output
            else -> null
        },
        key = row.key,
    )
}

/** For a tool that the core still calls running, although no result can come any more. */
internal fun ChatItem.Tool.withoutResult() = copy(
    state = ToolState.NoResult,
    source = source.copy(noOutput = R.string.chat_without_result),
)

private fun noteOf(key: String, kind: ChatRow.Kind): ChatItem.Note {
    fun note(@StringRes text: Int, vararg args: Any) = ChatItem.Note(key, text, args.toList())
    return when (kind) {
        ChatRow.Kind.Started -> note(R.string.chat_started)
        ChatRow.Kind.Resumed -> note(R.string.chat_resumed)
        ChatRow.Kind.Stopped -> note(R.string.chat_stopped)
        ChatRow.Kind.StoppedByItself -> note(R.string.chat_stopped_by_itself)
        ChatRow.Kind.CannotAsk -> note(R.string.chat_cannot_ask)
        ChatRow.Kind.ApprovalsLost -> note(R.string.chat_approvals_lost)
        is ChatRow.Kind.LineDropped ->
            note(R.string.chat_line_dropped, kind.bytes, shown(kind.why))
        is ChatRow.Kind.Gap, is ChatRow.Kind.WentBack -> note(R.string.chat_gap)
        ChatRow.Kind.Unreadable -> note(R.string.chat_unreadable)
        ChatRow.Kind.Unknown -> note(R.string.chat_unknown)
        ChatRow.Kind.Interrupted -> note(R.string.chat_interrupted)
        is ChatRow.Kind.TurnFailed -> {
            val isCut = kind.rest != null || kind.text.length > LINE
            ChatItem.Note(
                key,
                R.string.chat_turn_failed,
                listOf(shown(kind.text, LINE)),
                textSource(kind.text, kind.rest).takeIf { isCut },
            )
        }
        is ChatRow.Kind.Asked -> askedNote(key, kind)
    }
}

private fun askedNote(key: String, asked: ChatRow.Kind.Asked): ChatItem.Note {
    val subject = asked.subject.orEmpty()
    val by = asked.by?.let { shown(it) }
    if (by == null) {
        val text = when (asked.isQuestion) {
            true -> R.string.chat_asked_question
            false -> R.string.chat_asked_tool
            null -> R.string.chat_asked
        }
        return ChatItem.Note(key, text, listOf(subject))
    }
    if (asked.by == ResolvedBy.DAEMON) {
        // Not a device that said no: the turn or the session ended first.
        return if (asked.isQuestion == null) {
            ChatItem.Note(key, R.string.chat_request_nobody)
        } else {
            ChatItem.Note(key, R.string.chat_nobody_answered, listOf(subject))
        }
    }
    if (asked.by == ResolvedBy.MAC) return atMac(key, asked, subject)
    return when (asked.isQuestion) {
        true -> ChatItem.Note(
            key,
            if (asked.refused) R.string.chat_question_declined else R.string.chat_question_answered,
            listOf(subject, by),
        )
        false -> ChatItem.Note(
            key,
            if (asked.refused) R.string.chat_tool_denied else R.string.chat_tool_allowed,
            listOf(subject, by),
        )
        null -> ChatItem.Note(
            key,
            if (asked.refused) R.string.chat_request_denied else R.string.chat_request_answered,
            listOf(by),
        )
    }
}

/** The Mac itself, and no device with a name. */
private fun atMac(key: String, asked: ChatRow.Kind.Asked, subject: String): ChatItem.Note {
    val text = when (asked.isQuestion) {
        true ->
            if (asked.refused) {
                R.string.chat_question_declined_at_mac
            } else {
                R.string.chat_question_answered_at_mac
            }
        false ->
            if (asked.refused) R.string.chat_tool_denied_at_mac else R.string.chat_tool_allowed_at_mac
        null ->
            if (asked.refused) {
                R.string.chat_request_denied_at_mac
            } else {
                R.string.chat_request_answered_at_mac
            }
    }
    return ChatItem.Note(key, text, if (asked.isQuestion == null) emptyList() else listOf(subject))
}

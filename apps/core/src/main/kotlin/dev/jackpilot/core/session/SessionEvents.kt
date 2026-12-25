package dev.jackpilot.core.session

import dev.jackpilot.core.wire.AgentFrame
import dev.jackpilot.core.wire.PendingRequest
import java.time.Duration

/** A prompt that the Mac has not accepted yet. The [id] stays the same for every try. */
data class Prompt(val id: String, val text: String)

/**
 * What the app stores for a session, so that it can go on after the process ended.
 *
 * @property lastSeq the [HistoryItem.seq] of the last item it has stored, or 0
 * @property prompts the last list from [SessionClient.Listener.onPrompts]
 */
data class SavedSession(val lastSeq: Long = 0, val prompts: List<Prompt> = emptyList())

/** The history of a session, in order and without repeats. What is missing is an item too. */
sealed interface HistoryItem {
    /** Store it together with the item: the history goes on after this number. */
    val seq: Long

    /** @property frame one that has a number: a frame, a request, or the end of a request */
    data class Message(override val seq: Long, val frame: AgentFrame) : HistoryItem

    /** From a newer Mac. There is nothing to show. */
    data class Unknown(override val seq: Long) : HistoryItem

    /** The Mac sent a message with wrong fields, and would send the same again. Show the hole. */
    data class Unreadable(override val seq: Long) : HistoryItem

    /** The Mac no longer has the messages [first] to [last]. Show the hole. */
    data class Gap(val first: Long, val last: Long) : HistoryItem {
        override val seq get() = last
    }

    /**
     * The Mac's history ends at [seq], before the [lastSeen] that the app has, for example after a
     * backup was restored. New messages get the numbers after [seq] once more.
     */
    data class WentBack(val lastSeen: Long, override val seq: Long) : HistoryItem
}

/** What became of one try to deliver a prompt. */
sealed interface PromptAnswer {
    /** Done: the Mac has it. */
    data object Accepted : PromptAnswer

    /** Done: the Mac will not take it. An unknown [code] is here too, so show the [message]. */
    data class Refused(val code: String, val message: String) : PromptAnswer

    /** The session can't take it now. It is sent again after [retryIn]. */
    data class Busy(val retryIn: Duration) : PromptAnswer

    /**
     * Jack does not run, and the app has to ask for a resume. The prompt stays, and is sent when
     * Jack runs again, after a reconnect, or with [SessionClient.sendPromptsNow].
     */
    data object NeedsResume : PromptAnswer
}

/** What became of the answer to a request, or of an interrupt. */
sealed interface ReplyResult {
    data object Accepted : ReplyResult

    /** Somebody else was faster, or the turn is over. Not a failure. */
    data object AlreadyAnswered : ReplyResult

    /** Nothing was done. The request is still open. */
    data class Failed(val code: String, val message: String) : ReplyResult

    /**
     * The connection was lost before the Mac said anything. It is never sent again by itself: if
     * the request is still open after the reconnect, the person decides anew.
     */
    data object Unclear : ReplyResult
}

/**
 * The requests that wait for an answer, oldest first.
 *
 * @property answerable false while there is no connection: then nobody knows which are still open
 */
data class OpenRequests(val requests: List<PendingRequest>, val answerable: Boolean)

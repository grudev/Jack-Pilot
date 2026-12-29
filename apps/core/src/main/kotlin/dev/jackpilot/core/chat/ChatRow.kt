package dev.jackpilot.core.chat

/**
 * One row of a chat. The words are the app's: a row has kinds and the texts of others, no sentences.
 * These texts are as they were sent, except [Tool.verb], [Tool.detail] and [Asked.subject].
 */
sealed interface ChatRow {
    /** Stays the same for the same history, and no two rows share it. */
    val key: String

    /** Milliseconds since the Unix epoch, if the Mac said it. */
    val ts: Long?

    /**
     * A prompt from any device.
     *
     * @property rest what [text] has no room for
     * @property author the name of the device that sent it
     */
    data class Prompt(
        override val key: String,
        override val ts: Long?,
        val text: String,
        val rest: Ref?,
        val author: String?,
        val isMine: Boolean,
    ) : ChatRow

    data class JackText(
        override val key: String,
        override val ts: Long?,
        val text: String,
        val rest: Ref?,
    ) : ChatRow

    enum class State { Running, Done, Failed }

    /**
     * @property verb the name of the tool
     * @property detail one line that says what it works on
     * @property output null while the tool runs
     * @property outputBytes how large the output really was, if Jack cut it; else null
     */
    data class Tool(
        override val key: String,
        override val ts: Long?,
        val verb: String,
        val detail: String,
        val state: State,
        val input: Excerpt,
        val output: Excerpt? = null,
        val outputBytes: Long? = null,
    ) : ChatRow

    /** Everything quiet. */
    data class Note(
        override val key: String,
        override val ts: Long?,
        val kind: Kind,
    ) : ChatRow

    /**
     * Jack ended before these prompts were answered. Nobody sends them again by itself.
     *
     * @property mayBeIncomplete a part of the history is missing, so there can be more of them
     */
    data class TurnLost(
        override val key: String,
        override val ts: Long?,
        val prompts: List<LostPrompt>,
        val mayBeIncomplete: Boolean,
    ) : ChatRow

    /** The whole text is [text] and then [rest]. */
    data class LostPrompt(
        val id: String,
        val text: String,
        val rest: Ref?,
        val author: String?,
        val isMine: Boolean,
    )

    sealed interface Kind {
        data object Started : Kind
        data object Resumed : Kind
        data object Stopped : Kind
        data object StoppedByItself : Kind

        /** The Jack that has just started can't ask for a yes, and refuses by itself what needs one. */
        data object CannotAsk : Kind

        /** Jack could ask until now, and can't any more until it is resumed. */
        data object ApprovalsLost : Kind

        /** @property why as the Mac says it, also a reason that this build does not know */
        data class LineDropped(val why: String, val bytes: Long) : Kind

        data class Gap(val first: Long, val last: Long) : Kind
        data class WentBack(val lastSeen: Long) : Kind
        data object Unreadable : Kind
        data object Unknown : Kind

        /** A person stopped the turn, on this device or another one. */
        data object Interrupted : Kind

        /** A turn ended with an error. [text] is what Jack says about it. */
        data class TurnFailed(val text: String, val rest: Ref?) : Kind

        /**
         * Jack asked for a permission, or asked a question.
         *
         * @property isQuestion null if only the end of the request is in the history
         * @property subject the name of the tool, or the first question; null like [isQuestion]
         * @property by who closed it, or null while it is open
         * @property refused the answer was "deny", or nobody wanted to answer
         */
        data class Asked(
            val isQuestion: Boolean?,
            val subject: String?,
            val by: String? = null,
            val refused: Boolean = false,
        ) : Kind
    }
}

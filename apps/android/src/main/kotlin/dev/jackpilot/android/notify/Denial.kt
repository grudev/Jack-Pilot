package dev.jackpilot.android.notify

import androidx.annotation.StringRes
import dev.jackpilot.android.R
import dev.jackpilot.core.session.HistoryItem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.MacClient
import dev.jackpilot.core.session.OfflineReason
import dev.jackpilot.core.session.OpenRequests
import dev.jackpilot.core.session.Prompt
import dev.jackpilot.core.session.PromptAnswer
import dev.jackpilot.core.session.ReplyResult
import dev.jackpilot.core.session.SavedSession
import dev.jackpilot.core.session.SessionClient
import dev.jackpilot.core.wire.Decision
import dev.jackpilot.core.wire.PermissionRequest
import dev.jackpilot.core.wire.QuestionRequest

/** What became of a tap on Deny. [words] are for a notification that stays. */
internal enum class DenialEnd(@StringRes val words: Int?) {
    Denied(null),

    /** The request was not open any more, so nothing was denied. */
    Closed(null),

    /** It didn't go out, and never will. */
    NotSent(R.string.notify_deny_not_sent),

    /** The Mac didn't take it. */
    Failed(R.string.notify_deny_failed),

    /** It went out, and there was no answer. The app can have ended the connection itself. */
    Unclear(R.string.notify_deny_unclear),
}

/**
 * One tap on Deny in a notification. The notification knows only the number of the message, so the
 * request is looked for among those that the Mac says are open now, and nothing else is ever answered.
 *
 * On the thread of the scheduler. [onEnd] is called there, once.
 */
internal class Denial(
    val session: String,
    val seq: Long,
    private val onEnd: (DenialEnd) -> Unit,
) {
    /** The id of the request that the answer went to. */
    private var sent: String? = null

    /** Called before [onEnd]. */
    var onOver: () -> Unit = {}

    var isOver = false
        private set

    /** The first list that the Mac vouches for decides. */
    fun look(open: OpenRequests, client: SessionClient) {
        if (isOver || sent != null || !open.answerable) return
        val request = open.requests.singleOrNull { it.seq == seq } ?: return end(DenialEnd.Closed)
        val isSent = when (request) {
            is PermissionRequest -> client.answer(request, Decision.Deny)
            is QuestionRequest -> client.decline(request)
        }
        if (isSent) sent = request.requestId else end(DenialEnd.NotSent)
    }

    fun replied(requestId: String?, result: ReplyResult) {
        if (isOver || requestId == null || requestId != sent) return
        end(
            when (result) {
                ReplyResult.Accepted -> DenialEnd.Denied
                ReplyResult.AlreadyAnswered -> DenialEnd.Closed
                is ReplyResult.Failed -> DenialEnd.Failed
                ReplyResult.Unclear -> DenialEnd.Unclear
            },
        )
    }

    /** There is no such session any more, and so no request. */
    fun gone() = end(DenialEnd.Closed)

    /** There is no connection, or it took too long. It is not sent later. */
    fun giveUp() = end(if (sent == null) DenialEnd.NotSent else DenialEnd.Unclear)

    private fun end(end: DenialEnd) {
        if (isOver) return
        isOver = true
        onOver()
        onEnd(end)
    }
}

/**
 * A connection to a session whose chat is not open, for as long as the taps on Deny there take. They
 * share it, because a second one to the same session would end the first.
 */
internal class DenyLine(
    private val mac: MacClient,
    private val session: String,
) : SessionClient.Listener {
    private val denials = mutableListOf<Denial>()
    private var client: SessionClient? = null
    private var requests: OpenRequests? = null

    /** Its connection has ended, so the next tap needs another one. */
    val isOver get() = denials.isNotEmpty() && denials.all { it.isOver }

    fun add(denial: Denial) {
        if (denial.isOver) return
        denials += denial
        denial.onOver = { if (isOver) mac.unfollow(session) }
        if (client == null) {
            // The history up to the request is of no use here.
            client = mac.follow(session, SavedSession(lastSeq = denial.seq), this)
        }
        val client = client ?: return denial.gone()
        requests?.let { denial.look(it, client) }
    }

    override fun onState(state: LinkState) {
        when (state) {
            LinkState.Offline(OfflineReason.NoSuchSession) -> denials.forEach { it.gone() }
            // Also when the chat of this session is opened, which takes the connection's place.
            LinkState.Offline(OfflineReason.Off), LinkState.NotPaired, LinkState.WrongVersion ->
                denials.forEach { it.giveUp() }
            // What was open then may be answered by now.
            else -> if (state != LinkState.Live) requests = null
        }
    }

    override fun onRequests(open: OpenRequests) {
        requests = open
        client?.let { client -> denials.forEach { it.look(open, client) } }
    }

    override fun onReply(requestId: String?, result: ReplyResult) =
        denials.forEach { it.replied(requestId, result) }

    override fun onReady(inTurn: Boolean) = Unit
    override fun onHistory(item: HistoryItem) = Unit
    override fun onPrompts(waiting: List<Prompt>) = Unit
    override fun onPromptAnswer(id: String, answer: PromptAnswer) = Unit
}

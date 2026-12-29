package dev.jackpilot.android.approval

import dev.jackpilot.core.session.OpenRequests
import dev.jackpilot.core.session.ReplyResult
import dev.jackpilot.core.wire.Decision
import dev.jackpilot.core.wire.PermissionRequest
import dev.jackpilot.core.wire.QuestionRequest

/** What the Mac says about the requests of one session, in the order in which it says it. */
sealed interface RequestNews {
    /** The requests that are open now. */
    data class Open(val requests: OpenRequests) : RequestNews

    /** A request that was open here is closed. [by] is as the Mac sent it. */
    data class Closed(val requestId: String, val by: String) : RequestNews

    /** What became of an answer from here. */
    data class Reply(val requestId: String, val result: ReplyResult) : RequestNews

    /** An answer from here has not gone out, and never will. */
    data class NotSent(val requestId: String) : RequestNews

    /** The connection is gone for good, and nothing more comes. */
    data object Lost : RequestNews
}

/** The way to a session's requests and back. For the main thread. */
interface RequestLine {
    /** The first news comes only after the main thread has returned from opening the session. */
    var onRequest: ((RequestNews) -> Unit)?

    /**
     * Goes out now or never, and only while exactly this request is open. [RequestNews] says what
     * became of it.
     */
    fun answer(request: PermissionRequest, decision: Decision)

    /** Like the other one. [answers] is from the id of a question to what was chosen for it. */
    fun answer(request: QuestionRequest, answers: Map<String, List<String>>)

    /** Like [answer], when the person does not want to. */
    fun decline(request: QuestionRequest)
}

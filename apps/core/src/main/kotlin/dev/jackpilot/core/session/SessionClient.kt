package dev.jackpilot.core.session

import dev.jackpilot.core.PROTO
import dev.jackpilot.core.wire.AgentFrame
import dev.jackpilot.core.wire.ClientFrame
import dev.jackpilot.core.wire.Decision
import dev.jackpilot.core.wire.ErrorCode
import dev.jackpilot.core.wire.Incoming
import dev.jackpilot.core.wire.PendingRequest
import dev.jackpilot.core.wire.PermissionRequest
import dev.jackpilot.core.wire.QuestionRequest
import dev.jackpilot.core.wire.WireException
import dev.jackpilot.core.wire.numberOrNull
import dev.jackpilot.core.wire.parseObject
import dev.jackpilot.core.wire.textOrNull
import kotlinx.serialization.json.JsonObject

/**
 * Follows one session over any number of connections: its history without holes or repeats, prompts
 * that arrive once, and the requests that are open.
 *
 * Only on the thread of the [Scheduler], see [MacClient]. The listener may call back at any time.
 */
class SessionClient internal constructor(
    val id: String,
    path: String,
    private val mac: Mac,
    private val clientName: String,
    private val newId: () -> String,
    saved: SavedSession,
    private val listener: Listener,
) {
    interface Listener {
        fun onState(state: LinkState)

        /** After each connect. [inTurn]: whether Jack works on something now. */
        fun onReady(inTurn: Boolean)

        fun onHistory(item: HistoryItem)

        /** The prompts not accepted yet, oldest first. Store the list: they are sent after this. */
        fun onPrompts(waiting: List<Prompt>)

        fun onPromptAnswer(id: String, answer: PromptAnswer)

        fun onRequests(open: OpenRequests)

        /** @param requestId null for an interrupt */
        fun onReply(requestId: String?, result: ReplyResult)
    }

    internal val link = Link(mac, path, Owner())

    /** The number of the last item that the listener got. */
    var lastSeq: Long = saved.lastSeq
        private set

    private val prompts = saved.prompts.toMutableList()

    /**
     * The first prompt, while its answer is awaited on this connection. The next one is sent only
     * after that, or `busy` for one prompt would let a later one overtake it.
     */
    private var inFlight: String? = null

    /** The first prompt has to wait, although the connection is ready. */
    private var isHeld = false
    private val busyAlarm = Alarm(mac.scheduler)
    private val busyDelay = RetryDelay()

    private val open = LinkedHashMap<String, PendingRequest>()

    /** Up to this number, `pending` in `ready` has said which requests are open. */
    private var readySeq = 0L

    /** From the id of our message to the request that it answers, or to null for an interrupt. */
    private val replies = LinkedHashMap<String, String?>()

    /**
     * Keeps the prompt until the Mac has accepted or refused it, and returns its id. Null if it is
     * too long to be sent.
     */
    fun prompt(text: String): String? {
        val prompt = Prompt(newId(), text)
        if (tooLarge(prompt.toSay().encode())) return null
        prompts += prompt
        listener.onPrompts(prompts.toList())
        sendNextPrompt()
        return prompt.id
    }

    /**
     * Sends a prompt that an earlier [SessionClient] had, with its old id, so that the Mac runs it
     * once even if it has it already. Nothing happens if it is in the list.
     */
    fun prompt(prompt: Prompt) {
        if (prompts.any { it.id == prompt.id }) return
        prompts += prompt
        listener.onPrompts(prompts.toList())
        sendNextPrompt()
    }

    /**
     * Gives a prompt up. False if its answer is just awaited, or if it is not here any more. If a
     * connection broke while it was sent, the Mac may have it all the same.
     */
    fun withdraw(promptId: String): Boolean {
        if (promptId == inFlight) return false
        val wasFirst = prompts.firstOrNull()?.id == promptId
        if (!prompts.removeAll { it.id == promptId }) return false
        if (wasFirst) release()
        listener.onPrompts(prompts.toList())
        sendNextPrompt()
        return true
    }

    /** Does not wait any longer after [PromptAnswer.Busy] or [PromptAnswer.NeedsResume]. */
    fun sendPromptsNow() {
        release()
        sendNextPrompt()
    }

    /** False if the request is not open, was just answered, or if there is no connection. */
    fun answer(request: PermissionRequest, decision: Decision): Boolean =
        reply(request) { ClientFrame.PermissionReply(request.requestId, decision, it) }

    /** Like the other one. [answers] is as in [ClientFrame.QuestionReply]. */
    fun answer(request: QuestionRequest, answers: Map<String, List<String>>): Boolean =
        reply(request) { ClientFrame.QuestionReply(request.requestId, false, answers, it) }

    /** Like [answer], when the person does not want to. */
    fun decline(request: QuestionRequest): Boolean =
        reply(request) { ClientFrame.QuestionReply(request.requestId, true, emptyMap(), it) }

    /** Stops the current turn. False if there is no connection. It is never sent later. */
    fun interrupt(): Boolean = link.isReady && sendReply(null) { ClientFrame.Interrupt(it) }

    private fun reply(request: PendingRequest, message: (String) -> ClientFrame): Boolean {
        val isOpen = link.isReady && open[request.requestId] == request
        if (!isOpen || replies.containsValue(request.requestId)) return false
        return sendReply(request.requestId, message)
    }

    private fun sendReply(requestId: String?, message: (String) -> ClientFrame): Boolean {
        val messageId = newId()
        val text = message(messageId).encode()
        if (tooLarge(text) || !link.send(text)) return false
        replies[messageId] = requestId
        return true
    }

    private fun sendNextPrompt() {
        if (!link.isReady || isHeld || inFlight != null) return
        val next = prompts.firstOrNull() ?: return
        inFlight = next.id
        // If this fails, the connection is ending, and the prompt is sent again on the next one.
        link.send(next.toSay().encode())
    }

    private fun release() {
        busyAlarm.cancel()
        isHeld = false
    }

    private fun onReady(ready: AgentFrame.Ready) {
        if (ready.proto != PROTO) return mac.refused(LinkState.WrongVersion)
        val isRight = !link.isReady && ready.session == id && ready.oldestSeq <= ready.seq + 1
        if (!isRight) return link.complain()

        readySeq = ready.seq
        open.clear()
        for (request in ready.pending) {
            if (request is Incoming.Known) open[request.message.requestId] = request.message
        }
        val hole = when {
            ready.seq < lastSeq -> HistoryItem.WentBack(lastSeq, ready.seq)
            ready.oldestSeq > lastSeq + 1 -> HistoryItem.Gap(lastSeq + 1, ready.oldestSeq - 1)
            else -> null
        }
        if (hole != null) lastSeq = hole.seq

        link.ready()
        listener.onReady(ready.running)
        if (hole != null) listener.onHistory(hole)
        tellRequests()
        sendNextPrompt()
    }

    private fun onNumbered(item: HistoryItem) {
        when {
            // Too early, or something before it is missing. Never show that as complete.
            !link.isReady || item.seq > lastSeq + 1 -> link.complain()
            item.seq <= lastSeq -> Unit
            else -> {
                lastSeq = item.seq
                link.worked()
                val changed = item is HistoryItem.Message && track(item.frame)
                listener.onHistory(item)
                if (changed) tellRequests()
                if (isHeld && item is HistoryItem.Message && startsJack(item.frame)) {
                    sendPromptsNow()
                }
            }
        }
    }

    /** Returns whether the open requests are others now. */
    private fun track(frame: AgentFrame): Boolean = when (frame) {
        // A replayed one is open only if `pending` has it, and then it is here already.
        is PendingRequest ->
            (frame.seq > readySeq).also { isNew -> if (isNew) open[frame.requestId] = frame }
        is AgentFrame.PermissionResolved -> open.remove(frame.requestId) != null
        is AgentFrame.QuestionResolved -> open.remove(frame.requestId) != null
        else -> false
    }

    private fun onAccepted(ref: String) {
        if (ref == inFlight) {
            busyDelay.reset()
            promptDone(PromptAnswer.Accepted)
        } else if (ref in replies) {
            // The request stays open until the Mac says that it is resolved.
            listener.onReply(replies.remove(ref), ReplyResult.Accepted)
        }
    }

    private fun onError(error: AgentFrame.Error) {
        val ref = error.ref
        when {
            error.code == ErrorCode.PROTO_MISMATCH -> mac.refused(LinkState.WrongVersion)
            !link.isReady && error.code == ErrorCode.NO_SUCH_SESSION ->
                link.stop(OfflineReason.NoSuchSession)
            !link.isReady -> link.complain()
            ref != null && ref == inFlight -> promptFailed(error)
            ref != null && ref in replies -> replyFailed(ref, error)
            // A Mac with a lower limit than ours closes now. Sent again, it would never end.
            error.code == ErrorCode.TOO_LARGE && inFlight != null -> promptFailed(error)
            else -> Unit
        }
    }

    private fun promptFailed(error: AgentFrame.Error) {
        val promptId = inFlight ?: return
        when (error.code) {
            ErrorCode.BUSY -> {
                val wait = busyDelay.next()
                hold()
                busyAlarm.set(wait, ::sendPromptsNow)
                listener.onPromptAnswer(promptId, PromptAnswer.Busy(wait))
            }
            ErrorCode.NOT_RUNNING -> {
                hold()
                listener.onPromptAnswer(promptId, PromptAnswer.NeedsResume)
            }
            else -> promptDone(PromptAnswer.Refused(error.code, error.message))
        }
    }

    private fun hold() {
        inFlight = null
        isHeld = true
    }

    private fun promptDone(answer: PromptAnswer) {
        val done = prompts.removeAt(0)
        inFlight = null
        listener.onPrompts(prompts.toList())
        listener.onPromptAnswer(done.id, answer)
        sendNextPrompt()
    }

    private fun replyFailed(ref: String, error: AgentFrame.Error) {
        val requestId = replies.remove(ref)
        if (error.code != ErrorCode.NOT_PENDING) {
            return listener.onReply(requestId, ReplyResult.Failed(error.code, error.message))
        }
        val changed = open.remove(requestId) != null
        listener.onReply(requestId, ReplyResult.AlreadyAnswered)
        if (changed) tellRequests()
    }

    private fun tellRequests() =
        listener.onRequests(OpenRequests(open.values.toList(), answerable = link.isReady))

    private fun onUnreadable(text: String) {
        val seq = try {
            numberOrNull(parseObject(text)["seq"])
        } catch (_: WireException) {
            null
        }
        if (seq == null) return link.complain()
        // Connecting again would bring the same message again, so it must not hold up the others.
        onNumbered(HistoryItem.Unreadable(seq))
    }

    private inner class Owner : Link.Owner {
        private var wasLive = false

        override fun hello(): String =
            ClientFrame.Hello(PROTO, clientName, lastSeq.takeIf { it > 0 }).encode()

        override fun onState(state: LinkState) {
            val ended = wasLive && state != LinkState.Live
            wasLive = state == LinkState.Live
            if (!ended) return listener.onState(state)

            inFlight = null
            release()
            val unclear = replies.values.toList()
            replies.clear()
            listener.onState(state)
            for (requestId in unclear) listener.onReply(requestId, ReplyResult.Unclear)
            tellRequests()
        }

        override fun onMessage(text: String) {
            val incoming = try {
                AgentFrame.decode(text)
            } catch (_: WireException) {
                return onUnreadable(text)
            }
            when (incoming) {
                is Incoming.Unknown -> {
                    val seq = incoming.seq
                    if (seq != null && link.isReady) onNumbered(HistoryItem.Unknown(seq))
                }
                is Incoming.Known -> when (val message = incoming.message) {
                    is AgentFrame.Ready -> onReady(message)
                    is AgentFrame.Accepted -> onAccepted(message.ref)
                    is AgentFrame.Error -> onError(message)
                    // Types that are added later count too, if they have a number.
                    else -> numberOrNull(message.toJson()["seq"])
                        ?.let { onNumbered(HistoryItem.Message(it, message)) }
                }
            }
        }
    }
}

private fun Prompt.toSay() = ClientFrame.Say(id, text)

/** The daemon's limit for one message from us, before it is decoded. */
private const val MAX_MESSAGE = 1 shl 20

private fun tooLarge(message: String) = message.toByteArray().size > MAX_MESSAGE

private fun startsJack(frame: AgentFrame): Boolean =
    frame is AgentFrame.Frame &&
        textOrNull((frame.msg as? JsonObject)?.get("type")) == "pilot_session_started"

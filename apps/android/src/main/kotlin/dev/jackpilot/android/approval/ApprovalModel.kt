package dev.jackpilot.android.approval

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.components.shown
import dev.jackpilot.core.session.OpenRequests
import dev.jackpilot.core.session.ReplyResult
import dev.jackpilot.core.wire.Decision
import dev.jackpilot.core.wire.PendingRequest
import dev.jackpilot.core.wire.PermissionRequest
import dev.jackpilot.core.wire.QuestionRequest
import dev.jackpilot.core.wire.ResolvedBy

/** How long the buttons of a new sheet do nothing: a second tap may still be for the last one. */
internal const val DEAF_MS = 500L

/** The most characters of the Mac's own words about an answer. */
private const val MESSAGE = 300

/** Where the end of the sheet's list is, in pixels of the list. */
internal data class SheetPlace(
    /** The sheet neither moves nor is held, and its list doesn't scroll. */
    val isStill: Boolean,
    /** The last item in view is the last one of all. */
    val isLast: Boolean,
    val top: Int,
    val bottom: Int,
    val viewTop: Int,
    val viewBottom: Int,
)

/** What there is to say about the request with this id. */
internal data class Notice(val requestId: String, val word: Word)

/**
 * What Jack asks in one session, and the answers. The Mac decides what is open: a request leaves only
 * when the Mac says so. Main thread only.
 *
 * A yes needs three things of the same request: its end was on the screen, Android says who taps, and
 * the request is still open and on the sheet when Android says it. Nothing of that is stored, and a
 * sheet that stops being shown begins anew.
 *
 * @param now milliseconds of a clock that never goes back
 */
internal class ApprovalModel(
    private val now: () -> Long = { System.nanoTime() / 1_000_000 },
) {
    var sheet by mutableStateOf<OpenRequest?>(null)
        private set

    /** False without a connection: nobody knows then which requests are still open. */
    var isAnswerable by mutableStateOf(false)
        private set

    var notice by mutableStateOf<Notice?>(null)
        private set

    /** Oldest first, as the Mac said last. */
    private var waiting by mutableStateOf(emptyList<PendingRequest>())

    /** The answers from here whose requests are not closed yet, by the id of the request. */
    private val sent = mutableStateMapOf<String, Sent>()

    /** Requests that were closed with "not now". They open again only for a tap. */
    private val aside = HashSet<String>()

    /** The requests that were on the sheet. */
    private val seen = HashMap<String, Seen>()

    /** The number of the request that a notification was about, until the Mac has said what is open. */
    private var wanted: Long? = null

    private var line: RequestLine? = null
    private var yes: Yes? = null

    private class Sent(val isYes: Boolean) {
        var isTaken = false

        /** Set if the request was closed before the Mac said what became of this answer. */
        var closedBy: String? = null
    }

    private class Seen(val subject: String) {
        /** A yes from here went out, and nobody knows what became of it. */
        var mayHaveRun = false
    }

    /** Android's question for one yes. An answer to any other one counts for nothing. */
    private class Yes(val open: OpenRequest, val request: PermissionRequest) {
        var takeBack: () -> Unit = {}
    }

    /** The bar above the field, for requests that are open without a sheet. */
    val showsBar: Boolean get() = sheet == null && waiting.any { it.requestId !in sent }

    fun isSent(open: OpenRequest): Boolean = open.request.requestId in sent

    /**
     * What became of an answer to this very request. It belongs beside the buttons: whoever approves is at
     * the end of the request, and wouldn't see it at the top.
     */
    fun noticeOn(open: OpenRequest): Notice? =
        notice?.takeIf { it.requestId == open.request.requestId }

    /** What there is to say about another request while this one is on the sheet. */
    fun noticeBefore(open: OpenRequest): Notice? =
        notice?.takeIf { it.requestId != open.request.requestId }

    fun attach(new: RequestLine) {
        detach()
        line = new
        new.onRequest = { news -> if (line === new) hear(news) }
    }

    /** The chat is left. */
    fun close() {
        detach()
        sheet = null
    }

    private fun detach() {
        line?.onRequest = null
        line = null
        lost()
    }

    // What the screen says.

    /** The sheet is drawn. Its buttons begin to work a moment later. */
    fun shown(open: OpenRequest) {
        if (sheet === open && open.shownAt == null) open.shownAt = now()
    }

    fun looked(open: OpenRequest, place: SheetPlace) {
        if (sheet !== open || !place.isStill || !place.isLast) return
        if (place.top >= place.viewTop && place.bottom <= place.viewBottom) open.isEndSeen = true
    }

    /**
     * Something lies over the sheet's window now. It begins anew at once, and not only in [uncovered]:
     * when the other window goes, a tap can come before this one hears that it is in front.
     */
    fun covered(open: OpenRequest) = beginAnew(open)

    /**
     * The sheet's window has come to the front. Whatever lay over it, nobody saw the sheet under it, and a
     * second tap may still be for what was there.
     */
    fun uncovered(open: OpenRequest) = beginAnew(open)

    /** Not for Android's question for this yes: its success can come after its window has gone. */
    private fun beginAnew(open: OpenRequest) {
        if (sheet === open && yes == null) open.lookAnew()
    }

    /** The activity stops, turns or ends, or the sheet is not drawn any more. */
    fun stopped() {
        withdraw()
        sheet?.lookAnew()
    }

    // What the person does.

    /** Never an answer. */
    fun notNow(open: OpenRequest) {
        if (sheet !== open) return
        leave()
        // Not the next one either: the person wants to see something else now.
        waiting.mapTo(aside) { it.requestId }
    }

    /** A tap on the bar. */
    fun openAgain() {
        if (sheet != null) return
        aside.clear()
        waiting.firstOrNull { it.requestId !in sent }?.let(::show)
    }

    /**
     * A tap on the notification of the request with this number. It takes the place of another one on
     * the sheet, with a sheet that begins anew, and Android's question for the other one is taken back.
     */
    fun openAt(seq: Long) {
        wanted = seq
        showWanted()
    }

    private fun showWanted() {
        val seq = wanted
        if (seq == null || !isAnswerable) return
        wanted = null
        val request = waiting.firstOrNull { it.seq == seq && it.requestId !in sent } ?: return
        aside -= request.requestId
        if (sheet?.request == request) return
        leave()
        show(request)
    }

    fun closeNotice() {
        notice = null
    }

    fun approve(open: OpenRequest, prompt: YesPrompt) {
        val request = open.request as? PermissionRequest ?: return
        if (!mayAnswer(open) || !open.isEndSeen || yes != null) return
        open.problem = null
        val lock = when (val choice = chooseLock(prompt.biometrics, prompt.hasScreenLock)) {
            is LockChoice.Ask -> choice.lock
            is LockChoice.No -> {
                open.problem = Word(choice.why)
                return
            }
        }
        val mine = Yes(open, request)
        yes = mine
        val question = YesQuestion(
            open.title,
            inNumbers(shown(request.tool)),
            inNumbers(startOf(request)),
        )
        mine.takeBack = prompt.ask(question, lock) { step -> onStep(mine, step) }
    }

    private fun onStep(mine: Yes, step: YesStep) {
        if (yes !== mine || step == YesStep.Failed) return
        // Whatever comes after this belongs to no question.
        yes = null
        when (step) {
            YesStep.Succeeded -> if (mayAnswer(mine.open) && mine.request in waiting) {
                send(mine.request, isYes = true) { it.answer(mine.request, Decision.Allow) }
            }
            YesStep.LockedOut -> mine.open.problem = Word(R.string.approval_locked_out)
            is YesStep.Broken -> mine.open.problem =
                Word(R.string.approval_check_failed, shown(step.message, MESSAGE))
            YesStep.Cancelled, YesStep.Failed -> Unit
        }
    }

    fun deny(open: OpenRequest) {
        val request = open.request as? PermissionRequest ?: return
        if (!mayAnswer(open)) return
        send(request) { it.answer(request, Decision.Deny) }
    }

    fun choose(open: OpenRequest, choice: Choice, option: Int) {
        if (mayAnswer(open)) choice.tap(option)
    }

    fun write(open: OpenRequest, choice: Choice, text: String) {
        if (sheet === open && !isSent(open)) choice.write(text)
    }

    /** All questions of the request at once. */
    fun answer(open: OpenRequest) {
        val request = open.request as? QuestionRequest ?: return
        if (!mayAnswer(open) || !open.isAnswered) return
        val answers = open.choices.associate { it.question.id to it.answer }
        send(request) { it.answer(request, answers) }
    }

    fun decline(open: OpenRequest) {
        val request = open.request as? QuestionRequest ?: return
        if (mayAnswer(open)) send(request) { it.decline(request) }
    }

    private fun mayAnswer(open: OpenRequest): Boolean {
        val shownAt = open.shownAt ?: return false
        return sheet === open && isAnswerable && !isSent(open) && now() - shownAt >= DEAF_MS
    }

    private fun send(request: PendingRequest, isYes: Boolean = false, how: (RequestLine) -> Unit) {
        val line = line ?: return
        withdraw()
        sheet?.problem = null
        if (notice?.requestId == request.requestId) notice = null
        sent[request.requestId] = Sent(isYes)
        how(line)
    }

    // What the Mac says.

    private fun hear(news: RequestNews) {
        when (news) {
            is RequestNews.Open -> onOpen(news.requests)
            is RequestNews.Closed -> onClosed(news.requestId, news.by)
            is RequestNews.Reply -> onReply(news.requestId, news.result)
            is RequestNews.NotSent -> onNotSent(news.requestId)
            RequestNews.Lost -> lost()
        }
    }

    private fun onOpen(open: OpenRequests) {
        waiting = open.requests
        isAnswerable = open.answerable
        if (!isAnswerable) return withdraw()
        val current = sheet?.request
        if (current != null && current !in waiting) {
            leave()
            val id = current.requestId
            val isOver = waiting.none { it.requestId == id }
            // The end of it may still come with the history, and then it says who it was.
            if (isOver && id !in sent && notice?.requestId != id) say(id, R.string.approval_gone)
        }
        // The Mac took these, and their end was in a part of the history that is not here.
        sent.filter { (id, one) -> one.isTaken && waiting.none { it.requestId == id } }
            .keys.forEach(sent::remove)
        showWanted()
        next()
    }

    private fun onClosed(id: String, by: String) {
        waiting = waiting.filter { it.requestId != id }
        if (sheet?.request?.requestId == id) leave()
        val mine = sent[id]
        when {
            mine == null -> sayWho(id, by)
            mine.isTaken -> sent -= id
            // Perhaps by this very answer. What the Mac says to it tells.
            else -> mine.closedBy = by
        }
        next()
    }

    private fun onReply(id: String, result: ReplyResult) {
        val mine = sent[id] ?: return
        if (result == ReplyResult.Accepted) {
            // The request goes when the Mac says that it is closed.
            if (mine.closedBy != null) sent -= id else mine.isTaken = true
            return
        }
        when (result) {
            is ReplyResult.Failed -> {
                sent -= id
                // Nothing waits any more, whatever went wrong with the answer.
                mine.closedBy?.let { return sayWho(id, it) }
                notice = Notice(id, Word(R.string.approval_failed, shown(result.message, MESSAGE)))
            }
            ReplyResult.AlreadyAnswered -> uncounted(id, mine, R.string.approval_gone)
            else -> uncounted(id, mine, R.string.approval_unclear)
        }
    }

    private fun onNotSent(id: String) {
        val mine = sent.remove(id) ?: return
        mine.closedBy?.let { return sayWho(id, it) }
        notice = Notice(id, Word(R.string.approval_not_sent))
    }

    /** The answer didn't count, or nobody knows whether it did. */
    private fun uncounted(id: String, mine: Sent, word: Int) {
        sent -= id
        if (mine.isYes) seen[id]?.mayHaveRun = true
        val by = mine.closedBy
        if (by != null) sayWho(id, by) else say(id, word)
    }

    /** From here on nobody hears what becomes of an answer that is on its way. */
    private fun lost() {
        isAnswerable = false
        withdraw()
        for ((id, mine) in sent.toMap()) {
            if (mine.isTaken) sent -= id else uncounted(id, mine, R.string.approval_unclear)
        }
    }

    private fun say(id: String, word: Int) {
        val subject = seen[id]?.subject ?: return
        notice = Notice(id, Word(word, subject))
    }

    private fun sayWho(id: String, by: String) {
        val request = seen[id] ?: return
        notice = Notice(
            id,
            when (by) {
                ResolvedBy.MAC -> Word(R.string.approval_answered_at_mac, request.subject)
                ResolvedBy.DAEMON -> Word(
                    if (request.mayHaveRun) {
                        R.string.approval_may_have_run
                    } else {
                        R.string.approval_answered_by_nobody
                    },
                    request.subject,
                )
                else -> Word(R.string.approval_answered_by, request.subject, shown(by))
            },
        )
    }

    // The sheet.

    private fun next() {
        if (sheet != null || !isAnswerable) return
        waiting.firstOrNull { it.requestId !in aside && it.requestId !in sent }?.let(::show)
    }

    private fun show(request: PendingRequest) {
        seen.getOrPut(request.requestId) { Seen(subjectOf(request)) }
        sheet = OpenRequest(request)
    }

    private fun leave() {
        withdraw()
        sheet = null
    }

    /** Takes Android's question back. Its callbacks count for nothing from here on. */
    private fun withdraw() {
        val open = yes ?: return
        yes = null
        open.takeBack()
    }

    private fun subjectOf(request: PendingRequest): String = when (request) {
        is PermissionRequest -> shown(request.tool)
        is QuestionRequest -> shown(
            request.questions.firstOrNull()?.let { it.header.ifBlank { it.question } }.orEmpty(),
        )
    }
}

package dev.jackpilot.android.chat

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.jackpilot.android.approval.RequestNews
import dev.jackpilot.android.notify.Denial
import dev.jackpilot.core.chat.ChatLog
import dev.jackpilot.core.chat.ChatRow
import dev.jackpilot.core.chat.Ref
import dev.jackpilot.core.session.HistoryItem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.MacClient
import dev.jackpilot.core.session.OfflineReason
import dev.jackpilot.core.session.OpenRequests
import dev.jackpilot.core.session.Prompt
import dev.jackpilot.core.session.PromptAnswer
import dev.jackpilot.core.session.ReplyResult
import dev.jackpilot.core.session.SavedSession
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.session.SessionClient
import dev.jackpilot.core.wire.AgentFrame
import dev.jackpilot.core.wire.Decision
import dev.jackpilot.core.wire.ErrorCode
import dev.jackpilot.core.wire.PendingRequest
import dev.jackpilot.core.wire.PermissionRequest
import dev.jackpilot.core.wire.QuestionRequest
import dev.jackpilot.core.wire.WirePath
import java.io.File
import java.time.Duration
import kotlinx.serialization.json.JsonObject

/**
 * The longest prompt that [OpenSession.send] takes. A character is at most six bytes in JSON, so
 * this fits into the Mac's limit of 1 MiB, and nothing has to be encoded to know it.
 */
internal const val LONGEST_PROMPT = 150_000

/** How many ids of prompts that were sent again are kept for one session. */
internal const val MOST_SENT_AGAIN = 200

/** How long rows are gathered before the screen gets them. */
private val BATCH = Duration.ofMillis(50)

/** What did not work, for the screen to say. */
sealed interface ChatProblem {
    /** The Mac will not take it, and it is off the list. [message] is the Mac's own text. */
    data class Refused(val prompt: Prompt, val message: String) : ChatProblem

    /**
     * Jack does not run, and the prompts are held for that. Ask the person, and then send
     * `resume_session`. See [OpenSession.needsResume].
     */
    data object NeedsResume : ChatProblem

    data object NoSuchSession : ChatProblem

    /** The phone could not store it, so it was not sent. */
    data class NotSaved(val text: String) : ChatProblem

    /** It stays on the list, because its answer is awaited. The Mac may have it already. */
    data class NotWithdrawn(val id: String) : ChatProblem

    /** It is off the list, but the Mac may have it already, and may run it. */
    data class MayStillRun(val id: String) : ChatProblem

    /** Its whole text can't be read any more, so nothing was sent. */
    data class NotSentAgain(val id: String) : ChatProblem

    /** There was no connection for an interrupt, and it is not sent later. */
    data object StopNotSent : ChatProblem

    /** The Mac didn't pass the interrupt on. [message] is its own text. */
    data class StopRefused(val message: String) : ChatProblem

    /** Jack's turn goes on. [message] is the Mac's own text, also about the request that was open. */
    data class StopNoEffect(val message: String) : ChatProblem

    /** The connection broke before the Mac said anything about the interrupt. */
    data object StopUnclear : ChatProblem
}

/** Everything that the screen shows, changed at once. */
private data class View(
    val rows: List<ChatRow> = emptyList(),
    val inTurn: Boolean = false,
    val canInterrupt: Boolean? = null,
    val interrupt: Interrupt = Interrupt.None,
    val turnsEnded: Long = 0,
    val link: LinkState = LinkState.Connecting,
    val isCaughtUp: Boolean = false,
    val waiting: List<Prompt> = emptyList(),
    val leftOver: List<Prompt> = emptyList(),
    val mayBeThere: Set<String> = emptySet(),
    val sentAgain: Set<String> = emptySet(),
    val trouble: ChatProblem? = null,
    val needsResume: Boolean = false,
)

/**
 * The chat of one session while its screen is open: the rows, and the prompts that are on their way.
 *
 * A prompt goes out by itself only while the chat in which it was typed is open. What the Mac has
 * not taken by then is [leftOver] at the next opening, and waits for a tap.
 *
 * For the main thread. What the Mac says is read and turned into rows on the thread of the
 * [scheduler], and only finished things that never change come here.
 */
class OpenSession internal constructor(
    val id: String,
    val name: String,
    private val mac: MacClient,
    private val scheduler: Scheduler,
    private val main: (() -> Unit) -> Unit,
    private val saved: SavedPrompts,
    folder: File,
    myName: String?,
    private val onClosed: (OpenSession) -> Unit,
    /**
     * Hears whether Jack runs, on the main thread: once all that the Mac had is read, and then each
     * time that it changes. Null when the connection is lost: from then on it can't know.
     */
    private val onRuns: (Boolean?) -> Unit = {},
) : ChatSession {
    private var view by mutableStateOf(View())
    private var isClosed = false

    /** Ended with the connection, while the screen stays. */
    private var isLost = false

    /**
     * Whether a turn runs, by the last that this chat has heard. It stays when the connection is lost,
     * until there is another one. False while the history comes in.
     */
    internal var isTurnKnown = false
        private set

    override val rows: List<ChatRow> get() = view.rows
    override val inTurn: Boolean get() = view.inTurn

    /** See [ChatLog.canInterrupt]. */
    override val canInterrupt: Boolean? get() = view.canInterrupt
    override val interrupt: Interrupt get() = view.interrupt
    override val link: LinkState get() = view.link
    override var onProblem: ((ChatProblem) -> Unit)? = null
    override var onRequest: ((RequestNews) -> Unit)? = null

    /** All that the Mac had when this connection began is in [rows]. */
    override val isCaughtUp: Boolean get() = view.isCaughtUp

    /** Typed, or tapped, and not accepted yet. */
    override val waiting: List<Prompt> get() = view.waiting

    /** From an earlier opening. Nothing sends them but [sendLeftOver]. */
    override val leftOver: List<Prompt> get() = view.leftOver

    /** Ids of [leftOver] and [waiting] prompts that the history has: the Mac may have run them. */
    override val mayBeThere: Set<String> get() = view.mayBeThere

    /** The ids of lost prompts that [sendAgain] has sent. */
    override val sentAgain: Set<String> get() = view.sentAgain

    override val problem: ChatProblem?
        get() = view.trouble ?: ChatProblem.NeedsResume.takeIf { view.needsResume }

    /** Also true while [problem] is about something else. */
    override val needsResume: Boolean get() = view.needsResume

    // All from here on belongs to the thread of the scheduler.
    private val texts = FileTexts(folder)
    private val log = ChatLog(texts)
    private var client: SessionClient? = null
    private var isGone = false
    private var batch: Scheduler.Timer? = null

    private var phoneName = myName
    private var shownRows = emptyList<ChatRow>()
    private var haveRowsChanged = false
    private var state: LinkState = LinkState.Connecting
    private var caughtUp = false
    private var readySeq: Long? = null
    private var isRunning = false
    private var asking = Interrupt.None

    /** [ChatLog.turnsEnded] when the last interrupt went out. */
    private var turnAsked = 0L

    /** Whether Jack runs, by the last start or end in the history. */
    private var hasJack: Boolean? = null

    /** What [onRuns] has heard on this connection. */
    private var toldRuns: Boolean? = null
    private var unaccepted = emptyList<Prompt>()
    private val earlier = mutableListOf<Prompt>()
    private val again = LinkedHashSet<String>()
    private val inHistory = HashSet<String>()

    /** The requests that were open here. The history can have the ends of thousands of others. */
    private val asked = HashSet<String>()

    /** What the Mac said last about the open requests. */
    private var requests: OpenRequests? = null

    /** Taps on Deny in a notification, whose end is not known yet. */
    private val denials = mutableListOf<Denial>()

    /** What the core has just taken off its list, for the text of a refused one. */
    private var taken = emptyList<Prompt>()
    private var trouble: ChatProblem? = null

    /** Apart from [trouble]: it lasts as long as the prompts are held, whatever is tapped. */
    private var isHeldForResume = false

    /** Ids from an earlier opening, which may have gone out then. */
    private val fromEarlier = HashSet<String>()

    /** Ids that went out in this opening, and that the Mac has not turned down. */
    private val gone = HashSet<String>()

    init {
        scheduler.post {
            if (isGone) return@post
            val stored = saved.load(id)
            earlier += stored.unsent
            stored.unsent.forEach { fromEarlier += it.id }
            again += stored.sentAgain
            // No prompts: nothing from an earlier opening goes out by itself.
            client = mac.follow(id, SavedSession(), Events())
            if (client == null) trouble = ChatProblem.NoSuchSession
            publish()
        }
    }

    /** False if nothing was taken: no words, too long, or this chat has ended. */
    override fun send(text: String): Boolean {
        if (isClosed || text.isBlank() || text.length > LONGEST_PROMPT) return false
        if (view.trouble == ChatProblem.NoSuchSession) return false
        act { it.prompt(text) }
        return true
    }

    /** A tap on one of [leftOver]. It keeps its id, so the Mac runs it once. */
    override fun sendLeftOver(id: String) = act { client ->
        val prompt = earlier.firstOrNull { it.id == id } ?: return@act
        client.prompt(prompt)
    }

    /**
     * Takes a prompt off the list, unless its answer is awaited. If the Mac may have it all the
     * same, [problem] says so.
     */
    override fun withdraw(id: String) = act { client ->
        // An old one that the history does not have is only known to be new once all of it is here.
        val mayBeAtMac = id in gone || id in inHistory || (id in fromEarlier && !caughtUp)
        if (earlier.removeAll { it.id == id }) {
            store()
        } else if (!client.withdraw(id) && unaccepted.any { it.id == id }) {
            trouble = ChatProblem.NotWithdrawn(id)
            return@act
        }
        if (mayBeAtMac) trouble = ChatProblem.MayStillRun(id)
    }

    /** A tap on a prompt that a lost turn took with it: a new prompt with its whole text. */
    override fun sendAgain(lost: ChatRow.LostPrompt) = act { client ->
        val isListed = (unaccepted + earlier).any { it.id == lost.id }
        if (lost.id in again || isListed) return@act
        val rest = lost.rest?.let { texts.read(it, 0, it.length) }.orEmpty()
        if (rest.length != (lost.rest?.length ?: 0)) {
            trouble = ChatProblem.NotSentAgain(lost.id)
            return@act
        }
        // Before the prompt, so that both are in the same write.
        again += lost.id
        while (again.size > MOST_SENT_AGAIN) again.remove(again.first())
        val isTaken = client.prompt(lost.text + rest) != null
        if (!isTaken) trouble = ChatProblem.NotSentAgain(lost.id)
        if (!isTaken || trouble is ChatProblem.NotSaved) again -= lost.id
    }

    /** Does not wait any longer after a resume, or for a Mac that was busy. */
    override fun sendNow() = act {
        isHeldForResume = false
        it.sendPromptsNow()
    }

    /**
     * Asks Jack to stop the turn that is on the screen, now or not at all. An interrupt names no turn,
     * so it is not sent if that turn has ended by now: the next one may have begun.
     */
    override fun interrupt() {
        if (isClosed || view.interrupt == Interrupt.Asking) return
        val seen = view.turnsEnded
        // At once, so that a second tap is none.
        view = view.copy(interrupt = Interrupt.Asking)
        act { client ->
            val canStop = log.inTurn && log.canInterrupt == true && log.turnsEnded == seen
            when {
                asking == Interrupt.Asking -> Unit
                // Before all of the history is here, nobody knows what runs.
                !caughtUp -> trouble = ChatProblem.StopNotSent
                !canStop -> Unit
                client.interrupt() -> {
                    asking = Interrupt.Asking
                    turnAsked = seen
                }
                else -> trouble = ChatProblem.StopNotSent
            }
        }
    }

    override fun answer(request: PermissionRequest, decision: Decision) =
        reply(request) { it.answer(request, decision) }

    override fun answer(request: QuestionRequest, answers: Map<String, List<String>>) =
        reply(request) { it.answer(request, answers) }

    override fun decline(request: QuestionRequest) = reply(request) { it.decline(request) }

    private fun reply(request: PendingRequest, send: (SessionClient) -> Boolean) {
        val notSent = RequestNews.NotSent(request.requestId)
        if (isClosed) {
            onRequest?.invoke(notSent)
            return
        }
        scheduler.post {
            // The core sends it now, or not at all.
            val isSent = !isGone && client?.let(send) == true
            if (!isSent) tell(notSent)
        }
    }

    /** From a notification. The sheet hears of it as of an answer from another device. */
    internal fun deny(denial: Denial) = scheduler.post {
        val client = client
        when {
            isGone -> denial.giveUp()
            client == null || trouble == ChatProblem.NoSuchSession -> denial.gone()
            else -> {
                denials += denial
                requests?.let { denial.look(it, client) }
            }
        }
    }

    private fun tell(news: RequestNews) = main { if (!isClosed) onRequest?.invoke(news) }

    /**
     * Reads a part of a large text. [onRead] is not called once the screen is left. It gets nothing
     * once the connection is gone for good, because the texts are gone with it.
     */
    override fun read(ref: Ref, from: Int, count: Int, onRead: (String) -> Unit) {
        if (isLost) return onRead("")
        scheduler.post {
            val text = texts.read(ref, from, count)
            main {
                if (isLost) {
                    onRead("")
                } else if (!isClosed) {
                    onRead(text)
                }
            }
        }
    }

    /** The screen is left. */
    override fun close() {
        if (isClosed) return
        isClosed = true
        onClosed(this)
        scheduler.post(::drop)
    }

    /** The connection to the Mac is gone for good. What is shown stays, and [link] says why. */
    internal fun end(why: LinkState) {
        if (isClosed) return
        isClosed = true
        isLost = true
        val last = view.copy(
            link = why,
            isCaughtUp = false,
            inTurn = false,
            interrupt = Interrupt.None,
        )
        view = if (why != LinkState.NotPaired) {
            last
        } else {
            last.copy(
                waiting = emptyList(),
                leftOver = emptyList(),
                mayBeThere = emptySet(),
                needsResume = false,
            )
        }
        onRequest?.invoke(RequestNews.Lost)
        scheduler.post(::drop)
    }

    internal fun setName(value: String) = scheduler.post {
        if (isGone || phoneName == value) return@post
        phoneName = value
        haveRowsChanged = true
        publish()
    }

    /** On the thread of the scheduler. */
    internal fun readyAt(path: String, seq: Long) {
        if (path == WirePath.session(id)) readySeq = seq
    }

    /** On the thread of the scheduler: a prompt has just gone to the Mac. */
    internal fun said(path: String, promptId: String) {
        if (path == WirePath.session(id)) gone += promptId
    }

    private fun act(action: (SessionClient) -> Unit) {
        if (isClosed) return
        scheduler.post {
            val client = client ?: return@post
            // A session that is gone stays gone, whatever is tapped.
            if (trouble != ChatProblem.NoSuchSession) trouble = null
            action(client)
            publish()
        }
    }

    private fun drop() {
        isGone = true
        denials.forEach { it.giveUp() }
        batch?.cancel()
        if (client != null) mac.unfollow(id)
        texts.delete()
    }

    private fun store() =
        saved.save(id, SavedPrompts.Saved(earlier + unaccepted, again.toList()))

    private fun checkCaughtUp() {
        val client = client ?: return
        val end = readySeq ?: return
        if (caughtUp || state != LinkState.Live || client.lastSeq < end) return
        caughtUp = true
        // The daemon knows of prompts that Jack never got. The history does not.
        log.setInTurn(isRunning)
        publish()
        tellRuns()
    }

    private fun tellRuns() {
        if (!caughtUp) return
        // With neither in the history, its beginning is gone. An end would still be there.
        val runs = hasJack ?: true
        if (runs != toldRuns) tellRuns(runs)
    }

    private fun tellRuns(runs: Boolean?) {
        toldRuns = runs
        main { if (!isClosed) onRuns(runs) }
    }

    private fun publishSoon() {
        if (batch == null) batch = scheduler.after(BATCH) { publish() }
    }

    private fun publish() {
        batch?.cancel()
        batch = null
        if (isGone) return
        if (haveRowsChanged) {
            shownRows = log.rows.map(::signed)
            haveRowsChanged = false
        }
        val listed = earlier + unaccepted
        val new = View(
            rows = shownRows,
            inTurn = log.inTurn,
            canInterrupt = log.canInterrupt,
            interrupt = asking,
            turnsEnded = log.turnsEnded,
            link = state,
            isCaughtUp = caughtUp,
            waiting = unaccepted,
            leftOver = earlier.toList(),
            mayBeThere = listed.map { it.id }.filterTo(HashSet()) { it in inHistory },
            sentAgain = LinkedHashSet(again),
            trouble = trouble,
            needsResume = isHeldForResume,
        )
        main {
            if (isClosed) return@main
            val old = view.trouble
            view = new
            val isLive = new.link == LinkState.Live
            isTurnKnown = if (new.isCaughtUp) new.inTurn else isTurnKnown && !isLive
            new.trouble?.takeIf { it !== old }?.let { onProblem?.invoke(it) }
        }
    }

    /** [ChatRow.Prompt.isMine] is set here, because the name can come after the rows. */
    private fun signed(row: ChatRow): ChatRow {
        val mine = phoneName ?: return row
        return when (row) {
            is ChatRow.Prompt -> row.copy(isMine = row.author == mine)
            is ChatRow.TurnLost ->
                row.copy(prompts = row.prompts.map { it.copy(isMine = it.author == mine) })
            else -> row
        }
    }

    private inner class Events : SessionClient.Listener {
        override fun onState(state: LinkState) {
            if (isGone) return
            this@OpenSession.state = state
            if (state != LinkState.Live) {
                caughtUp = false
                if (toldRuns != null) tellRuns(null)
            }
            if (state == LinkState.Offline(OfflineReason.NoSuchSession)) {
                trouble = ChatProblem.NoSuchSession
                denials.forEach { it.gone() }
                tellRuns(false)
            }
            publish()
        }

        override fun onReady(inTurn: Boolean) {
            isRunning = inTurn
            caughtUp = false
        }

        override fun onHistory(item: HistoryItem) {
            if (isGone) return
            if (log.add(item).isNotEmpty()) haveRowsChanged = true
            if (asking == Interrupt.Taken && log.turnsEnded != turnAsked) asking = Interrupt.None
            notePilot(item)
            noteEnd(item)
            checkCaughtUp()
            tellRuns()
            publishSoon()
        }

        private fun notePilot(item: HistoryItem) {
            val frame = (item as? HistoryItem.Message)?.frame as? AgentFrame.Frame ?: return
            val msg = frame.msg as? JsonObject ?: return
            when (textOf(msg["type"])) {
                "pilot_prompt" -> textOf(msg["id"])?.let(inHistory::add)
                "pilot_session_started" -> {
                    isHeldForResume = false
                    hasJack = true
                }
                "pilot_session_stopped" -> hasJack = false
            }
        }

        private fun noteEnd(item: HistoryItem) {
            val (id, by) = when (val frame = (item as? HistoryItem.Message)?.frame) {
                is AgentFrame.PermissionResolved -> frame.requestId to frame.by
                is AgentFrame.QuestionResolved -> frame.requestId to frame.by
                else -> return
            }
            if (asked.remove(id)) tell(RequestNews.Closed(id, by))
        }

        override fun onPrompts(waiting: List<Prompt>) {
            val added = waiting.filter { new -> unaccepted.none { it.id == new.id } }
            taken = unaccepted.filter { old -> waiting.none { it.id == old.id } }
            unaccepted = waiting
            if (waiting.isEmpty()) isHeldForResume = false
            val tapped = earlier.filter { old -> added.any { it.id == old.id } }
            earlier.removeAll(tapped)
            if (!store() && added.isNotEmpty()) {
                // The core sends after this returns. What is not stored does not go out.
                earlier += tapped
                for (prompt in added) client?.withdraw(prompt.id)
                trouble = added.first().let { ChatProblem.NotSaved(it.text) }
            }
            publish()
        }

        override fun onPromptAnswer(id: String, answer: PromptAnswer) {
            // Anything but `accepted` says that Jack does not have it.
            if (answer != PromptAnswer.Accepted) gone -= id
            when (answer) {
                PromptAnswer.Accepted -> isHeldForResume = false
                is PromptAnswer.Refused -> taken.firstOrNull { it.id == id }?.let {
                    trouble = ChatProblem.Refused(it, answer.message)
                }
                PromptAnswer.NeedsResume -> isHeldForResume = true
                // Held for another reason now.
                is PromptAnswer.Busy -> isHeldForResume = false
            }
            publish()
        }

        override fun onRequests(open: OpenRequests) {
            if (isGone) return
            checkCaughtUp()
            open.requests.mapTo(asked) { it.requestId }
            tell(RequestNews.Open(open))
            requests = open
            denials.removeAll { it.isOver }
            client?.let { client -> denials.toList().forEach { it.look(open, client) } }
        }

        override fun onReply(requestId: String?, result: ReplyResult) {
            if (isGone) return
            denials.forEach { it.replied(requestId, result) }
            if (requestId == null) onInterrupt(result) else tell(RequestNews.Reply(requestId, result))
        }

        private fun onInterrupt(result: ReplyResult) {
            asking = Interrupt.None
            when (result) {
                // The end of the turn can overtake this answer.
                ReplyResult.Accepted ->
                    if (log.turnsEnded == turnAsked) asking = Interrupt.Taken
                ReplyResult.AlreadyAnswered -> Unit
                is ReplyResult.Failed -> trouble = when (result.code) {
                    ErrorCode.CANNOT_INTERRUPT -> ChatProblem.StopNoEffect(result.message)
                    else -> ChatProblem.StopRefused(result.message)
                }
                ReplyResult.Unclear -> trouble = ChatProblem.StopUnclear
            }
            publish()
        }
    }
}

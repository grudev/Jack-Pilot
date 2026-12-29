package dev.jackpilot.android.chat

import androidx.annotation.StringRes
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.structuralEqualityPolicy
import dev.jackpilot.android.R
import dev.jackpilot.android.approval.ApprovalModel
import dev.jackpilot.android.service.Answer
import dev.jackpilot.android.ui.components.StopButton
import dev.jackpilot.android.ui.components.shown
import dev.jackpilot.core.chat.ChatRow
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.OfflineReason
import dev.jackpilot.core.session.Prompt
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult

/** How many texts from the field are remembered, in case one comes back. */
private const val TYPED = 20

/** The most characters of the Mac's own words about a problem. */
private const val MESSAGE = 300

internal enum class LostButton { None, Send, Sent }

/** A prompt or an interrupt that did not get through, until the person has seen it. */
internal data class Returned(
    val number: Int,
    @StringRes val why: Int,
    /** The Mac's own words, ready to be shown. */
    val message: String?,
    /** The whole prompt, or null if the screen still has it elsewhere. */
    val text: String?,
    val isInField: Boolean,
)

internal sealed interface SheetPiece {
    data class Heading(@StringRes val text: Int) : SheetPiece
    data class Text(val text: String) : SheetPiece
    data class Cut(val bytes: Long) : SheetPiece
    data class Note(@StringRes val text: Int) : SheetPiece
}

internal class OpenSheet(var source: Source) {
    val verb get() = source.verb
    val detail get() = source.detail
    val pieces = mutableStateListOf<SheetPiece>()
    var isLoading by mutableStateOf(true)
}

/**
 * What the chat of one session shows and does. It lives through a rotation, and it gets a new
 * [ChatSession] when the connection to the Mac was made anew. For the main thread.
 */
internal class ChatModel(
    val id: String,
    private val request: (ControlOp, (Answer) -> Unit) -> Unit,
) {
    var session by mutableStateOf<ChatSession?>(null)
        private set

    /** What Jack asks, and the answers. */
    val approval = ApprovalModel()

    /** What is being written. */
    var field by mutableStateOf("")
        private set

    /** Why what is in the field was not sent. */
    @get:StringRes
    var fieldProblem by mutableStateOf<Int?>(null)
        private set

    val returned = mutableStateListOf<Returned>()
    private var numbers = 0

    /** What went from the field, so that it can come back. */
    private val typed = ArrayList<String>()

    private var dismissed by mutableStateOf<ChatProblem?>(null)

    var isResuming by mutableStateOf(false)
        private set
    var resumeProblem by mutableStateOf<Returned?>(null)
        private set

    /** The bar that says that Jack doesn't run, with its button. */
    val showsResume: Boolean get() = isResuming || session?.needsResume == true

    var sheet by mutableStateOf<OpenSheet?>(null)
        private set

    /** Whether the reader is at the end, so that new rows keep them there. */
    var follows by mutableStateOf(true)
        private set

    /** A row has come, and the list has not been at its end since. */
    private var isBelow by mutableStateOf(false)
    private var newest: String? = null

    /** Rows have come below what the reader looks at. */
    val hasNew: Boolean get() = isBelow && !follows

    /** The message that a notification was about, until the list goes there. */
    var goal by mutableStateOf<Long?>(null)
        private set

    /** Where the list was when it was last looked at. */
    private var firstItem = 0
    private var firstOffset = 0
    private var wasMoving = false

    private var isRevealed by mutableStateOf(false)

    /** While the history comes in, the list stays hidden. */
    val isLoading: Boolean get() = !isRevealed && session?.isCaughtUp != true

    /** Whether to say that a prompt goes later. Not while the connection is only being made. */
    val saysGoesLater: Boolean
        get() {
            val link = session?.link ?: return false
            return !isLoading && link != LinkState.Live
        }

    /** Null where nothing can be stopped, or where nobody knows whether it can. */
    val stop: StopButton?
        get() {
            val session = session ?: return null
            if (session.link != LinkState.Live) return null
            if (session.interrupt == Interrupt.Asking) return StopButton.Asking
            val canStop = session.isCaughtUp && session.inTurn && session.canInterrupt == true
            return StopButton.Stop.takeIf { canStop }
        }

    /** One quiet line about the turn that runs. */
    @get:StringRes
    val turnHint: Int?
        get() {
            val session = session ?: return null
            if (!session.isCaughtUp || !session.inTurn) return null
            return when {
                session.canInterrupt == false -> R.string.chat_cannot_interrupt
                session.interrupt == Interrupt.Taken -> R.string.chat_stop_taken
                else -> null
            }
        }

    /**
     * The item that the list shows first: the last one for a reader at the end, or the top of the
     * chat is seen before the jump there.
     */
    val startAt: Int get() = if (follows) items.lastIndex.coerceAtLeast(0) else 0

    private var builtFrom = emptyList<ChatRow>()
    private val built = ArrayList<ChatItem>()
    private var builtList = emptyList<ChatItem>()

    /** The place of the last row after which no tool can end, and the tools that still run. */
    private var lastEnd = -1
    private val running = HashSet<Int>()

    private val pending = HashMap<String, ChatItem.Pending>()

    private val rowItems by derivedStateOf(structuralEqualityPolicy()) {
        rowItems(session?.rows.orEmpty())
    }

    val items: List<ChatItem> by derivedStateOf(structuralEqualityPolicy()) {
        val session = session
        val rows = rowItems
        if (session == null) return@derivedStateOf rows
        val there = session.mayBeThere
        val end = buildList {
            if (session.inTurn) add(ChatItem.Working)
            for (prompt in session.leftOver) add(pendingOf(prompt, true, prompt.id in there))
            for (prompt in session.waiting) add(pendingOf(prompt, false, prompt.id in there))
        }
        if (end.isEmpty()) rows else rows + end
    }

    val isRemoved: Boolean get() = session?.problem == ChatProblem.NoSuchSession

    /** The words for a problem that only needs to be said. */
    @get:StringRes
    val notice: Int?
        get() {
            val problem = session?.problem
            if (problem === dismissed) return null
            return when (problem) {
                is ChatProblem.NotWithdrawn -> R.string.chat_not_withdrawn
                is ChatProblem.MayStillRun -> R.string.chat_may_still_run
                is ChatProblem.NotSentAgain -> R.string.chat_not_sent_again
                else -> null
            }
        }

    /** Whether a session has to be opened, for the first time or once more. */
    fun needsSession(connection: LinkState): Boolean {
        val session = session ?: return true
        val off = LinkState.Offline(OfflineReason.Off)
        return session.link == off && connection != off
    }

    fun attach(new: ChatSession) {
        session?.onProblem = null
        builtFrom = emptyList()
        built.clear()
        builtList = emptyList()
        running.clear()
        lastEnd = -1
        pending.clear()
        newest = null
        follows = true
        isBelow = false
        firstItem = 0
        firstOffset = 0
        wasMoving = false
        isRevealed = false
        sheet = null
        new.onProblem = ::hear
        approval.attach(new)
        session = new
    }

    fun close() {
        approval.close()
        session?.onProblem = null
        session?.close()
    }

    /** The history has come in, or it has taken long enough. */
    fun reveal() {
        isRevealed = true
    }

    /**
     * Where the list is now: its first item in view, and how far that one is scrolled. Only a
     * movement says where the reader wants to be, and only one back up takes them from the end: a new
     * row also leaves the end behind, under a finger that rests on the list.
     */
    fun listAt(item: Int, offset: Int, atEnd: Boolean, isMoving: Boolean) {
        val isUp = item < firstItem || item == firstItem && offset < firstOffset
        if (isMoving || wasMoving) {
            if (atEnd) {
                toEnd()
            } else if (isUp) {
                follows = false
            }
        }
        firstItem = item
        firstOffset = offset
        wasMoving = isMoving
    }

    /** To the message with this number: a result, an error, or a request with its sheet. */
    fun goTo(seq: Long) {
        goal = seq
        approval.openAt(seq)
    }

    /**
     * Once all is here: the item for [goal], which is over then. Not every message has a row, so it is
     * the last one up to it. Null if nothing came after it, because the list goes to its end then.
     */
    fun takeGoal(): Int? {
        val seq = goal ?: return null
        if (session?.isCaughtUp != true) return null
        goal = null
        val at = items.indexOfLast { (seqOf(it) ?: Long.MAX_VALUE) <= seq }
        if (items.drop(at + 1).none { seqOf(it) != null }) {
            toEnd()
            return null
        }
        follows = false
        return at.coerceAtLeast(0)
    }

    /** The number of the message that a row was made from. Null for what the Mac doesn't have yet. */
    private fun seqOf(item: ChatItem): Long? = item.key.substringBefore('.').toLongOrNull()

    /** The list has gone to its end, as [itemsChanged] said. */
    fun reachedEnd() {
        isBelow = false
    }

    /** After a change of [items]: true if the list goes to its end, false if it stays. */
    fun itemsChanged(): Boolean {
        val last = session?.rows?.lastOrNull()?.key
        // A row that changes, or rows above, are nothing new at the end.
        if (last != newest) isBelow = true
        newest = last
        return follows
    }

    fun toEnd() {
        follows = true
        isBelow = false
    }

    fun write(text: String) {
        if (text != field) fieldProblem = null
        field = text
    }

    fun send() {
        val text = field
        if (text.isBlank()) return
        if (text.length > LONGEST_PROMPT) {
            fieldProblem = R.string.chat_too_long
            return
        }
        // Before the call, which may report that it could not be saved.
        typed += text
        if (typed.size > TYPED) typed.removeAt(0)
        if (session?.send(text) != true) {
            typed.removeAt(typed.lastIndex)
            fieldProblem = R.string.chat_not_sent
            return
        }
        field = ""
        fieldProblem = null
        toEnd()
    }

    fun stop() {
        if (stop == StopButton.Stop) session?.interrupt()
    }

    fun sendLeftOver(id: String) {
        session?.sendLeftOver(id)
        toEnd()
    }

    fun withdraw(id: String) {
        session?.withdraw(id)
    }

    fun buttonFor(prompt: ChatRow.LostPrompt): LostButton {
        val session = session ?: return LostButton.None
        return when {
            prompt.id in session.sentAgain -> LostButton.Sent
            session.waiting.any { it.id == prompt.id } -> LostButton.None
            session.leftOver.any { it.id == prompt.id } -> LostButton.None
            prompt.isMine -> LostButton.Send
            else -> LostButton.None
        }
    }

    /** Only for a tap. */
    fun sendAgain(prompt: ChatRow.LostPrompt) {
        if (buttonFor(prompt) != LostButton.Send) return
        session?.sendAgain(prompt)
        toEnd()
    }

    fun putBack(one: Returned) {
        val at = returned.indexOf(one)
        val text = one.text ?: return
        if (at < 0 || field.isNotEmpty()) return
        write(text)
        returned[at] = one.copy(isInField = true)
    }

    fun seen(one: Returned) {
        returned.remove(one)
    }

    fun closeNotice() {
        dismissed = session?.problem
    }

    /** An error of a resume belongs to the bar that it was on. */
    fun forgetResumeProblem() {
        if (!showsResume) resumeProblem = null
    }

    fun resume() {
        if (isResuming) return
        isResuming = true
        resumeProblem = null
        request(ControlOp.ResumeSession(id)) { answer ->
            isResuming = false
            resumeProblem = when (answer) {
                Answer.NotSent -> problem(R.string.home_not_sent)
                Answer.Unknown -> problem(R.string.home_start_unknown)
                is Answer.Result -> when (val result = answer.result) {
                    is ControlResult.Resumed -> null.also { session?.sendNow() }
                    is ControlResult.Error ->
                        problem(R.string.chat_resume_refused, shown(result.message, MESSAGE))
                    else -> problem(R.string.home_start_unknown)
                }
            }
        }
    }

    /** Reads what was tapped, a part at a time. */
    fun open(source: Source) {
        val open = OpenSheet(source)
        sheet = open
        read(open, 0)
    }

    /**
     * A sheet that was opened while its tool ran gets what the tool has come to. It goes after what
     * is there, so the reader keeps their place.
     */
    fun refreshSheet() {
        val open = sheet ?: return
        if (open.source.noOutput != R.string.chat_still_running) return
        val now = items.firstOrNull { it.key == open.source.key } as? ChatItem.Tool ?: return
        if (now.source.noOutput == R.string.chat_still_running) return
        val read = open.source.parts.size
        open.source = now.source
        // A read that goes on takes the new one.
        if (open.isLoading) return
        // The note that it was still running.
        open.pieces.removeAt(open.pieces.lastIndex)
        open.isLoading = true
        read(open, read)
    }

    fun closeSheet() {
        sheet = null
    }

    private fun read(open: OpenSheet, index: Int) {
        val source = open.source
        val part = source.parts.getOrNull(index)
        if (part == null) {
            source.noOutput?.let { open.pieces += SheetPiece.Note(it) }
            open.isLoading = false
            return
        }
        if (part.heading == R.string.chat_output) {
            source.cutBytes?.let { open.pieces += SheetPiece.Cut(it) }
        }
        part.heading?.let { open.pieces += SheetPiece.Heading(it) }
        val pieces = Pieces(part.keepEmoji) { open.pieces += SheetPiece.Text(it) }
        pieces.add(part.head)
        val ref = part.rest
        val session = session
        fun next(from: Int) {
            if (ref == null || session == null || from >= ref.length) {
                pieces.end()
                read(open, index + 1)
                return
            }
            session.read(ref, from, PIECE) { text ->
                if (sheet !== open) return@read
                if (text.isEmpty()) {
                    pieces.end()
                    open.pieces += SheetPiece.Note(R.string.chat_unreadable_rest)
                    read(open, index + 1)
                } else {
                    pieces.add(text)
                    next(from + text.length)
                }
            }
        }
        next(0)
    }

    private fun problem(@StringRes why: Int, message: String? = null) =
        Returned(numbers++, why, message, text = null, isInField = false)

    private fun hear(problem: ChatProblem) {
        when (problem) {
            is ChatProblem.Refused -> {
                typed.remove(problem.prompt.text)
                giveBack(R.string.chat_refused, shown(problem.message, MESSAGE), problem.prompt.text)
            }
            is ChatProblem.NotSaved -> {
                // A left-over one stays on the list, so its text is not lost.
                val isListed = session?.leftOver.orEmpty().any { it.text == problem.text }
                val isTyped = typed.remove(problem.text)
                giveBack(R.string.chat_not_saved, null, problem.text.takeIf { isTyped && !isListed })
            }
            ChatProblem.StopNotSent -> giveBack(R.string.home_not_sent, null, null)
            is ChatProblem.StopRefused ->
                giveBack(R.string.chat_stop_refused, shown(problem.message, MESSAGE), null)
            is ChatProblem.StopNoEffect ->
                giveBack(R.string.chat_stop_no_effect, shown(problem.message, MESSAGE), null)
            ChatProblem.StopUnclear -> giveBack(R.string.chat_stop_unclear, null, null)
            else -> Unit
        }
    }

    private fun giveBack(@StringRes why: Int, message: String?, text: String?) {
        val fits = text != null && field.isEmpty()
        if (fits) field = text.orEmpty()
        returned += Returned(numbers++, why, message, text, isInField = fits)
    }

    private fun pendingOf(prompt: Prompt, isLeftOver: Boolean, mayBeThere: Boolean): ChatItem {
        val key = "$isLeftOver.$mayBeThere.${prompt.id}"
        return pending.getOrPut(key) { pendingItem(prompt, isLeftOver, mayBeThere) }
    }

    /** Makes anew only the rows that are new or changed. */
    private fun rowItems(rows: List<ChatRow>): List<ChatItem> {
        if (rows === builtFrom) return builtList
        for (at in rows.indices) {
            val row = rows[at]
            if (at < built.size && row == builtFrom.getOrNull(at)) continue
            val item = itemOf(row)
            if (at < built.size) built[at] = item else built += item
            if (row.endsTools()) lastEnd = maxOf(lastEnd, at)
            if (item is ChatItem.Tool && item.state == ToolState.Running) {
                running += at
            } else {
                running -= at
            }
        }
        val over = running.filter { it < lastEnd }
        for (at in over) {
            built[at] = (built[at] as ChatItem.Tool).withoutResult()
            running -= at
        }
        builtFrom = rows
        builtList = built.toList()
        return builtList
    }
}

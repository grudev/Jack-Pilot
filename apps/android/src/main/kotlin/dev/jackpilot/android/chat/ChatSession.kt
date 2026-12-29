package dev.jackpilot.android.chat

import dev.jackpilot.android.approval.RequestLine
import dev.jackpilot.core.chat.ChatRow
import dev.jackpilot.core.chat.Ref
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.Prompt

/** What became of the last tap on Stop. */
enum class Interrupt {
    None,

    /** Sent, and not answered yet. */
    Asking,

    /** The Mac has accepted it. That doesn't mean that a turn was stopped. It lasts until one ends. */
    Taken,
}

/** What the screen needs of [OpenSession], which says what each of these does. */
interface ChatSession : RequestLine {
    val rows: List<ChatRow>
    val inTurn: Boolean
    val canInterrupt: Boolean?
    val interrupt: Interrupt
    val link: LinkState
    val isCaughtUp: Boolean
    val waiting: List<Prompt>
    val leftOver: List<Prompt>
    val mayBeThere: Set<String>
    val sentAgain: Set<String>
    val problem: ChatProblem?
    val needsResume: Boolean

    /**
     * Hears each new problem on the main thread. [problem] holds only the latest one, and a screen
     * that looks from time to time could miss one that was replaced at once.
     */
    var onProblem: ((ChatProblem) -> Unit)?

    fun send(text: String): Boolean
    fun sendLeftOver(id: String)
    fun withdraw(id: String)
    fun sendAgain(lost: ChatRow.LostPrompt)
    fun sendNow()
    fun interrupt()
    fun read(ref: Ref, from: Int, count: Int, onRead: (String) -> Unit)
    fun close()
}

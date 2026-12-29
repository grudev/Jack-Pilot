package dev.jackpilot.android.chat

import dev.jackpilot.android.R
import dev.jackpilot.android.net.OnInterrupt
import dev.jackpilot.android.ui.components.StopButton
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.wire.AgentFrame
import dev.jackpilot.core.wire.ClientFrame
import dev.jackpilot.core.wire.ErrorCode
import dev.jackpilot.core.wire.Incoming
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener

/** Stop and the waiting prompts, from the button to the Mac, with the real client and core. */
class StopTest {
    private val rig = ChatRig()
    private val history = rig.history
    private val phone = rig.Phone()
    private val model = ChatModel("s1") { _, _ -> }

    @AfterTest
    fun stop() = rig.close()

    /** Long enough for something that should not happen. */
    private fun settle() = Thread.sleep(400)

    private fun open(): OpenSession {
        val chat = phone.open()
        phone.onMain { model.attach(chat) }
        phone.until("caught up") { chat.isCaughtUp }
        // As the screen does.
        phone.onMain { model.reveal() }
        return chat
    }

    private var prompts = 0

    private fun turn() {
        history.prompt("p-${++prompts}", "Run the tests.")
        history.add("""{"type":"system","subtype":"init"}""")
    }

    private fun turnEnds() =
        history.add("""{"type":"result","is_error":false,"result":"Done."}""")

    private fun interrupted() = history.add(
        """{"type":"result","subtype":"error","is_error":true,"result":"","stop_reason":"interrupted"}""",
    )

    private fun lost() = history.add("""{"type":"pilot_approvals_lost"}""")

    /** Until all that the Mac has is on the screen. */
    private fun seen(chat: OpenSession) {
        val rows = rowsOf(history.items())
        phone.until("all rows") { chat.isCaughtUp && chat.rows == rows }
        // What makes no row is on its way too.
        settle()
    }

    private fun goOffline(chat: OpenSession) {
        rig.isShut = true
        rig.daemon.breakAll()
        phone.until("offline") { chat.link != LinkState.Live }
    }

    private fun comeBack(chat: OpenSession) {
        rig.isShut = false
        phone.until("back") { chat.isCaughtUp }
    }

    @Test
    fun chat_stop_only_where_it_can_work() {
        fun expect(chat: OpenSession, stop: StopButton?, hint: Int?, where: String) {
            seen(chat)
            assertEquals(stop to hint, phone.onMain { model.stop to model.turnHint }, where)
        }
        // An older daemon says nothing about it, so the app doesn't either.
        history.started()
        turn()
        history.running = true
        val chat = open()
        expect(chat, null, null, "not known")

        history.started(approvals = false)
        expect(chat, null, null, "no turn, can't")
        turn()
        expect(chat, null, R.string.chat_cannot_interrupt, "can't")

        history.started(approvals = true)
        expect(chat, null, null, "no turn")
        turn()
        expect(chat, StopButton.Stop, null, "a turn")
        turnEnds()
        expect(chat, null, null, "the turn is over")

        turn()
        lost()
        expect(chat, null, R.string.chat_cannot_interrupt, "the line is lost")
        // Resumed by a Jack that has the line.
        history.started(approvals = true)
        turn()
        expect(chat, StopButton.Stop, null, "resumed")

        goOffline(chat)
        assertEquals(null to null, phone.onMain { model.stop to model.turnHint }, "offline")
        comeBack(chat)
        expect(chat, StopButton.Stop, null, "back")
    }

    @Test
    fun chat_stop_sends_one_interrupt_and_never_later() {
        history.started(approvals = true)
        turn()
        history.running = true
        val chat = open()
        phone.until("stop") { model.stop == StopButton.Stop }

        // Two quick taps, and one while the answer is awaited.
        history.onInterrupt = OnInterrupt.Hold
        phone.onMain {
            model.stop()
            assertEquals(StopButton.Asking, model.stop)
            model.stop()
            // Even past the button.
            chat.interrupt()
        }
        phone.until("sent") { history.interrupts.size == 1 }
        settle()
        assertEquals(StopButton.Asking, phone.onMain { model.stop })
        phone.onMain { model.stop() }
        settle()
        assertEquals(1, history.interrupts.size)

        // Accepted is no end: only Jack's own word is.
        history.answerInterrupt()
        phone.until("taken") { model.turnHint == R.string.chat_stop_taken }
        assertEquals(StopButton.Stop, phone.onMain { model.stop })
        assertTrue(phone.onMain { model.items.last() == ChatItem.Working })
        interrupted()
        phone.until("over") { !chat.inTurn }
        assertEquals(null to null, phone.onMain { model.stop to model.turnHint })
        val last = phone.onMain { model.items.last() } as ChatItem.Note
        assertEquals(R.string.chat_interrupted, last.text)

        // The end of the turn overtakes the answer. The next turn was not asked to stop.
        turn()
        phone.until("stop") { model.stop == StopButton.Stop }
        phone.onMain { model.stop() }
        phone.until("sent") { history.interrupts.size == 2 }
        interrupted()
        turn()
        seen(chat)
        history.answerInterrupt()
        phone.until("answered") { model.stop == StopButton.Stop }
        assertNull(phone.onMain { model.turnHint })

        // The turn on the screen is over, and the next one has begun: that one isn't meant.
        phone.onMain {
            turnEnds()
            turn()
            Thread.sleep(500)
            assertEquals(StopButton.Stop, model.stop)
            model.stop()
        }
        settle()
        assertEquals(2, history.interrupts.size)
        phone.until("stop") { model.stop == StopButton.Stop }

        // Turned down, in the Mac's words.
        history.onInterrupt = OnInterrupt.Refuse
        phone.onMain { model.stop() }
        phone.until("refused") { model.returned.isNotEmpty() }
        phone.onMain {
            val card = model.returned.single()
            assertEquals(R.string.chat_stop_refused to "the line is busy", card.why to card.message)
            model.seen(card)
        }
        assertEquals(3, history.interrupts.size)

        // The connection breaks before the answer. Nothing is asked again after it.
        history.onInterrupt = OnInterrupt.Hold
        phone.until("stop") { model.stop == StopButton.Stop }
        phone.onMain { model.stop() }
        phone.until("sent") { history.interrupts.size == 4 }
        goOffline(chat)
        phone.until("unclear") { model.returned.singleOrNull()?.why == R.string.chat_stop_unclear }
        phone.onMain {
            assertNull(model.stop)
            model.stop()
            model.seen(model.returned.single())
            chat.interrupt()
        }
        phone.until("not sent") { model.returned.singleOrNull()?.why == R.string.home_not_sent }
        comeBack(chat)
        phone.until("stop") { model.stop == StopButton.Stop }
        settle()
        assertEquals(4, history.interrupts.size)
    }

    /** The history's Mac, but Jack doesn't take an interrupt, and the Mac says so with [text]. */
    private inner class Refuses(private val text: String) : WebSocketListener() {
        private val mac = history.listener()

        override fun onMessage(webSocket: WebSocket, text: String) {
            val message = (ClientFrame.decode(text) as Incoming.Known).message
            if (message is ClientFrame.Interrupt) {
                val error = AgentFrame.Error(ErrorCode.CANNOT_INTERRUPT, message.id, this.text)
                webSocket.send(error.encode())
            } else {
                mac.onMessage(webSocket, text)
            }
        }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) =
            mac.onClosing(webSocket, code, reason)

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) =
            mac.onFailure(webSocket, t, response)
    }

    @Test
    fun chat_stop_that_jack_refuses_is_not_called_taken() {
        // As long as the longest that the daemon writes, so that nothing of it is cut off.
        val text = "Jack did not take this stop. This turn goes on, and Jack may ask again. " +
            "If it had only just begun, another stop may work. " +
            "The open request had a yes, so it may still be carried out. " +
            "Stopping the session ends the turn, but commands that still run may go on."
        rig.sessionListener = { Refuses(text) }
        history.started(approvals = true)
        turn()
        turnEnds()
        val chat = open()
        seen(chat)
        assertNull(phone.onMain { model.stop })

        // Jack goes on by itself: a turn like any other, with Stop.
        history.add("""{"type":"pilot_turn_started"}""")
        phone.until("stop") { model.stop == StopButton.Stop }
        assertEquals(ChatItem.Working, phone.onMain { model.items.last() })
        phone.onMain { model.stop() }
        phone.until("refused") { model.returned.isNotEmpty() }
        phone.onMain {
            val card = model.returned.single()
            assertEquals(R.string.chat_stop_no_effect to text, card.why to card.message)
            // Nothing says that it is over, or that Jack was reached.
            assertNull(model.turnHint)
            assertEquals(StopButton.Stop, model.stop)
            assertTrue(chat.inTurn)
            assertEquals(ChatItem.Working, model.items.last())
            model.seen(card)
        }

        // Only the result ends it.
        turnEnds()
        phone.until("over") { !chat.inTurn }
        assertNull(phone.onMain { model.stop })
    }

    @Test
    fun chat_an_offline_prompt_goes_once() {
        history.started()
        history.says("ready")
        val chat = open()
        seen(chat)
        val rows = phone.onMain { model.items }
        goOffline(chat)

        phone.onMain {
            model.write("fix the login")
            model.send()
        }
        phone.until("waiting") { chat.waiting.map { it.text } == listOf("fix the login") }
        settle()
        phone.onMain {
            // The chat can still be read, and the prompt says that it waits.
            assertEquals(rows, model.items.dropLast(1))
            assertEquals("fix the login", (model.items.last() as ChatItem.Pending).text)
            assertTrue(model.saysGoesLater)
        }
        assertEquals(0, history.said.size)

        comeBack(chat)
        phone.until("accepted") { chat.waiting.isEmpty() }
        // Another connection doesn't bring it again.
        goOffline(chat)
        comeBack(chat)
        settle()
        assertEquals(listOf("fix the login"), history.said.map { it.text })
        assertEquals(mapOf(history.said.single().id to 1), history.ran.toMap())
    }
}

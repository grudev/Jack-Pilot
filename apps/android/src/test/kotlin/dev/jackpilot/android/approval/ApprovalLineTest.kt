package dev.jackpilot.android.approval

import dev.jackpilot.android.R
import dev.jackpilot.android.chat.ChatRig
import dev.jackpilot.android.chat.ME
import dev.jackpilot.core.PROTO
import dev.jackpilot.core.wire.AgentFrame
import dev.jackpilot.core.wire.ClientFrame
import dev.jackpilot.core.wire.Decision
import dev.jackpilot.core.wire.Incoming
import dev.jackpilot.core.wire.PendingRequest
import java.util.concurrent.CopyOnWriteArrayList
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener

/** One session that only asks. It answers as the daemon does, or not at all. */
private class AskingMac : WebSocketListener() {
    private val history = mutableListOf<AgentFrame>()
    private val open = LinkedHashMap<String, PendingRequest>()
    private var socket: WebSocket? = null

    @Volatile
    var isSilent = false
    val replies = CopyOnWriteArrayList<ClientFrame>()

    /** [make] gets the number of the new message. */
    @Synchronized
    private fun add(make: (Long) -> AgentFrame) {
        val frame = make(history.size + 1L)
        history += frame
        if (frame is PendingRequest) open[frame.requestId] = frame
        if (frame is AgentFrame.PermissionResolved) open.remove(frame.requestId)
        socket?.send(frame.encode())
    }

    fun ask(id: String) = add { permission(id).copy(seq = it) }

    fun resolve(id: String, decision: Decision, by: String) =
        add { AgentFrame.PermissionResolved(id, decision, by, it) }

    @Synchronized
    private fun hello(new: WebSocket, from: Long) {
        val last = history.size.toLong()
        val pending = open.values.map { Incoming.Known(it) }
        new.send(AgentFrame.Ready(PROTO, "s1", last, 1, last > 0, pending).encode())
        history.drop(from.toInt()).forEach { new.send(it.encode()) }
        socket = new
    }

    override fun onMessage(webSocket: WebSocket, text: String) {
        when (val message = (ClientFrame.decode(text) as Incoming.Known).message) {
            is ClientFrame.Hello -> hello(webSocket, message.fromSeq ?: 0)
            is ClientFrame.PermissionReply -> {
                replies += message
                if (isSilent) return
                val isOpen = synchronized(this) { message.requestId in open }
                if (isOpen) resolve(message.requestId, message.decision, ME)
                val answer = if (isOpen) {
                    AgentFrame.Accepted(message.id)
                } else {
                    AgentFrame.Error("not_pending", message.id, "it is not open")
                }
                webSocket.send(answer.encode())
            }
            else -> Unit
        }
    }

    override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
        webSocket.close(code, reason)
    }

    override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = Unit
}

/** From the sheet to a Mac and back, with the real client, its TLS and the core. */
class ApprovalLineTest {
    private val rig = ChatRig()
    private val mac = AskingMac()
    private val prompt = FakePrompt()

    @AfterTest
    fun stop() = rig.close()

    @Test
    fun approval_an_answer_reaches_the_mac_and_its_end_comes_back() {
        rig.sessionListener = { mac }
        mac.ask("r-0")
        mac.resolve("r-0", Decision.Deny, "@daemon")
        mac.ask("r-1")
        val phone = rig.Phone()
        var clock = 0L
        val model = ApprovalModel { clock }
        // In one step, as the app does it: what the Mac says before the model listens is lost.
        val session = phone.onMain {
            checkNotNull(phone.link.openSession("s1", "login-fix", rig.folder)).also(model::attach)
        }

        fun sheetOf(id: String): OpenRequest {
            phone.until("the sheet of $id") { model.sheet?.request?.requestId == id }
            return phone.onMain {
                checkNotNull(model.sheet).also {
                    model.shown(it)
                    clock += DEAF_MS
                    model.looked(it, AtTheEnd)
                }
            }
        }

        fun approve(id: String) {
            val open = sheetOf(id)
            phone.onMain {
                model.approve(open, prompt)
                prompt.asked.last().step(YesStep.Succeeded)
            }
        }

        fun reply(id: String, decision: Decision, at: Int) {
            val sent = mac.replies[at] as ClientFrame.PermissionReply
            assertEquals(id to decision, sent.requestId to sent.decision)
        }

        approve("r-1")
        phone.until("closed") { model.sheet == null }
        reply("r-1", Decision.Allow, at = 0)
        // Long enough for an answer that comes after the end.
        Thread.sleep(300)
        assertNull(phone.onMain { model.notice })

        // Somebody else is faster.
        mac.ask("r-2")
        sheetOf("r-2")
        mac.resolve("r-2", Decision.Deny, "laptop")
        phone.until("who it was") {
            model.notice?.word == Word(R.string.approval_answered_by, "Bash", "laptop")
        }
        assertNull(phone.onMain { model.sheet })

        // The connection breaks after a yes. It isn't sent again, and the person decides anew.
        mac.ask("r-3")
        mac.isSilent = true
        approve("r-3")
        phone.until("sent") { mac.replies.size == 2 }
        rig.daemon.breakAll()
        phone.until("unclear") { model.notice?.word?.text == R.string.approval_unclear }
        phone.until("connected again") { model.isAnswerable }
        Thread.sleep(300)
        assertEquals(2, mac.replies.size)
        mac.isSilent = false
        val open = sheetOf("r-3")
        phone.onMain { model.deny(open) }
        phone.until("denied") { model.sheet == null }
        reply("r-3", Decision.Deny, at = 2)

        // After the end of the chat's connection nothing goes out.
        mac.ask("r-4")
        val last = sheetOf("r-4")
        phone.onMain {
            session.close()
            model.deny(last)
        }
        Thread.sleep(300)
        assertEquals(3, mac.replies.size)
        assertTrue(phone.onMain { model.notice?.word?.text == R.string.approval_not_sent })
    }
}

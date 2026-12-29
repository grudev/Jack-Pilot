package dev.jackpilot.android.notify

import dev.jackpilot.android.approval.permission
import dev.jackpilot.android.approval.question
import dev.jackpilot.android.approval.questions
import dev.jackpilot.android.service.Answer
import dev.jackpilot.android.service.ServiceRig
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.wire.AttentionKind.DONE
import dev.jackpilot.core.wire.AttentionKind.PROBLEM
import dev.jackpilot.core.wire.AttentionKind.QUESTION
import dev.jackpilot.core.wire.ClientFrame
import dev.jackpilot.core.wire.ControlEvent
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.Decision
import java.time.Duration
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertContains
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** With the real client and core, against a server with the daemon's TLS rules. */
class NotifyOverTlsTest {
    private val rig = ServiceRig()
    private val history = rig.history

    @AfterTest
    fun stop() = rig.close()

    /** Connected without a screen, for the session `s1`. */
    private fun ServiceRig.Phone.isAway(): ServiceRig.Phone {
        rig.sessions["s1"] = true
        openScreen()
        until("live") { state == LinkState.Live }
        request(ControlOp.ResumeSession("s1"))
        until("the first time is known") { notifier.lastEvent != null }
        until("active") { isInForeground }
        closeScreen()
        return this
    }

    private fun ServiceRig.Phone.seqs() = tray.told.map { (it.target as Target.Session).seq }

    @Test
    fun notify_each_event_once_after_a_reconnect_and_a_restart() {
        val phone = rig.Phone().isAway()
        rig.tell(attention(1, DONE))
        phone.until("the first one") { phone.seqs() == listOf(1L) }

        // While the phone is away. What comes later has a larger id, but an old question ends too.
        rig.goAway()
        phone.until("gone") { phone.state != LinkState.Live }
        rig.tell(attention(2, QUESTION))
        rig.tell(attention(3, PROBLEM))
        rig.tell(attention(4, QUESTION))
        rig.tell(attention(2, QUESTION, handled = true))
        rig.isAway = false
        phone.until("back") { phone.state == LinkState.Live && phone.seqs().size == 3 }
        phone.aWhile()
        assertEquals(listOf(1L, 3L, 4L), phone.seqs())
        assertEquals(listOf(null, 1L), rig.hellos.map { it.lastEvent })

        // The process ends, and the Mac doesn't know its last event any more: everything comes again.
        phone.kill()
        rig.forgetLastEvent = true
        val next = rig.Phone()
        next.restartedByAndroid()
        next.until("live") { next.state == LinkState.Live }
        rig.tell(attention(5, DONE))
        next.until("the new one") { 5L in next.seqs() }
        next.aWhile()
        assertEquals(listOf(5L), next.seqs())
        assertEquals(4L, rig.hellos.last().lastEvent)
    }

    @Test
    fun `the first turn of a phone that was away is told`() {
        val phone = rig.Phone().isAway()
        rig.goAway()
        phone.until("gone") { phone.state != LinkState.Live }
        rig.tell(attention(1, DONE))
        rig.isAway = false
        phone.until("told") { phone.seqs() == listOf(1L) }
        assertEquals(0L, rig.hellos.last().lastEvent)
    }

    @Test
    fun notify_known_text_is_in_no_notification() {
        val known = listOf("KNOWN-PROMPT", "KNOWN-COMMAND", "KNOWN-QUESTION", "KNOWN-RESULT", "shop-api")
        history.started(approvals = true)
        history.prompt("p-1", known[0])
        val command = history.asks { permission("r-1", """{"command":"${known[1]}"}""").copy(seq = it) }
        val asked = history.asks {
            questions("r-2", question("q", false, "a").copy(question = known[2])).copy(seq = it)
        }
        val result = history.add("""{"type":"result","is_error":true,"result":"${known[3]}"}""")
        val phone = rig.Phone().isAway()
        // The app has all of it: its chat was open, and stays so in the background.
        val chat = phone.openChat("s1")
        phone.until("all of it is in the chat") { chat.isCaughtUp }
        val rows = phone.onMain { chat.rows }.toString()
        for (text in known.dropLast(1)) assertContains(rows, text.substringAfter("KNOWN-COMMAND"))
        phone.request(ControlOp.ListSessions)

        rig.tell(attention(1, QUESTION, seq = command.seq))
        rig.tell(attention(2, QUESTION, seq = asked.seq))
        rig.tell(attention(3, PROBLEM, seq = result.seq))
        rig.tell(attention(4, DONE, seq = result.seq))
        rig.tell(attention(5, "storm", seq = result.seq))
        phone.until("all are told") { phone.tray.told.size == 5 }
        // One that says why a Deny went wrong, and one about the connection.
        rig.isChatShut = true
        rig.goAway()
        phone.until("gone") { phone.state != LinkState.Live }
        phone.deny(NoteButton.Deny("s1", 1), Duration.ofSeconds(1))
        phone.until("not sent") { phone.tray.told.size == 6 }
        val all = phone.tray.told + Note.unreachable()
        assertTrue(all.any { it.text != null })
        for (note in all) {
            for (text in known) assertFalse(text in everythingIn(note), "$text in $note")
        }

        // The same search finds one that is there: a session that somebody gave such a name.
        val planted = Note.ofSession(attention(9, DONE, name = known[1]))
        assertTrue(known.any { it in everythingIn(planted) })
        assertFalse(known.any { it in planted.publicWords })
    }

    @Test
    fun notify_deny_answers_only_the_request_it_names() {
        val phone = rig.Phone().isAway()
        history.started(approvals = true)
        val first = history.asks { permission("r-1").copy(seq = it) }
        val second = history.asks { permission("r-2").copy(seq = it) }
        val question = history.asks { questions("r-3", question("q", false, "a")).copy(seq = it) }
        rig.tell(attention(1, QUESTION, seq = first.seq))
        rig.tell(attention(2, QUESTION, seq = second.seq))
        rig.tell(attention(3, QUESTION, seq = question.seq))
        phone.until("all are told") { phone.tray.now.size == 3 }

        // Without a chat, on a connection of its own.
        assertTrue(phone.deny(NoteButton.Deny("s1", 2)))
        phone.until("it is gone") { phone.seqs().size == 3 && phone.tray.now.size == 2 }
        val denied = history.replies.single() as ClientFrame.PermissionReply
        assertEquals("r-2" to Decision.Deny, denied.requestId to denied.decision)
        phone.until("the connection has ended") { history.open == 0 }

        // Over the chat that is open, which goes on.
        val chat = phone.openChat("s1")
        phone.until("caught up") { chat.isCaughtUp }
        val connections = history.connections.get()
        assertTrue(phone.deny(NoteButton.Deny("s1", 3)))
        phone.until("it is gone") { phone.tray.now.size == 1 }
        val declined = history.replies.last() as ClientFrame.QuestionReply
        assertEquals("r-3" to true, declined.requestId to declined.declined)
        assertEquals(connections to 1, history.connections.get() to history.open)
        assertEquals(LinkState.Live, phone.onMain { chat.link })
        assertEquals(2, history.replies.size)

        // The first one still waits, and nobody has answered it.
        assertEquals(listOf(first.seq), phone.tray.now.map { (it.target as Target.Session).seq })
    }

    @Test
    fun notify_deny_of_a_closed_request_denies_nothing() {
        val phone = rig.Phone().isAway()
        history.started(approvals = true)
        val old = history.asks { permission("r-1").copy(seq = it) }
        rig.tell(attention(1, QUESTION, seq = old.seq))
        // One that is still open, and that the tap was not for.
        history.asks { permission("r-2").copy(seq = it) }
        phone.until("told") { phone.tray.now.size == 1 }
        history.closes("r-1")
        assertTrue(phone.deny(NoteButton.Deny("s1", 1)))
        phone.until("it is gone") { phone.tray.now.isEmpty() }
        assertEquals(emptyList(), history.replies.toList())

        // A button from before a new pairing, or with an id that was made up.
        assertFalse(phone.deny(NoteButton.Deny("s1", 1)))
        assertFalse(phone.deny(NoteButton.Deny("s1", 77)))
        phone.aWhile()
        assertEquals(emptyList(), history.replies.toList())
        assertEquals(1, phone.tray.told.size)
    }

    @Test
    fun `two taps on Deny in one session share a connection`() {
        val phone = rig.Phone().isAway()
        history.started(approvals = true)
        val first = history.asks { permission("r-1").copy(seq = it) }
        val second = history.asks { permission("r-2").copy(seq = it) }
        rig.tell(attention(1, QUESTION, seq = first.seq))
        rig.tell(attention(2, QUESTION, seq = second.seq))
        phone.until("both are told") { phone.tray.now.size == 2 }
        assertTrue(phone.deny(NoteButton.Deny("s1", 1)))
        assertTrue(phone.deny(NoteButton.Deny("s1", 2)))
        phone.until("both are gone") { phone.tray.now.isEmpty() }
        val denied = history.replies.map { it as ClientFrame.PermissionReply }
        assertEquals(setOf("r-1", "r-2"), denied.map { it.requestId }.toSet())
        assertEquals(setOf(Decision.Deny), denied.map { it.decision }.toSet())
        assertEquals(2 to 2, denied.size to phone.tray.told.size)
        phone.until("the connection has ended") { history.open == 0 }

        // The next tap has a new one.
        val third = history.asks { permission("r-3").copy(seq = it) }
        rig.tell(attention(3, QUESTION, seq = third.seq))
        phone.until("told") { phone.tray.now.size == 1 }
        assertTrue(phone.deny(NoteButton.Deny("s1", 3)))
        phone.until("gone") { phone.tray.now.isEmpty() }
        assertEquals(3, history.replies.size)
    }

    /** Two requests of `s1`, told as the events 1 and 2. */
    private fun ServiceRig.Phone.isAskedTwice() {
        history.started(approvals = true)
        val first = history.asks { permission("r-1").copy(seq = it) }
        val second = history.asks { permission("r-2").copy(seq = it) }
        rig.tell(attention(1, QUESTION, seq = first.seq))
        rig.tell(attention(2, QUESTION, seq = second.seq))
        until("both are told") { tray.now.size == 2 }
    }

    private fun ServiceRig.Phone.bothAreDenied() {
        until("both are gone") { tray.now.isEmpty() }
        val denied = history.replies.map { it as ClientFrame.PermissionReply }
        assertEquals(listOf("r-1", "r-2"), denied.map { it.requestId }.sorted())
        assertEquals(setOf(Decision.Deny), denied.map { it.decision }.toSet())
        // Neither of them said that it wasn't sent.
        assertEquals(emptyList(), tray.told.mapNotNull { it.text })
    }

    @Test
    fun `two taps on Deny without a connection both go out once it is there`() {
        val phone = rig.Phone().isAway()
        phone.isAskedTwice()
        rig.goAway()
        phone.until("it waits for its next try") {
            (phone.state as? LinkState.Reconnecting)?.retryIn != null
        }
        assertTrue(phone.deny(NoteButton.Deny("s1", 1)))
        // Without a problem that it is for: somebody wanted the next try now.
        phone.until("it tries at once") { LinkState.Reconnecting(null, null) in phone.states }
        // The first one is on its way by then.
        phone.aWhile()
        assertTrue(phone.deny(NoteButton.Deny("s1", 2)))
        assertEquals(emptyList(), history.replies.toList())
        rig.isAway = false
        phone.bothAreDenied()
    }

    @Test
    fun `two taps on Deny while the service starts both go out`() {
        val old = rig.Phone().isAway()
        old.isAskedTwice()
        old.kill()
        val phone = rig.Phone()
        // The notifications outlive the process.
        old.tray.now.forEach { phone.tray.show(it) }
        phone.keyTakes = Duration.ofSeconds(3)
        assertTrue(phone.deny(NoteButton.Deny("s1", 1)))
        assertTrue(phone.deny(NoteButton.Deny("s1", 2)))
        phone.bothAreDenied()
        assertEquals(1, phone.starts)
    }

    @Test
    fun `a problem that ends the last session is told although the chat hears of the end first`() {
        rig.sessions["s1"] = true
        history.started()
        val phone = rig.Phone().isAway()
        phone.openChat("s1")
        phone.until("the chat is here") { phone.isInForeground && history.connections.get() == 1 }
        phone.aWhile()

        history.add("""{"type":"pilot_session_stopped","requested":false}""")
        phone.until("the session is over") { rig.active.values["sessions"] != setOf("s1") }
        rig.tell(attention(1, PROBLEM))
        phone.until("told") { phone.tray.now.size == 1 }
        assertEquals("login-fix: Jack hit a problem", phone.tray.now.single().words)
        phone.until("ended") { phone.hasEnded }
    }

    @Test
    fun `a Deny without an answer makes no notification over the open chat`() {
        val phone = rig.Phone().isAway()
        history.started(approvals = true)
        val request = history.asks { permission("r-1").copy(seq = it) }
        rig.tell(attention(1, QUESTION, seq = request.seq))
        phone.until("told") { phone.tray.now.size == 1 }
        history.isDeaf = true
        assertTrue(phone.deny(NoteButton.Deny("s1", 1)))
        phone.until("it is out") { history.replies.size == 1 }
        phone.openScreen()
        val chat = phone.openChat("s1")
        phone.until("the chat is here") { chat.isCaughtUp }
        phone.aWhile()
        assertEquals(1 to 0, phone.tray.told.size to phone.tray.now.size)

        // The question is still open when the app is left.
        phone.closeScreen()
        phone.until("told again") { phone.tray.told.size == 2 }
        assertEquals("login-fix: Jack has a question", phone.tray.now.single().words)
        assertEquals(1, history.replies.size)
    }

    @Test
    fun `a chat that is opened takes the place of a Deny that is on its way, and stays`() {
        val phone = rig.Phone().isAway()
        history.started(approvals = true)
        val request = history.asks { permission("r-1").copy(seq = it) }
        rig.tell(attention(1, QUESTION, seq = request.seq))
        phone.until("told") { phone.tray.now.size == 1 }
        history.isDeaf = true
        assertTrue(phone.deny(NoteButton.Deny("s1", 1)))
        phone.until("it is out") { history.replies.size == 1 }
        val chat = phone.openChat("s1")
        phone.until("it says that nobody knows") { phone.tray.told.size == 2 }
        phone.until("the chat is here") { chat.isCaughtUp }
        phone.aWhile()
        assertEquals(LinkState.Live to 1, phone.onMain { chat.link } to history.open)
        assertEquals(1, history.replies.size)
    }

    @Test
    fun `a deny that could not go out says so and is never sent later`() {
        val phone = rig.Phone().isAway()
        history.started(approvals = true)
        val request = history.asks { permission("r-1").copy(seq = it) }
        rig.tell(attention(1, QUESTION, seq = request.seq))
        phone.until("told") { phone.tray.now.size == 1 }
        val button = NoteButton.Deny("s1", 1)

        rig.isChatShut = true
        assertTrue(phone.deny(button, Duration.ofSeconds(3)))
        // A second tap while the first is on its way is none.
        assertFalse(phone.deny(button))
        phone.until("it says so") { phone.tray.told.size == 2 }
        assertEquals(
            "Your Deny wasn’t sent, and it isn’t sent later. Jack may still wait for an answer.",
            phone.tray.now.single().text?.let(Texts::of),
        )
        assertEquals(button, phone.tray.now.single().button)
        rig.isChatShut = false
        val chat = phone.openChat("s1")
        phone.until("connected") { chat.isCaughtUp }
        phone.aWhile()
        assertEquals(emptyList(), history.replies.toList())

        // It went out, and the connection breaks before the Mac says anything.
        history.isDeaf = true
        assertTrue(phone.deny(button))
        phone.until("it is out") { history.replies.size == 1 }
        rig.daemon.breakAll()
        phone.until("it says that nobody knows") { phone.tray.told.size == 3 }
        assertEquals(
            "There was no answer from your Mac. This app doesn’t know whether your Deny counted.",
            phone.tray.now.single().text?.let(Texts::of),
        )
        phone.until("connected again") { chat.isCaughtUp }
        phone.aWhile()
        assertEquals(1, history.replies.size)

        // The chat is closed while an answer is awaited.
        history.isDeaf = false
        assertTrue(phone.deny(button))
        phone.until("denied after all") { phone.tray.now.isEmpty() }
        assertEquals(2, history.replies.size)
    }

    @Test
    fun `the open chat knows whether a turn runs, also when it has lost the Mac`() {
        history.started(approvals = true)
        history.prompt("p-1", "Run the tests.")
        history.add("""{"type":"system","subtype":"init"}""")
        history.running = true
        val phone = rig.Phone().isAway()
        assertEquals(null, phone.onMain { phone.turn })
        val chat = phone.openChat("s1")
        phone.until("a turn") { phone.turn == "s1" }
        rig.goAway()
        phone.until("lost") { chat.link != LinkState.Live && phone.state != LinkState.Live }
        assertEquals("s1", phone.onMain { phone.turn })
        history.running = false
        history.add("""{"type":"result","is_error":false,"result":"Done."}""")
        rig.isAway = false
        phone.until("the turn is over") { chat.isCaughtUp && phone.turn == null }
    }

    @Test
    fun `a test from the Mac is confirmed over the connection`() {
        val phone = rig.Phone().isAway()
        rig.tell(ControlEvent.TestNotification("t-1", "Notifications arrive here."))
        phone.until("confirmed") { ControlOp.ConfirmTest("t-1") in rig.asked }
        assertEquals(1, phone.tray.now.size)
        phone.onMain { phone.notifier.heard(Answer.NotSent) }
    }
}

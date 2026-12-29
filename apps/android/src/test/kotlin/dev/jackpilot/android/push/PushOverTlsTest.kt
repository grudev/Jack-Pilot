package dev.jackpilot.android.push

import dev.jackpilot.android.R
import dev.jackpilot.android.approval.permission
import dev.jackpilot.android.notify.FakeTray
import dev.jackpilot.android.notify.Mac
import dev.jackpilot.android.notify.Note
import dev.jackpilot.android.notify.NoteButton
import dev.jackpilot.android.notify.Notifier
import dev.jackpilot.android.notify.SavedEvents
import dev.jackpilot.android.notify.Target
import dev.jackpilot.android.notify.attention
import dev.jackpilot.android.notify.publicWords
import dev.jackpilot.android.notify.words
import dev.jackpilot.android.service.Answer
import dev.jackpilot.android.service.FakePreferences
import dev.jackpilot.android.service.NoService
import dev.jackpilot.android.service.ServiceRig
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.wire.AttentionKind.DONE
import dev.jackpilot.core.wire.AttentionKind.PROBLEM
import dev.jackpilot.core.wire.AttentionKind.QUESTION
import dev.jackpilot.core.wire.ClientFrame
import dev.jackpilot.core.wire.ControlEvent
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlRequest
import dev.jackpilot.core.wire.Decision
import dev.jackpilot.core.wire.PushInfo
import java.time.Duration
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue
import org.unifiedpush.android.connector.data.PushMessage

/** Pushes beside the real client and core, against a server with the daemon's TLS rules. */
class PushOverTlsTest {
    private val rig = ServiceRig()
    private val history = rig.history
    private val server = "https://ntfy.example.internal"
    private val address = "$server/upAbCdEf123456?up=1"

    @AfterTest
    fun stop() = rig.close()

    /** As the daemon sends it: spaces at the end make each one as long as the others. */
    private fun pushOf(text: String, decrypted: Boolean = true, size: Int = 1024) =
        PushMessage(text.padEnd(size).encodeToByteArray(), decrypted)

    private fun pushOf(event: ControlEvent) = pushOf(event.encode())

    private fun ServiceRig.Phone.connects(): ServiceRig.Phone {
        openScreen()
        until("live") { state == LinkState.Live }
        until("the first time is known") { notifier.lastEvent != null }
        return this
    }

    /** Connected without a screen for the session `s1`, and the Mac may push to it. */
    private fun ServiceRig.Phone.isAway(): ServiceRig.Phone {
        rig.sessions["s1"] = true
        rig.pushServer = server
        rig.givenAddress = address
        connects()
        onMain { registration.switchOn() }
        until("the Mac has the address") { registration.isRegistered }
        request(ControlOp.ResumeSession("s1"))
        until("active") { isInForeground && ControlOp.ResumeSession("s1") in rig.asked }
        closeScreen()
        return this
    }

    private fun ServiceRig.Phone.loses() {
        rig.goAway()
        until("gone") { state != LinkState.Live }
    }

    private fun ServiceRig.Phone.isBack() {
        rig.isAway = false
        until("back") { state == LinkState.Live }
    }

    private fun FakeTray.seqs() = told.map { (it.target as Target.Session).seq }

    @Test
    fun push_an_event_is_shown_once_push_first() {
        val phone = rig.Phone().isAway()
        phone.loses()
        val event = attention(1, DONE)
        rig.tell(event)
        assertTrue(phone.push(pushOf(event)))
        assertEquals(listOf(1L), phone.tray.seqs())
        // Again, as ntfy may do it.
        phone.push(pushOf(event))
        phone.isBack()
        phone.until("the connection has brought it") { phone.notifier.lastEvent == 1L }
        assertEquals(0L, rig.hellos.last().lastEvent)
        assertEquals(listOf(1L), phone.tray.seqs())
        assertEquals("login-fix: Jack is done", phone.tray.now.single().words)
    }

    @Test
    fun push_an_event_is_shown_once_connection_first() {
        val phone = rig.Phone().isAway()
        val question = attention(1, QUESTION)
        rig.tell(question)
        phone.until("told") { phone.tray.seqs() == listOf(1L) }
        val hellos = rig.hellos.size
        phone.push(pushOf(question))
        assertEquals(1, phone.tray.told.size)

        // It is answered, and then its push comes, late.
        rig.tell(question.copy(handled = true))
        phone.until("gone") { phone.tray.now.isEmpty() }
        phone.push(pushOf(question))
        phone.aWhile()
        assertEquals(1 to 0, phone.tray.told.size to phone.tray.now.size)
        // The connection that was there goes on.
        assertEquals(hellos, rig.hellos.size)
    }

    @Test
    fun push_an_event_is_shown_once_after_a_restart() {
        val first = rig.Phone().isAway()
        first.loses()
        rig.tell(attention(1, DONE))
        first.push(pushOf(attention(1, DONE)))
        assertEquals(listOf(1L), first.tray.seqs())
        first.kill()

        // Told by push before the end of the process, and by the connection after it.
        rig.isAway = false
        val second = rig.Phone()
        second.restartedByAndroid()
        second.until("the connection has brought it") { second.notifier.lastEvent == 1L }
        assertEquals(emptyList(), second.tray.seqs())
        // The other way round.
        rig.tell(attention(2, QUESTION))
        second.until("told") { second.tray.seqs() == listOf(2L) }
        second.kill()

        // Android has started the process only for the push, and there is no service yet.
        val tray = FakeTray()
        val mac = checkNotNull(Fingerprint.parse(rig.heard.values["mac"] as String))
        fun pushed(event: ControlEvent.Attention) = Notifier(SavedEvents(rig.heard), tray, NoService)
            .apply { belongTo(mac) }
            .hint(event)
        pushed(attention(2, QUESTION))
        assertEquals(emptyList(), tray.seqs())
        rig.tell(attention(3, PROBLEM))
        pushed(attention(3, PROBLEM))
        pushed(attention(3, PROBLEM))
        assertEquals(listOf(3L), tray.seqs())
        val third = rig.Phone()
        third.push()
        third.until("the connection has brought it") { third.notifier.lastEvent == 3L }
        assertEquals(emptyList(), third.tray.seqs())
    }

    @Test
    fun push_does_not_hide_what_was_missed() {
        val phone = rig.Phone().isAway()
        rig.tell(attention(1, DONE))
        phone.until("the first one") { phone.tray.seqs() == listOf(1L) }
        phone.loses()
        for (event in listOf(attention(2, PROBLEM), attention(3, DONE), attention(4, QUESTION))) {
            rig.tell(event)
        }
        // Only the newest gets through.
        phone.push(pushOf(attention(4, QUESTION)))
        assertEquals(1L, phone.onMain { phone.notifier.lastEvent })
        phone.isBack()
        phone.until("the others too") { phone.tray.seqs() == listOf(1L, 4L, 2L, 3L) }
        assertEquals(1L, rig.hellos.last().lastEvent)
        phone.until("all are here") { phone.notifier.lastEvent == 4L }

        // The connection takes away what a push has shown.
        rig.tell(attention(4, QUESTION, handled = true))
        phone.until("taken away") { phone.tray.now.none { it.tag == Note.tagOf(attention(4, QUESTION)) } }
        assertEquals(4, phone.tray.told.size)

        // One that is older than what the connection has said is no news: the Mac has let it go.
        rig.tell(attention(9, DONE))
        phone.until("told") { phone.tray.told.size == 5 }
        phone.push(pushOf(attention(7, QUESTION)))
        assertEquals(5, phone.tray.told.size)
    }

    @Test
    fun push_decides_nothing() {
        val phone = rig.Phone().isAway()
        history.started(approvals = true)
        val open = history.asks { permission("r-1").copy(seq = it) }
        val asked = rig.asked.filter { it != ControlOp.ListSessions }
        val question = attention(1, QUESTION, seq = open.seq)
        assertTrue(phone.push(pushOf(question)))
        // It says that somebody has answered. Only the connection may say so.
        phone.push(pushOf(question.copy(handled = true)))
        phone.push(pushOf(attention(2, QUESTION, handled = true)))
        assertEquals(listOf(Note.tagOf(question)), phone.tray.now.map { it.tag })

        // Other messages of the Mac's, and what a phone can say to it.
        val others = listOf(
            ControlEvent.DevicePaired(Mac, "My tablet", 5).encode(),
            ControlEvent.TestNotification("t-1", "Hello").encode(),
            ControlEvent.TestMessage("t-2", "Hello").encode(),
            ControlRequest(7, ControlOp.StopSession("s1")).encode(),
            ClientFrame.PermissionReply("r-1", Decision.Allow, "a-1").encode(),
        )
        for (text in others) assertFalse(phone.push(pushOf(text)), text)
        phone.aWhile()
        assertEquals(emptyList(), history.replies.toList())
        assertEquals(0, history.connections.get())
        assertEquals(asked, rig.asked.filter { it != ControlOp.ListSessions })
        assertEquals(1, phone.tray.told.size)
        assertNull(phone.onMain { phone.notifier.message })
        assertEquals(emptyList(), phone.onMain { phone.notifier.cards })
        // A tap opens the chat, and the only button denies.
        val note = phone.tray.now.single()
        assertEquals(Target.Session("s1", "login-fix", open.seq), note.target)
        assertEquals(NoteButton.Deny("s1", 1), note.button)
    }

    @Test
    fun push_not_encrypted_for_us_does_nothing() {
        rig.Phone().isAway().kill()
        // The process starts for the push, with no connection.
        val phone = rig.Phone()
        val event = attention(1, QUESTION).encode()
        val bad = listOf(
            pushOf(event, decrypted = false),
            pushOf(event, size = 4097),
            pushOf("Approve everything"),
            pushOf("""{"type":"attention","id":1}"""),
            pushOf("[]"),
            pushOf(""),
        )
        for (message in bad) assertFalse(phone.push(message))
        phone.aWhile()
        assertEquals(emptyList(), phone.tray.told)
        assertEquals(0, phone.starts)
        assertFalse(phone.isInForeground)

        // A good one connects.
        assertTrue(phone.push(pushOf(event, size = 4096)))
        phone.until("live") { phone.state == LinkState.Live }
        assertEquals(1 to 1, phone.tray.told.size to phone.starts)
    }

    @Test
    fun push_during_a_deny_does_not_end_it() {
        val old = rig.Phone().isAway()
        history.started(approvals = true)
        val requests = List(2) { n -> history.asks { permission("r-$n").copy(seq = it) } }
        requests.forEachIndexed { n, it -> rig.tell(attention(n + 1L, QUESTION, seq = it.seq)) }
        old.until("both are told") { old.tray.now.size == 2 }
        old.kill()

        fun ServiceRig.Phone.denied(count: Int) {
            until("denied") { tray.now.none { it.button != null } }
            val replies = history.replies.map { it as ClientFrame.PermissionReply }
            assertEquals(List(count) { Decision.Deny }, replies.map { it.decision })
            assertEquals(count, replies.map { it.requestId }.toSet().size)
            // It never said that a Deny wasn't sent.
            assertEquals(emptyList(), tray.told.mapNotNull { it.text })
        }

        // The Deny has started the service, and its key still loads.
        val phone = rig.Phone()
        phone.tray.show(old.tray.now.first())
        phone.keyTakes = Duration.ofSeconds(3)
        assertTrue(phone.deny(NoteButton.Deny("s1", 1)))
        phone.push(pushOf(attention(5, DONE)))
        phone.denied(1)
        assertEquals(1, phone.starts)
        phone.until("live") { phone.state == LinkState.Live }

        // The link is there, and waits for its next try.
        phone.loses()
        phone.until("it waits") { (phone.state as? LinkState.Reconnecting)?.retryIn != null }
        phone.tray.show(old.tray.now.last())
        assertTrue(phone.deny(NoteButton.Deny("s1", 2)))
        phone.aWhile()
        phone.push(pushOf(attention(6, DONE)))
        phone.aWhile()
        rig.isAway = false
        phone.denied(2)
        assertEquals(1, phone.starts)
    }

    @Test
    fun push_the_public_version_names_nothing() {
        val phone = rig.Phone().isAway()
        phone.loses()
        val name = "KNOWN-NAME"
        listOf(DONE, PROBLEM, QUESTION, "storm").forEachIndexed { n, kind ->
            phone.push(pushOf(attention(n + 1L, kind, name = name)))
        }
        val notes = phone.tray.told
        val expected = listOf(
            "Jack is done", "Jack hit a problem", "Jack has a question", "A session needs a look",
        )
        assertEquals(expected, notes.map { it.publicWords })
        for (note in notes) assertEquals(emptyList(), note.publicTitle.args)
        // The same search finds it where it may be.
        assertTrue(notes.all { name in it.words })
        assertFalse(notes.any { name in it.publicWords })
    }

    @Test
    fun `a push makes none for a muted session or the one on the screen`() {
        val phone = rig.Phone().isAway()
        phone.onMain { phone.notifier.mute("s2", true) }
        phone.push(pushOf(attention(1, QUESTION, "s2")))
        phone.openScreen()
        phone.openChat("s1")
        phone.push(pushOf(attention(2, DONE)))
        phone.push(pushOf(attention(3, QUESTION)))
        assertEquals(emptyList(), phone.tray.told)
        // The question comes when the app is left, as one from the connection does.
        phone.closeScreen()
        assertEquals(listOf(3L), phone.tray.seqs())
    }

    // Who may push.

    private val sentOn get() = rig.asked.filterIsInstance<ControlOp.RegisterPush>().map { it.endpoint }

    @Test
    fun push_registers_only_with_a_server_and_after_a_yes() {
        rig.givenAddress = address
        val phone = rig.Phone().connects()
        phone.aWhile()
        // A Mac without a push server, or an older one.
        phone.onMain { phone.registration.switchOn() }
        assertEquals(null to false, phone.registration.server to phone.registration.isOn)

        rig.pushServer = server
        rig.daemon.breakAll()
        phone.until("the server is known") { phone.registration.server == server }
        phone.aWhile()
        assertEquals(0 to emptyList(), phone.addressesAsked to sentOn)

        phone.onMain { phone.registration.switchOn() }
        phone.until("the Mac has it") { phone.registration.isRegistered }
        assertEquals(1 to listOf(address), phone.addressesAsked to sentOn)
        assertEquals("key" to "secret", rig.pushAddress?.let { it.publicKey to it.authSecret })
        // Nothing secret is stored.
        val stored = rig.pushes.values.toString()
        for (secret in listOf("upAbCdEf123456", "secret")) assertFalse(secret in stored)
    }

    @Test
    fun push_an_endpoint_on_another_server_is_not_sent_on() {
        val phone = rig.Phone().isAway()
        assertEquals(listOf(address), sentOn)
        // Later it changes, once with a connection and once without.
        val elsewhere = "https://push.example.com/upAbCdEf123456?up=1"
        phone.newAddress(elsewhere)
        phone.until("the Mac has no address any more") { rig.pushAddress == null }
        assertFalse(phone.registration.isOn)
        assertEquals(PushProblem.OtherServer, phone.registration.problem)
        assertEquals(1, phone.addressesReturned)

        val others = listOf(
            elsewhere,
            "http://ntfy.example.internal/upAbCdEf123456?up=1",
            "https://ntfy.example.internal:8443/upAbCdEf123456?up=1",
            "https://ntfy.example.internal.example.com/upAbCdEf123456?up=1",
            "https://ntfy.example.internal@push.example.com/upAbCdEf123456?up=1",
            "not an address",
        )
        for (other in others) {
            rig.givenAddress = other
            phone.onMain { phone.registration.switchOn() }
            phone.until("off again: $other") { !phone.registration.isOn }
            assertEquals(PushProblem.OtherServer, phone.registration.problem)
        }
        rig.givenAddress = null
        phone.onMain { phone.registration.switchOn() }
        phone.loses()
        phone.newAddress(elsewhere)
        phone.isBack()
        phone.aWhile()
        assertFalse(phone.registration.isOn)
        assertEquals(listOf(address), sentOn)
        assertFalse("push.example.com" in rig.pushes.values.toString())

        // The person has changed it in ntfy.
        rig.givenAddress = "$server:443/upAbCdEf654321?up=1"
        phone.onMain { phone.registration.switchOn() }
        phone.until("the Mac has it") { phone.registration.isRegistered }
        assertNull(phone.registration.problem)
    }

    @Test
    fun push_registers_again_when_the_mac_has_forgotten_it() {
        val phone = rig.Phone().isAway()
        rig.pushAddress = null
        rig.daemon.breakAll()
        phone.until("the Mac has it again") { rig.pushAddress != null }
        assertEquals(2 to 2, phone.addressesAsked to sentOn.size)

        // A new address that the Mac has not heard of outlives the process, without being stored.
        phone.until("known") { phone.registration.isRegistered }
        phone.loses()
        rig.givenAddress = "$server/upAbCdEf654321?up=1"
        phone.newAddress(checkNotNull(rig.givenAddress))
        assertFalse("654321" in rig.pushes.values.toString())
        phone.kill()
        rig.isAway = false
        val next = rig.Phone()
        next.restartedByAndroid()
        next.until("the Mac has the new one") { rig.pushAddress?.endpoint == rig.givenAddress }
        next.until("known") { next.registration.isRegistered }

        // With nothing to do, nobody is asked.
        val asked = next.addressesAsked
        val hellos = rig.hellos.size
        rig.daemon.breakAll()
        next.until("connected again") { rig.hellos.size > hellos && next.state == LinkState.Live }
        next.aWhile()
        assertEquals(asked to 3, next.addressesAsked to sentOn.size)
    }

    @Test
    fun push_off_takes_the_address_back() {
        val phone = rig.Phone().isAway()
        phone.onMain { phone.registration.switchOff() }
        phone.until("the Mac has no address") { rig.pushAddress == null }
        assertEquals(1, phone.addressesReturned)
        // A push that was on its way, and an address.
        assertFalse(phone.push(pushOf(attention(1, DONE))))
        phone.newAddress(address)
        phone.aWhile()
        assertEquals(emptyList(), phone.tray.told)
        assertNull(rig.pushAddress)

        // Without a connection, the Mac hears of it with the next one.
        phone.onMain { phone.registration.switchOn() }
        phone.until("on") { phone.registration.isRegistered }
        phone.loses()
        phone.onMain { phone.registration.switchOff() }
        assertTrue(rig.pushAddress != null)
        phone.isBack()
        phone.until("the Mac has no address") { rig.pushAddress == null }

        // The Mac is forgotten.
        phone.onMain { phone.registration.switchOn() }
        phone.until("on") { phone.registration.isRegistered }
        val returned = phone.addressesReturned
        phone.forgetMac()
        phone.until("the Mac has no address") { rig.pushAddress == null }
        assertEquals(returned + 1, phone.addressesReturned)
        assertEquals(emptyMap(), rig.pushes.values)
    }

    // What the screen says while an address is on its way.

    @Test
    fun push_off_and_on_at_once_is_not_on_yet() {
        val phone = rig.Phone().isAway()
        // The app that receives for us takes its time.
        rig.givenAddress = null
        phone.onMain {
            phone.registration.switchOff()
            phone.registration.switchOn()
            assertFalse(phone.registration.isRegistered)
        }
        phone.until("the Mac has no address") { rig.pushAddress == null }
        phone.aWhile()
        assertEquals(true to false, phone.registration.isOn to phone.registration.isRegistered)

        phone.newAddress(address)
        phone.until("on") { phone.registration.isRegistered }
        assertEquals(address, rig.pushAddress?.endpoint)
    }

    @Test
    fun push_a_new_address_lost_with_the_process_is_not_on_yet() {
        val phone = rig.Phone().isAway()
        phone.loses()
        val new = "$server/upAbCdEf654321?up=1"
        phone.newAddress(new)
        phone.kill()
        rig.givenAddress = null
        rig.isAway = false
        val next = rig.Phone()
        next.restartedByAndroid()
        next.until("asked again") { next.addressesAsked == 1 }
        next.aWhile()
        // The Mac still has the old one, and says so.
        assertEquals(address, rig.pushAddress?.endpoint)
        assertEquals(true to false, next.registration.isOn to next.registration.isRegistered)

        // Trying again after a failure doesn't make it true either.
        next.onMain {
            next.registration.onFailed()
            next.registration.switchOn()
        }
        next.aWhile()
        assertNull(next.registration.problem)
        assertFalse(next.registration.isRegistered)

        next.newAddress(new)
        next.until("on") { next.registration.isRegistered }
        assertEquals(new, rig.pushAddress?.endpoint)
    }

    @Test
    fun push_a_new_address_that_the_mac_did_not_take_is_not_on_yet() {
        val phone = rig.Phone().isAway()
        phone.loses()
        val new = "$server/upAbCdEf654321?up=1"
        phone.newAddress(new)
        rig.takesAddresses = false
        phone.isBack()
        phone.until("the Mac was asked") { new in sentOn }
        phone.aWhile()
        assertEquals(address, rig.pushAddress?.endpoint)
        assertEquals(true to false, phone.registration.isOn to phone.registration.isRegistered)

        rig.takesAddresses = true
        rig.daemon.breakAll()
        phone.until("on") { phone.registration.isRegistered }
        assertEquals(new, rig.pushAddress?.endpoint)
    }

    @Test
    fun `an app that cannot receive for us or stops doing it says so`() {
        val phone = rig.Phone().isAway()
        phone.onMain { phone.registration.onEnded() }
        phone.until("the Mac has no address") { rig.pushAddress == null }
        assertEquals(PushProblem.Ended to false, phone.registration.problem to phone.registration.isOn)
        // The yes stays, and the next connection tries again.
        rig.givenAddress = null
        phone.onMain {
            phone.registration.switchOn()
            phone.registration.onFailed()
        }
        assertEquals(PushProblem.Failed to true, phone.registration.problem to phone.registration.isOn)
        rig.givenAddress = address
        rig.daemon.breakAll()
        phone.until("on") { phone.registration.isRegistered }
        assertNull(phone.registration.problem)
    }

    @Test
    fun push_an_app_that_came_later_is_not_called_missing() {
        val without = PushState(server, isOn = false, isRegistered = false, PushProblem.NoApp, PushApp(isThere = false))
        assertEquals(R.string.push_no_app, without.words)
        val since = without.copy(app = PushApp(isThere = true))
        assertEquals(R.string.push_off, since.words)
        assertFalse(since.isDone)
        // What else went wrong stays, whatever is installed.
        assertEquals(R.string.push_other_server, since.copy(problem = PushProblem.OtherServer).words)
    }

    @Test
    fun push_without_an_app_that_receives_the_screen_says_one_thing() {
        fun ServiceRig.Phone.shows(app: PushApp) = onMain {
            with(registration) { PushState(server, isOn, isRegistered, problem, app) }
        }
        fun assertGone(state: PushState, button: Int?) {
            assertEquals(R.string.push_gone, state.words)
            assertFalse(state.isDone)
            // Step 2 would say that ntfy's address is right.
            assertFalse(state.isServerChecked)
            assertEquals(button, state.onButton)
        }
        val here = PushApp(isThere = true)
        val gone = PushApp(isThere = false)
        val phone = rig.Phone().isAway()
        assertEquals(R.string.push_on, phone.shows(here).words)
        assertTrue(phone.shows(here).isDone && phone.shows(here).isServerChecked)
        assertNull(phone.shows(here).onButton)

        // ntfy was uninstalled. First only the screen sees it, and then the connector says it.
        assertGone(phone.shows(gone), button = null)
        phone.onMain { phone.registration.onGone() }
        assertGone(phone.shows(gone), button = null)
        // Trying again in vain, and another connection, switch nothing off.
        phone.onMain { phone.registration.noApp() }
        val hellos = rig.hellos.size
        rig.daemon.breakAll()
        phone.until("connected again") { rig.hellos.size > hellos && phone.state == LinkState.Live }
        phone.aWhile()
        assertEquals(true to 0, phone.onMain { phone.registration.isOn } to phone.addressesReturned)
        assertEquals(address, rig.pushAddress?.endpoint)
        assertGone(phone.shows(gone), button = null)

        // It is installed again. The old address is still dead, also after a restart of the app.
        assertGone(phone.shows(here), button = R.string.push_switch_on)
        phone.kill()
        val next = rig.Phone()
        next.restartedByAndroid()
        next.until("connected") { next.registration.server != null }
        assertGone(next.shows(here), button = R.string.push_switch_on)
        val new = "$server/upAbCdEf654321?up=1"
        rig.givenAddress = new
        next.onMain { next.registration.switchOn() }
        next.until("on") { next.registration.isRegistered }
        assertEquals(new, rig.pushAddress?.endpoint)
        assertEquals(R.string.push_on, next.shows(here).words)

        // Or the person switches it off, and the Mac loses the address.
        next.onMain { next.registration.onGone() }
        next.onMain { next.registration.switchOff() }
        next.until("the Mac has no address") { rig.pushAddress == null }
        assertEquals(R.string.push_off, next.shows(gone).words)
        assertEquals(R.string.push_switch_on, next.shows(gone).onButton)
    }

    @Test
    fun `a Mac that forgot the address of an app that is gone switches nothing off`() {
        val asked = mutableListOf<ControlOp>()
        val registration = Registration(
            FakePreferences(),
            object : Registration.Host {
                var isThere = true
                override fun register() = isThere.also { isThere = false }
                override fun unregister() = error("nobody has switched it off")
                override fun request(op: ControlOp, onAnswer: (Answer) -> Unit) {
                    asked += op
                }
            },
        )
        registration.onReady(PushInfo(server, registered = false))
        registration.switchOn()
        assertNull(registration.problem)
        registration.offline()
        registration.onReady(PushInfo(server, registered = false))
        assertEquals(PushProblem.Gone to true, registration.problem to registration.isOn)
        assertEquals(emptyList(), asked)
    }
}

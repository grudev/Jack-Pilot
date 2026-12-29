package dev.jackpilot.android.service

import dev.jackpilot.android.R
import dev.jackpilot.android.home.Question
import dev.jackpilot.android.home.Questions
import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.net.ProvenKey
import dev.jackpilot.android.net.toIdentity
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.PROTO
import dev.jackpilot.core.chat.ChatRow
import dev.jackpilot.core.session.AddressBook
import dev.jackpilot.core.session.LinkProblem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.OfflineReason
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
import java.io.File
import java.net.InetAddress
import java.time.Duration
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import okhttp3.tls.HeldCertificate

/** When the service lives without a screen: against a server, and with a clock moved by hand. */
class ServiceLifeTest {
    private val rig = ServiceRig()

    @AfterTest
    fun stop() = rig.close()

    private fun lists() = rig.asked.count { it == ControlOp.ListSessions }

    /** A phone with an open screen that is connected. */
    private fun connected() = rig.Phone().apply {
        openScreen()
        until("connected") { state == LinkState.Live }
    }

    /** The same, and the session `s1` was started on it. */
    private fun active() = connected().apply {
        request(ControlOp.StartSession("shop-api"))
        until("s1 is stored") { rig.active.values["sessions"] == setOf("s1") }
    }

    @Test
    fun service_runs_only_while_a_session_is_active() {
        rig.sessions["of somebody else"] = true
        val phone = connected()
        phone.request(ControlOp.ListSessions)
        phone.aWhile()
        assertFalse(phone.isInForeground)

        // Before the Mac answers: it can take a minute, and the screen may be gone by then.
        rig.isMute = true
        phone.request(ControlOp.StartSession("shop-api"))
        assertTrue(phone.isInForeground)
        phone.closeScreen()
        phone.aWhile()
        assertTrue(phone.isInForeground)
        assertFalse(phone.hasEnded)

        // The answer comes, and says no.
        phone.kill()
        rig.isMute = false
        rig.active.values.clear()
        rig.error = ControlResult.Error("busy", "no")
        val second = connected()
        second.request(ControlOp.StartSession("shop-api"))
        second.until("left") { !second.isInForeground }
        assertEquals(1, second.stays)
        second.kill()
        rig.error = null

        val third = connected()
        third.request(ControlOp.StartSession("shop-api"))
        third.until("stored") { rig.active.values.isNotEmpty() }
        assertTrue(third.isInForeground)
        third.request(ControlOp.StopSession("s2"))
        third.until("left") { !third.isInForeground }
        // The screen still has its connection.
        assertFalse(third.hasEnded)
        assertEquals(LinkState.Live, third.state)
    }

    @Test
    fun service_ends_within_a_minute_after_the_last_session() {
        val phone = active()
        phone.closeScreen()
        phone.until("asked") { lists() == 1 }
        // The clock stands still, so no ping leads to another question.
        phone.aWhile()
        assertEquals(1, lists())

        rig.sessions["s1"] = false
        rig.now += DaemonClient.DEFAULT_PING_INTERVAL
        phone.until("ended") { phone.hasEnded }
        assertFalse(phone.isInForeground)
        assertEquals(2, lists())
        assertTrue(rig.active.values.isEmpty())

        // Whenever it ends between two pings, and without more questions than pings.
        val interval = DaemonClient.DEFAULT_PING_INTERVAL.seconds
        for (end in 1..2 * interval) {
            val bench = Bench()
            bench.startAndClose("s1")
            bench.life.onState(LinkState.Live)
            var second = 0L
            while (!bench.hasEnded) {
                second++
                bench.now += Duration.ofSeconds(1)
                if (second == end) bench.running.clear()
                if (second % interval == 0L) bench.life.onPing()
                assertTrue(second <= end + 60, "stopped at $end, and still there at $second")
            }
        }
        val hour = Bench()
        hour.startAndClose("s1")
        hour.life.onState(LinkState.Live)
        repeat(3600) {
            hour.now += Duration.ofSeconds(1)
            // More of them than there are intervals: the Mac's own, and the replies to ours.
            if (it % 9 == 0) hour.life.onPing()
        }
        assertTrue(hour.asked <= 3600 / (interval - 5) + 1, "${hour.asked}")
        assertTrue(hour.waits.isEmpty())
    }

    @Test
    fun service_the_end_in_the_open_chat_is_heard_at_once() {
        rig.sessions["s1"] = true
        rig.history.started()
        val phone = connected()
        phone.openChat("s1")
        phone.until("active") { phone.isInForeground }
        rig.history.add("""{"type":"pilot_session_stopped","requested":true}""")
        phone.until("left") { !phone.isInForeground }
        assertFalse(phone.hasEnded)

        // Somebody resumes it, and the open chat hears that too.
        rig.history.add("""{"type":"pilot_session_started","resumed":true}""")
        phone.until("active again") { phone.isInForeground }
        phone.closeScreen()
        rig.now += Duration.ofHours(1)
        phone.aWhile()
        // The chat hears it by itself, so the list is not asked for.
        assertEquals(0, lists())
        rig.history.add("""{"type":"pilot_session_stopped","requested":false}""")
        phone.until("ended") { phone.hasEnded }
    }

    @Test
    fun service_closing_the_screen_keeps_an_active_session_connected() {
        rig.sessions["s1"] = true
        rig.history.started()
        val phone = connected()
        val chat = phone.openChat("s1")
        phone.until("active") { phone.isInForeground }
        phone.closeScreen()
        rig.history.says("done")
        phone.until("the message is there") {
            chat.rows.any { it is ChatRow.JackText && it.text == "done" }
        }
        phone.aWhile()
        assertFalse(phone.hasEnded)
        assertEquals(LinkState.Live, phone.state)
        assertEquals(1, rig.history.connections.get())
        assertEquals(2, rig.daemon.knocks.get())
    }

    @Test
    fun service_without_a_session_ends_when_the_screen_closes() {
        // It runs, but its chat is of one that has ended.
        rig.sessions["of somebody else"] = true
        rig.sessions["s1"] = false
        rig.history.started()
        rig.history.add("""{"type":"pilot_session_stopped","requested":true}""")
        val phone = connected()
        val chat = phone.openChat("s1")
        phone.until("read") { chat.isCaughtUp }
        phone.aWhile()
        // Not even for a moment, while the old start came in.
        assertEquals(0, phone.stays)
        phone.closeScreen()
        assertTrue(phone.hasEnded)
        phone.until("the connection is gone") { rig.history.open == 0 }

        // The next screen has it again.
        phone.openScreen()
        phone.until("connected") { phone.state == LinkState.Live }
    }

    @Test
    fun service_stays_a_moment_for_the_event_about_the_end() {
        val bench = Bench()
        bench.startAndClose("s1")
        // The chat hears it first.
        bench.life.heard("s1", runs = false)
        assertFalse(bench.sessions.isActive)
        assertFalse(bench.hasEnded, "the event is still on its way")
        assertEquals(listOf(ServiceLife.LAST_EVENT), bench.waits)
        // It isn't prolonged.
        bench.life.heard("s1", runs = false)
        assertEquals(1, bench.waits.size)
        bench.timePasses()
        assertTrue(bench.hasEnded)

        // With a screen there is nothing to wait for.
        val watched = Bench()
        watched.startAndClose("s1")
        watched.life.screenOpened()
        watched.life.heard("s1", runs = false)
        assertTrue(watched.waits.isEmpty())
        watched.life.screenClosed()
        assertTrue(watched.hasEnded)
    }

    @Test
    fun service_a_lost_connection_is_not_an_end() {
        val phone = active()
        phone.closeScreen()
        phone.until("asked") { lists() == 1 }

        // The question is lost with the connection.
        rig.isMute = true
        rig.now += DaemonClient.DEFAULT_PING_INTERVAL
        phone.until("asked again") { lists() == 2 }
        rig.goAway()
        phone.until("it tries") { phone.state is LinkState.Reconnecting }
        rig.now += Duration.ofHours(11)
        phone.aWhile()
        assertTrue(phone.isInForeground)
        assertFalse(phone.hasEnded)
        assertEquals(setOf("s1"), rig.active.values["sessions"])

        // The session ended in the meantime, and only the Mac can say so.
        rig.sessions["s1"] = false
        rig.isMute = false
        rig.isAway = false
        phone.until("ended") { phone.hasEnded }
        assertFalse(phone.hasGivenUp)
        assertEquals(3, lists())
    }

    /** A phone whose request reaches the Mac, and then the connection is lost. No screen is open. */
    private fun loses(op: ControlOp) = connected().apply {
        request(ControlOp.ListSessions)
        until("a list") { lists() == 1 }
        rig.isMute = true
        request(op)
        closeScreen()
        until("it has arrived") { op in rig.asked }
        rig.isMute = false
        rig.daemon.breakAll()
        until("asked after the loss") { lists() == 2 }
        aWhile()
        assertTrue(isInForeground)
        assertFalse(hasEnded)
    }

    private fun ping() {
        rig.now += DaemonClient.DEFAULT_PING_INTERVAL
    }

    @Test
    fun service_a_start_whose_answer_is_lost_is_not_an_end() {
        rig.sessions["of somebody else"] = true
        // The Mac has no session yet when it is asked: Jack is still starting.
        val phone = loses(ControlOp.StartSession("shop-api"))
        rig.sessions["new"] = true
        ping()
        phone.until("found") { rig.active.values["sessions"] == setOf("new") }
        assertTrue(phone.isInForeground)
        rig.sessions["new"] = false
        ping()
        phone.until("ended") { phone.hasEnded }
    }

    @Test
    fun service_a_resume_whose_answer_is_lost_is_not_an_end() {
        rig.sessions["s1"] = false
        val phone = loses(ControlOp.ResumeSession("s1"))
        rig.sessions["s1"] = true
        ping()
        phone.until("asked") { lists() == 3 }
        phone.aWhile()
        assertFalse(phone.hasEnded)
        rig.sessions["s1"] = false
        ping()
        phone.until("ended") { phone.hasEnded }
    }

    @Test
    fun service_a_lost_start_that_never_was_ends_too() {
        val phone = loses(ControlOp.StartSession("shop-api"))
        rig.now += ActiveSessions.LONGEST_START
        phone.until("ended") { phone.hasEnded }
        assertTrue(rig.active.values.isEmpty())
    }

    @Test
    fun service_a_chat_that_cannot_connect_says_nothing_about_its_session() {
        rig.sessions["s1"] = true
        rig.history.started()
        val phone = connected()
        phone.openChat("s1")
        phone.until("active") { phone.isInForeground }
        phone.closeScreen()
        ping()
        phone.aWhile()
        assertEquals(0, lists())

        rig.isChatShut = true
        rig.daemon.breakAll()
        phone.until("the list is asked for") { lists() > 0 }
        phone.aWhile()
        assertFalse(phone.hasEnded)
        rig.sessions["s1"] = false
        ping()
        phone.until("ended") { phone.hasEnded }
    }

    @Test
    fun service_another_version_does_not_hold_it_for_ever() {
        val phone = active()
        phone.closeScreen()
        rig.proto = PROTO + 1
        rig.daemon.breakAll()
        phone.until("refused") { phone.state == LinkState.WrongVersion }
        assertTrue(phone.isInForeground)
        // Nothing is tried by itself. Opening the app does it.
        rig.proto = PROTO
        phone.aWhile()
        assertEquals(LinkState.WrongVersion, phone.state)
        phone.openScreen()
        phone.until("connected") { phone.state == LinkState.Live }
        for (state in listOf(LinkState.Live, LinkState.Connecting, LinkState.NotPaired)) {
            assertFalse(needsNewTry(state))
        }

        // No news comes in this state, so the time has to end by itself.
        val bench = Bench()
        bench.startAndClose("s1")
        bench.life.onState(LinkState.Live)
        bench.life.onState(LinkState.WrongVersion)
        assertEquals(listOf(ServiceLife.LONGEST_SILENCE), bench.waits)
        bench.timePasses()
        assertTrue(bench.hasEnded)
        assertEquals(1, bench.givenUp)
        assertTrue(bench.sessions.isActive)

        // With a screen it doesn't end, and the time goes on when the screen closes.
        val watched = Bench()
        watched.startAndClose("s1")
        watched.life.screenOpened()
        watched.life.onState(LinkState.WrongVersion)
        watched.now += Duration.ofHours(2)
        watched.life.screenClosed()
        assertEquals(listOf(Duration.ofHours(10)), watched.waits)
        // A new try ends the wait.
        watched.life.connecting()
        watched.timePasses()
        assertFalse(watched.hasEnded)
    }

    @Test
    fun service_gives_up_after_half_a_day_and_says_so() {
        val bench = Bench()
        bench.startAndClose("s1")
        bench.life.onState(LinkState.Live)
        val waiting = LinkState.Reconnecting(LinkProblem.Unreachable, Duration.ofSeconds(60))
        fun away(hours: Int) = repeat(hours * 60) {
            bench.now += Duration.ofMinutes(1)
            bench.life.onState(waiting)
        }
        away(11)
        // Without a network, or with a new one, it is not the Mac that is silent.
        bench.life.onState(LinkState.Offline(OfflineReason.NoNetwork))
        bench.now += Duration.ofHours(20)
        bench.life.onState(LinkState.Reconnecting(null, null))
        away(11)
        assertFalse(bench.hasEnded)
        assertEquals(0, bench.givenUp)
        away(2)
        assertTrue(bench.hasEnded)
        assertEquals(1, bench.givenUp)
        assertFalse(bench.life.isStaying)
        // It is no end of the session: the next screen takes it up again.
        assertTrue(bench.sessions.isActive)
        bench.life.screenOpened()
        bench.life.connecting()
        bench.life.decide()
        assertTrue(bench.life.isStaying)
    }

    @Test
    fun service_a_restart_by_android_asks_the_mac_first() {
        active().kill()
        val before = lists()

        // The Mac can't be reached: that is no answer.
        rig.isAway = true
        val lost = rig.Phone()
        lost.restartedByAndroid()
        lost.until("it tries") { lost.state is LinkState.Reconnecting }
        assertTrue(lost.isInForeground)
        lost.kill()
        rig.isAway = false

        val second = rig.Phone()
        second.restartedByAndroid()
        assertTrue(second.isInForeground)
        second.until("asked") { lists() == before + 1 }
        second.aWhile()
        assertFalse(second.hasEnded)
        second.kill()

        rig.sessions["s1"] = false
        val third = rig.Phone()
        third.restartedByAndroid()
        third.until("ended") { third.hasEnded }
        assertEquals(before + 2, lists())
        third.kill()

        // Nothing was active, so not even the Mac is asked.
        val knocks = rig.daemon.knocks.get()
        val fourth = rig.Phone()
        fourth.restartedByAndroid()
        assertTrue(fourth.hasEnded)
        assertFalse(fourth.isInForeground)
        fourth.aWhile()
        assertEquals(knocks, rig.daemon.knocks.get())

        // As soon as there is a connection, and not only with the first ping.
        val bench = Bench()
        bench.startAndClose("s1")
        bench.running.clear()
        assertFalse(bench.hasEnded)
        bench.life.onState(LinkState.Live)
        assertEquals(1, bench.asked)
        assertTrue(bench.hasEnded)
    }

    @Test
    fun service_a_push_without_a_session_does_not_keep_it() {
        rig.sessions["of somebody else"] = true
        val phone = rig.Phone()
        phone.push()
        assertTrue(phone.isInForeground)
        phone.until("connected") { phone.state == LinkState.Live }
        phone.until("ended") { phone.hasEnded }
        assertFalse(phone.isInForeground)
        assertTrue(phone.waits.single() < Duration.ofMinutes(1))
        phone.kill()

        // With one, the push changes nothing about how long it stays.
        rig.sessions.clear()
        active().kill()
        val other = rig.Phone()
        other.push()
        other.until("asked") { lists() == 1 }
        Thread.sleep(ServiceLife.LOOK.toMillis() / 10 + 300)
        assertTrue(other.isInForeground)
        assertFalse(other.hasEnded)
    }

    @Test
    fun service_asks_for_each_permission_once_and_says_why() {
        val stored = FakePreferences()
        val allowed = mutableSetOf<Question>()
        val questions = Questions(stored, allowed::contains)
        // Never at the start of the app.
        assertNull(questions.current)
        assertNull(questions.refused)

        questions.begin()
        assertEquals(Question.Notifications, questions.current)
        assertEquals(Question.Notifications, questions.goOn())
        // Android's dialog is in front: the next one waits, also if another session starts.
        assertNull(questions.current)
        questions.begin()
        assertNull(questions.current)
        allowed += Question.Notifications
        questions.answered()
        assertEquals(Question.Battery, questions.current)
        questions.refuse()
        assertNull(questions.current)

        // Never again, also after a restart and when what was allowed is taken back.
        allowed.clear()
        for (each in listOf(questions, Questions(stored, allowed::contains))) {
            each.begin()
            assertNull(each.current)
            assertNull(each.goOn())
        }
        // What is allowed already is not asked for.
        val other = Questions(FakePreferences()) { it == Question.Notifications }
        other.begin()
        assertEquals(Question.Battery, other.current)

        val texts = File("src/main/res/values/strings_home.xml").readText()
        fun text(name: String) =
            assertNotNull(Regex("""name="$name">([^<]+)<""").find(texts), name).groupValues[1]
        assertEquals(R.string.ask_notifications_why, Question.Notifications.why)
        assertEquals(R.string.ask_battery_why, Question.Battery.why)
        assertTrue("when Jack is done or hit a problem and, with a Jack that has --bridge-fd," in text("ask_notifications_why"))
        assertTrue("cuts the connection while the phone sleeps" in text("ask_battery_why"))
    }

    @Test
    fun service_a_refusal_is_said_and_nothing_else_stops() {
        val phone = active()
        val stored = FakePreferences()
        val allowed = mutableSetOf<Question>()
        val questions = Questions(stored, allowed::contains)
        questions.begin()
        questions.refuse()
        assertEquals(R.string.home_no_notifications, questions.refused)
        // A no in Android's own dialog counts as much.
        assertEquals(Question.Battery, questions.goOn())
        questions.answered()
        assertEquals(R.string.home_no_both, questions.refused)
        assertEquals(R.string.home_no_both, Questions(stored, allowed::contains).refused)

        // The session goes on all the same, with and without a screen.
        phone.request(ControlOp.StartSession("notes-sync"))
        phone.until("both") { rig.active.values["sessions"] == setOf("s1", "s2") }
        phone.closeScreen()
        phone.until("asked") { lists() == 1 }
        phone.aWhile()
        assertTrue(phone.isInForeground)
        assertEquals(LinkState.Live, phone.state)

        // Given later, in Android's settings.
        allowed += Question.Notifications
        questions.look()
        assertEquals(R.string.home_no_battery, questions.refused)
        allowed += Question.Battery
        questions.look()
        assertNull(questions.refused)
    }

    /** The first session begins before the question, so the notification is there too early. */
    @Test
    fun service_a_yes_to_notifications_brings_the_permanent_one() {
        val phone = connected()
        phone.isNotificationAllowed = false
        phone.resumeScreen()
        phone.request(ControlOp.StartSession("shop-api"))
        phone.until("active") { phone.isInForeground }
        assertFalse(phone.isNotificationShown)

        // Android's dialog, with a yes.
        phone.isNotificationAllowed = true
        phone.resumeScreen()
        assertTrue(phone.isNotificationShown)

        // Without a session there is none, whatever comes to the front.
        phone.until("s1 is stored") { rig.active.values["sessions"] == setOf("s1") }
        phone.request(ControlOp.StopSession("s1"))
        phone.until("over") { !phone.isInForeground }
        phone.resumeScreen()
        assertFalse(phone.isNotificationShown)
    }

    @Test
    fun service_the_ping_interval_is_at_one_place() {
        val usual = DaemonClient.DEFAULT_PING_INTERVAL
        val lan = InetAddress.getByAddress(byteArrayOf(192.toByte(), 168.toByte(), 7, 10))
        val key = Fingerprint.ofKey(ByteArray(3))
        val stored = FakePreferences()
        SavedConnection.save(stored, SavedConnection(key, AddressBook(listOf(lan)), 47600))
        // A phone that is paired already gets a new interval with the next version.
        assertFalse(stored.values.keys.any { "ping" in it }, "${stored.values}")
        assertEquals(usual, SavedConnection.load(stored)?.pingInterval)

        val identity = HeldCertificate.Builder().build().toIdentity()
        val client = DaemonClient(identity).httpClient(key, ProvenKey(key))
        assertEquals(usual.toMillis(), client.pingIntervalMillis.toLong())

        val places = File("src/main/kotlin").walk().filter { it.isFile }
            .flatMap { file -> file.readLines().map { file.name to it } }
            .filter { (_, line) -> Regex("""\b${usual.seconds}(L|_000L?)?\b""").containsMatchIn(line) }
            .map { it.first }.toList()
        assertEquals(listOf("DaemonClient.kt"), places)
    }

    @Test
    fun `a test can hold the connection without a session`() {
        val bench = Bench()
        bench.isHeld = true
        bench.life.screenOpened()
        assertTrue(bench.life.isStaying)
        bench.life.screenClosed()
        bench.life.onState(LinkState.Live)
        bench.life.onPing()
        assertFalse(bench.hasEnded)
        assertEquals(0, bench.asked)
        bench.isHeld = false
        bench.life.decide()
        assertTrue(bench.hasEnded)
    }

    @Test
    fun `a service that Android keeps out of the foreground ends without a screen`() {
        val bench = Bench()
        bench.mayStay = false
        bench.startAndClose("s1")
        assertTrue(bench.hasEnded)
        // It stays stored for the next screen.
        assertTrue(bench.sessions.isActive)
    }

    /** The same rules with nothing real below them, for long times. */
    private class Bench : ServiceLife.Host {
        var now: Duration = Duration.ofHours(1)
        val running = mutableSetOf<String>()
        var asked = 0
        var givenUp = 0
        var hasEnded = false
        var mayStay = true
        val waits = mutableListOf<Duration>()
        private var last: () -> Unit = {}
        val sessions = ActiveSessions(FakePreferences()) { now }
        val life = ServiceLife(sessions, this) { now }
        override var isHeld = false
        override val heard: String? = null

        init {
            sessions.belongTo(Fingerprint.ofKey(ByteArray(3)))
            life.pingInterval = DaemonClient.DEFAULT_PING_INTERVAL
        }

        fun startAndClose(id: String) {
            life.screenOpened()
            running += id
            sessions.asked(ControlOp.StartSession("shop-api"))(
                Answer.Result(ControlResult.Started(info(id, true))),
            )
            life.decide()
            life.screenClosed()
        }

        override fun stay() = mayStay
        override fun showAgain() = Unit
        override fun leave() = Unit
        override fun end() {
            hasEnded = true
        }

        override fun ask() {
            asked++
            sessions.asked(ControlOp.ListSessions)(
                Answer.Result(ControlResult.Sessions(running.map { info(it, true) })),
            )
            life.decide()
        }

        override fun sayGivenUp() {
            givenUp++
        }

        override fun after(delay: Duration, task: () -> Unit): Scheduler.Timer {
            waits += delay
            last = task
            return Scheduler.Timer { last = {} }
        }

        /** The latest wait is over. */
        fun timePasses() {
            now += waits.last()
            last()
        }
    }
}

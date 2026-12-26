package dev.jackpilot.core.session

import dev.jackpilot.core.PROTO
import dev.jackpilot.core.wire.AgentFrame
import dev.jackpilot.core.wire.ClientFrame
import dev.jackpilot.core.wire.Decision
import dev.jackpilot.core.wire.ErrorCode
import dev.jackpilot.core.wire.Incoming
import java.time.Duration
import kotlin.random.Random
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class SessionClientTest {
    /** Where a connection can be cut. */
    private enum class Moment { BeforeReady, InReplay, PromptUnanswered, Quiet }

    @Test
    fun session_100_random_cuts_end_with_the_full_list() {
        val seed = System.getenv("JACK_PILOT_CUTS_SEED")?.toLong() ?: Random.nextLong()
        try {
            randomCuts(Random(seed))
        } catch (e: Throwable) {
            throw AssertionError("to repeat this: JACK_PILOT_CUTS_SEED=$seed: ${e.message}", e)
        }
    }

    private fun randomCuts(random: Random) {
        val setup = Setup(automatic = false)
        val (network, daemon, screen) = Triple(setup.network, setup.daemon, setup.screen)
        val given = mutableListOf<String>()
        var replayEnd = 0L

        fun hasSocket() = network.of("/session/s1").any { !it.isOver }
        fun isLive() = hasSocket() && screen.states.lastOrNull() == LinkState.Live

        /** One thing happens, anywhere. Time passes only when nothing else can happen. */
        fun step() {
            val steps = network.steps().toMutableList()
            if (setup.scheduler.hasPosted) steps += setup.scheduler::runOne
            when {
                steps.isNotEmpty() -> steps.random(random)()
                setup.scheduler.nextIn != null -> setup.scheduler.timePasses()
            }
        }

        fun stepUntil(what: String, isSo: () -> Boolean) {
            repeat(10_000) { if (isSo()) return else step() }
            error("never came to this: $what")
        }

        fun isAt(moment: Moment) = when (moment) {
            Moment.BeforeReady -> hasSocket() && !isLive()
            Moment.InReplay -> isLive() && setup.session.lastSeq < replayEnd
            Moment.PromptUnanswered -> isLive() && screen.waiting.isNotEmpty()
            Moment.Quiet -> isLive() && screen.waiting.isEmpty()
        }

        setup.mac.start()
        val cuts = Moment.entries.associateWith { 0 }.toMutableMap()
        for (moment in List(100) { Moment.entries[it % 4] }.shuffled(random)) {
            // Nobody listens now, so this is for the replay.
            repeat(random.nextInt(4) + if (moment == Moment.InReplay) 5 else 0) { daemon.write("$it") }
            replayEnd = daemon.newest
            if (moment == Moment.PromptUnanswered) {
                stepUntil("live") { isLive() }
                repeat(random.nextInt(1, 4)) {
                    given += "prompt ${given.size}"
                    setup.session.prompt(given.last())
                }
            }
            stepUntil("$moment") { isAt(moment) }
            // Somewhere in this moment, and not always at its beginning.
            for (i in 0 until random.nextInt(12)) if (isAt(moment)) step()
            if (isAt(moment)) cuts[moment] = cuts.getValue(moment) + 1
            // Either the connection breaks, or the phone leaves it while messages still come in.
            if (random.nextBoolean()) network.breakAll() else setup.mac.networkChanged()
        }
        assertTrue(cuts.values.all { it >= 5 }, "the cuts were not spread: $cuts")

        network.isAutomatic = true
        network.settle()
        repeat(100) { if (!isLive() || screen.waiting.isNotEmpty()) setup.timePasses() }
        val expected = daemon.log.map { it as AgentFrame.Frame }
        assertEquals((1..daemon.newest).toList(), screen.history.map { it.seq })
        assertEquals<List<HistoryItem>>(expected.map { HistoryItem.Message(it.seq, it) }, screen.history)
        assertEquals(given, daemon.delivered.map { it.text })
        assertTrue(daemon.says.size > given.size, "no prompt had to be sent again")
    }

    @Test
    fun `a prompt from an earlier opening keeps its id, and two taps are one`() {
        val setup = Setup()
        setup.start()
        setup.network.isAutomatic = false
        val old = Prompt("earlier", "fix the login")
        setup.session.prompt(old)
        setup.session.prompt(old)
        assertEquals(listOf(old), setup.screen.waiting)
        setup.network.isAutomatic = true
        setup.network.settle()
        assertEquals(listOf(old), setup.daemon.delivered)
        assertEquals(1, setup.daemon.says.size)
    }

    @Test
    fun session_a_prompt_is_delivered_exactly_once() {
        for (macGotIt in listOf(false, true)) {
            val setup = Setup()
            setup.start()
            setup.network.isAutomatic = false
            val id = assertNotNull(setup.session.prompt("fix the login"))
            assertEquals(listOf(Prompt(id, "fix the login")), setup.screen.waiting)
            if (macGotIt) {
                val macReads = setup.network.steps().single()
                macReads()
                assertEquals(1, setup.daemon.delivered.size)
            }
            assertEquals(emptyList(), setup.screen.answers)
            setup.network.breakAll()
            setup.network.settle()
            // Nothing is lost while there is no connection, also not a new one.
            val second = assertNotNull(setup.session.prompt("and the logout"))
            assertEquals(2, setup.screen.waiting.size)

            setup.network.isAutomatic = true
            setup.timePasses()
            setup.timePasses()
            assertEquals(
                listOf(Prompt(id, "fix the login"), Prompt(second, "and the logout")),
                setup.daemon.delivered,
            )
            assertEquals(if (macGotIt) 3 else 2, setup.daemon.says.size)
            assertEquals(emptyList(), setup.screen.waiting)
            assertEquals<List<Pair<String, PromptAnswer>>>(
                listOf(id to PromptAnswer.Accepted, second to PromptAnswer.Accepted),
                setup.screen.answers,
            )
            setup.reconnect()
            assertEquals(2, setup.daemon.delivered.size)
        }
    }

    @Test
    fun session_lost_history_is_a_visible_gap() {
        val setup = Setup()
        repeat(3) { setup.daemon.write("old $it") }
        setup.start()
        setup.network.breakAll()
        repeat(7) { setup.daemon.write("new $it") }
        setup.daemon.forgetsBefore(8)
        setup.reconnect()
        assertEquals((1L..3).toList() + 7L + (8L..10), setup.screen.history.map { it.seq })
        assertEquals(HistoryItem.Gap(4, 7), setup.screen.history[3])

        // The hole is part of the stored history, so it is not reported twice.
        setup.reconnect()
        assertEquals(7, setup.screen.history.size)

        // Also for a phone that has nothing yet.
        val fresh = SessionRecorder()
        setup.mac.follow("s1", SavedSession(), fresh)
        setup.network.settle()
        assertEquals(HistoryItem.Gap(1, 7), fresh.history.first())
        assertEquals((7L..10).toList(), fresh.history.map { it.seq })
    }

    @Test
    fun session_open_requests_are_right_after_a_reconnect() {
        val setup = Setup()
        setup.start()
        setup.daemon.asks("r1")
        val second = setup.daemon.asks("r2")
        setup.network.settle()
        assertEquals(listOf("r1", "r2"), setup.screen.openIds)
        assertTrue(setup.screen.requests.answerable)

        setup.network.breakAll()
        setup.network.settle()
        assertFalse(setup.screen.requests.answerable)
        assertFalse(setup.session.answer(second, Decision.Allow), "answered without a connection")
        // Resolved elsewhere, and so long ago that nobody can tell the phone any more.
        setup.daemon.resolves("r1")
        val third = setup.daemon.asks("r3")
        setup.daemon.forgetsBefore(4)
        setup.daemon.asks("r4")
        setup.daemon.resolves("r4")
        setup.network.isAutomatic = false
        // Both connections wait.
        repeat(2) { setup.scheduler.timePasses() }
        for (i in 0 until 100) {
            setup.network.settle()
            if (setup.screen.states.last() == LinkState.Live) break
            assertFalse(setup.session.answer(second, Decision.Allow), "answered before ready")
            setup.network.steps().first()()
        }
        // From `ready` alone, before the replay.
        assertEquals(listOf("r2", "r3"), setup.screen.openIds)
        setup.network.isAutomatic = true
        setup.network.settle()
        assertEquals(listOf("r2", "r3"), setup.screen.openIds)

        // One that is open for longer than its advice stays open.
        assertTrue(third.timeoutMs < Duration.ofDays(1).toMillis())
        assertTrue(setup.session.answer(third, Decision.Allow))
        assertFalse(setup.session.answer(third, Decision.Deny), "answered twice")
        setup.network.settle()
        assertEquals(listOf("r2"), setup.screen.openIds)
        assertEquals(listOf<Pair<String?, ReplyResult>>("r3" to ReplyResult.Accepted), setup.screen.replies)
    }

    @Test
    fun session_a_replayed_request_that_is_not_pending_is_closed() {
        val setup = Setup()
        setup.daemon.asks("r1")
        setup.daemon.pending.clear()
        setup.start()
        assertEquals(1, setup.screen.history.size)
        assertEquals(emptyList(), setup.screen.openIds)
    }

    @Test
    fun session_an_answer_is_never_sent_again_by_itself() {
        val setup = Setup()
        setup.start()
        val request = setup.daemon.asks("r1")
        setup.network.settle()
        setup.network.isAutomatic = false
        assertTrue(setup.session.answer(request, Decision.Allow))
        assertTrue(setup.session.interrupt())
        setup.network.breakAll()
        setup.network.isAutomatic = true
        setup.network.settle()
        assertEquals<List<Pair<String?, ReplyResult>>>(
            listOf("r1" to ReplyResult.Unclear, null to ReplyResult.Unclear),
            setup.screen.replies,
        )
        assertFalse(setup.session.interrupt())
        setup.timePasses()
        setup.timePasses()
        assertEquals(listOf("r1"), setup.screen.openIds)
        assertTrue(setup.screen.requests.answerable)
        assertEquals(1, setup.socket.sent.size)
    }

    @Test
    fun session_an_unclear_answer_can_be_given_again() {
        val setup = Setup()
        setup.start()
        val request = setup.daemon.asks("r1")
        setup.network.settle()
        setup.network.isAutomatic = false
        assertTrue(setup.session.answer(request, Decision.Allow))
        setup.network.breakAll()
        setup.network.isAutomatic = true
        setup.network.settle()
        repeat(2) { setup.timePasses() }
        assertEquals(listOf("r1"), setup.screen.openIds)

        assertTrue(setup.session.answer(request, Decision.Deny), "the lost answer is in the way")
        setup.network.settle()
        assertEquals<List<Pair<String?, ReplyResult>>>(
            listOf("r1" to ReplyResult.Unclear, "r1" to ReplyResult.Accepted),
            setup.screen.replies,
        )
        assertEquals(emptyList(), setup.screen.openIds)
    }

    @Test
    fun session_a_ready_for_another_session_is_refused() {
        val setup = Setup()
        setup.daemon.write("hello")
        setup.start()
        setup.network.sessions["s1"] = FakeSession("s2").apply { repeat(3) { write("not ours $it") } }
        setup.network.breakAll()
        setup.network.settle()
        repeat(2) { setup.timePasses() }
        val state = setup.screen.states.last() as LinkState.Reconnecting
        assertEquals(LinkProblem.BadMessage, state.problem)
        assertEquals(1, setup.screen.history.size)
        assertEquals(1, setup.session.lastSeq)
    }

    @Test
    fun session_a_late_answer_is_already_answered() {
        val setup = Setup()
        setup.start()
        val request = setup.daemon.asks("r1")
        setup.network.settle()
        setup.daemon.pending.clear()
        assertTrue(setup.session.answer(request, Decision.Allow))
        setup.network.settle()
        assertEquals("r1" to ReplyResult.AlreadyAnswered, setup.screen.replies.single())
        assertEquals(emptyList(), setup.screen.openIds)
    }

    @Test
    fun session_repeats_are_dropped_and_a_jump_is_never_shown() {
        val setup = Setup()
        repeat(3) { setup.daemon.write("$it") }
        setup.start()
        setup.macSends(setup.daemon.log[1].encode())
        assertEquals(listOf<Long>(1, 2, 3), setup.screen.history.map { it.seq })

        val jump = AgentFrame.Frame(5, 1, null, setup.daemon.log[0].toJson())
        setup.macSends(jump.encode())
        assertEquals(listOf<Long>(1, 2, 3), setup.screen.history.map { it.seq })
        val wait = Duration.ofSeconds(1)
        assertEquals(LinkState.Reconnecting(LinkProblem.BadMessage, wait), setup.screen.states.last())
        repeat(2) { setup.daemon.write("later $it") }
        setup.timePasses()
        assertEquals((1L..5).toList(), setup.screen.history.map { it.seq })
        val hello = ClientFrame.decode(setup.socket.sent.first())
        assertEquals(Incoming.Known(ClientFrame.Hello(PROTO, "phone", 3)), hello)
    }

    @Test
    fun session_a_mac_that_always_sends_nonsense_is_tried_less_and_less() {
        val setup = Setup()
        setup.start()
        val waits = List(4) {
            setup.macSends("nonsense")
            val state = setup.screen.states.last() as LinkState.Reconnecting
            setup.timePasses()
            state.retryIn?.seconds
        }
        assertEquals(listOf<Long?>(1, 2, 4, 8), waits)
        // Something good came, so the next loss is an ordinary one.
        setup.daemon.write("hello")
        setup.network.settle()
        setup.network.breakAll()
        setup.network.settle()
        val lost = LinkState.Reconnecting(LinkProblem.Lost, Duration.ofSeconds(1))
        assertEquals(lost, setup.screen.states.last())
    }

    @Test
    fun session_unknown_and_unreadable_messages_count_by_their_number() {
        val setup = Setup()
        setup.start()
        setup.macSends("""{"type":"weather","seq":1}""")
        setup.macSends("""{"type":"weather"}""")
        setup.macSends("""{"type":"permission_request","request_id":"r1","seq":2}""")
        assertEquals(listOf(HistoryItem.Unknown(1), HistoryItem.Unreadable(2)), setup.screen.history)
        assertEquals(LinkState.Live, setup.screen.states.last())
        assertEquals(2, setup.session.lastSeq)
    }

    @Test
    fun session_a_history_that_went_back_is_reported() {
        val setup = Setup(SavedSession(lastSeq = 9))
        repeat(4) { setup.daemon.write("$it") }
        setup.start()
        assertEquals(listOf<HistoryItem>(HistoryItem.WentBack(9, 4)), setup.screen.history)
        setup.daemon.write("new")
        setup.network.settle()
        assertEquals(5, setup.screen.history.last().seq)
    }

    @Test
    fun session_busy_is_tried_again_and_keeps_the_order() {
        val setup = Setup()
        setup.start()
        setup.daemon.refusals += listOf(ErrorCode.BUSY, ErrorCode.BUSY)
        val first = assertNotNull(setup.session.prompt("one"))
        setup.session.prompt("two")
        setup.network.settle()
        assertEquals(emptyList(), setup.daemon.delivered)
        setup.timePasses()
        setup.timePasses()
        assertEquals(listOf("one", "two"), setup.daemon.delivered.map { it.text })
        assertEquals(
            listOf(1L, 2L).map { first to PromptAnswer.Busy(Duration.ofSeconds(it)) },
            setup.screen.answers.take(2),
        )
    }

    @Test
    fun session_a_prompt_waits_for_a_resume() {
        val setup = Setup()
        setup.start()
        setup.daemon.refusals += ErrorCode.NOT_RUNNING
        val id = assertNotNull(setup.session.prompt("one"))
        setup.network.settle()
        assertEquals(listOf<Pair<String, PromptAnswer>>(id to PromptAnswer.NeedsResume), setup.screen.answers)
        assertEquals(listOf(Prompt(id, "one")), setup.screen.waiting)
        assertNull(setup.scheduler.nextIn)
        setup.daemon.write("", type = "pilot_session_started")
        setup.network.settle()
        assertEquals(listOf(Prompt(id, "one")), setup.daemon.delivered)
    }

    @Test
    fun session_a_refused_prompt_is_not_sent_again() {
        val setup = Setup()
        setup.start()
        setup.daemon.refusals += "something_new"
        val id = assertNotNull(setup.session.prompt(" "))
        setup.session.prompt("two")
        setup.network.settle()
        assertEquals(id to PromptAnswer.Refused("something_new", "no"), setup.screen.answers.first())
        assertEquals(listOf("two"), setup.daemon.delivered.map { it.text })
        assertEquals(emptyList(), setup.screen.waiting)
    }

    @Test
    fun session_a_prompt_can_be_withdrawn_unless_its_answer_is_awaited() {
        val setup = Setup()
        setup.start()
        setup.daemon.refusals += ErrorCode.BUSY
        val first = assertNotNull(setup.session.prompt("one"))
        assertFalse(setup.session.withdraw(first))
        setup.session.prompt("two")
        setup.network.settle()
        assertTrue(setup.session.withdraw(first))
        assertFalse(setup.session.withdraw(first))
        setup.network.settle()
        assertEquals(listOf("two"), setup.daemon.delivered.map { it.text })
    }

    @Test
    fun session_a_prompt_over_the_limit_is_not_taken() {
        val setup = Setup()
        setup.start()
        // Under the limit in characters, and over it in bytes.
        assertNull(setup.session.prompt("ü".repeat(600_000)))
        assertEquals(emptyList(), setup.screen.waiting)
        assertEquals(1, setup.socket.sent.size)
    }

    @Test
    fun session_goes_on_after_the_process_ended() {
        val saved = SavedSession(lastSeq = 2, prompts = listOf(Prompt("old-id", "from yesterday")))
        val setup = Setup(saved)
        repeat(3) { setup.daemon.write("$it") }
        setup.start()
        assertEquals(3, setup.screen.history.first().seq)
        assertEquals(listOf(Prompt("old-id", "from yesterday")), setup.daemon.delivered)
    }

    @Test
    fun session_that_does_not_exist_is_not_tried_again() {
        val setup = Setup()
        setup.network.sessions.clear()
        setup.start()
        assertEquals(LinkState.Offline(OfflineReason.NoSuchSession), setup.screen.states.last())
        assertEquals(LinkState.Live, setup.app.states.last())
        assertNull(setup.scheduler.nextIn)
        assertNull(setup.mac.follow("no/session", SavedSession(), setup.screen))
    }

    @Test
    fun session_the_app_may_call_back_from_the_listener() {
        val setup = Setup()
        val seen = mutableListOf<Long>()
        val stops = object : SessionClient.Listener by SessionRecorder() {
            override fun onHistory(item: HistoryItem) {
                seen += item.seq
                if (item.seq == 2L) setup.mac.unfollow("s1")
            }
        }
        setup.mac.follow("s1", SavedSession(), stops)
        setup.start()
        // All three have arrived when the app stops at the second one.
        val transport = setup.socket.listener
        repeat(3) { setup.daemon.write("$it") }
        setup.daemon.log.forEach { transport.onMessage(it.encode()) }
        setup.network.settle()
        assertEquals(listOf<Long>(1, 2), seen)
        assertNull(setup.scheduler.nextIn)
        assertEquals(listOf("/control"), setup.network.live.map { it.path })
    }
}

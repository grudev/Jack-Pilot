package dev.jackpilot.android.home

import dev.jackpilot.android.R
import dev.jackpilot.android.service.Answer
import dev.jackpilot.android.ui.components.shown
import dev.jackpilot.core.session.LinkProblem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.SessionInfo
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

/** The home screen against a stand-in for `Connection.request`. */
class HomeModelTest {
    private val mac = StandIn()
    private val model = HomeModel(mac::request)

    private val fix = session("s1", "login-fix", startedAt = 2, running = true)
    private val old = session("s2", "old-work", startedAt = 1, running = false)

    @Test
    fun home_shows_only_the_projects_from_the_mac() {
        assertNull(model.projects)
        model.connection(LinkState.Live)
        assertNull(model.projects)

        // A session in a folder that is not on the list adds no project.
        val stray = session("s3", "stray", project = "elsewhere")
        mac.lists(listOf("shop-api", "notes-sync"), listOf(old, fix, stray))
        assertEquals(listOf(Project("shop-api", 1), Project("notes-sync", 0)), model.projects)
        assertEquals(listOf("login-fix", "stray", "old-work"), model.sessions?.map { it.name })

        // The old lists stay without a connection, and nothing is asked.
        model.connection(LinkState.Reconnecting(LinkProblem.Lost, null))
        model.refresh()
        assertEquals(2, model.projects?.size)
        model.openStart("shop-api")
        assertNull(model.sheet)
        assertEquals(emptyList(), mac.open)

        // An older answer that comes late does not replace a newer one.
        model.connection(LinkState.Live)
        model.refresh()
        val (first, _, second, _) = mac.take(4)
        second.answer(ControlResult.Projects(emptyList()))
        first.answer(ControlResult.Projects(listOf("shop-api")))
        assertEquals(emptyList(), model.projects)

        // Nothing is left of a Mac that is gone, also when its answer comes late.
        model.refresh()
        val late = mac.take(2)
        model.forget()
        late[0].answer(ControlResult.Projects(listOf("shop-api")))
        assertNull(model.projects)
        assertNull(model.sessions)
    }

    @Test
    fun home_starts_names_stops_and_resumes() {
        live(listOf(fix, old))

        model.openStart("shop-api")
        model.start()
        assertEquals(ControlOp.StartSession("shop-api", null), mac.one().op)
        mac.take(1)[0].answer(ControlResult.Started(fix))
        assertNull(model.sheet)
        mac.lists(listOf("shop-api"), listOf(fix, old))

        model.openStart("shop-api")
        model.typeStartName("  tidy-up ")
        model.start()
        assertEquals(ControlOp.StartSession("shop-api", "tidy-up"), mac.one().op)
        mac.take(1)[0].answer(ControlResult.Started(fix))
        mac.lists(listOf("shop-api"), listOf(fix, old))

        model.openRename(fix)
        assertEquals("login-fix", model.newName)
        model.typeNewName("login-fix-2")
        model.rename()
        assertEquals(ControlOp.RenameSession("s1", "login-fix-2"), mac.one().op)
        assertEquals(mapOf("s1" to SessionAction.Rename), model.actions)
        mac.take(1)[0].answer(ControlResult.Renamed(fix))
        assertNull(model.sheet)
        mac.lists(listOf("shop-api"), listOf(fix, old))

        // Only a stopped one is resumed, and only once while it goes on.
        model.resume(fix)
        model.resume(old)
        model.resume(old)
        assertEquals(ControlOp.ResumeSession("s2"), mac.one().op)
        assertEquals(mapOf("s2" to SessionAction.Resume), model.actions)
        mac.take(1)[0].answer(ControlResult.Resumed(old))
        assertEquals(emptyMap(), model.actions)
        assertNull(model.notice)
        mac.lists(listOf("shop-api"), listOf(fix, old))

        model.askStop(fix)
        model.stop()
        assertEquals(ControlOp.StopSession("s1"), mac.one().op)
        mac.take(1)[0].answer(ControlResult.Stopped)
        assertNull(model.notice)
        mac.lists(listOf("shop-api"), listOf(old))
        assertEquals(listOf("old-work"), model.sessions?.map { it.name })
    }

    @Test
    fun home_refuses_a_33_character_name_and_shows_the_macs_text_for_a_duplicate() {
        live(listOf(fix))
        val long = "x".repeat(33)
        model.openStart("shop-api")
        model.typeStartName(long)
        model.start()
        assertEquals(Notice.Ours(R.string.home_name_long), model.startProblem)
        model.openRename(fix)
        model.typeNewName(long)
        model.rename()
        assertEquals(Notice.Ours(R.string.home_name_long), model.renameProblem)
        model.typeNewName("   ")
        model.rename()
        assertEquals(Notice.Ours(R.string.home_name_empty), model.renameProblem)
        assertEquals(emptyList(), mac.open)

        val taken = ControlResult.Error("name_taken", "the name is taken")
        model.openStart("shop-api")
        model.typeStartName("login-fix")
        model.start()
        mac.take(1)[0].answer(taken)
        assertEquals(Notice.FromMac("the name is taken"), model.startProblem)
        assertEquals("login-fix", model.startName)
        assertEquals(HomeSheet.Start("shop-api"), model.sheet)
        mac.lists(listOf("shop-api"), listOf(fix))

        model.openRename(fix)
        model.typeNewName("old-work")
        model.rename()
        // The Mac's own words, without signs that can't be seen, and not all of a long text.
        mac.take(1)[0].answer(ControlResult.Error("x", "taken\u202e" + "!".repeat(500)))
        val text = (model.renameProblem as Notice.FromMac).text
        assertEquals("taken\\u{202e}" + "!".repeat(194) + "…", text)
        assertEquals("old-work", model.newName)
    }

    @Test
    fun `a name is checked as the daemon does`() {
        val longest = listOf("ü".repeat(32), "🙂".repeat(32))
        for (good in listOf("login-fix", "x", "Fix the login 2", "修复登录") + longest) {
            assertEquals(CheckedName(good), checkName(good))
        }
        assertEquals(CheckedName("login-fix"), checkName(" \u00a0login-fix "))
        val unseen = listOf("two\nlines", "login-fix\n", "a\tb", "a\u200bb", "a\u202eb", "a\u3164")
        for (bad in unseen) {
            assertEquals(R.string.home_name_unseen, checkName(bad).problem, shown(bad))
        }
        assertEquals(R.string.home_name_long, checkName("🙂".repeat(33)).problem)
        assertEquals(R.string.home_name_dash, checkName(" --resume").problem)
    }

    @Test
    fun home_a_start_is_sent_once_and_shows_that_it_goes_on() {
        live(emptyList())
        model.openStart("shop-api")
        model.typeStartName("login-fix")
        repeat(10) { model.start() }
        assertEquals("shop-api", model.starting)

        // Closed and opened again, also on another project, and the screen made anew.
        model.dismiss()
        model.openStart("notes-sync")
        assertEquals(HomeSheet.Start("shop-api"), model.sheet)
        assertEquals("login-fix", model.startName)
        model.connection(LinkState.Live)
        model.start()
        assertEquals(1, mac.sent.count { it is ControlOp.StartSession })
        assertEquals("shop-api", model.starting)

        mac.take(1)[0].answer(ControlResult.Started(fix))
        assertNull(model.starting)
        assertNull(model.sheet)
    }

    @Test
    fun home_a_lost_connection_during_a_start_says_so() {
        live(emptyList())
        model.openStart("shop-api")
        model.start()
        val start = mac.take(1)[0]

        // As the connection does it: the state first, and then the answer.
        model.connection(LinkState.Reconnecting(LinkProblem.Lost, null))
        start.reply(Answer.Unknown)
        assertEquals(Notice.Ours(R.string.home_start_unknown), model.startProblem)
        assertNull(model.starting)
        assertEquals(emptyList(), mac.open)

        // Nothing is sent again by itself, and the list is asked for.
        model.connection(LinkState.Live)
        assertEquals(listOf(ControlOp.ListProjects, ControlOp.ListSessions), mac.open.map { it.op })
        mac.lists(emptyList(), emptyList())

        // With the sheet closed, the screen says it.
        model.start()
        val again = mac.take(1)[0]
        model.dismiss()
        again.reply(Answer.Unknown)
        assertEquals(Notice.Ours(R.string.home_start_unknown), model.notice)
        assertEquals(listOf(ControlOp.ListProjects, ControlOp.ListSessions), mac.open.map { it.op })
    }

    @Test
    fun home_stopping_asks_first() {
        live(listOf(fix, old))
        model.askStop(old)
        assertNull(model.sheet)

        model.askStop(fix)
        assertEquals(HomeSheet.Stop("s1", "login-fix"), model.sheet)
        assertEquals(emptyList(), mac.open)
        model.dismiss()
        model.stop()
        assertEquals(emptyList(), mac.open)

        model.askStop(fix)
        model.stop()
        model.stop()
        assertEquals(listOf<ControlOp>(ControlOp.StopSession("s1")), mac.open.map { it.op })
    }

    @Test
    fun home_a_notice_goes_when_it_no_longer_applies() {
        live(listOf(old))

        // By hand.
        model.resume(old)
        mac.take(1)[0].answer(ControlResult.Error("x", "too many sessions are open"))
        mac.lists(listOf("shop-api"), listOf(old))
        assertEquals(Notice.FromMac("too many sessions are open"), model.notice)
        model.closeNotice()
        assertNull(model.notice)

        // "No connection" goes when the Mac answers again.
        model.resume(old)
        mac.take(1)[0].reply(Answer.NotSent)
        assertEquals(Notice.Ours(R.string.home_not_sent), model.notice)
        model.connection(LinkState.Reconnecting(LinkProblem.Lost, null))
        mac.take(2).forEach { it.reply(Answer.NotSent) }
        assertEquals(Notice.Ours(R.string.home_not_sent), model.notice)
        model.connection(LinkState.Live)
        mac.lists(listOf("shop-api"), listOf(old))
        assertNull(model.notice)

        // What the Mac refused stays until the list shows that it happened all the same.
        model.resume(old)
        mac.take(1)[0].answer(ControlResult.Error("x", "no"))
        mac.lists(listOf("shop-api"), listOf(old))
        assertEquals(Notice.FromMac("no"), model.notice)
        model.refresh()
        mac.lists(listOf("shop-api"), listOf(old.copy(running = true)))
        assertNull(model.notice)

        model.askStop(fix)
        model.stop()
        mac.take(1)[0].reply(Answer.Unknown)
        mac.lists(listOf("shop-api"), listOf(fix))
        assertEquals(Notice.Ours(R.string.home_unknown), model.notice)
        model.refresh()
        mac.lists(listOf("shop-api"), listOf(fix.copy(running = false)))
        assertNull(model.notice)

        model.openRename(fix)
        model.typeNewName("tidy-up")
        model.rename()
        model.dismiss()
        mac.take(1)[0].reply(Answer.Unknown)
        mac.lists(listOf("shop-api"), listOf(fix))
        assertEquals(Notice.Ours(R.string.home_unknown), model.notice)
        model.refresh()
        mac.lists(listOf("shop-api"), listOf(fix.copy(name = "tidy-up")))
        assertNull(model.notice)

        // A start: the session that was not there before.
        model.openStart("shop-api")
        model.start()
        model.dismiss()
        mac.take(1)[0].reply(Answer.Unknown)
        mac.lists(listOf("shop-api"), listOf(fix))
        assertEquals(Notice.Ours(R.string.home_start_unknown), model.notice)
        // One in another folder is not it.
        val elsewhere = session("s8", "other", project = "notes-sync")
        model.refresh()
        mac.lists(listOf("shop-api"), listOf(fix, elsewhere))
        assertEquals(Notice.Ours(R.string.home_start_unknown), model.notice)
        model.refresh()
        mac.lists(listOf("shop-api"), listOf(fix, elsewhere, session("s9", "jack-7f3a")))
        assertNull(model.notice)

        // A start that the Mac refused did not happen, whatever appears.
        model.openStart("shop-api")
        model.start()
        model.dismiss()
        mac.take(1)[0].answer(ControlResult.Error("x", "too many"))
        mac.lists(listOf("shop-api"), listOf(fix, session("s10", "by-another")))
        assertEquals(Notice.FromMac("too many"), model.notice)
        model.closeNotice()

        // A list that the Mac would not give, until it gives both.
        model.refresh()
        val (projects, sessions) = mac.take(2)
        projects.answer(ControlResult.Error("x", "not now"))
        sessions.answer(ControlResult.Sessions(listOf(fix)))
        assertEquals(Notice.FromMac("not now"), model.notice)
        model.refresh()
        val (again, others) = mac.take(2)
        others.answer(ControlResult.Sessions(listOf(fix)))
        assertEquals(Notice.FromMac("not now"), model.notice)
        again.answer(ControlResult.Projects(listOf("shop-api")))
        assertNull(model.notice)
    }

    private fun live(sessions: List<SessionInfo>) {
        model.connection(LinkState.Live)
        mac.lists(listOf("shop-api"), sessions)
    }

    private fun session(
        id: String,
        name: String,
        project: String = "shop-api",
        startedAt: Long = 1,
        running: Boolean = true,
    ) = SessionInfo(id, name, project, startedAt, running, seq = 0)

    /** Keeps what was asked until the test answers it. */
    private class StandIn {
        class Request(val op: ControlOp, private val onAnswer: (Answer) -> Unit) {
            fun reply(answer: Answer) = onAnswer(answer)

            fun answer(result: ControlResult) = reply(Answer.Result(result))
        }

        val sent = mutableListOf<ControlOp>()
        val open = mutableListOf<Request>()

        fun request(op: ControlOp, onAnswer: (Answer) -> Unit) {
            sent += op
            open += Request(op, onAnswer)
        }

        fun one(): Request = open.single()

        /** The oldest [count] that wait, which then no longer do. */
        fun take(count: Int): List<Request> =
            open.take(count).also { repeat(count) { open.removeAt(0) } }

        /** Answers one round of asking for the lists. */
        fun lists(projects: List<String>, sessions: List<SessionInfo>) {
            val (first, second) = take(2)
            first.answer(ControlResult.Projects(projects))
            second.answer(ControlResult.Sessions(sessions))
        }
    }
}

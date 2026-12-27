package dev.jackpilot.android.service

import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.SessionInfo
import java.time.Duration
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue

/** Which sessions keep the connection, whatever order the answers come in. */
class ActiveSessionsTest {
    private val preferences = FakePreferences()
    private val mac = Fingerprint.ofKey(ByteArray(3))
    private var now = Duration.ofHours(1)
    private val sessions = stored()

    /** As after a restart of the app. */
    private fun stored() = ActiveSessions(preferences) { now }.apply { belongTo(mac) }

    private val ids get() = preferences.values["sessions"] ?: emptySet<String>()

    private fun lists(vararg all: SessionInfo) = Answer.Result(ControlResult.Sessions(all.toList()))
    private fun list(vararg all: SessionInfo) = sessions.asked(ControlOp.ListSessions)(lists(*all))
    private fun resume(id: String) = sessions.asked(ControlOp.ResumeSession(id))(
        Answer.Result(ControlResult.Resumed(info(id, true))),
    )

    @Test
    fun `sessions that this phone never opened don't count`() {
        list(info("s1", true), info("s2", true))
        assertFalse(sessions.isActive)
        sessions.opened("s2")
        assertEquals(setOf("s2"), ids)
        // One that is stopped is only read.
        list(info("s1", false), info("s2", true))
        sessions.opened("s1")
        assertEquals(setOf("s2"), ids)
    }

    @Test
    fun `a start counts from the request on, and not after a failure`() {
        val start = ControlOp.StartSession("shop-api")
        val failures = listOf(
            Answer.NotSent,
            Answer.Result(ControlResult.Error("busy", "no")),
        )
        for (failure in failures) {
            val answered = sessions.asked(start)
            assertTrue(sessions.isActive)
            assertFalse(sessions.hasNew)
            answered(failure)
            assertFalse(sessions.isActive, "$failure")
        }
        for (failure in failures) {
            sessions.asked(ControlOp.ResumeSession("s1"))(failure)
            assertFalse(sessions.isActive, "$failure")
        }
        sessions.asked(start)(Answer.Result(ControlResult.Started(info("s1", true))))
        assertTrue(sessions.isActive)
        assertTrue(sessions.hasNew)
        assertEquals(setOf("s1"), ids)
    }

    @Test
    fun `after a start without an answer a list decides`() {
        list(info("mine", true), info("old", false))
        sessions.asked(ControlOp.StartSession("shop-api"))(Answer.Unknown)
        assertTrue(sessions.isActive)
        assertTrue(sessions.needsList(null))
        // Jack may still be starting, and the Mac has no such session before that.
        val elsewhere = info("s8", true).copy(project = "notes-sync")
        val stopped = info("s7", false)
        now += Duration.ofMinutes(2)
        list(info("mine", true), info("old", true), elsewhere, stopped)
        assertTrue(sessions.isActive)
        assertFalse(sessions.hasNew)

        // Also after a restart of the app.
        val again = stored()
        assertTrue(again.isActive)
        again.asked(ControlOp.ListSessions)(lists(info("mine", true), info("s9", true)))
        assertEquals(setOf("s9"), ids)
        assertTrue(again.hasNew)
        again.asked(ControlOp.ListSessions)(lists(info("mine", true), info("s9", false)))
        assertFalse(again.isActive)

        // What counts is when the list was asked for, not when it came.
        list(info("mine", true))
        assertTrue(sessions.isActive)
        val early = sessions.asked(ControlOp.ListSessions)
        now += ActiveSessions.LONGEST_START
        early(lists(info("mine", true)))
        assertTrue(sessions.isActive)
        list(info("mine", true))
        assertFalse(sessions.isActive)
        assertTrue(preferences.values.isEmpty())
    }

    @Test
    fun `a second start does not hide one whose answer was lost`() {
        list()
        sessions.asked(ControlOp.StartSession("shop-api"))(Answer.Unknown)
        now += Duration.ofSeconds(20)
        sessions.asked(ControlOp.StartSession("shop-api"))(
            Answer.Result(ControlResult.Started(info("s2", true))),
        )
        // The Mac has said itself which start this one belongs to.
        list(info("s2", true))
        assertEquals(setOf("s2"), ids)
        assertTrue(sessions.needsList("s2"))
        list(info("s2", true), info("s1", true))
        assertEquals(setOf("s1", "s2"), ids)
        list(info("s2", false), info("s1", true))
        assertEquals(setOf("s1"), ids)
        list(info("s2", false), info("s1", false))
        assertFalse(sessions.isActive)
        assertTrue(preferences.values.isEmpty())
    }

    @Test
    fun `each session that is found settles one lost start`() {
        list()
        sessions.asked(ControlOp.StartSession("shop-api"))(Answer.Unknown)
        now += Duration.ofSeconds(20)
        sessions.asked(ControlOp.StartSession("shop-api"))(Answer.Unknown)
        list(info("s1", true))
        assertEquals(setOf("s1"), ids)

        // Also after a restart of the app, which still waits for the other one.
        val again = stored()
        again.asked(ControlOp.ListSessions)(lists(info("s1", false)))
        assertTrue(again.isActive)
        again.asked(ControlOp.ListSessions)(lists(info("s1", false), info("s2", true)))
        assertEquals(setOf("s2"), ids)
        again.asked(ControlOp.ListSessions)(lists(info("s1", false), info("s2", false)))
        assertFalse(again.isActive)
    }

    @Test
    fun `two lost starts that one list shows are both settled`() {
        list(info("old", true))
        sessions.asked(ControlOp.StartSession("shop-api"))(Answer.Unknown)
        sessions.asked(ControlOp.StartSession("shop-api"))(Answer.Unknown)
        list(info("old", true), info("s1", true), info("s2", true))
        assertEquals(setOf("s1", "s2"), ids)
        list(info("old", true), info("s1", false), info("s2", false))
        assertFalse(sessions.isActive)
        assertTrue(preferences.values.isEmpty())
    }

    @Test
    fun `after a resume without an answer a list decides`() {
        fun lose() = sessions.asked(ControlOp.ResumeSession("s1"))(Answer.Unknown)
        lose()
        assertEquals(setOf("s1"), ids)
        assertFalse(sessions.hasNew)
        // The Mac still has the end before it, and so has the chat.
        list(info("s1", false))
        sessions.heard("s1", false)
        assertTrue(sessions.isActive)
        // Not even its chat can say that nothing comes.
        assertTrue(sessions.needsList("s1"))
        assertTrue(stored().isActive)

        list(info("s1", true))
        assertTrue(sessions.hasNew)
        assertFalse(sessions.needsList("s1"))
        list(info("s1", false))
        assertFalse(sessions.isActive)

        lose()
        sessions.heard("s1", true)
        sessions.heard("s1", false)
        assertFalse(sessions.isActive)

        // It never ran.
        lose()
        now += ActiveSessions.LONGEST_START
        list(info("s1", false))
        assertFalse(sessions.isActive)
    }

    @Test
    fun `a new name changes nothing`() {
        resume("s1")
        val renamed = info("s1", true).copy(name = "tidy-up")
        sessions.asked(ControlOp.RenameSession("s1", "tidy-up"))(
            Answer.Result(ControlResult.Renamed(renamed)),
        )
        list(renamed)
        assertTrue(sessions.isActive)
    }

    @Test
    fun `one that has ended counts again only when it is opened or resumed here`() {
        resume("s1")
        list(info("s1", false))
        assertFalse(sessions.isActive)
        // Somebody else resumes it.
        list(info("s1", true))
        assertFalse(sessions.isActive)
        sessions.opened("s1")
        assertTrue(sessions.isActive)

        // The open chat hears both.
        sessions.heard("s1", false)
        assertFalse(sessions.isActive)
        sessions.heard("s1", true)
        assertTrue(sessions.isActive)
    }

    @Test
    fun `an answer that is older than what is known ends nothing`() {
        resume("s1")
        val oldList = sessions.asked(ControlOp.ListSessions)
        val oldStop = sessions.asked(ControlOp.StopSession("s1"))
        resume("s1")
        oldList(lists(info("s1", false)))
        oldStop(Answer.Result(ControlResult.Stopped))
        assertTrue(sessions.isActive)

        // Of two lists, the newer one counts, whichever comes first.
        val first = sessions.asked(ControlOp.ListSessions)
        val second = sessions.asked(ControlOp.ListSessions)
        second(lists(info("s1", true)))
        first(lists(info("s1", false)))
        assertTrue(sessions.isActive)

        sessions.asked(ControlOp.StopSession("s1"))(Answer.Result(ControlResult.Stopped))
        assertFalse(sessions.isActive)
    }

    @Test
    fun `no answer ends nothing, and neither does an error`() {
        resume("s1")
        val none = listOf(
            Answer.NotSent,
            Answer.Unknown,
            Answer.Result(ControlResult.Error("busy", "no")),
        )
        for (answer in none) {
            sessions.asked(ControlOp.ListSessions)(answer)
            sessions.asked(ControlOp.StopSession("s1"))(answer)
            assertTrue(sessions.isActive, "$answer")
        }
        assertEquals(setOf("s1"), ids)
    }

    @Test
    fun `what is stored belongs to one Mac`() {
        resume("s1")
        val again = ActiveSessions(preferences) { now }
        assertFalse(again.isActive)
        again.belongTo(mac)
        assertTrue(again.isActive)
        // Nobody has opened it in this run of the app, so nothing is asked of the user.
        assertFalse(again.hasNew)

        again.belongTo(Fingerprint.ofKey(ByteArray(4)))
        assertFalse(again.isActive)
        assertTrue(preferences.values.isEmpty())
    }
}

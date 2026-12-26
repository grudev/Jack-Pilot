package dev.jackpilot.android.chat

import android.content.SharedPreferences
import dev.jackpilot.android.net.OnSay
import dev.jackpilot.android.service.FakePreferences
import dev.jackpilot.android.service.SavedConnection
import dev.jackpilot.core.chat.ChatRow
import dev.jackpilot.core.chat.Ref
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.OfflineReason
import dev.jackpilot.core.session.Prompt
import java.io.File
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertTrue

/** A chat against a server with the daemon's TLS rules, with the real client and core. */
class OpenSessionTest {
    private val rig = ChatRig()
    private val history = rig.history

    @AfterTest
    fun stop() = rig.close()

    /** Long enough for something that should not happen. */
    private fun settle() = Thread.sleep(400)

    private fun stored(session: String = "s1") = SavedPrompts(rig.prompts).load(session)

    /** A turn of many messages, [count] frames in all. */
    private fun turn(count: Int) {
        history.started()
        history.prompt("p-0", "Run the tests.", author = "Other phone")
        history.add("""{"type":"system","subtype":"init"}""")
        history.says("x".repeat(10_000))
        for (i in 5 until count) history.says("message $i")
        history.add("""{"type":"result","is_error":false,"result":"Done."}""")
    }

    @Test
    fun chat_500_messages_arrive_once_and_in_order() {
        turn(500)
        val phone = rig.Phone()
        val chat = phone.chat()
        val expected = rowsOf(history.items())
        assertEquals(498, expected.size)
        // Caught up means that all of it is there.
        assertEquals(expected, phone.onMain { chat.rows })
        assertEquals(expected.map { it.key }, phone.onMain { chat.rows.map { it.key } }.distinct())
        assertFalse(phone.onMain { chat.inTurn })
        // In batches, not once for each message.
        assertTrue(phone.deliveries.get() < 250, "${phone.deliveries.get()} deliveries")

        // Opened again, it shows the same.
        phone.onMain { chat.close() }
        val again = phone.chat()
        phone.until("the same rows") { again.rows == expected }
    }

    @Test
    fun chat_a_cut_network_leaves_no_gap_and_no_repeat() {
        history.started()
        history.prompt("p-0", "Run the tests.")
        history.add("""{"type":"system","subtype":"init"}""")
        history.running = true
        repeat(60) { history.says("before $it") }
        // In the replay and in the turn: nothing at all, one, a few, many.
        val cuts = listOf(0, 1, 7, 30, 2, 50, 0, 13, 25, 4, 40, 9, 1, 20)
        history.cuts.addAll(cuts)
        val phone = rig.Phone()
        val chat = phone.open()
        var written = 0
        phone.until("all cuts") {
            if (written < 150) history.says("during ${written++}")
            val keys = chat.rows.map { it.key }
            check(keys == keys.distinct()) { "a row is there twice" }
            written == 150 && history.cuts.isEmpty()
        }
        history.running = false
        history.add("""{"type":"result","is_error":false,"result":"Done."}""")
        val expected = rowsOf(history.items())
        phone.until("the whole list") { chat.isCaughtUp && chat.rows == expected }
        assertFalse(phone.onMain { chat.inTurn })
        assertTrue(history.connections.get() > cuts.size)
        // The name that makes a prompt "mine" was asked for, and is kept with the connection.
        assertEquals(ME, SavedConnection.load(rig.connection, allowLoopback = true)?.myName)
    }

    @Test
    fun chat_an_unsent_prompt_survives_a_restart_and_runs_once() {
        history.started()
        for (macGotIt in listOf(true, false)) {
            val before = history.said.size
            history.onSay = if (macGotIt) OnSay.RunUnanswered else OnSay.Silent
            // Gone before `accepted`, and the old process gets no second chance.
            history.afterSay = {
                rig.isShut = true
                rig.daemon.breakAll()
            }
            val first = rig.Phone()
            val chat = first.chat()
            assertTrue(first.onMain { chat.send("fix the login $macGotIt") })
            first.until("sent") { history.said.size == before + 1 }
            val id = history.said.last().id
            first.kill()

            history.onSay = OnSay.Run
            history.afterSay = {}
            rig.isShut = false
            val second = rig.Phone()
            val back = second.chat()
            val prompt = Prompt(id, "fix the login $macGotIt")
            second.until("kept") { back.leftOver == listOf(prompt) }
            settle()
            assertEquals(before + 1, history.said.size)
            assertEquals(macGotIt, id in second.onMain { back.mayBeThere })

            // Two quick taps are one.
            second.onMain {
                back.sendLeftOver(id)
                back.sendLeftOver(id)
            }
            second.until("accepted") { back.leftOver.isEmpty() && back.waiting.isEmpty() }
            settle()
            assertEquals(before + 2, history.said.size)
            assertEquals(1, history.ran[id])
            assertEquals(SavedPrompts.Saved(), stored())
            second.kill()
        }
    }

    @Test
    fun chat_an_old_unsent_prompt_waits_for_a_tap() {
        history.started()
        for (jackHadIt in listOf(true, false)) {
            val before = history.said.size
            history.onSay = if (jackHadIt) OnSay.RunUnanswered else OnSay.LogUnanswered
            val first = rig.Phone()
            val chat = first.chat()
            first.onMain { chat.send("deploy $jackHadIt") }
            first.until("in the history") {
                chat.rows.any { (it as? ChatRow.Prompt)?.text == "deploy $jackHadIt" }
            }
            val id = history.said.last().id
            // It is still on the list, although the history has it.
            first.until("marked") {
                chat.waiting.map { it.id } == listOf(id) && id in chat.mayBeThere
            }
            first.onMain { chat.close() }

            history.onSay = OnSay.Silent
            fun nothingGoesOut(phone: ChatRig.Phone, open: OpenSession) {
                phone.until("kept") { open.leftOver.map { it.id } == listOf(id) }
                settle()
                assertEquals(before + 1, history.said.size)
                assertTrue(id in phone.onMain { open.mayBeThere })
                assertEquals(listOf(id), stored().unsent.map { it.id })
            }
            // Opened again.
            val reopened = first.chat()
            nothingGoesOut(first, reopened)
            // A new connection.
            val connections = history.connections.get()
            rig.daemon.breakAll()
            first.until("back") { history.connections.get() > connections && reopened.isCaughtUp }
            nothingGoesOut(first, reopened)
            // A new process.
            first.kill()
            val second = rig.Phone()
            val later = second.chat()
            nothingGoesOut(second, later)

            second.onMain { later.sendLeftOver(id) }
            second.until("tapped") { history.said.size == before + 2 }
            assertEquals(id, history.said.last().id)
            second.until("waiting") { later.waiting.map { it.id } == listOf(id) }
            assertEquals(listOf(id), stored().unsent.map { it.id })
            // The chat in which it was tapped is open, so it goes again by itself.
            history.onSay = OnSay.Run
            rig.daemon.breakAll()
            second.until("accepted") { later.waiting.isEmpty() && later.leftOver.isEmpty() }
            assertEquals(1, history.ran[id])
            assertEquals(SavedPrompts.Saved(), stored())
            second.kill()
        }
    }

    @Test
    fun `a withdrawn old prompt is gone and never goes out`() {
        history.started()
        SavedPrompts(rig.prompts).save("s1", SavedPrompts.Saved(listOf(Prompt("old", "drop it"))))
        val phone = rig.Phone()
        val chat = phone.chat()
        phone.until("kept") { chat.leftOver.size == 1 }
        phone.onMain { chat.withdraw("old") }
        phone.until("gone") { chat.leftOver.isEmpty() }
        assertEquals(SavedPrompts.Saved(), stored())
        assertEquals(0, history.said.size)
        assertEquals(null, phone.onMain { chat.problem })
    }

    @Test
    fun `a sent prompt that is withdrawn after a break may still run`() {
        history.started()
        history.onSay = OnSay.RunUnanswered
        history.afterSay = {
            rig.isShut = true
            rig.daemon.breakAll()
        }
        val phone = rig.Phone()
        val chat = phone.chat()
        phone.onMain { chat.send("deploy") }
        phone.until("sent") { history.said.size == 1 }
        val id = history.said.single().id
        phone.until("offline") { chat.link is LinkState.Reconnecting }
        phone.onMain { chat.withdraw(id) }
        phone.until("told") { chat.waiting.isEmpty() && chat.problem != null }
        assertEquals<ChatProblem?>(ChatProblem.MayStillRun(id), phone.onMain { chat.problem })
        assertEquals(SavedPrompts.Saved(), stored())
    }

    @Test
    fun `a prompt that never left is withdrawn without a word`() {
        history.started()
        history.onSay = OnSay.Silent
        val phone = rig.Phone()
        val chat = phone.chat()
        fun withdrawn(text: String) {
            val id = phone.onMain { chat.waiting.single { it.text == text }.id }
            phone.onMain { chat.withdraw(id) }
            phone.until("gone") { chat.waiting.none { it.id == id } }
            assertEquals(null, phone.onMain { chat.problem })
        }
        // Behind one whose answer is awaited.
        phone.onMain {
            chat.send("first")
            chat.send("second")
        }
        phone.until("sent") { history.said.size == 1 && chat.waiting.size == 2 }
        withdrawn("second")
        // Typed without a connection.
        rig.isShut = true
        rig.daemon.breakAll()
        phone.until("offline") { chat.link is LinkState.Reconnecting }
        phone.onMain { chat.send("third") }
        phone.until("kept") { chat.waiting.size == 2 }
        withdrawn("third")
    }

    @Test
    fun `an old prompt that the Mac may have says so when it is withdrawn`() {
        history.started()
        history.prompt("in-history", "once")
        val old = listOf(Prompt("in-history", "once"), Prompt("unknown", "never seen"))
        SavedPrompts(rig.prompts).save("s1", SavedPrompts.Saved(old))
        // Before the history is here, nothing says that the Mac does not have it.
        rig.isShut = true
        val phone = rig.Phone()
        val chat = phone.open()
        phone.until("loaded") { chat.leftOver.size == 2 }
        phone.onMain { chat.withdraw("unknown") }
        phone.until("told") { chat.problem == ChatProblem.MayStillRun("unknown") }
        // And the history has the other one.
        rig.isShut = false
        phone.until("caught up") { chat.isCaughtUp }
        phone.onMain { chat.withdraw("in-history") }
        phone.until("told") { chat.problem == ChatProblem.MayStillRun("in-history") }
        assertEquals(emptyList(), phone.onMain { chat.leftOver })
    }

    /** A chat whose first prompt is held, because Jack does not run. */
    private fun held(phone: ChatRig.Phone): OpenSession {
        history.onSay = OnSay.NotRunning
        val chat = phone.chat()
        phone.onMain { chat.send("one") }
        phone.until("asked") { chat.problem == ChatProblem.NeedsResume }
        return chat
    }

    @Test
    fun `the resume is still asked for after a second prompt`() {
        history.started()
        val phone = rig.Phone()
        val chat = held(phone)
        phone.onMain { chat.send("two") }
        phone.until("both wait") { chat.waiting.size == 2 }
        settle()
        assertEquals<ChatProblem?>(ChatProblem.NeedsResume, phone.onMain { chat.problem })
    }

    @Test
    fun `the resume is still asked for after an old prompt is withdrawn`() {
        history.started()
        SavedPrompts(rig.prompts).save("s1", SavedPrompts.Saved(listOf(Prompt("old", "drop it"))))
        val phone = rig.Phone()
        val chat = held(phone)
        phone.onMain { chat.withdraw("old") }
        phone.until("gone") { chat.leftOver.isEmpty() }
        settle()
        assertEquals<ChatProblem?>(ChatProblem.NeedsResume, phone.onMain { chat.problem })
    }

    @Test
    fun `another problem does not make the resume be forgotten`() {
        history.started()
        history.prompt("old", "once")
        SavedPrompts(rig.prompts).save("s1", SavedPrompts.Saved(listOf(Prompt("old", "once"))))
        val phone = rig.Phone()
        val chat = held(phone)
        phone.onMain { chat.withdraw("old") }
        phone.until("other") { chat.problem == ChatProblem.MayStillRun("old") }
        assertTrue(phone.onMain { chat.needsResume })
        phone.onMain { chat.send("two") }
        phone.until("asked again") { chat.problem == ChatProblem.NeedsResume }
        // Nothing waits any more, so nothing is held.
        // The last one first: without the first, the core sends the next, which is then awaited.
        phone.onMain { chat.waiting.map { it.id }.reversed().forEach(chat::withdraw) }
        phone.until("over") { chat.waiting.isEmpty() && !chat.needsResume }
        assertEquals(null, phone.onMain { chat.problem })
    }

    @Test
    fun `a prompt whose answer is awaited can't be called back`() {
        history.started()
        history.onSay = OnSay.Silent
        val phone = rig.Phone()
        val chat = phone.chat()
        phone.onMain { chat.send("stop") }
        phone.until("sent") { history.said.size == 1 }
        val id = history.said.single().id
        phone.onMain { chat.withdraw(id) }
        phone.until("told") { chat.problem == ChatProblem.NotWithdrawn(id) }
        assertEquals(listOf(id), phone.onMain { chat.waiting.map { it.id } })
    }

    @Test
    fun `refusals and a stopped Jack are told`() {
        history.started()
        history.onSay = OnSay.Refuse
        val phone = rig.Phone()
        val chat = phone.chat()
        assertFalse(phone.onMain { chat.send("  ") })
        assertFalse(phone.onMain { chat.send("x".repeat(LONGEST_PROMPT + 1)) })
        phone.onMain { chat.send("no") }
        phone.until("refused") { chat.problem is ChatProblem.Refused }
        val refused = phone.onMain { chat.problem as ChatProblem.Refused }
        assertEquals("no", refused.prompt.text)
        assertEquals("the prompt has no text", refused.message)
        assertEquals(emptyList(), phone.onMain { chat.waiting })
        assertEquals(SavedPrompts.Saved(), stored())

        history.onSay = OnSay.NotRunning
        phone.onMain { chat.send("later") }
        phone.until("asked to resume") { chat.problem == ChatProblem.NeedsResume }
        assertEquals(listOf("later"), stored().unsent.map { it.text })
        history.onSay = OnSay.Run
        history.started()
        phone.until("sent by itself") { chat.waiting.isEmpty() && chat.problem == null }
    }

    @Test
    fun `a prompt that can't be stored is not sent`() {
        history.started()
        rig.storage = Watched(rig.prompts, fails = true)
        val phone = rig.Phone()
        val chat = phone.chat()
        phone.onMain { chat.send("keep me") }
        phone.until("told") { chat.problem == ChatProblem.NotSaved("keep me") }
        settle()
        assertEquals(0, history.said.size)
        assertEquals(emptyList(), phone.onMain { chat.waiting })
    }

    @Test
    fun chat_messages_are_read_off_the_main_thread() {
        history.started()
        val watched = Watched(rig.prompts)
        rig.storage = watched
        val phone = rig.Phone()
        val chat = phone.chat()
        val mainThread = phone.onMain { Thread.currentThread().name }

        // The main thread does nothing now, and everything goes on all the same.
        val blocked = CountDownLatch(1)
        phone.main.execute { blocked.await() }
        history.says("y".repeat(1_000_000))
        fun largeFiles() = rig.folder.walk().count { it.isFile && it.length() > 1_000_000 }
        val end = System.nanoTime() + 20_000_000_000
        while (largeFiles() == 0 && System.nanoTime() < end) Thread.sleep(10)
        val whileBlocked = largeFiles()
        blocked.countDown()
        assertEquals(1, whileBlocked)

        phone.onMain { chat.send("and write") }
        phone.until("accepted") { history.said.size == 1 && chat.waiting.isEmpty() }
        assertTrue(watched.commits.isNotEmpty())
        assertFalse(mainThread in watched.commits)
    }

    @Test
    fun chat_leaving_ends_the_connection_of_the_session() {
        history.started()
        history.says("z".repeat(10_000))
        val phone = rig.Phone()
        val chat = phone.chat()
        phone.until("connected") { history.open == 1 && chat.rows.size == 2 }
        fun files() = rig.folder.walk().count { it.isFile }
        assertEquals(1, files())
        val rows = phone.onMain { chat.rows }

        phone.onMain { chat.close() }
        phone.until("ended") { history.open == 0 && files() == 0 }
        val connections = history.connections.get()
        history.says("nobody reads this")
        settle()
        assertEquals(connections, history.connections.get())
        assertEquals(rows, phone.onMain { chat.rows })
        assertFalse(phone.onMain { chat.send("too late") })

        // Another one closes the first.
        val first = phone.chat()
        val second = phone.chat()
        phone.until("one connection") { history.open == 1 }
        assertFalse(phone.onMain { first.send("too late") })
        // And the end of the service ends the last one, with a state to show.
        phone.onMain { phone.link.stop() }
        assertTrue(phone.onMain { second.link } is LinkState.Offline)
    }

    @Test
    fun chat_a_removed_phone_keeps_no_prompt() {
        history.started()
        history.onSay = OnSay.Silent
        val other = SavedPrompts(rig.prompts)
        other.save("s2", SavedPrompts.Saved(listOf(Prompt("o", "other session")), listOf("lost")))
        val phone = rig.Phone()
        val chat = phone.chat()
        phone.onMain { chat.send("secret") }
        phone.until("sent") { history.said.size == 1 && chat.waiting.size == 1 }
        assertEquals(setOf("s1", "s2"), rig.prompts.values.keys)

        rig.daemon.paired.clear()
        rig.daemon.breakAll()
        phone.until("removed") { chat.link == LinkState.NotPaired }
        assertEquals(emptyList(), phone.onMain { chat.waiting })
        assertFalse(phone.onMain { chat.send("more") })
        phone.until("forgotten") { rig.prompts.values.isEmpty() }
        // What was opened before the removal writes nothing any more.
        assertFalse(other.save("s2", SavedPrompts.Saved(listOf(Prompt("o", "again")))))
        assertEquals(emptyMap(), rig.prompts.values)
    }

    /** A turn that was lost with one long prompt in it. */
    private fun lostTurn(text: String) {
        history.started()
        history.prompt("lost-1", text)
        history.add("""{"type":"system","subtype":"init"}""")
        history.add("""{"type":"pilot_turn_lost"}""")
    }

    private fun lost(phone: ChatRig.Phone, chat: OpenSession): ChatRow.LostPrompt {
        phone.until("lost turn") { chat.rows.any { it is ChatRow.TurnLost } }
        return phone.onMain {
            chat.rows.filterIsInstance<ChatRow.TurnLost>().single().prompts.single()
        }
    }

    @Test
    fun chat_a_prompt_sent_again_stays_marked_after_a_restart() {
        val text = "a long one ".repeat(1_000)
        lostTurn(text)
        val watched = Watched(rig.prompts)
        rig.storage = watched
        val first = rig.Phone()
        val chat = first.chat()
        val gone = lost(first, chat)
        settle()
        assertEquals(0, history.said.size)

        first.onMain {
            chat.sendAgain(gone)
            chat.sendAgain(gone)
        }
        first.until("accepted") { history.said.size == 1 && chat.waiting.isEmpty() }
        assertEquals(text, history.said.single().text)
        assertNotEquals("lost-1", history.said.single().id)
        first.until("marked") { chat.sentAgain == setOf("lost-1") }
        assertEquals(SavedPrompts.Saved(sentAgain = listOf("lost-1")), stored())
        // No write has the new prompt without the mark: the process could end right after it.
        val writes = watched.writes.map { value ->
            val copy = FakePreferences().apply { edit().putString("s1", value).commit() }
            SavedPrompts(copy).load("s1")
        }
        val withPrompt = writes.filter { write -> write.unsent.any { it.text == text } }
        assertTrue(withPrompt.isNotEmpty())
        assertTrue(withPrompt.all { it.sentAgain == listOf("lost-1") })
        first.kill()

        val second = rig.Phone()
        val back = second.chat()
        val still = lost(second, back)
        second.until("marked") { back.sentAgain == setOf("lost-1") }
        second.onMain { back.sendAgain(still) }
        settle()
        assertEquals(1, history.said.size)
    }

    @Test
    fun `a lost prompt that is still listed is not sent again`() {
        lostTurn("once")
        SavedPrompts(rig.prompts).save("s1", SavedPrompts.Saved(listOf(Prompt("lost-1", "once"))))
        val phone = rig.Phone()
        val chat = phone.chat()
        val gone = lost(phone, chat)
        phone.onMain { chat.sendAgain(gone) }
        settle()
        assertEquals(0, history.said.size)
        assertEquals(emptyList(), stored().sentAgain)
    }

    @Test
    fun `only the newest ids of prompts that were sent again are kept`() {
        lostTurn("once")
        val old = List(MOST_SENT_AGAIN) { "old-$it" }
        SavedPrompts(rig.prompts).save("s1", SavedPrompts.Saved(sentAgain = old))
        val phone = rig.Phone()
        val chat = phone.chat()
        val gone = lost(phone, chat)
        phone.onMain { chat.sendAgain(gone) }
        phone.until("accepted") { history.said.size == 1 && chat.waiting.isEmpty() }
        assertEquals(old.drop(1) + "lost-1", stored().sentAgain)
    }

    @Test
    fun chat_the_mac_says_whether_jack_works_after_a_gap() {
        history.started()
        history.add("""{"type":"system","subtype":"init"}""")
        history.says("dropped")
        // Its result is gone from the Mac's history too, or never was in what is held.
        history.prompt("p-1", "Run the tests.")
        history.oldest = 4
        history.running = false
        val phone = rig.Phone()
        val chat = phone.chat()
        phone.until("rows") { chat.rows.any { it is ChatRow.Prompt } }
        phone.until("the Mac's word") { !chat.inTurn }

        // After every connect.
        history.running = true
        val connections = history.connections.get()
        rig.daemon.breakAll()
        phone.until("the new word") { history.connections.get() > connections && chat.inTurn }
        history.running = false
        rig.daemon.breakAll()
        phone.until("the newest word") { !chat.inTurn && chat.isCaughtUp }
    }

    /** Says on which threads something was written, or writes nothing. */
    private class Watched(
        private val real: SharedPreferences,
        private val fails: Boolean = false,
    ) : SharedPreferences by real {
        val commits: MutableList<String> = CopyOnWriteArrayList()

        /** Each value that was to be written. */
        val writes: MutableList<String> = CopyOnWriteArrayList()

        override fun edit(): SharedPreferences.Editor = Editor(real.edit())

        private inner class Editor(private val to: SharedPreferences.Editor) :
            SharedPreferences.Editor by to {
            override fun putString(key: String, value: String?) = apply {
                value?.let { writes += it }
                to.putString(key, value)
            }
            override fun remove(key: String) = apply { to.remove(key) }
            override fun commit(): Boolean {
                commits += Thread.currentThread().name
                return !fails && to.commit()
            }
        }
    }

    @Test
    fun chat_a_text_asked_for_after_the_end_answers_with_nothing() {
        rig.history.started()
        val phone = rig.Phone()
        val chat = phone.chat()
        val got = mutableListOf<String>()

        phone.onMain {
            // One is on its way when the connection ends, and one is asked for afterwards.
            chat.read(Ref("gone", 10), 0, 10) { got += it }
            chat.end(LinkState.Offline(OfflineReason.Off))
            chat.read(Ref("gone", 10), 0, 10) { got += it }
        }

        phone.until("both are answered") { got == listOf("", "") }
    }
}

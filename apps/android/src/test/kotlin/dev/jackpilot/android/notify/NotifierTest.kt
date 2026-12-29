package dev.jackpilot.android.notify

import android.app.NotificationManager.IMPORTANCE_DEFAULT
import android.app.NotificationManager.IMPORTANCE_HIGH
import dev.jackpilot.android.R
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.session.LinkProblem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.OfflineReason
import dev.jackpilot.core.wire.AttentionKind.DONE
import dev.jackpilot.core.wire.AttentionKind.PROBLEM
import dev.jackpilot.core.wire.AttentionKind.QUESTION
import dev.jackpilot.core.wire.ControlEvent
import dev.jackpilot.core.wire.ControlOp
import java.io.File
import java.time.Duration
import java.time.ZoneOffset
import javax.xml.parsers.DocumentBuilderFactory
import kotlin.test.Test
import kotlin.test.assertContains
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** What is told, when, and with which words, without a network. */
class NotifierTest {
    private val rig = NotifyRig()
    private val tray = rig.tray
    private val lost = LinkState.Reconnecting(LinkProblem.Lost, Duration.ofSeconds(1))

    private fun shownWords() = tray.now.map { it.words }

    @Test
    fun notify_each_kind_has_its_words_channel_and_target() {
        rig.tell(attention(1, DONE), attention(2, PROBLEM), attention(3, QUESTION), attention(4, "storm"))
        rig.active += "s1"
        rig.notifier.onState(LinkState.Live)
        rig.notifier.onState(lost)
        rig.timePasses()

        val looks = tray.now.map { listOf(it.words, it.channel.importance, it.channel.hasSound) }
        val expected = listOf(
            listOf("login-fix: Jack is done", IMPORTANCE_DEFAULT, false),
            listOf("login-fix: Jack hit a problem", IMPORTANCE_DEFAULT, true),
            listOf("login-fix: Jack has a question", IMPORTANCE_HIGH, true),
            listOf("login-fix", IMPORTANCE_DEFAULT, true),
            listOf("Can’t reach your Mac", IMPORTANCE_DEFAULT, true),
        )
        assertEquals(expected, looks)
        val targets = (1L..4L).map { Target.Session("s1", "login-fix", it) } + Target.App
        assertEquals(targets, tray.now.map { it.target })
        assertEquals(tray.now.size, tray.now.map { it.tag }.distinct().size)

        // Only a question has a button, and it denies.
        val buttons = listOf(null, null, NoteButton.Deny("s1", 3), null, null)
        assertEquals(buttons, tray.now.map { it.button })
        assertEquals(NoteChannel.entries.size, NoteChannel.entries.map { Texts.of(it.label) }.toSet().size)
    }

    @Test
    fun notify_a_name_is_escaped_and_short() {
        fun title(name: String) = Note.ofSession(attention(1, DONE, name = name)).words
        assertEquals("a\\u{202e}b: Jack is done", title("a\u202eb"))
        assertEquals("%1\$s %d: Jack is done", title("%1\$s %d"))
        for (long in listOf("x".repeat(500), "\u202e".repeat(60), "😀".repeat(61))) {
            val name = title(long).removeSuffix(": Jack is done")
            assertEquals(60, name.codePointCount(0, name.length), name)
            assertTrue(name.endsWith("…"))
        }
        assertEquals("x".repeat(60) + ": Jack is done", title("x".repeat(60)))
        assertEquals("Jack is done", title(""))
    }

    @Test
    fun notify_the_public_version_names_nothing() {
        val device = ControlEvent.DevicePaired(Mac, "My tablet", 5)
        val notes = listOf(DONE, PROBLEM, QUESTION, "storm").map { Note.ofSession(attention(1, it)) } +
            Note.ofSession(attention(1, QUESTION), DenialEnd.NotSent) +
            Note.unreachable() + Note.test("Notifications arrive here.") + Note.ofDevice(device)
        val expected = listOf(
            "Jack is done",
            "Jack hit a problem",
            "Jack has a question",
            "A session needs a look",
            "Jack has a question",
            "Can’t reach your Mac",
            "A test from your Mac",
            "A new device was paired with your Mac",
        )
        assertEquals(expected, notes.map { it.publicWords })
        // There is no place in them for anything else.
        for (note in notes) assertEquals(emptyList(), note.publicTitle.args)
    }

    @Test
    fun `a tap on a bundle takes no notification of a session away`() {
        for (kind in listOf(DONE, PROBLEM, QUESTION, "new kind")) {
            assertFalse(Note.ofSession(attention(1, kind)).goesWithTap, kind)
        }
        // Nothing else would take these away.
        assertTrue(Note.unreachable().goesWithTap && Note.test("Hello").goesWithTap)

        // The chat takes its own away, and leaves those of other sessions.
        val (mine, other) = attention(1, DONE) to attention(2, QUESTION, session = "s2")
        rig.tell(mine, other)
        rig.isInFront = true
        rig.notifier.looksAt(mine.session)
        assertEquals(listOf(Note.tagOf(other)), tray.now.map { it.tag })
    }

    /** Two would be there after a tap on a notification without the app, Home, and a tap on its icon. */
    @Test
    fun `no second copy of the app opens over a chat`() {
        val activities = DocumentBuilderFactory.newInstance().newDocumentBuilder()
            .parse(File("src/main/AndroidManifest.xml")).getElementsByTagName("activity")
        val main = List(activities.length) { activities.item(it).attributes }
            .single { it.getNamedItem("android:name").nodeValue == ".MainActivity" }
        assertEquals("singleTop", main.getNamedItem("android:launchMode")?.nodeValue)
    }

    @Test
    fun notify_a_handled_question_goes_away() {
        val question = attention(3, QUESTION)
        rig.tell(question, attention(4, DONE))
        rig.tell(question.copy(handled = true))
        assertEquals(listOf("login-fix: Jack is done"), shownWords())
        // Twice, and for one that this phone never had.
        rig.tell(question.copy(handled = true), attention(9, QUESTION, handled = true))
        assertEquals(1, tray.now.size)
        assertEquals(2, tray.told.size)
        // The old state of it says nothing any more.
        rig.tell(question, attention(9, QUESTION))
        assertEquals(1, tray.now.size)

        // Also after a restart, when only the tray still has it.
        rig.tell(attention(12, QUESTION))
        rig.restart()
        rig.tell(attention(12, QUESTION, handled = true))
        assertEquals(1, tray.now.size)
    }

    @Test
    fun notify_none_for_the_session_on_screen_or_a_muted_one() {
        rig.open("s1")
        rig.tell(attention(1, DONE), attention(2, QUESTION), attention(3, QUESTION))
        assertEquals(emptyList(), tray.told)
        // Another session is not on the screen.
        rig.tell(attention(4, DONE, session = "s2", name = "docs"))
        assertEquals(listOf("docs: Jack is done"), shownWords())

        // In the background, the question that is still open is told, and only that one.
        rig.tell(attention(3, QUESTION, handled = true))
        rig.leave()
        assertEquals(listOf(4L, 2L), tray.told.map { it.target as Target.Session }.map { it.seq })
        rig.leave()
        assertEquals(2, tray.told.size)
        // The chat is still open there, and nobody sees it.
        rig.tell(attention(5, DONE))
        assertEquals(3, tray.told.size)

        // Back in the chat, they have done their work.
        rig.open("s1")
        assertEquals(listOf("docs: Jack is done"), shownWords())
        rig.leave()
        assertEquals(listOf("docs: Jack is done", "login-fix: Jack has a question"), shownWords())

        // A question that was held outlives the process.
        rig.open("s1")
        rig.tell(attention(6, QUESTION))
        rig.restart()
        assertEquals(6L, (tray.now.last().target as Target.Session).seq)

        // Muted, also after a restart, and until the session is gone.
        val before = tray.told.size
        rig.notifier.mute("s3", true)
        rig.restart()
        rig.tell(attention(10, DONE, "s3"), attention(11, PROBLEM, "s3"), attention(12, QUESTION, "s3"))
        rig.open("s3")
        rig.leave()
        assertEquals(before, tray.told.size)
        rig.has("s1", "s3")
        assertEquals(setOf("s3"), rig.notifier.muted)
        rig.notifier.mute("s3", false)
        rig.tell(attention(13, DONE, "s3"))
        assertEquals(before + 1, tray.told.size)
        rig.notifier.mute("s3", true)
        rig.has("s1")
        assertEquals(emptySet(), rig.notifier.muted)
        rig.restart()
        assertEquals(emptySet(), rig.notifier.muted)
    }

    @Test
    fun notify_unreachable_only_during_a_turn_after_two_minutes() {
        fun breaks() {
            rig.notifier.onState(LinkState.Live)
            rig.notifier.onState(lost)
        }
        // Nothing runs, or nobody knows of it, or it is not one that this phone stays connected for.
        breaks()
        rig.turn = "s1"
        breaks()
        assertEquals(emptyList(), rig.waits)

        rig.active += "s1"
        breaks()
        // The tries go on, and each has a state. That is the same outage.
        rig.notifier.onState(LinkState.Reconnecting(LinkProblem.Lost, null))
        rig.notifier.onState(LinkState.Reconnecting(LinkProblem.Unreachable, Duration.ofSeconds(2)))
        rig.notifier.onState(LinkState.Offline(OfflineReason.NoNetwork))
        rig.notifier.onState(LinkState.Connecting)
        assertEquals(listOf(Duration.ofMinutes(2)), rig.waits.map { it.delay })
        assertEquals(emptyList(), tray.told)
        rig.timePasses()
        rig.notifier.onState(lost)
        assertEquals(listOf("Can’t reach your Mac"), shownWords())
        assertEquals(emptyList(), rig.waits)
        rig.notifier.onState(LinkState.Live)
        assertEquals(emptyList(), tray.now)

        // Back in time: nothing is said.
        rig.notifier.onState(lost)
        rig.notifier.onState(LinkState.Live)
        assertEquals(emptyList(), rig.waits)

        // An open question is a part of a turn, whatever the chat knows.
        rig.turn = null
        rig.tell(attention(1, QUESTION))
        rig.notifier.onState(lost)
        // In front of the app the banner says it.
        rig.isInFront = true
        rig.timePasses()
        assertEquals(1, tray.told.count { it.tag == Note.UNREACHABLE })
        rig.isInFront = false

        // Not a Mac that has removed the phone, nor one that nobody wants to reach.
        val ends = listOf(
            LinkState.NotPaired, LinkState.WrongVersion, LinkState.Offline(OfflineReason.Off),
        )
        for (end in ends) {
            breaks()
            assertEquals(1, rig.waits.size)
            rig.notifier.onState(end)
            assertEquals(emptyList(), rig.waits, "$end")
        }
        rig.notifier.mute("s1", true)
        breaks()
        assertEquals(emptyList(), rig.waits)
    }

    @Test
    fun notify_the_test_is_shown_and_then_confirmed() {
        rig.lastSeen = 1
        rig.tell(ControlEvent.TestNotification("t-1", "Notifications\u202e arrive here."))
        assertEquals("Notifications\\u{202e} arrive here.", Texts.of(assertNotNull(tray.now.single().text)))
        assertEquals(listOf<ControlOp>(ControlOp.ConfirmTest("t-1")), rig.asked)

        // Without a screen, a message is a notification too.
        rig.tell(ControlEvent.TestMessage("t-2", "Messages arrive here."))
        assertEquals("Messages arrive here.", Texts.of(assertNotNull(tray.now.single().text)))
        assertEquals(ControlOp.ConfirmTest("t-2"), rig.asked.last())
        assertNull(rig.notifier.message)

        // With one it is a card, and the Mac hears of it once it can be seen.
        rig.isInFront = true
        val message = ControlEvent.TestMessage("t-3", "Messages arrive here.")
        rig.tell(message)
        assertEquals(2, tray.told.size)
        assertEquals(message, rig.notifier.message)
        assertEquals(2, rig.asked.size)
        rig.notifier.messageShown(message, isInFront = true)
        assertEquals(ControlOp.ConfirmTest("t-3"), rig.asked.last())
        rig.notifier.closeMessage()
        rig.notifier.messageShown(message, isInFront = true)
        assertEquals(3, rig.asked.size)

        // Android shows nothing, so there is nothing to confirm.
        rig.isInFront = false
        tray.isAllowed = false
        rig.tell(ControlEvent.TestNotification("t-4", "x"), ControlEvent.TestMessage("t-5", "x"))
        assertEquals(3, rig.asked.size)
    }

    @Test
    fun `a test message under a sheet is confirmed once the sheet is gone`() {
        rig.lastSeen = 1
        rig.isInFront = true
        val message = ControlEvent.TestMessage("t-1", "Messages arrive here.")
        rig.tell(message)
        rig.notifier.messageShown(message, isInFront = false)
        assertEquals(emptyList(), rig.asked)
        rig.notifier.messageShown(message, isInFront = true)
        assertEquals(listOf<ControlOp>(ControlOp.ConfirmTest("t-1")), rig.asked)
        // Another sheet over the same card, and gone again.
        rig.notifier.messageShown(message, isInFront = false)
        rig.notifier.messageShown(message, isInFront = true)
        assertEquals(1, rig.asked.size)
    }

    @Test
    fun notify_a_new_device_is_told_once() {
        val key = Fingerprint.ofKey("tablet".toByteArray())
        val tablet = ControlEvent.DevicePaired(key, "My\u202etablet", 86_400_000)
        rig.tell(tablet, tablet)
        val note = tray.told.single()
        assertEquals("A new device was paired with your Mac", note.words)
        val text = Texts.of(Note.deviceText(tablet, ZoneOffset.UTC))
        assertContains(text, "My\\u{202e}tablet")
        assertContains(text, key.short)
        assertContains(text, "1970")
        assertContains(text, "If you don’t know it, remove it.")
        // Nobody knows who wanted it.
        assertFalse("approved" in everythingIn(note) || "confirmed" in everythingIn(note))
        assertEquals(Target.Devices to NoteButton.Devices, note.target to note.button)

        // With a screen there is only the card, which stays until it is closed.
        rig.isInFront = true
        val phone = ControlEvent.DevicePaired(Mac, "Other phone", 7)
        rig.tell(phone)
        assertEquals(1, tray.told.size)
        rig.restart()
        rig.tell(tablet, phone)
        assertEquals(1, tray.told.size)
        assertEquals(listOf(tablet, phone), rig.notifier.cards)
        rig.notifier.closeCard(tablet)
        assertEquals(emptyList(), tray.now)
        rig.restart()
        rig.tell(tablet, phone)
        assertEquals(listOf(phone), rig.notifier.cards)

        // Revoked and paired again is news.
        rig.tell(tablet.copy(ts = 86_500_000))
        assertEquals(2, tray.told.size)
    }

    @Test
    fun `a phone without an event gets its first one, and none from before`() {
        rig.lastSeen = 5_000
        // Without a time to go by, it asks for nothing old.
        assertNull(rig.notifier.lastEvent)
        rig.notifier.onState(LinkState.Live)
        assertEquals(0L, rig.notifier.lastEvent)
        rig.restart()
        assertEquals(0L, rig.notifier.lastEvent)

        // All that the Mac keeps comes now.
        rig.tell(attention(1, DONE, ts = 4_999), attention(2, QUESTION, ts = 4_999))
        assertEquals(emptyList(), tray.told)
        rig.tell(attention(3, DONE, ts = 5_000))
        assertEquals(listOf(3L), tray.told.map { (it.target as Target.Session).seq })
        assertEquals(3L, rig.notifier.lastEvent)
        // It asks for the time only once.
        rig.notifier.onState(LinkState.Live)
        assertEquals(1, rig.asked.size)
    }

    @Test
    fun `after a first new event none is old, whatever the clock of the Mac says`() {
        rig.lastSeen = 5_000
        rig.notifier.onState(LinkState.Live)
        rig.tell(attention(1, DONE, ts = 4_000), attention(2, DONE, ts = 5_500))
        assertEquals(1, tray.told.size)
        // The clock is set back. Also after a restart of the app.
        rig.tell(attention(3, QUESTION, ts = 100))
        assertEquals(2, tray.told.size)
        rig.restart()
        rig.tell(attention(4, QUESTION, ts = 200))
        assertEquals(3, tray.told.size)
        // What was old stays old.
        rig.tell(attention(1, DONE, ts = 4_000))
        assertEquals(3, tray.told.size)
    }

    @Test
    fun `an event that is not on the disk does not count, and is told all the same`() {
        rig.tell(attention(1, DONE))
        rig.stored.isFull = true
        rig.tell(attention(2, DONE), attention(2, DONE))
        assertEquals(2, tray.told.size)
        // The next hello has to name the one before it.
        assertEquals(1L, rig.notifier.lastEvent)
        rig.stored.isFull = false
        rig.tell(attention(3, DONE))
        assertEquals(3L, rig.notifier.lastEvent)
        rig.restart()
        rig.tell(attention(2, DONE), attention(3, DONE))
        assertEquals(3, tray.told.size)
    }

    @Test
    fun `as many events are known as the Mac keeps, and each open question`() {
        rig.tell(attention(1, QUESTION))
        val turns = (2L..150L).map { attention(it, DONE) }
        rig.tell(*turns.toTypedArray())
        // Late, and smaller than the largest.
        rig.restart()
        assertEquals(150L, rig.notifier.lastEvent)
        tray.told.clear()
        rig.tell(attention(1, QUESTION), *turns.takeLast(100).toTypedArray())
        assertEquals(emptyList(), tray.told)
        assertEquals(150L, rig.notifier.lastEvent)
    }

    @Test
    fun `what belongs to another Mac or to no pairing is gone`() {
        rig.lastSeen = 1
        rig.notifier.onState(LinkState.Live)
        rig.tell(attention(3, QUESTION), ControlEvent.DevicePaired(Mac, "My tablet", 5))
        rig.notifier.mute("s1", true)
        assertEquals(2, tray.now.size)
        rig.notifier.belongTo(Fingerprint.ofKey("another".toByteArray()))
        fun isEmpty() = tray.now.isEmpty() && rig.notifier.lastEvent == null &&
            rig.notifier.cards.isEmpty() && rig.notifier.muted.isEmpty()
        assertTrue(isEmpty())

        rig.tell(attention(4, QUESTION))
        rig.notifier.forget()
        assertTrue(isEmpty())
        rig.restart()
        assertTrue(isEmpty())
    }

    @Test
    fun `the audit log says paired, and not who wanted it`() {
        assertEquals("paired", Texts.of(R.string.audit_paired))
    }
}

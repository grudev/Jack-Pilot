package dev.jackpilot.android.approval

import android.hardware.biometrics.BiometricManager
import android.hardware.biometrics.BiometricPrompt
import dev.jackpilot.android.R
import dev.jackpilot.core.session.ReplyResult
import dev.jackpilot.core.wire.Decision
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNotSame
import kotlin.test.assertNull
import kotlin.test.assertSame
import kotlin.test.assertTrue

class ApprovalModelTest {
    private val rig = ApprovalRig()
    private val line = rig.line
    private val prompt = rig.prompt
    private val model = rig.model

    private val first = permission("r-1")
    private val second = permission("r-2", """{"command":"git push"}""")

    @Test
    fun approval_a_yes_needs_the_end_and_the_unlock() {
        line.open(first)
        val open = rig.sheet()
        val notTheEnd = listOf(
            AtTheEnd.copy(isStill = false),
            AtTheEnd.copy(isLast = false),
            // A pixel of it is below the edge, or above.
            AtTheEnd.copy(bottom = AtTheEnd.viewBottom + 1),
            AtTheEnd.copy(top = AtTheEnd.viewTop - 1),
        )
        for (place in notTheEnd) {
            model.looked(open, place)
            assertFalse(open.isEndSeen, "$place")
            model.approve(open, prompt)
            assertTrue(prompt.asked.isEmpty(), "$place")
        }

        rig.seeTheEnd(open)
        // Scrolled back up, it is still known.
        model.looked(open, AtTheEnd.copy(isLast = false))
        model.approve(open, prompt)
        assertTrue(line.decisions.isEmpty(), "a tap alone was a yes")
        prompt.asked.single().step(YesStep.Succeeded)
        assertEquals(listOf(first to Decision.Allow), line.decisions)

        // It is on its way, and stays on the sheet until the Mac says that it is closed.
        assertTrue(model.isSent(open))
        line.reply("r-1", ReplyResult.Accepted)
        assertSame(open, model.sheet)
        assertTrue(model.isSent(open))
        line.closed("r-1", "My Android")
        assertNull(model.sheet)
        assertNull(model.notice, "the person knows that it was them")

        // For the next request, the end has to be seen anew.
        line.open(second)
        val next = rig.sheet()
        assertFalse(next.isEndSeen)
        model.approve(next, prompt)
        assertEquals(1, prompt.asked.size)
    }

    @Test
    fun approval_a_yes_goes_only_to_the_request_that_was_shown() {
        // Answered elsewhere while Android asks, and the next one is on the sheet.
        line.open(first, second)
        val asked = rig.askForYes()
        assertEquals(R.string.approval_run, asked.question.title)
        assertEquals("Bash", asked.question.tool)
        assertEquals("cargo test --workspace", asked.question.start)
        line.closed("r-1", "laptop")
        assertTrue(asked.isTakenBack)
        assertEquals(second, model.sheet?.request)
        rig.seeTheEnd(rig.sheet())
        asked.step(YesStep.Succeeded)
        assertTrue(line.decisions.isEmpty())

        // The Mac says something else about the same id.
        val again = rig.askForYes(checkNotNull(model.sheet))
        val changed = permission("r-2", """{"command":"git push --force"}""")
        line.open(changed)
        assertTrue(again.isTakenBack)
        assertEquals(changed, model.sheet?.request)
        assertFalse(checkNotNull(model.sheet).isEndSeen)
        again.step(YesStep.Succeeded)
        assertTrue(line.decisions.isEmpty())

        // Closed with "not now", and opened once more.
        val left = rig.askForYes()
        model.notNow(checkNotNull(model.sheet))
        assertTrue(left.isTakenBack)
        model.openAgain()
        rig.seeTheEnd(rig.sheet())
        left.step(YesStep.Succeeded)
        assertTrue(line.decisions.isEmpty())

        // One success is one yes, and it has the whole request that was shown.
        val good = rig.askForYes(checkNotNull(model.sheet))
        good.step(YesStep.Succeeded)
        good.step(YesStep.Succeeded)
        assertEquals(listOf(changed to Decision.Allow), line.decisions)
        // Also after the Mac did not take it.
        line.reply("r-2", ReplyResult.Failed("busy", "the disk is full"))
        good.step(YesStep.Succeeded)
        assertEquals(1, line.decisions.size)
    }

    @Test
    fun approval_a_sheet_that_was_covered_begins_anew() {
        line.open(first)
        val open = rig.sheet()
        rig.seeTheEnd(open)

        // Another sheet lay over it, and its last tap comes twice.
        model.uncovered(open)
        model.shown(open)
        assertFalse(open.isEndSeen, "nobody saw it under the other one")
        rig.clock += DEAF_MS - 1
        rig.seeTheEnd(open)
        model.deny(open)
        model.approve(open, prompt)
        assertTrue(line.decisions.isEmpty() && prompt.asked.isEmpty(), "the tap was for the other one")
        rig.clock += 1

        // Android's own question lies over it, too, and goes before it says who it was.
        val asked = rig.askForYes(open)
        model.uncovered(open)
        asked.step(YesStep.Succeeded)
        assertEquals(listOf(first to Decision.Allow), line.decisions)
    }

    @Test
    fun approval_a_sheet_begins_anew_as_soon_as_it_is_covered() {
        line.open(first)
        val open = rig.sheet()
        rig.seeTheEnd(open)
        rig.clock += DEAF_MS

        // The other sheet goes, and its last tap comes twice before this one hears that it is in front.
        model.covered(open)
        model.deny(open)
        model.approve(open, prompt)
        assertTrue(line.decisions.isEmpty() && prompt.asked.isEmpty(), "the tap was for the other one")
        assertFalse(open.isEndSeen, "nobody saw it under the other one")

        // Android's own question covers it, too, and that is no reason to forget who says yes.
        model.uncovered(open)
        model.shown(open)
        rig.clock += DEAF_MS
        val asked = rig.askForYes(open)
        model.covered(open)
        asked.step(YesStep.Succeeded)
        assertEquals(listOf(first to Decision.Allow), line.decisions)
    }

    /** In dp, with letters twice as large as usual. */
    @Test
    fun approval_the_texts_above_the_buttons_leave_room_for_the_end() {
        val end = 52
        val buttons = 60
        val gaps = 24
        // From a small phone on its side to a tablet.
        for (room in 250..1_200) {
            val list = room - textsHeight(room, most = 224) - buttons - gaps
            assertTrue(list >= end, "$list of $room")
        }
    }

    @Test
    fun approval_rotation_background_and_a_new_process_are_no_yes() {
        line.open(first)
        val open = rig.sheet()
        // Both a turn and the way to the background stop the activity.
        val asked = rig.askForYes(open)
        model.stopped()
        assertTrue(asked.isTakenBack)
        asked.step(YesStep.Succeeded)
        assertTrue(line.decisions.isEmpty())

        // The request is still there, and everything about the yes begins anew.
        assertSame(open, model.sheet)
        assertFalse(open.isEndSeen)
        assertEquals(1, open.look)
        rig.seeTheEnd(open)
        model.approve(open, prompt)
        assertEquals(1, prompt.asked.size, "the buttons of a sheet that is not drawn work")
        rig.sheet()
        model.approve(open, prompt)
        assertEquals(2, prompt.asked.size)

        // A lost connection takes it back too, also if it is there again before the success.
        line.open(first, answerable = false)
        assertTrue(prompt.asked.last().isTakenBack)
        line.open(first)
        prompt.asked.last().step(YesStep.Succeeded)
        assertTrue(line.decisions.isEmpty())

        // The chat is left, and a new process begins.
        val last = rig.askForYes(open)
        model.close()
        assertTrue(last.isTakenBack)
        val fresh = rig.newModel()
        line.open(first)
        val new = rig.sheet(fresh)
        assertNotSame(open, new)
        assertFalse(new.isEndSeen)
        last.step(YesStep.Succeeded)
        fresh.approve(new, prompt)
        assertEquals(3, prompt.asked.size)
        assertTrue(line.decisions.isEmpty())
    }

    @Test
    fun approval_cancel_failure_and_lockout_are_no_yes() {
        line.open(first)
        val open = rig.sheet()

        // A finger that is not known: Android goes on asking, and the right one still counts.
        val asked = rig.askForYes(open)
        asked.step(YesStep.Failed)
        assertTrue(line.decisions.isEmpty())
        model.approve(open, prompt)
        assertEquals(1, prompt.asked.size, "two questions at once")
        asked.step(YesStep.Cancelled)
        assertNull(open.problem)

        val ends = mapOf(
            BiometricPrompt.BIOMETRIC_ERROR_CANCELED to null,
            BiometricPrompt.BIOMETRIC_ERROR_USER_CANCELED to null,
            BiometricPrompt.BIOMETRIC_ERROR_LOCKOUT to R.string.approval_locked_out,
            BiometricPrompt.BIOMETRIC_ERROR_LOCKOUT_PERMANENT to R.string.approval_locked_out,
            BiometricPrompt.BIOMETRIC_ERROR_TIMEOUT to R.string.approval_check_failed,
            BiometricPrompt.BIOMETRIC_ERROR_VENDOR to R.string.approval_check_failed,
            12345 to R.string.approval_check_failed,
        )
        for ((code, word) in ends) {
            val one = rig.askForYes(open)
            one.step(stepFor(code, "Android's words\u202e"))
            assertEquals(word, open.problem?.text, "$code")
            // Nothing after the end counts.
            one.step(YesStep.Succeeded)
            assertTrue(line.decisions.isEmpty(), "$code")
            assertSame(open, model.sheet)
        }
        assertEquals(listOf("Android's words\\u{202e}"), open.problem?.args)

        // The request is still open, and the next try can be a yes.
        rig.askForYes(open).step(YesStep.Succeeded)
        assertEquals(listOf(first to Decision.Allow), line.decisions)
        assertNull(open.problem)
    }

    @Test
    fun approval_the_screen_lock_only_without_class_3() {
        line.open(first)
        val open = rig.sheet()
        rig.seeTheEnd(open)

        /** What Android was asked with, or the word for why it was not asked. */
        fun tryWith(biometrics: Int, hasScreenLock: Boolean): Any? {
            prompt.biometrics = biometrics
            prompt.hasScreenLock = hasScreenLock
            val before = prompt.asked.size
            model.approve(open, prompt)
            if (prompt.asked.size == before) return open.problem?.text
            prompt.asked.last().step(YesStep.Cancelled)
            return prompt.asked.last().lock
        }

        assertEquals(YesLock.Biometric, tryWith(BiometricManager.BIOMETRIC_SUCCESS, true))
        for (none in listOf(
            BiometricManager.BIOMETRIC_ERROR_NONE_ENROLLED,
            BiometricManager.BIOMETRIC_ERROR_NO_HARDWARE,
        )) {
            assertEquals(YesLock.ScreenLock, tryWith(none, true))
            assertEquals(R.string.approval_no_screen_lock, tryWith(none, false))
        }
        // In any other state the screen lock takes nobody's place.
        val others = mapOf(
            BiometricManager.BIOMETRIC_ERROR_HW_UNAVAILABLE to R.string.approval_sensor_busy,
            BiometricManager.BIOMETRIC_ERROR_SECURITY_UPDATE_REQUIRED to
                R.string.approval_update_needed,
            BiometricManager.BIOMETRIC_ERROR_IDENTITY_CHECK_NOT_ACTIVE to
                R.string.approval_cannot_check,
            12345 to R.string.approval_cannot_check,
        )
        for ((state, word) in others) assertEquals(word, tryWith(state, true), "$state")
        assertTrue(line.decisions.isEmpty())
    }

    @Test
    fun approval_deny_goes_out_at_once() {
        // Neither the end nor Android is needed.
        line.open(first, second)
        val open = rig.sheet()
        model.deny(open)
        assertEquals(listOf(first to Decision.Deny), line.decisions)
        assertTrue(prompt.asked.isEmpty())
        assertTrue(model.isSent(open))
        line.closed("r-1", "My Android")
        line.reply("r-1", ReplyResult.Accepted)
        assertNull(model.notice)

        // While Android asks for a yes, a no wins.
        val asked = rig.askForYes()
        model.deny(checkNotNull(model.sheet))
        assertTrue(asked.isTakenBack)
        asked.step(YesStep.Succeeded)
        assertEquals(listOf(first to Decision.Deny, second to Decision.Deny), line.decisions)
    }

    @Test
    fun approval_a_second_tap_answers_nothing_else() {
        line.open(first, second)
        val open = rig.sheet()
        model.deny(open)
        model.deny(open)
        assertEquals(1, line.decisions.size)

        line.reply("r-1", ReplyResult.Accepted)
        line.closed("r-1", "My Android")
        val next = checkNotNull(model.sheet)
        assertEquals(second, next.request)
        fun tapAll() {
            model.deny(next)
            model.approve(next, prompt)
        }
        // Not drawn yet, however long that takes.
        rig.seeTheEnd(next)
        rig.clock += 60_000
        tapAll()
        model.shown(next)
        tapAll()
        rig.clock += DEAF_MS - 1
        tapAll()
        // The last one's button, which is still drawn for a moment.
        model.deny(open)
        assertEquals(1, line.decisions.size)
        assertTrue(prompt.asked.isEmpty())

        rig.clock += 1
        model.deny(next)
        assertEquals(second to Decision.Deny, line.decisions.last())

        // The same for questions.
        line.open(questions("q-1", question("a", false, "Yes", "No")))
        val asking = checkNotNull(model.sheet)
        model.shown(asking)
        model.choose(asking, asking.choices.single(), 0)
        model.decline(asking)
        assertTrue(asking.choices.single().answer.isEmpty())
        assertTrue(line.declined.isEmpty())
    }

    @Test
    fun approval_not_now_leaves_the_request_open() {
        line.open(first, second)
        val open = rig.sheet()
        assertFalse(model.showsBar)
        model.notNow(open)
        assertNull(model.sheet)
        assertTrue(model.showsBar)
        assertTrue(line.decisions.isEmpty())

        // It doesn't come back by itself, also after a reconnect.
        line.open(first, second, answerable = false)
        line.open(first, second)
        assertNull(model.sheet)
        assertTrue(model.showsBar)

        // The bar opens the oldest one again, and the next one follows it.
        model.openAgain()
        val again = rig.sheet()
        assertEquals(first, again.request)
        assertFalse(model.showsBar)
        model.deny(again)
        line.closed("r-1", "My Android")
        assertEquals(second, model.sheet?.request)

        // An answer that is on its way is nothing to wait for.
        val last = rig.sheet()
        model.deny(last)
        model.notNow(last)
        assertFalse(model.showsBar)
        assertEquals(2, line.decisions.size)

        // A new request opens the sheet, although another one was put off.
        line.open(second, permission("r-3"))
        assertEquals("r-3", model.sheet?.request?.requestId)
    }

    @Test
    fun `a tap on a notification opens the sheet of its request, which begins anew`() {
        val one = first.copy(seq = 41)
        val two = second.copy(seq = 58)
        // Before the Mac has said what is open.
        model.openAt(58)
        assertNull(model.sheet)
        line.open(one, two, answerable = false)
        assertNull(model.sheet)
        line.open(one, two)
        assertEquals(two, model.sheet?.request)

        // Android asks for a yes to that one, and a tap leads to the other.
        val asked = rig.askForYes()
        model.openAt(41)
        assertTrue(asked.isTakenBack)
        val sheet = rig.sheet()
        assertEquals(one, sheet.request)
        asked.step(YesStep.Succeeded)
        assertTrue(line.decisions.isEmpty())
        // Its end was not seen, so there is no yes to it.
        model.approve(sheet, prompt)
        assertEquals(1, prompt.asked.size)

        // The same request again changes nothing, not even Android's question.
        val again = rig.askForYes(sheet)
        model.openAt(41)
        assertFalse(again.isTakenBack)
        assertTrue(sheet === model.sheet)

        // One that was put off comes back, and one that is closed or unknown opens nothing.
        model.notNow(sheet)
        model.sheet?.let(model::notNow)
        assertNull(model.sheet)
        model.openAt(41)
        assertEquals(one, model.sheet?.request)
        model.openAt(77)
        assertEquals(one, model.sheet?.request)
        assertTrue(line.decisions.isEmpty())
    }

    @Test
    fun approval_says_who_answered() {
        fun noticeAfter(by: String): Word {
            line.open(first)
            assertNotNull(model.sheet)
            line.closed("r-1", by)
            assertNull(model.sheet)
            return checkNotNull(model.notice).word
        }
        assertEquals(Word(R.string.approval_answered_by, "Bash", "laptop"), noticeAfter("laptop"))
        assertEquals(
            Word(R.string.approval_answered_by, "Bash", "a\\u{202e}b\\u{a}"),
            noticeAfter("a\u202eb\n"),
        )
        assertEquals(Word(R.string.approval_answered_at_mac, "Bash"), noticeAfter("@mac"))
        assertEquals(Word(R.string.approval_answered_by_nobody, "Bash"), noticeAfter("@daemon"))
        model.closeNotice()
        assertNull(model.notice)

        // Somebody was faster, whichever the Mac says first.
        for (isEndFirst in listOf(true, false)) {
            line.open(first)
            model.deny(rig.sheet())
            if (isEndFirst) {
                line.closed("r-1", "laptop")
                assertNull(model.notice, "it could be this phone's own answer")
                line.reply("r-1", ReplyResult.AlreadyAnswered)
            } else {
                line.reply("r-1", ReplyResult.AlreadyAnswered)
                assertEquals(R.string.approval_gone, model.notice?.word?.text)
                line.closed("r-1", "laptop")
            }
            assertEquals(Word(R.string.approval_answered_by, "Bash", "laptop"), model.notice?.word)
            assertNull(model.sheet)
            model.closeNotice()
        }

        // Over while there was no connection. The history says later who it was.
        line.open(first)
        line.open(first, answerable = false)
        line.open()
        assertNull(model.sheet)
        assertEquals(Word(R.string.approval_gone, "Bash"), model.notice?.word)
        line.closed("r-1", "@mac")
        assertEquals(Word(R.string.approval_answered_at_mac, "Bash"), model.notice?.word)

        // The first of two: the sheet goes on, and says which one it means.
        line.open(first, second)
        line.closed("r-1", "laptop")
        assertEquals(second, model.sheet?.request)
        assertEquals("r-1", model.notice?.requestId)
    }

    @Test
    fun approval_an_error_leaves_it_open_and_a_lost_connection_is_unclear() {
        line.open(first)
        val open = rig.sheet()
        rig.askForYes(open).step(YesStep.Succeeded)
        line.reply("r-1", ReplyResult.Failed("busy", "the disk is full\u0007"))
        assertSame(open, model.sheet)
        assertFalse(model.isSent(open))
        assertEquals(Word(R.string.approval_failed, "the disk is full\\u{7}"), model.notice?.word)

        // Not without Android a second time.
        model.approve(open, prompt)
        assertEquals(1, line.decisions.size)
        prompt.asked.last().step(YesStep.Succeeded)
        assertEquals(2, line.decisions.size)
        assertNull(model.notice)

        // The connection breaks before the answer to this yes.
        val unclear = Word(R.string.approval_unclear, "Bash")
        line.reply("r-1", ReplyResult.Unclear)
        line.open(first, answerable = false)
        assertEquals(unclear, model.notice?.word)
        assertSame(open, model.sheet)
        model.approve(open, prompt)
        model.deny(open)
        assertEquals(2, line.decisions.size, "answered without a connection")

        // Still open: nothing goes by itself, and the person decides anew.
        line.open(first)
        assertEquals(unclear, model.notice?.word)
        assertEquals(2, line.decisions.size)
        rig.askForYes(open).step(YesStep.Succeeded)
        assertEquals(3, line.decisions.size)

        // Not open any more, and the Mac could not say who it was.
        line.reply("r-1", ReplyResult.Unclear)
        line.open(first, answerable = false)
        line.open()
        assertEquals(unclear, model.notice?.word)
        line.closed("r-1", "@daemon")
        assertEquals(Word(R.string.approval_may_have_run, "Bash"), model.notice?.word)

        // It never went out.
        line.open(second)
        model.deny(rig.sheet())
        line.say(RequestNews.NotSent("r-2"))
        assertEquals(R.string.approval_not_sent, model.notice?.word?.text)
        assertFalse(model.isSent(checkNotNull(model.sheet)))

        // The connection ends for good while an answer is on its way.
        model.deny(checkNotNull(model.sheet))
        line.say(RequestNews.Lost)
        assertEquals(Word(R.string.approval_unclear, "Bash"), model.notice?.word)
        assertFalse(model.isAnswerable)
    }

    @Test
    fun approval_an_error_after_the_end_says_who_closed_it() {
        val words = mapOf(
            "@daemon" to Word(R.string.approval_answered_by_nobody, "Bash"),
            "@mac" to Word(R.string.approval_answered_at_mac, "Bash"),
            "laptop" to Word(R.string.approval_answered_by, "Bash", "laptop"),
        )
        for ((by, word) in words) {
            line.open(first)
            rig.askForYes().step(YesStep.Succeeded)
            line.closed("r-1", by)
            assertNull(model.notice, "it could be this phone's own answer")
            line.reply("r-1", ReplyResult.Failed("busy", "the log is locked"))
            assertEquals(word, model.notice?.word)
            assertNull(model.sheet)
            assertFalse(model.showsBar, "nothing waits any more")
            model.closeNotice()
        }
    }

    @Test
    fun approval_what_became_of_an_answer_stands_beside_its_own_buttons() {
        line.open(first, second)
        val open = rig.sheet()
        for (result in listOf(ReplyResult.Failed("busy", "the log is locked"), ReplyResult.Unclear)) {
            rig.askForYes(open).step(YesStep.Succeeded)
            assertNull(model.noticeOn(open))
            line.reply("r-1", result)
            assertSame(open, model.sheet)
            assertNotNull(model.noticeOn(open))
            assertNull(model.noticeBefore(open))
        }

        // On the next sheet it is about an earlier request.
        line.closed("r-1", "laptop")
        val next = rig.sheet()
        assertEquals(second, next.request)
        assertNull(model.noticeOn(next))
        assertEquals("r-1", model.noticeBefore(next)?.requestId)
    }

    @Test
    fun approval_questions_take_one_several_or_none() {
        val request = questions(
            "q-1",
            question("one", false, "SQLite", "Postgres"),
            question("several", true, "Format", "Lint", "Test"),
        )
        line.open(request)
        val open = rig.sheet()
        val (one, several) = open.choices
        assertTrue(open.choices.all { it.answer.isEmpty() }, "something was chosen beforehand")
        model.answer(open)
        assertTrue(line.answers.isEmpty())

        // One: the last tap counts.
        model.choose(open, one, 0)
        model.choose(open, one, 1)
        assertEquals(listOf("Postgres"), one.answer)
        assertFalse(open.isAnswered)
        model.answer(open)
        assertTrue(line.answers.isEmpty(), "sent without an answer to each question")

        // Several, in the order of the options; a second tap takes one back.
        model.choose(open, several, 2)
        model.choose(open, several, 1)
        model.choose(open, several, 0)
        model.choose(open, several, 1)
        assertEquals(listOf("Format", "Test"), several.answer)

        // Own words: in place of the one, and beside the several.
        model.write(open, one, "MariaDB")
        assertEquals(listOf("MariaDB"), one.answer)
        model.choose(open, one, 0)
        assertEquals(listOf("SQLite"), one.answer)
        model.write(open, several, "The links too")
        model.answer(open)
        assertEquals(
            listOf(
                "q-1" to mapOf(
                    "one" to listOf("SQLite"),
                    "several" to listOf("Format", "Test", "The links too"),
                ),
            ),
            line.answers,
        )
        assertTrue(prompt.asked.isEmpty())
        // On its way, so nothing changes any more.
        model.choose(open, one, 1)
        model.answer(open)
        model.decline(open)
        assertEquals(listOf("SQLite"), one.answer)
        assertEquals(1, line.answers.size)
        line.reply("q-1", ReplyResult.Accepted)
        line.closed("q-1", "My Android")

        // None.
        line.open(questions("q-2", question("a", false, "Yes")))
        model.decline(rig.sheet())
        assertEquals(listOf("q-2"), line.declined)
        assertEquals(1, line.answers.size)
        line.closed("q-2", "My Android")

        // What can't be answered can still be declined.
        for (strange in listOf(
            questions("q-3"),
            questions("q-4", question("a", false, "Yes"), question("a", false, "No")),
        )) {
            line.open(strange)
            val sheet = rig.sheet()
            sheet.choices.forEach { model.choose(sheet, it, 0) }
            model.answer(sheet)
            assertEquals(1, line.answers.size)
            model.decline(sheet)
            assertEquals(strange.requestId, line.declined.last())
            line.closed(strange.requestId, "My Android")
        }
    }
}

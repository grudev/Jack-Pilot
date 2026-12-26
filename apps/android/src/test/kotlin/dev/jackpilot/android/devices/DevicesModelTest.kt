package dev.jackpilot.android.devices

import dev.jackpilot.android.R
import dev.jackpilot.android.service.Answer
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.session.LinkProblem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.DeviceInfo
import dev.jackpilot.core.wire.ErrorCode
import java.time.ZoneOffset
import java.util.Locale
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The devices screen against stand-ins for `Connection.request` and Android's question. */
class DevicesModelTest {
    private val mac = StandIn()
    private val prompt = FakeUnlock()
    private val model = DevicesModel(mac::request, prompt, { ZoneOffset.UTC })

    private val phone = device(1, "Pixel", thisDevice = true)
    private val laptop = device(2, "laptop")
    private val twin = device(3, "laptop")

    @Test
    fun devices_the_list_shows_every_field() {
        val before = Locale.getDefault()
        Locale.setDefault(Locale.US)
        try {
            assertNull(model.devices)
            val paired = 1_767_625_440_000 // 5 January 2026, 15:04 UTC
            live(
                listOf(
                    phone.copy(pairedAt = paired, lastSeen = paired, connected = true),
                    laptop.copy(pairedAt = paired),
                    device(4, "evil\u202ename\n"),
                ),
            )
            val (mine, other, strange) = assertNotNullList(model.devices)

            assertEquals("Pixel", mine.name)
            assertEquals(phone.fingerprint.short, mine.short)
            assertEquals(
                listOf(
                    R.string.devices_this_phone,
                    R.string.devices_connected,
                    R.string.devices_paired,
                    R.string.devices_last_connected,
                ),
                mine.details.map { it.text },
            )
            assertEquals("Jan 5, 2026", mine.details[2].value)
            val seen = checkNotNull(mine.details[3].value)
            assertTrue("Jan 5, 2026" in seen && "3:04" in seen, seen)

            assertEquals(
                listOf(R.string.devices_paired, R.string.devices_never_connected),
                other.details.map { it.text },
            )
            assertEquals("evil\\u{202e}name\\u{a}", strange.name)
        } finally {
            Locale.setDefault(before)
        }
    }

    @Test
    fun devices_revoking_names_the_device() {
        live(listOf(phone, laptop, twin))
        model.choose(rowOf(twin))
        // A tap alone asks nobody.
        assertTrue(prompt.questions.isEmpty())
        model.remove()
        val question = prompt.questions.single()
        assertEquals("laptop", question.device.name)
        assertEquals(twin.fingerprint.short, question.device.short)

        // The list changes meanwhile. What the sheet showed is what goes.
        model.refresh()
        mac.list(listOf(phone, laptop))
        assertEquals(twin.fingerprint, model.chosen?.fingerprint)
        question.step(UnlockStep.Succeeded)
        assertNull(model.chosen)
        assertEquals(ControlOp.RevokeDevice(twin.fingerprint), mac.one().op)
        assertEquals(twin.fingerprint, model.removing)
        mac.answer(ControlResult.Revoked)
        assertNull(model.removing)
        assertNull(model.notice)
        mac.list(listOf(phone, laptop))

        revoke(laptop)
        mac.answer(ControlResult.Error(ErrorCode.NO_SUCH_DEVICE, "no such device"))
        assertEquals(DevicesNotice.Ours(R.string.devices_gone_already), model.notice)
        mac.list(listOf(phone, laptop))

        revoke(laptop)
        mac.answer(ControlResult.Error(ErrorCode.BUSY, "the disk is full"))
        assertEquals(DevicesNotice.FromMac("the disk is full"), model.notice)
        mac.list(listOf(phone, laptop))
    }

    @Test
    fun devices_an_unknown_answer_is_looked_up_in_the_list() {
        live(listOf(phone, laptop))
        for ((after, said) in listOf(
            listOf(phone, laptop) to R.string.devices_unknown_there,
            listOf(phone) to R.string.devices_unknown_gone,
        )) {
            // An older list that is still on its way says nothing about it.
            model.refresh()
            val older = mac.take()
            revoke(laptop)
            mac.take().reply(Answer.Unknown)
            older.answer(ControlResult.Devices(listOf(phone, laptop)))
            assertEquals(DevicesNotice.Ours(R.string.devices_unknown), model.notice)
            mac.list(after)
            assertEquals(
                DevicesNotice.Ours(said, "laptop (${laptop.fingerprint.short})"),
                model.notice,
            )
            model.refresh()
            mac.list(listOf(phone, laptop))
        }
    }

    @Test
    fun devices_nothing_is_sent_without_the_fingerprint() {
        live(listOf(phone, laptop, twin))

        // No screen lock: not even a question.
        prompt.hasScreenLock = false
        model.choose(rowOf(laptop))
        model.remove()
        assertTrue(model.needsScreenLock)
        assertTrue(prompt.questions.isEmpty())
        prompt.hasScreenLock = true

        // An unknown finger leaves the question open, and an end ends it.
        model.remove()
        assertEquals(false, model.needsScreenLock)
        val ended = prompt.questions.last()
        ended.step(UnlockStep.Failed)
        assertNothingSent()
        ended.step(UnlockStep.Ended)
        assertNothingSent()
        // Too late.
        ended.step(UnlockStep.Succeeded)
        assertNothingSent()

        // The sheet is closed.
        model.remove()
        val closed = prompt.questions.last()
        model.dismiss()
        assertTrue(closed.isTakenBack)
        closed.step(UnlockStep.Succeeded)
        assertNothingSent()

        // The answer to an older question, while a newer one is open.
        model.choose(rowOf(twin))
        model.remove()
        closed.step(UnlockStep.Succeeded)
        ended.step(UnlockStep.Succeeded)
        assertNothingSent()

        // The screen is left, or the app goes to the background.
        val left = prompt.questions.last()
        model.withdraw()
        assertTrue(left.isTakenBack)
        left.step(UnlockStep.Succeeded)
        assertNothingSent()

        // No connection at the moment of the yes: not now, and not later either.
        model.remove()
        model.connection(LinkState.Reconnecting(LinkProblem.Lost, null))
        prompt.questions.last().step(UnlockStep.Succeeded)
        assertNothingSent()
        assertEquals(DevicesNotice.Ours(R.string.devices_not_sent), model.notice)
        model.connection(LinkState.Live)
        mac.list(listOf(phone, laptop, twin))
        assertNothingSent()

        // A wrong finger leaves the question open: the right one still counts, once.
        model.choose(rowOf(laptop))
        model.remove()
        val tried = prompt.questions.last()
        tried.step(UnlockStep.Failed)
        tried.step(UnlockStep.Succeeded)
        assertEquals(listOf<ControlOp>(ControlOp.RevokeDevice(laptop.fingerprint)), mac.revoked)
    }

    @Test
    fun devices_the_mac_is_asked_once() {
        live(listOf(phone, laptop, twin))
        model.choose(rowOf(laptop))
        model.remove()
        model.remove()
        val question = prompt.questions.single()
        question.step(UnlockStep.Succeeded)
        question.step(UnlockStep.Succeeded)
        // While it goes on, nothing else can be removed.
        model.choose(rowOf(twin))
        model.remove()
        assertEquals(1, prompt.questions.size)
        assertEquals(listOf<ControlOp>(ControlOp.RevokeDevice(laptop.fingerprint)), mac.revoked)
    }

    @Test
    fun devices_this_phone_hears_of_no_failure_when_it_removes_itself() {
        for (answer in listOf(Answer.Result(ControlResult.Revoked), Answer.Unknown)) {
            val mac = StandIn()
            val model = DevicesModel(mac::request, prompt)
            model.connection(LinkState.Live)
            mac.list(listOf(phone, laptop))
            model.choose(checkNotNull(model.devices).first())
            assertEquals(true, model.chosen?.isThis)
            model.remove()
            prompt.questions.last().step(UnlockStep.Succeeded)
            mac.take().reply(answer)
            // No failure, and nothing more to ask: the pairing screens come by themselves.
            assertNull(model.notice)
            assertTrue(mac.open.isEmpty())
        }
    }

    private fun assertNothingSent() = assertEquals(emptyList(), mac.revoked)

    private fun <T> assertNotNullList(list: List<T>?) = checkNotNull(list)

    private fun live(devices: List<DeviceInfo>) {
        model.connection(LinkState.Live)
        mac.list(devices)
    }

    private fun rowOf(device: DeviceInfo) =
        checkNotNull(model.devices).single { it.fingerprint == device.fingerprint }

    private fun revoke(device: DeviceInfo) {
        model.choose(rowOf(device))
        model.remove()
        prompt.questions.last().step(UnlockStep.Succeeded)
    }
}

internal fun device(number: Int, name: String, thisDevice: Boolean = false) = DeviceInfo(
    Fingerprint.ofKey(byteArrayOf(number.toByte())),
    name,
    pairedAt = 0,
    lastSeen = null,
    connected = false,
    thisDevice = thisDevice,
)

/** Keeps each question, so that the test can answer it at any time. */
internal class FakeUnlock : Unlock {
    class Question(val device: DeviceRow, val step: (UnlockStep) -> Unit) {
        var isTakenBack = false
    }

    override var hasScreenLock = true
    val questions = mutableListOf<Question>()

    override fun ask(device: DeviceRow, onStep: (UnlockStep) -> Unit): () -> Unit {
        val question = Question(device, onStep)
        questions += question
        return { question.isTakenBack = true }
    }
}

/** Keeps what was asked until the test answers it. */
private class StandIn {
    class Request(val op: ControlOp, private val onAnswer: (Answer) -> Unit) {
        fun reply(answer: Answer) = onAnswer(answer)

        fun answer(result: ControlResult) = reply(Answer.Result(result))
    }

    val open = mutableListOf<Request>()
    val revoked = mutableListOf<ControlOp>()

    fun request(op: ControlOp, onAnswer: (Answer) -> Unit) {
        if (op is ControlOp.RevokeDevice) revoked += op
        open += Request(op, onAnswer)
    }

    fun one(): Request = open.single()

    /** The oldest that waits, which then no longer does. */
    fun take(): Request = open.removeAt(0)

    fun answer(result: ControlResult) = take().answer(result)

    fun list(devices: List<DeviceInfo>) {
        assertEquals(ControlOp.ListDevices, open.first().op)
        answer(ControlResult.Devices(devices))
    }
}

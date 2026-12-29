package dev.jackpilot.android.audit

import dev.jackpilot.android.R
import dev.jackpilot.android.service.Answer
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.session.LinkProblem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.wire.AuditDevice
import dev.jackpilot.core.wire.AuditEntry
import dev.jackpilot.core.wire.AuditSession
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.DeviceInfo
import dev.jackpilot.core.wire.ErrorCode
import java.time.ZoneOffset
import java.util.Locale
import kotlin.test.AfterTest
import kotlin.test.BeforeTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The audit screen against a stand-in for `Connection.request` that pages as the daemon does. */
class AuditModelTest {
    private val mac = LogStandIn()
    private val model = AuditModel(mac::request) { ZoneOffset.UTC }

    private val phone = key(1)
    private val laptop = key(2)
    private val session = AuditSession("s-1", "login-fix")
    private lateinit var locale: Locale

    @BeforeTest
    fun english() {
        locale = Locale.getDefault()
        Locale.setDefault(Locale.US)
    }

    @AfterTest
    fun restore() = Locale.setDefault(locale)

    @Test
    fun audit_screen_pages_have_no_gap_and_no_repeat() {
        repeat(1000) { mac.write("connected") }
        val written = mac.ids()
        live()
        assertEquals(written.take(100), ids())

        // Two quick calls for the same page.
        val before = mac.asked
        model.sees(ids()[90], ids()[99])
        model.sees(ids()[92], ids()[99])
        assertEquals(before + 1, mac.asked)

        // It fails: what is there stays, and nothing is asked until the reader says so.
        mac.take().reply(Answer.Unknown)
        assertEquals(written.take(100), ids())
        assertEquals(Failure(Load.Older), model.failure)
        model.sees(ids()[90], ids()[99])
        assertEquals(before + 1, mac.asked)
        model.retry()
        mac.page()
        assertNull(model.failure)
        assertEquals(written.take(200), ids())

        // To the end, while the Mac writes on.
        val seen = scrollDown { mac.write("connected") }
        assertEquals(written, seen)
        assertEquals(written, ids())

        // And only now the new ones, from the top.
        model.startAnew()
        mac.page()
        assertEquals(mac.ids().take(100), ids())
        assertTrue(ids().first() > written.first())
    }

    @Test
    fun audit_screen_holds_no_more_than_2000_entries_and_loads_them_again() {
        repeat(4500) { mac.write("connected") }
        val written = mac.ids()
        live()
        val down = scrollDown {
            assertTrue(ids().size <= MOST_ENTRIES)
            mac.write("connected")
        }
        assertEquals(written, down)
        assertTrue(model.hasNewer)

        val up = scrollUp { assertTrue(ids().size <= MOST_ENTRIES) }
        assertEquals(written.asReversed(), up)
        assertEquals(false, model.hasNewer)
        assertEquals(written.first(), ids().first())
    }

    @Test
    fun audit_screen_holds_no_more_than_its_limit_in_bytes() {
        val long = "a".repeat(1 shl 20)
        repeat(60) { mac.write("prompt", by = phone, session = session, text = long) }
        val written = mac.ids()
        val bytes = mac.log.associate { it.id to bytesOf(it) }
        fun withinLimit() {
            // The newest page is held also while it is not in the list.
            val apart = if (model.hasNewer) bytes.getValue(written.first()) else 0
            val held = apart + ids().sumOf { bytes.getValue(it) }
            assertTrue(held <= MOST_BYTES, "$held bytes")
        }
        live()
        assertEquals(written, scrollDown(::withinLimit))
        // Fifteen fit, and the newest page, which is kept apart, is the sixteenth at most.
        assertTrue(ids().size in 10..15, "${ids().size}")
        assertEquals(written.asReversed(), scrollUp(::withinLimit))
    }

    @Test
    fun audit_screen_starts_anew_when_the_log_is_another_one() {
        repeat(300) { mac.write("connected") }
        live()
        mac.log.clear()
        mac.write("log_created")
        model.sees(ids()[90], ids()[99])
        mac.take().answer(ControlResult.Error(ErrorCode.BAD_FRAME, "no entry begins there"))
        mac.page()
        assertTrue(model.isAnotherLog)
        assertEquals(mac.ids(), ids())
    }

    @Test
    fun audit_screen_shows_nothing_of_the_old_log_when_the_new_one_does_not_come() {
        repeat(300) { mac.write("connected") }
        live()
        mac.log.clear()
        mac.write("log_created")
        model.sees(ids()[90], ids()[99])
        mac.take().answer(ControlResult.Error(ErrorCode.BAD_FRAME, "no entry begins there"))
        mac.take().reply(Answer.Unknown)
        assertNull(model.rows)
        assertTrue(model.isAnotherLog)
        assertEquals(Failure(Load.Anew), model.failure)
        model.retry()
        mac.page()
        assertEquals(mac.ids(), ids())
    }

    @Test
    fun audit_screen_pages_on_after_newer_entries_did_not_come() {
        repeat(300) { mac.write("connected") }
        val written = mac.ids()
        live()
        model.startAnew()
        mac.take().reply(Answer.NotSent)
        model.connection(LinkState.Reconnecting(LinkProblem.Lost, null))
        model.connection(LinkState.Live)
        model.sees(ids()[92], ids()[99])
        mac.page()
        assertEquals(written.take(200), ids())
    }

    @Test
    fun audit_screen_keeps_what_is_there_when_a_page_does_not_come() {
        assertNull(model.rows)
        live()
        assertEquals(emptyList(), ids())
        repeat(3) { mac.write("connected") }
        model.startAnew()
        mac.take().reply(Answer.NotSent)
        assertEquals(Failure(Load.Anew), model.failure)
        model.retry()
        mac.page()
        val shown = ids()

        model.startAnew()
        mac.take().answer(ControlResult.Error(ErrorCode.BUSY, "the disk\u202eis full"))
        assertEquals(Failure(Load.Anew, "the disk\\u{202e}is full"), model.failure)
        assertEquals(shown, ids())

        // An id that comes twice is shown once.
        mac.log.add(0, mac.log.first())
        model.retry()
        mac.page()
        assertEquals(shown, ids())

        // A lost connection by itself asks nothing.
        val asked = mac.asked
        model.connection(LinkState.Reconnecting(LinkProblem.Lost, null))
        model.connection(LinkState.Live)
        assertEquals(asked, mac.asked)
    }

    @Test
    fun audit_screen_names_the_device_of_each_entry() {
        mac.write("log_created", ts = 0)
        mac.write("paired", by = phone, byName = "Pixel")
        mac.write("connected", by = laptop, byName = "evil\u202ename")
        mac.write("refused_key", by = key(3), byName = null)
        mac.write("unreadable", ts = 0)
        mac.write("stopped", by = phone, session = session, ts = DAY + 3_600_000)
        live()
        val rows = assertNotNull(model.rows)
        assertEquals(
            listOf(
                Who.Phone,
                null,
                Who.Device(null, key(3).short),
                Who.Device("evil\\u{202e}name", laptop.short),
                Who.Phone,
                Who.Mac,
            ),
            rows.map { it.who },
        )
        assertEquals("login-fix", rows[0].session)
        // The one that can't be read has no time, and stands under a neighbour's day.
        assertNull(rows[1].time)
        assertEquals(
            listOf("Jan 2, 1970", null, "Jan 1, 1970", null, null, null),
            rows.map { it.day },
        )
        assertTrue("1:00" in assertNotNull(rows[0].time))
        assertEquals(
            listOf(
                R.string.audit_stopped,
                R.string.audit_unreadable,
                R.string.audit_refused_key,
                R.string.audit_connected,
                R.string.audit_paired,
                R.string.audit_log_created,
            ),
            rows.map { it.what.text },
        )
    }

    @Test
    fun audit_screen_shows_approval_denial_and_answer() {
        mac.write("prompt", by = phone, session = session, text = "run the tests")
        mac.write("approved", by = phone, session = session)
        mac.write("denied", by = laptop, byName = "laptop", session = session)
        mac.write("answered", session = session)
        mac.write("interrupt", by = phone, session = session)
        // The Mac denied it by itself, for the phone that pressed Stop.
        val stop = "Jack was asked to stop"
        mac.write("denied", by = phone, session = session, reason = stop)
        mac.write("answered", by = phone, session = session, reason = stop)
        live()
        val rows = assertNotNull(model.rows)
        assertEquals(
            listOf(
                R.string.audit_denied_after_stop,
                R.string.audit_denied_after_stop,
                R.string.audit_interrupt,
                R.string.audit_answered,
                R.string.audit_denied,
                R.string.audit_approved,
                R.string.audit_prompt,
            ),
            rows.map { it.what.text },
        )
        assertEquals(
            listOf(
                Who.Phone,
                Who.Phone,
                Who.Phone,
                Who.Mac,
                Who.Device("laptop", laptop.short),
                Who.Phone,
                Who.Phone,
            ),
            rows.map { it.who },
        )
        assertTrue(rows.all { it.session == "login-fix" && !it.isQuiet })
    }

    @Test
    fun audit_screen_names_what_was_renamed_and_removed() {
        mac.write("renamed", session = session, newName = "login-done")
        mac.write("revoked", device = AuditDevice("laptop", laptop))
        mac.write("refused_keys_left_out", count = 7, last = key(3).short)
        live()
        val (left, removed, renamed) = assertNotNull(model.rows).map { it.what }
        assertEquals(listOf("login-fix", "login-done"), renamed.args)
        assertEquals(listOf("laptop (${laptop.short})"), removed.args)
        assertEquals(R.plurals.audit_refused_keys_left_out to 7, left.plural to left.count)
    }

    @Test
    fun audit_screen_shows_an_unknown_action() {
        mac.write("rewound\u202e" + "x".repeat(200), by = phone)
        live()
        val row = assertNotNull(model.rows).single()
        val word = assertNotNull(row.what.asIs)
        assertTrue(word.startsWith("rewound\\u{202e}x"), word)
        assertTrue(word.length < 80)
        assertTrue(row.isQuiet)
        assertEquals(Who.Phone, row.who)
    }

    @Test
    fun audit_screen_shows_the_full_command_on_a_tap() {
        // Longer than one piece, with a line end, and with a character of two halves at a cut.
        val text = "cargo test\n" + "a".repeat(PIECE * 2 - 12) + "\uD83D\uDE00" + "b".repeat(5000)
        mac.write("prompt", by = phone, byName = "Pixel", session = session, text = text)
        live()
        assertNull(model.sheet)
        model.choose(ids().single())
        val sheet = assertNotNull(model.sheet)
        assertEquals(text, sheet.pieces.joinToString(""))
        assertTrue(sheet.pieces.all { it.length in 1..PIECE })
        assertTrue(sheet.pieces.none { it.last().isHighSurrogate() })
        val facts = sheet.facts.associate { it.label to it.value }
        assertEquals(phone.toString(), facts[R.string.audit_fact_fingerprint])
        assertEquals("s-1", facts[R.string.audit_fact_session_id])
        assertEquals("login-fix", facts[R.string.audit_fact_session])
        model.dismiss()
        assertNull(model.sheet)
        assertEquals("a\n\tb\\u{202e}", readable("a\n\tb\u202e"))
    }

    private fun live() {
        model.connection(LinkState.Live)
        mac.devices(listOf(DeviceInfo(phone, "Pixel", 0, 0, connected = true, thisDevice = true)))
        mac.page()
    }

    private fun ids() = model.rows.orEmpty().map { it.id }

    /** Reads to the end with eight rows in sight, and returns every entry in the order it came. */
    private fun scrollDown(each: () -> Unit): List<Long> = scroll(1, each)

    private fun scrollUp(each: () -> Unit): List<Long> = scroll(-1, each)

    private fun scroll(step: Int, each: () -> Unit): List<Long> {
        val seen = LinkedHashSet<Long>()
        var at = if (step > 0) ids().first() else ids().last()
        while (true) {
            var shown = ids()
            assertEquals(shown.size, shown.toSet().size)
            val index = shown.indexOf(at)
            assertTrue(index >= 0, "the entry in sight was let go")
            val first = if (step > 0) index else maxOf(index - 7, 0)
            val last = if (step > 0) minOf(index + 7, shown.lastIndex) else index
            val inSight = shown.subList(first, last + 1)
            seen.addAll(if (step > 0) inSight else inSight.asReversed())
            val from = shown[first]
            val to = shown[last]
            var pages = 0
            while (true) {
                model.sees(from, to)
                if (mac.open.isEmpty()) break
                assertTrue(pages++ < 5, "pages come and go while the reader stays")
                mac.page()
                each()
            }
            shown = ids()
            val next = shown.indexOf(at) + step
            if (next !in shown.indices) return seen.toList()
            at = shown[next]
        }
    }
}

private const val DAY = 86_400_000L

private fun key(number: Int) = Fingerprint.ofKey(byteArrayOf(number.toByte()))

/** Keeps what was asked until the test answers it. */
private class LogStandIn {
    class Request(val op: ControlOp, private val onAnswer: (Answer) -> Unit) {
        fun reply(answer: Answer) = onAnswer(answer)

        fun answer(result: ControlResult) = reply(Answer.Result(result))
    }

    /** Newest first. */
    val log = mutableListOf<AuditEntry>()
    val open = mutableListOf<Request>()

    /** How many pages were asked for. */
    var asked = 0
        private set

    private var lastId = 0L

    fun request(op: ControlOp, onAnswer: (Answer) -> Unit) {
        if (op is ControlOp.ListAudit) asked++
        open += Request(op, onAnswer)
    }

    fun write(
        action: String,
        by: Fingerprint? = null,
        byName: String? = "Pixel",
        session: AuditSession? = null,
        text: String? = null,
        ts: Long = 1000,
        newName: String? = null,
        device: AuditDevice? = null,
        count: Long? = null,
        last: String? = null,
        reason: String? = null,
    ) {
        lastId += 10
        log.add(
            0,
            AuditEntry(
                lastId,
                ts,
                action,
                by = by?.let { AuditDevice(byName, it) },
                session = session,
                device = device,
                text = text,
                newName = newName,
                count = count,
                last = last,
                reason = reason,
            ),
        )
    }

    fun ids() = log.map { it.id }

    fun take(): Request = open.removeAt(0)

    fun devices(devices: List<DeviceInfo>) {
        assertEquals(ControlOp.ListDevices, open.first().op)
        take().answer(ControlResult.Devices(devices))
    }

    /** As the daemon: at most 100, and fewer where they pass 256 KiB, but at least one. */
    fun page() {
        val request = take()
        val op = request.op as ControlOp.ListAudit
        // The cursor means something to the daemon only.
        val older = log.filter { entry -> op.before?.let { entry.id < it - 7 } ?: true }
        val page = mutableListOf<AuditEntry>()
        var bytes = 0L
        for (entry in older.take((op.limit ?: 50).toInt().coerceIn(1, 100))) {
            bytes += bytesOf(entry)
            if (page.isNotEmpty() && bytes > 256 shl 10) break
            page += entry
        }
        val next = page.lastOrNull()?.takeIf { page.size < older.size }?.let { it.id + 7 }
        request.answer(ControlResult.Audit(page, next))
    }
}

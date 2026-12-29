package dev.jackpilot.android.audit

import androidx.annotation.PluralsRes
import androidx.annotation.StringRes
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.jackpilot.android.R
import dev.jackpilot.android.service.Answer
import dev.jackpilot.android.ui.components.isUnseen
import dev.jackpilot.android.ui.components.shown
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.wire.AuditDevice
import dev.jackpilot.core.wire.AuditEntry
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.ErrorCode
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle

/** The most that is held in memory: entries, and the bytes of their texts. */
internal const val MOST_ENTRIES = 2000
internal const val MOST_BYTES = 16L shl 20

/** The most characters of a long text that are drawn as one. */
internal const val PIECE = 4000

private const val PAGE = 100L

/** At most this many rows from an end of the list, the page beyond it is asked for. */
private const val NEAR = 3

private const val LONGEST_MESSAGE = 200

private const val UNREADABLE = "unreadable"

internal sealed interface Who {
    data object Phone : Who

    data object Mac : Who

    /** [name] is safe to show. A device that was refused may have none. */
    data class Device(val name: String?, val short: String) : Who
}

/** What an entry says: a text of ours, with a [count] for a plural, or the Mac's own word [asIs]. */
internal data class Words(
    @StringRes val text: Int = 0,
    val args: List<String> = emptyList(),
    @PluralsRes val plural: Int = 0,
    val count: Int = 0,
    val asIs: String? = null,
)

/** @property day the heading above this row. Null if the row above has the same one. */
internal data class AuditRow(
    val id: Long,
    val day: String?,
    val time: String?,
    val who: Who?,
    val what: Words,
    val session: String?,
) {
    val isQuiet: Boolean get() = what.asIs != null
}

/** One line of the sheet. [isExact] is for keys and ids, which are compared letter by letter. */
internal data class Fact(@StringRes val label: Int, val value: String, val isExact: Boolean = false)

/** All that one entry has. [pieces] are its full text, cut so that no part is too long to draw. */
internal data class AuditSheet(val row: AuditRow, val facts: List<Fact>, val pieces: List<String>)

internal enum class Load {
    /** From the newest entry, in place of what is there. */
    Anew,
    Older,

    /** A page that was let go and that the reader comes back to. */
    Newer,
}

/** @property message the Mac's own words, if it said why */
internal data class Failure(val load: Load, val message: String? = null)

/**
 * The audit log: pages from the Mac, newest first, of which a stretch without a gap is held. It only
 * reads, and keeps nothing once the screen is gone. Main thread only.
 *
 * The newest page is never let go: asked for again, it would hold entries written meanwhile. Every
 * other page stays the same when asked for with the same `before`.
 *
 * @param request calls back once, on the main thread
 */
internal class AuditModel(
    private val request: (ControlOp, (Answer) -> Unit) -> Unit,
    private val zone: () -> ZoneId = ZoneId::systemDefault,
) {
    private class Page(val before: Long?, val entries: List<AuditEntry>, val next: Long?) {
        val bytes = entries.sumOf(::bytesOf)
    }

    private var isLive = false

    /** Null until the first page has come. */
    var rows by mutableStateOf<List<AuditRow>?>(null)
        private set

    var isLoading by mutableStateOf(false)
        private set

    var failure by mutableStateOf<Failure?>(null)
        private set

    /** Newer pages than the first one shown were let go. */
    var hasNewer by mutableStateOf(false)
        private set

    /** The list was thrown away because the log is another one. */
    var isAnotherLog by mutableStateOf(false)
        private set

    /** How often the list has started anew, to scroll to its top. */
    var starts by mutableStateOf(0)
        private set

    var sheet by mutableStateOf<AuditSheet?>(null)
        private set

    private val pages = ArrayDeque<Page>()
    private var newest: Page? = null

    /** The `before` of each page that was let go above the list, without the newest page. */
    private val above = ArrayList<Long?>()

    private var mine: Fingerprint? = null
    private var isAskingWho = false

    fun connection(state: LinkState) {
        val wasLive = isLive
        isLive = state == LinkState.Live
        if (!isLive || wasLive) return
        askWho()
        if (rows == null) load(Load.Anew)
    }

    /** The reader sees the entries from [first] to [last]. */
    fun sees(first: Long, last: Long) {
        val shown = rows ?: return
        val failed = failure?.load
        val top = shown.indexOfFirst { it.id == first }
        val bottom = shown.indexOfFirst { it.id == last }
        if (top < 0 || bottom < 0) return
        // Less where few entries are held, as long prompts make it: with both ends near at once,
        // the two pages would push each other out for as long as the reader stays.
        val near = ((shown.size - (bottom - top + 1)) / 2 - 1).coerceIn(0, NEAR)
        if (bottom >= shown.lastIndex - near && pages.last().next != null && failed != Load.Older) {
            load(Load.Older)
        } else if (top <= near && hasNewer && failed != Load.Newer) {
            load(Load.Newer)
        }
    }

    fun retry() {
        failure?.let { load(it.load) }
    }

    fun startAnew() {
        isAnotherLog = false
        load(Load.Anew)
    }

    fun choose(id: Long) {
        val entry = held().firstOrNull { it.id == id } ?: return
        val row = rows?.firstOrNull { it.id == id } ?: return
        sheet = AuditSheet(row, factsOf(entry, row), piecesOf(entry.text.orEmpty()))
    }

    fun dismiss() {
        sheet = null
    }

    /** All that is in memory, also the newest page while it is not in the list. */
    private fun held(): Sequence<AuditEntry> {
        val apart = newest.takeIf { hasNewer }?.entries.orEmpty()
        return apart.asSequence() + pages.asSequence().flatMap { it.entries }
    }

    /** One at a time. */
    private fun load(load: Load) {
        if (isLoading) return
        val before = when (load) {
            Load.Anew -> null
            Load.Older -> pages.lastOrNull()?.next ?: return
            Load.Newer -> above.lastOrNull() ?: return
        }
        isLoading = true
        if (failure?.load == load || load == Load.Anew) failure = null
        request(ControlOp.ListAudit(before, PAGE)) { answer ->
            isLoading = false
            val result = (answer as? Answer.Result)?.result
            when {
                result is ControlResult.Audit -> take(load, before, result)
                result is ControlResult.Error && result.code == ErrorCode.BAD_FRAME &&
                    before != null -> {
                    forget()
                    isAnotherLog = true
                    load(Load.Anew)
                }
                else -> failure = Failure(
                    load,
                    (result as? ControlResult.Error)?.let { shown(it.message, LONGEST_MESSAGE) },
                )
            }
        }
    }

    /** Nothing of the log that was read is shown or held any more. */
    private fun forget() {
        pages.clear()
        above.clear()
        newest = null
        hasNewer = false
        rows = null
    }

    private fun take(load: Load, before: Long?, result: ControlResult.Audit) {
        if (load == Load.Anew) {
            forget()
            failure = null
            starts++
        }
        val known = held().mapTo(HashSet()) { it.id }
        // A `next` that leads back to where it came from would be asked for without end.
        val page = Page(
            before,
            result.entries.filter { known.add(it.id) },
            result.next.takeIf { it != before },
        )
        when (load) {
            Load.Anew -> {
                newest = page
                pages.add(page)
            }
            Load.Older -> {
                pages.add(page)
                while (isTooMuch() && pages.size > 1) {
                    val gone = pages.removeFirst()
                    if (gone === newest) hasNewer = true else above.add(gone.before)
                }
            }
            Load.Newer -> {
                above.removeAt(above.lastIndex)
                pages.addFirst(page)
                while (isTooMuch() && pages.size > 1) pages.removeLast()
                if (above.isEmpty()) {
                    newest?.let { pages.addFirst(it) }
                    hasNewer = false
                }
            }
        }
        rebuild()
        // Nothing new to see, so the reader can't come near the end of it.
        if (page.entries.isEmpty() && page.next != null && load != Load.Newer) load(Load.Older)
    }

    private fun isTooMuch(): Boolean {
        val apart = newest.takeIf { hasNewer }
        val entries = pages.sumOf { it.entries.size } + (apart?.entries?.size ?: 0)
        val bytes = pages.sumOf { it.bytes } + (apart?.bytes ?: 0)
        return entries > MOST_ENTRIES || bytes > MOST_BYTES
    }

    private fun askWho() {
        if (mine != null || isAskingWho) return
        isAskingWho = true
        request(ControlOp.ListDevices) { answer ->
            isAskingWho = false
            val result = (answer as? Answer.Result)?.result as? ControlResult.Devices
            val found = result?.devices?.firstOrNull { it.thisDevice } ?: return@request
            mine = found.fingerprint
            if (rows != null) rebuild()
        }
    }

    private fun rebuild() {
        val entries = pages.flatMap { it.entries }
        // An entry that can't be read has no time: it stands under the day of its neighbour.
        var day = entries.firstOrNull { it.action != UNREADABLE }?.let { dayOf(it.ts) }
        var heading: String? = null
        rows = entries.map { entry ->
            val isReadable = entry.action != UNREADABLE
            if (isReadable) day = dayOf(entry.ts)
            val new = day.takeIf { it != heading }
            heading = day
            AuditRow(
                id = entry.id,
                day = new,
                time = if (isReadable) timeOf(entry.ts) else null,
                who = if (isReadable) whoOf(entry.by) else null,
                what = wordsOf(entry),
                session = entry.session?.let { shown(it.name) },
            )
        }
    }

    private fun whoOf(by: AuditDevice?): Who = when {
        by == null -> Who.Mac
        by.fingerprint == mine -> Who.Phone
        else -> Who.Device(by.name?.let { shown(it) }, by.fingerprint.short)
    }

    private fun wordsOf(entry: AuditEntry): Words = when (entry.action) {
        "log_created" -> Words(R.string.audit_log_created)
        "paired" -> Words(R.string.audit_paired)
        "pairing_refused" -> Words(R.string.audit_pairing_refused)
        "connected" -> Words(R.string.audit_connected)
        "refused_key" -> Words(R.string.audit_refused_key)
        "refused_keys_left_out" -> Words(
            plural = R.plurals.audit_refused_keys_left_out,
            count = entry.count?.coerceIn(0, Int.MAX_VALUE.toLong())?.toInt() ?: 0,
        )
        "started" -> Words(R.string.audit_started)
        "resumed" -> Words(R.string.audit_resumed)
        "stopped" -> Words(R.string.audit_stopped)
        "renamed" -> Words(
            R.string.audit_renamed,
            listOf(shown(entry.session?.name.orEmpty()), shown(entry.newName.orEmpty())),
        )
        "prompt" -> Words(R.string.audit_prompt)
        "approved" -> Words(R.string.audit_approved)
        // With a reason, nobody has answered by hand.
        "denied" -> Words(
            if (entry.reason == null) R.string.audit_denied else R.string.audit_denied_after_stop,
        )
        "answered" -> Words(
            if (entry.reason == null) R.string.audit_answered else R.string.audit_denied_after_stop,
        )
        "interrupt" -> Words(R.string.audit_interrupt)
        "revoked" -> entry.device?.let {
            val name = it.name?.let { name -> "${shown(name)} (${it.fingerprint.short})" }
            Words(R.string.audit_revoked, listOf(name ?: it.fingerprint.short))
        } ?: Words(R.string.audit_revoked_unknown)
        UNREADABLE -> Words(R.string.audit_unreadable)
        else -> Words(asIs = shown(entry.action))
    }

    private fun factsOf(entry: AuditEntry, row: AuditRow): List<Fact> = buildList {
        if (row.time != null) add(Fact(R.string.audit_fact_time, "${dayOf(entry.ts)}, ${row.time}"))
        entry.by?.let {
            it.name?.let { name -> add(Fact(R.string.audit_fact_device, shown(name))) }
            add(Fact(R.string.audit_fact_fingerprint, it.fingerprint.toString(), isExact = true))
        }
        entry.session?.let {
            add(Fact(R.string.audit_fact_session, shown(it.name)))
            add(Fact(R.string.audit_fact_session_id, shown(it.id), isExact = true))
        }
        entry.newName?.let { add(Fact(R.string.audit_fact_new_name, shown(it))) }
        entry.device?.let {
            it.name?.let { name -> add(Fact(R.string.audit_fact_removed, shown(name))) }
            val key = it.fingerprint.toString()
            add(Fact(R.string.audit_fact_removed_fingerprint, key, isExact = true))
        }
        entry.reason?.let { add(Fact(R.string.audit_fact_reason, shown(it, LONGEST_MESSAGE))) }
        entry.last?.let { add(Fact(R.string.audit_fact_last, shown(it), isExact = true)) }
    }

    private fun dayOf(millis: Long): String =
        DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM).format(at(millis))

    private fun timeOf(millis: Long): String =
        DateTimeFormatter.ofLocalizedTime(FormatStyle.SHORT).format(at(millis))

    private fun at(millis: Long) = Instant.ofEpochMilli(millis).atZone(zone())
}

/** The bytes of all of an entry's texts, as UTF-8. */
internal fun bytesOf(entry: AuditEntry): Long = with(entry) {
    listOfNotNull(
        action, text, newName, reason, last, by?.name, device?.name, session?.id, session?.name,
    ).sumOf(::utf8Length)
}

private fun utf8Length(text: String): Long {
    var length = 0L
    for (char in text) {
        length += when {
            char.code < 0x80 -> 1
            char.code < 0x800 || char.isSurrogate() -> 2
            else -> 3
        }
    }
    return length
}

/** Cut at a line end where there is one, and never through a character. */
internal fun piecesOf(text: String): List<String> = buildList {
    var start = 0
    while (start < text.length) {
        var end = minOf(start + PIECE, text.length)
        if (end < text.length) {
            val line = text.lastIndexOf('\n', end - 1)
            if (line >= start + PIECE / 2) {
                end = line + 1
            } else if (text[end - 1].isHighSurrogate()) {
                end--
            }
        }
        add(text.substring(start, end))
        start = end
    }
}

/**
 * A piece of a text for the screen. Line ends and tabs stay; any other sign that can't be seen is
 * written as its number, in case the Mac has not done so.
 */
internal fun readable(piece: String): String = buildString {
    for (point in piece.codePoints()) {
        if (point != '\n'.code && point != '\t'.code && isUnseen(point)) {
            append("\\u{${point.toString(16)}}")
        } else {
            appendCodePoint(point)
        }
    }
}

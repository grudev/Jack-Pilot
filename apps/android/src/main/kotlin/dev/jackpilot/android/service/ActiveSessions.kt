package dev.jackpilot.android.service

import android.content.Context
import android.content.SharedPreferences
import android.os.SystemClock
import androidx.core.content.edit
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.SessionInfo
import java.time.Duration

/**
 * The sessions that are a reason to stay connected: those that this phone has started, resumed or
 * opened, for as long as they run.
 *
 * - They go by their id, so a new name changes nothing.
 * - Only the Mac ends one: with a list that no longer has it running, with the answer to a stop, or
 *   in the open chat. An answer that does not come ends nothing.
 * - One that has ended is forgotten. If somebody else resumes it, this phone has to open it again,
 *   unless its chat is open and hears of it.
 * - One that was stopped and resumed before the Mac was asked again has never ended for this phone.
 * - A start or resume whose answer was lost may run all the same. A list decides: after a start, the
 *   sessions that are new in that project and run are taken for it. The Mac lists a session as
 *   running only when Jack has answered, so a list without it says something only after
 *   [LONGEST_START].
 *
 * They are stored, for when Android ends the process. Main thread only.
 *
 * @param clock goes on while the phone sleeps
 */
internal class ActiveSessions(
    private val preferences: SharedPreferences,
    private val clock: () -> Duration,
) {
    /**
     * Starts whose answer was lost.
     *
     * @property before the sessions that were known when the first of them was asked for
     * @property until when a list without a new session says that there is none
     */
    private class LostStart(val projects: Set<String>, val before: Set<String>, val until: Duration)

    private var mac: Fingerprint? = null

    /** Each with the number of the latest question at the time when it was known to run. */
    private val running = LinkedHashMap<String, Int>()

    /** Starts and resumes without an answer yet. */
    private val starting = mutableSetOf<Any>()
    private var lostStart: LostStart? = null

    /** Those in [running] whose resume got no answer, and until when "stopped" says nothing. */
    private val lostResumes = mutableMapOf<String, Duration>()
    private var question = 0

    /** The newest list, and which question it answers. */
    private var listed = emptySet<String>()
    private var known = emptySet<String>()
    private var listedAt = 0
    private var isNew = false

    /** Also while the Mac has not answered to a start, which can take more than a minute. */
    val isActive: Boolean
        get() = running.isNotEmpty() || starting.isNotEmpty() || lostStart != null

    /** Whether one became active while the app was in use, and not only from what was stored. */
    val hasNew: Boolean get() = isNew && running.isNotEmpty()

    /** Whether only a list can say how it is. The open chat says it for the session [heard]. */
    fun needsList(heard: String?): Boolean =
        lostStart != null || running.keys.any { it != heard || it in lostResumes }

    /** Goes back to what was stored for this Mac. What belongs to another one is forgotten. */
    fun belongTo(mac: Fingerprint) {
        if (this.mac == mac) return
        // Reading one by one throws if a value has another type.
        val saved = preferences.all
        fun texts(key: String): Set<String> =
            (saved[key] as? Set<*>)?.filterIsInstance<String>().orEmpty().toSet()

        val ids = texts(SESSIONS)
        val resumes = texts(LOST_RESUMES)
        val projects = texts(LOST_STARTS)
        val before = texts(BEFORE)
        val isSame = saved[MAC] == mac.toString()
        clear()
        this.mac = mac
        if (!isSame) return
        ids.forEach { running[it] = question }
        // The clock may have begun anew, so they get the whole time again.
        val until = clock() + LONGEST_START
        for (id in resumes) if (id in running) lostResumes[id] = until
        if (projects.isNotEmpty()) lostStart = LostStart(projects, before, until)
        store()
    }

    fun clear() {
        mac = null
        running.clear()
        starting.clear()
        lostStart = null
        lostResumes.clear()
        listed = emptySet()
        known = emptySet()
        isNew = false
        store()
    }

    /** Call it when a request goes out, and the function that it returns with the answer. */
    fun asked(op: ControlOp): (Answer) -> Unit = when (op) {
        is ControlOp.StartSession -> {
            val before = known + running.keys
            askedToStart { lostStart(op.project, before) }
        }
        is ControlOp.ResumeSession -> askedToStart { lostResume(op.session) }
        is ControlOp.StopSession -> askedToStop(op.session)
        ControlOp.ListSessions -> askedForList()
        else -> { _ -> }
    }

    private fun askedToStart(onLost: () -> Unit): (Answer) -> Unit {
        val mine = Any()
        starting += mine
        return { answer ->
            if (starting.remove(mine)) {
                if (answer == Answer.Unknown) onLost() else started(resultOf(answer))
            }
        }
    }

    private fun lostStart(project: String, before: Set<String>) {
        val earlier = lostStart
        lostStart = LostStart(
            earlier?.projects.orEmpty() + project,
            earlier?.before ?: before,
            clock() + LONGEST_START,
        )
        store()
    }

    private fun lostResume(session: String) {
        running[session] = question
        lostResumes[session] = clock() + LONGEST_START
        store()
    }

    private fun askedToStop(session: String): (Answer) -> Unit {
        val number = ++question
        return { answer ->
            if (resultOf(answer) == ControlResult.Stopped) {
                lostResumes -= session
                end(number) { it == session }
            }
        }
    }

    private fun askedForList(): (Answer) -> Unit {
        val number = ++question
        val now = clock()
        return { answer ->
            (resultOf(answer) as? ControlResult.Sessions)?.let { list(it.sessions, number, now) }
        }
    }

    /** Its chat was opened. Whether it runs is known from the list that the user tapped on. */
    fun opened(session: String) {
        if (session in listed) runs(session)
    }

    /** From the open chat. */
    fun heard(session: String, runs: Boolean) {
        // While a resume goes on, the chat still has the end before it.
        if (runs) runs(session) else end { it == session && it !in lostResumes }
    }

    private fun started(result: ControlResult?) {
        val session = when (result) {
            is ControlResult.Started -> result.session
            is ControlResult.Resumed -> result.session
            else -> return
        }
        if (session.running) runs(session.session)
    }

    /** @param now when it was asked for */
    private fun list(sessions: List<SessionInfo>, number: Int, now: Duration) {
        // An older list that comes late.
        if (number < listedAt) return
        listedAt = number
        listed = sessions.filter { it.running }.mapTo(HashSet()) { it.session }
        known = sessions.mapTo(HashSet()) { it.session }
        listed.filter { it in lostResumes }.forEach(::runs)
        findLostStart(sessions, now)
        end(number) { it !in listed && now >= (lostResumes[it] ?: now) }
    }

    private fun findLostStart(sessions: List<SessionInfo>, now: Duration) {
        val lost = lostStart ?: return
        val found = sessions.filter {
            it.running && it.project in lost.projects && it.session !in lost.before
        }
        if (found.isEmpty() && now < lost.until) return
        lostStart = null
        store()
        found.forEach { runs(it.session) }
    }

    private fun runs(session: String) {
        val wasLost = lostResumes.remove(session) != null
        val isAdded = session !in running
        running[session] = question
        if (!isAdded && !wasLost) return
        isNew = true
        store()
    }

    /** What was known only after question [number] was asked is newer than its answer. */
    private fun end(number: Int = Int.MAX_VALUE, isOver: (String) -> Boolean) {
        if (!running.entries.removeAll { it.value < number && isOver(it.key) }) return
        lostResumes.keys.retainAll(running.keys)
        if (running.isEmpty()) isNew = false
        store()
    }

    private fun store() = preferences.edit {
        clear()
        val mac = mac ?: return@edit
        val lost = lostStart
        if (running.isEmpty() && lost == null) return@edit
        putString(MAC, mac.toString())
        putStringSet(SESSIONS, running.keys.toSet())
        if (lostResumes.isNotEmpty()) putStringSet(LOST_RESUMES, lostResumes.keys.toSet())
        if (lost != null) {
            putStringSet(LOST_STARTS, lost.projects)
            putStringSet(BEFORE, lost.before)
        }
    }

    private fun resultOf(answer: Answer) = (answer as? Answer.Result)?.result

    companion object {
        private const val MAC = "mac"
        private const val SESSIONS = "sessions"
        private const val LOST_RESUMES = "lost_resumes"
        private const val LOST_STARTS = "lost_starts"
        private const val BEFORE = "before"

        /** Longer than the Mac waits for Jack, with what it does before that. */
        val LONGEST_START: Duration = Duration.ofMinutes(3)

        fun of(context: Context) = ActiveSessions(
            context.getSharedPreferences("active_sessions", Context.MODE_PRIVATE),
        ) { Duration.ofMillis(SystemClock.elapsedRealtime()) }
    }
}

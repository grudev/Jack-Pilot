package dev.jackpilot.android.home

import androidx.annotation.StringRes
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.ViewModel
import dev.jackpilot.android.R
import dev.jackpilot.android.service.Answer
import dev.jackpilot.android.ui.components.shown
import dev.jackpilot.core.session.LinkProblem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.OfflineReason
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.SessionInfo

/** As much of the Mac's own words as the screen shows. */
private const val LONGEST_MESSAGE = 200

/** Why something did not work. */
internal sealed interface Notice {
    data class Ours(@StringRes val text: Int) : Notice

    data class FromMac(val text: String) : Notice
}

/** A folder that was chosen on the Mac, and how many sessions run in it. */
internal data class Project(val name: String, val running: Int)

internal sealed interface HomeSheet {
    data class Start(val project: String) : HomeSheet

    data class Rename(val session: String) : HomeSheet

    /** Nothing is stopped without this question. */
    data class Stop(val session: String, val name: String) : HomeSheet
}

/** What the Mac is doing with a session right now. */
internal enum class SessionAction { Resume, Stop, Rename }

/** Why the actions are off. Null when they are not. */
@StringRes
internal fun whyOff(connection: LinkState): Int? = when (connection) {
    LinkState.Live -> null
    LinkState.Connecting -> R.string.home_off_connecting
    is LinkState.Reconnecting -> if (connection.problem == LinkProblem.WrongKey) {
        R.string.home_off_wrong_key
    } else {
        R.string.home_off_trying
    }
    LinkState.WrongVersion -> R.string.home_off_version
    is LinkState.Offline -> if (connection.reason == OfflineReason.NoNetwork) {
        R.string.home_off_network
    } else {
        R.string.home_off
    }
    LinkState.NotPaired -> R.string.home_off
}

/**
 * The home screen: what the Mac has, and what the user asks of it. It lives on through a rotation, so
 * that a request that takes long is not sent twice. Main thread only.
 *
 * @param request calls back once, on the main thread
 */
class HomeModel internal constructor(
    private val request: (ControlOp, (Answer) -> Unit) -> Unit,
) : ViewModel() {
    var isLive by mutableStateOf(false)
        private set

    /** Null until the Mac has said. */
    private var folders by mutableStateOf<List<String>?>(null)
    private var list by mutableStateOf<List<SessionInfo>?>(null)

    /** Running ones first, then the newest first. */
    internal val sessions: List<SessionInfo>?
        get() = list?.distinctBy { it.session }
            ?.sortedWith(
                compareByDescending<SessionInfo> { it.running }.thenByDescending { it.startedAt },
            )

    internal val projects: List<Project>?
        get() = folders?.distinct()?.map { folder ->
            Project(folder, list.orEmpty().count { it.running && it.project == folder })
        }

    internal var sheet by mutableStateOf<HomeSheet?>(null)
        private set

    /** What did not work and has no sheet to say it in. */
    internal var notice by mutableStateOf<Notice?>(null)
        private set

    /**
     * Whether fresh lists show that [notice] is not true any more. Only lists that were asked for
     * after [saidAt] can show that.
     */
    private var isPast: () -> Boolean = { false }
    private var saidAt = 0

    internal var startName by mutableStateOf("")
        private set
    internal var startProblem by mutableStateOf<Notice?>(null)
        private set

    /** The project in which a session is being started. One at a time. */
    internal var starting by mutableStateOf<String?>(null)
        private set

    internal var newName by mutableStateOf("")
        private set
    internal var renameProblem by mutableStateOf<Notice?>(null)
        private set

    internal var actions by mutableStateOf(emptyMap<String, SessionAction>())
        private set

    /** Answers from before [forget] belong to another Mac. */
    private var generation = 0
    private var asked = 0
    private var shownFolders = 0
    private var shownList = 0

    fun connection(state: LinkState) {
        val wasLive = isLive
        isLive = state == LinkState.Live
        if (isLive && !wasLive) refresh()
    }

    /** Asks for both lists. The old ones stay until the new ones come. */
    fun refresh() {
        if (!isLive) return
        val turn = ++asked
        ask(ControlOp.ListProjects) { answer ->
            val result = (answer as? Answer.Result)?.result
            if (result is ControlResult.Projects && turn > shownFolders) {
                shownFolders = turn
                folders = result.projects
                dropPastNotice()
            }
            if (result is ControlResult.Error) tellListError(result)
        }
        ask(ControlOp.ListSessions) { answer ->
            val result = (answer as? Answer.Result)?.result
            if (result is ControlResult.Sessions && turn > shownList) {
                shownList = turn
                list = result.sessions
                dropPastNotice()
            }
            if (result is ControlResult.Error) tellListError(result)
        }
    }

    /** The Mac is gone from this phone. */
    fun forget() {
        generation++
        isLive = false
        folders = null
        list = null
        sheet = null
        notice = null
        startName = ""
        startProblem = null
        starting = null
        newName = ""
        renameProblem = null
        actions = emptyMap()
    }

    fun closeNotice() {
        notice = null
    }

    fun dismiss() {
        sheet = null
    }

    fun openStart(project: String) {
        val running = starting
        if (running == null) {
            if (!isLive) return
            startName = ""
            startProblem = null
        }
        // While one start goes on, this is the sheet that shows it.
        sheet = HomeSheet.Start(running ?: project)
    }

    fun typeStartName(text: String) {
        if (starting != null) return
        startName = text
        startProblem = null
    }

    fun start() {
        val project = (sheet as? HomeSheet.Start)?.project ?: return
        if (!isLive || starting != null) return
        val checked = checkName(startName)
        startProblem = checked.problem?.let(Notice::Ours)
        if (startProblem != null) return
        starting = project
        notice = null
        val before = list?.map { it.session }?.toSet()
        ask(ControlOp.StartSession(project, checked.name.ifEmpty { null })) { answer ->
            starting = null
            val problem = problem(answer, R.string.home_start_unknown) {
                it is ControlResult.Started
            }
            val isOpen = sheet is HomeSheet.Start
            if (problem == null) {
                if (isOpen) sheet = null
            } else if (isOpen) {
                startProblem = problem
            } else {
                // After a broken connection, a new session in the folder is the one.
                val isUnknown = problem == Notice.Ours(R.string.home_start_unknown)
                tell(problem) {
                    isUnknown && before != null &&
                        list.orEmpty().any { it.project == project && it.session !in before }
                }
            }
            refresh()
        }
    }

    fun openRename(session: SessionInfo) {
        if (!isLive) return
        newName = session.name
        renameProblem = null
        sheet = HomeSheet.Rename(session.session)
    }

    fun typeNewName(text: String) {
        newName = text
        renameProblem = null
    }

    fun rename() {
        val session = (sheet as? HomeSheet.Rename)?.session ?: return
        if (!isLive || session in actions) return
        val checked = checkName(newName)
        val wrong = checked.problem ?: R.string.home_name_empty.takeIf { checked.name.isEmpty() }
        renameProblem = wrong?.let(Notice::Ours)
        if (wrong != null) return
        val op = ControlOp.RenameSession(session, checked.name)
        act(session, SessionAction.Rename, op, { it is ControlResult.Renamed }) { problem ->
            val isOpen = sheet == HomeSheet.Rename(session)
            if (problem == null) {
                if (isOpen) sheet = null
            } else if (isOpen) {
                renameProblem = problem
            } else {
                tell(problem) { find(session)?.name == checked.name }
            }
        }
    }

    fun resume(session: SessionInfo) {
        if (!isLive || session.running || session.session in actions) return
        val op = ControlOp.ResumeSession(session.session)
        act(session.session, SessionAction.Resume, op, { it is ControlResult.Resumed }) {
            tell(it) { find(session.session)?.running == true }
        }
    }

    fun askStop(session: SessionInfo) {
        if (!isLive || !session.running) return
        sheet = HomeSheet.Stop(session.session, session.name)
    }

    fun stop() {
        val session = (sheet as? HomeSheet.Stop)?.session ?: return
        if (!isLive || session in actions) return
        sheet = null
        val op = ControlOp.StopSession(session)
        act(session, SessionAction.Stop, op, { it is ControlResult.Stopped }) {
            tell(it) { find(session)?.running != true }
        }
    }

    private fun act(
        session: String,
        action: SessionAction,
        op: ControlOp,
        isDone: (ControlResult) -> Boolean,
        then: (Notice?) -> Unit,
    ) {
        actions = actions + (session to action)
        notice = null
        ask(op) { answer ->
            actions = actions - session
            val unknown = if (action == SessionAction.Resume) {
                R.string.home_start_unknown
            } else {
                R.string.home_unknown
            }
            then(problem(answer, unknown, isDone))
            refresh()
        }
    }

    private fun tell(problem: Notice?, isPast: () -> Boolean) {
        notice = problem
        saidAt = asked
        // "There's no connection" is past as soon as the Mac answers again.
        this.isPast = if (problem == Notice.Ours(R.string.home_not_sent)) ({ true }) else isPast
    }

    /** Past when both lists have come again. */
    private fun tellListError(error: ControlResult.Error) =
        tell(fromMac(error)) { shownFolders > saidAt }

    private fun dropPastNotice() {
        if (notice != null && shownList > saidAt && isPast()) notice = null
    }

    private fun find(session: String) = list?.find { it.session == session }

    private fun ask(op: ControlOp, then: (Answer) -> Unit) {
        val mine = generation
        request(op) { if (mine == generation) then(it) }
    }

    /** Null if it is done. An answer of another kind says nothing about that. */
    private fun problem(
        answer: Answer,
        @StringRes unknown: Int,
        isDone: (ControlResult) -> Boolean,
    ): Notice? = when (answer) {
        Answer.NotSent -> Notice.Ours(R.string.home_not_sent)
        Answer.Unknown -> Notice.Ours(unknown)
        is Answer.Result -> when (val result = answer.result) {
            is ControlResult.Error -> fromMac(result)
            else -> if (isDone(result)) null else Notice.Ours(unknown)
        }
    }

    private fun fromMac(error: ControlResult.Error) =
        Notice.FromMac(shown(error.message, LONGEST_MESSAGE))
}

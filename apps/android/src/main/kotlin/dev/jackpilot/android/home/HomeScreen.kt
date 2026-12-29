package dev.jackpilot.android.home

import androidx.annotation.StringRes
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import dev.jackpilot.android.R
import dev.jackpilot.android.net.Cause
import dev.jackpilot.android.notify.DeviceCards
import dev.jackpilot.android.notify.Notifier
import dev.jackpilot.android.service.Answer
import dev.jackpilot.android.ui.components.ButtonKind
import dev.jackpilot.android.ui.components.ConnectionBanner
import dev.jackpilot.android.ui.components.InlineIcon
import dev.jackpilot.android.ui.components.JackButton
import dev.jackpilot.android.ui.components.JackIcons
import dev.jackpilot.android.ui.components.JackSheet
import dev.jackpilot.android.ui.components.JackTextField
import dev.jackpilot.android.ui.components.JackTopBar
import dev.jackpilot.android.ui.components.ListRow
import dev.jackpilot.android.ui.components.OfflineBanner
import dev.jackpilot.android.ui.components.shown
import dev.jackpilot.android.ui.components.statusOf
import dev.jackpilot.android.ui.components.whyOff
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackSizes
import dev.jackpilot.android.ui.theme.JackType
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.SessionInfo
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.delay

/** How often the lists are asked for while the screen is in front. */
private val AGAIN = 15.seconds

@Composable
internal fun HomeScreen(
    model: HomeModel,
    connection: LinkState,
    cause: Cause?,
    onChat: (SessionInfo) -> Unit,
    onDevices: () -> Unit,
    onAudit: () -> Unit,
    onAddress: () -> Unit,
    @StringRes refused: Int? = null,
    notifier: Notifier? = null,
    onPush: (() -> Unit)? = null,
) {
    LaunchedEffect(model, connection) { model.connection(connection) }
    val owner = LocalLifecycleOwner.current
    LaunchedEffect(model, owner) {
        owner.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            while (true) {
                model.refresh()
                delay(AGAIN)
            }
        }
    }
    Column(
        Modifier
            .fillMaxSize()
            .background(JackColors.Screen),
    ) {
        JackTopBar(
            stringResource(R.string.home_title),
            statusOf(connection),
            actions = { TopMenu(onDevices, onAudit, onPush) },
        )
        Column(
            modifier = Modifier
                .weight(1f)
                // Before the scrolling, so that no row passes under the navigation buttons.
                .navigationBarsPadding()
                .verticalScroll(rememberScrollState())
                // Clear of what is at the sides, such as the camera in landscape.
                .windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal))
                .padding(horizontal = 14.dp, vertical = 16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            cause?.let { ConnectionBanner(it, onAddress = onAddress) }
            notifier?.let { DeviceCards(it, onDevices) }
            model.notice?.let { NoticeText(it, model::closeNotice) }
            Projects(model)
            Sessions(model, notifier, onChat)
            refused?.let {
                Text(stringResource(it), color = JackColors.SecondaryText, style = JackType.Small)
            }
        }
    }
    StartSheet(model, connection, cause)
    RenameSheet(model, connection, cause)
    StopSheet(model, connection, cause)
}

@Composable
private fun TopMenu(onDevices: () -> Unit, onAudit: () -> Unit, onPush: (() -> Unit)?) {
    Menu(stringResource(R.string.home_menu), enabled = true) { close ->
        MenuItem(R.string.devices_title) {
            close()
            onDevices()
        }
        MenuItem(R.string.audit_title) {
            close()
            onAudit()
        }
        if (onPush != null) {
            MenuItem(R.string.push_title) {
                close()
                onPush()
            }
        }
    }
}

@Composable
private fun Menu(description: String, enabled: Boolean, items: @Composable (() -> Unit) -> Unit) {
    var isOpen by rememberSaveable { mutableStateOf(false) }
    Box {
        IconButton(
            onClick = { isOpen = true },
            modifier = Modifier.size(JackSizes.TouchTarget),
            enabled = enabled,
        ) {
            val tint = if (enabled) JackColors.Text else JackColors.SecondaryText
            InlineIcon(JackIcons.More, description, tint, size = 22.sp)
        }
        DropdownMenu(expanded = isOpen && enabled, onDismissRequest = { isOpen = false }) {
            items { isOpen = false }
        }
    }
}

@Composable
private fun MenuItem(text: Int, onClick: () -> Unit) {
    DropdownMenuItem(
        text = { Text(stringResource(text), style = JackType.Body) },
        onClick = onClick,
    )
}

@Composable
private fun Projects(model: HomeModel) {
    Heading(R.string.home_projects)
    val projects = model.projects
    if (projects == null) {
        if (model.isLive) Paragraph(stringResource(R.string.home_asking))
        return
    }
    if (projects.isEmpty()) Paragraph(stringResource(R.string.home_no_projects))
    for (project in projects) {
        val detail = if (project.running == 0) {
            stringResource(R.string.home_project_idle)
        } else {
            pluralStringResource(R.plurals.home_project_sessions, project.running, project.running)
        }
        // A tap does nothing without a connection, unless it shows a start that goes on.
        ListRow(
            shown(project.name),
            { model.openStart(project.name) },
            detail = detail,
            enabled = model.isLive || model.starting != null,
        )
    }
}

@Composable
private fun Sessions(model: HomeModel, notifier: Notifier?, onChat: (SessionInfo) -> Unit) {
    val sessions = model.sessions ?: return
    Heading(R.string.home_sessions)
    if (sessions.isEmpty()) Paragraph(stringResource(R.string.home_no_sessions))
    for (session in sessions) {
        // An open menu stays with its session when the order changes.
        key(session.session) { SessionRow(model, notifier, session, onChat) }
    }
}

@Composable
private fun SessionRow(
    model: HomeModel,
    notifier: Notifier?,
    session: SessionInfo,
    onChat: (SessionInfo) -> Unit,
) {
    val action = model.actions[session.session]
    val state = stringResource(
        when (action) {
            SessionAction.Resume -> R.string.home_starting
            SessionAction.Stop -> R.string.home_stopping
            SessionAction.Rename -> R.string.home_renaming
            null -> if (session.running) R.string.home_running else R.string.home_stopped
        },
    )
    val name = shown(session.name)
    val isMuted = notifier != null && session.session in notifier.muted
    val detail = stringResource(R.string.home_session_detail, shown(session.project), state)
    Row(verticalAlignment = Alignment.CenterVertically) {
        ListRow(
            name,
            { onChat(session) },
            Modifier.weight(1f),
            detail = if (isMuted) stringResource(R.string.notify_muted, detail) else detail,
        )
        Menu(
            stringResource(R.string.home_session_menu, name),
            enabled = model.isLive && action == null,
        ) { close ->
            MenuItem(R.string.home_rename) {
                close()
                model.openRename(session)
            }
            if (session.running) {
                MenuItem(R.string.home_stop) {
                    close()
                    model.askStop(session)
                }
            } else {
                MenuItem(R.string.home_resume) {
                    close()
                    model.resume(session)
                }
            }
            if (notifier != null) {
                MenuItem(if (isMuted) R.string.notify_unmute else R.string.notify_mute) {
                    close()
                    notifier.mute(session.session, !isMuted)
                }
            }
        }
    }
}

@Composable
private fun StartSheet(model: HomeModel, connection: LinkState, cause: Cause?) {
    val project = (model.sheet as? HomeSheet.Start)?.project
    val isStarting = model.starting != null
    JackSheet(
        visible = project != null,
        title = stringResource(R.string.home_start_title, shown(last(project).orEmpty())),
        onDismiss = model::dismiss,
        actions = {
            WideButton(R.string.home_start, model::start, enabled = model.isLive && !isStarting)
        },
    ) {
        JackTextField(
            model.startName,
            model::typeStartName,
            stringResource(R.string.home_name),
            hint = stringResource(R.string.home_name_lock_screen) + "\n" +
                stringResource(R.string.home_name_empty_picks),
            error = model.startProblem?.let { textOf(it) },
            enabled = !isStarting,
            onDone = model::start,
        )
        if (isStarting) Status(stringResource(R.string.home_starting))
        whyOff(connection, cause)?.let { OfflineBanner(stringResource(it)) }
    }
}

@Composable
private fun RenameSheet(model: HomeModel, connection: LinkState, cause: Cause?) {
    val session = (model.sheet as? HomeSheet.Rename)?.session
    val isBusy = model.actions[session] != null
    JackSheet(
        visible = session != null,
        title = stringResource(R.string.home_rename_title),
        onDismiss = model::dismiss,
        actions = {
            WideButton(R.string.home_rename, model::rename, enabled = model.isLive && !isBusy)
        },
    ) {
        JackTextField(
            model.newName,
            model::typeNewName,
            stringResource(R.string.home_name),
            hint = stringResource(R.string.home_name_lock_screen),
            error = model.renameProblem?.let { textOf(it) },
            enabled = !isBusy,
            onDone = model::rename,
        )
        whyOff(connection, cause)?.let { OfflineBanner(stringResource(it)) }
    }
}

@Composable
private fun StopSheet(model: HomeModel, connection: LinkState, cause: Cause?) {
    val stop = model.sheet as? HomeSheet.Stop
    JackSheet(
        visible = stop != null,
        title = stringResource(R.string.home_stop_title, shown(last(stop?.name).orEmpty())),
        onDismiss = model::dismiss,
        actions = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                WideButton(R.string.home_stop, model::stop, model.isLive, ButtonKind.Deny)
                WideButton(R.string.action_cancel, model::dismiss)
            }
        },
    ) {
        Paragraph(stringResource(R.string.home_stop_text))
        whyOff(connection, cause)?.let { OfflineBanner(stringResource(it)) }
    }
}

/** The last [value] that was there, for a sheet that is still moving away. */
@Composable
internal fun <T : Any> last(value: T?): T? {
    val kept = remember { mutableListOf(value) }
    if (value != null) kept[0] = value
    return kept[0]
}

@Composable
private fun textOf(notice: Notice): String = when (notice) {
    is Notice.Ours -> stringResource(notice.text)
    is Notice.FromMac -> notice.text
}

@Composable
private fun NoticeText(notice: Notice, onClose: () -> Unit) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(JackPairs.Deny.container, JackShapes.Row),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            textOf(notice),
            modifier = Modifier
                .weight(1f)
                .semantics { liveRegion = LiveRegionMode.Polite }
                .padding(start = 15.dp, top = 12.dp, bottom = 12.dp),
            color = JackPairs.Deny.content,
            style = JackType.Body,
        )
        IconButton(onClick = onClose, modifier = Modifier.size(JackSizes.TouchTarget)) {
            InlineIcon(
                JackIcons.Cross,
                stringResource(R.string.home_notice_close),
                JackPairs.Deny.content,
            )
        }
    }
}

@Composable
private fun Heading(text: Int) = Text(
    stringResource(text),
    modifier = Modifier.semantics { heading() },
    color = JackColors.Text,
    style = JackType.BodyStrong,
)

@Composable
private fun Paragraph(text: String) = Text(text, color = JackColors.Text, style = JackType.Body)

/** Also read out when it appears. */
@Composable
private fun Status(text: String) = Text(
    text,
    modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
    color = JackColors.Text,
    style = JackType.Body,
)

@Composable
private fun WideButton(
    text: Int,
    onClick: () -> Unit,
    enabled: Boolean = true,
    kind: ButtonKind = ButtonKind.Main,
) = JackButton(stringResource(text), onClick, Modifier.fillMaxWidth(), kind, enabled)

@Preview
@Composable
private fun HomeScreenPreview() {
    val session = SessionInfo("s1", "login-fix", "shop-api", 1, running = true, seq = 0)
    val model = HomeModel { op, answer ->
        when (op) {
            ControlOp.ListProjects -> ControlResult.Projects(listOf("shop-api", "notes-sync"))
            ControlOp.ListSessions -> ControlResult.Sessions(listOf(session))
            else -> null
        }?.let { answer(Answer.Result(it)) }
    }
    model.connection(LinkState.Live)
    JackPilotTheme {
        HomeScreen(model, LinkState.Live, null, {}, {}, {}, {})
    }
}

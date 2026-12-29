package dev.jackpilot.android.push

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import androidx.activity.compose.LocalActivity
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
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.layout
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import dev.jackpilot.android.R
import dev.jackpilot.android.net.Cause
import dev.jackpilot.android.service.Connection
import dev.jackpilot.android.ui.components.ButtonKind
import dev.jackpilot.android.ui.components.ConnectionBanner
import dev.jackpilot.android.ui.components.InlineIcon
import dev.jackpilot.android.ui.components.JackButton
import dev.jackpilot.android.ui.components.JackIcons
import dev.jackpilot.android.ui.components.JackTopBar
import dev.jackpilot.android.ui.components.shown
import dev.jackpilot.android.ui.components.statusOf
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackType
import dev.jackpilot.core.session.LinkState

/** What the screen shows of a [Registration]. The phone's own address is not in it: it is secret. */
internal data class PushState(
    val server: String?,
    val isOn: Boolean,
    val isRegistered: Boolean,
    val problem: PushProblem?,
    val app: PushApp,
) {
    /** Push is on, and the app that received for us is gone. */
    val isGone: Boolean get() = isOn && (!app.isThere || problem == PushProblem.Gone)

    /** The Mac can push to this phone. */
    val isDone: Boolean get() = isOn && isRegistered && problem == null && !isGone

    /** The address that the Mac has is on its server, and somebody receives there. */
    val isServerChecked: Boolean get() = isOn && isRegistered && !isGone

    /** The button to switch on or to try again. Null where it could do nothing. */
    @get:StringRes
    val onButton: Int?
        get() = when {
            isDone || isOn && !app.isThere -> null
            isOn && !isGone -> R.string.push_try_again
            else -> R.string.push_switch_on
        }

    /** What the last step says. */
    @get:StringRes
    val words: Int
        get() = when {
            isGone -> R.string.push_gone
            // None could at the last try, and now one is there: step 1 says so.
            problem == PushProblem.NoApp && app.isThere -> R.string.push_off
            problem != null -> problem.text
            !isOn -> R.string.push_off
            isDone -> R.string.push_on
            else -> R.string.push_waiting
        }
}

/** The way to push, step by step. The app opens neither a shop nor a link by itself. */
@Composable
internal fun PushScreen(onBack: () -> Unit) {
    val context = LocalContext.current
    val activity = LocalActivity.current
    val registration = Push.registration(context)
    var app by remember { mutableStateOf(PushApp(isThere = false)) }
    // The steps are done in other apps, and then the person comes back.
    LifecycleEventEffect(Lifecycle.Event.ON_RESUME) { app = Push.appOn(context) }
    LaunchedEffect(registration.isOn) { app = Push.appOn(context) }
    PushScreen(
        PushState(
            registration.server,
            registration.isOn,
            registration.isRegistered,
            registration.problem,
            app,
        ),
        Connection.state,
        Connection.cause,
        onCopy = { copy(context, it) },
        onSwitchOn = { activity?.let { switchOn(it, registration) } },
        onSwitchOff = registration::switchOff,
        onBack = onBack,
    )
}

private fun switchOn(activity: Activity, registration: Registration) =
    Push.choose(activity) { found ->
        if (found) registration.switchOn() else registration.noApp()
    }

private fun copy(context: Context, server: String) =
    context.getSystemService(ClipboardManager::class.java)
        .setPrimaryClip(ClipData.newPlainText(null, server))

@Composable
internal fun PushScreen(
    state: PushState,
    connection: LinkState,
    cause: Cause?,
    onCopy: (String) -> Unit,
    onSwitchOn: () -> Unit,
    onSwitchOff: () -> Unit,
    onBack: () -> Unit,
) {
    Column(
        Modifier
            .fillMaxSize()
            .background(JackColors.Screen),
    ) {
        JackTopBar(
            stringResource(R.string.push_title),
            statusOf(connection),
            onBack = onBack,
            keepsHeight = true,
        )
        // Only grows. If it went with the banner, a page at its end would slide down.
        var below by remember { mutableIntStateOf(0) }
        // Before the scrolling, so that nothing passes under the navigation buttons.
        Box(Modifier.weight(1f).navigationBarsPadding()) {
            Page(state, connection, onCopy, onSwitchOn, onSwitchOff, below)
            cause?.let {
                BannerBelow(it, Modifier.align(Alignment.BottomCenter)) { height ->
                    below = maxOf(below, height)
                }
            }
        }
    }
}

/** @param below the room in pixels to leave at the end, so that a banner hides nothing for good */
@Composable
private fun Page(
    state: PushState,
    connection: LinkState,
    onCopy: (String) -> Unit,
    onSwitchOn: () -> Unit,
    onSwitchOff: () -> Unit,
    below: Int,
) = Column(
    modifier = Modifier
        .fillMaxSize()
        .verticalScroll(rememberScrollState())
        .windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal))
        .padding(horizontal = 14.dp, vertical = 16.dp)
        .padding(bottom = with(LocalDensity.current) { below.toDp() }),
    verticalArrangement = Arrangement.spacedBy(12.dp),
) {
    Paragraph(stringResource(R.string.push_intro))
    val server = state.server
    if (server != null) {
        Steps(state, server, onCopy)
        SwitchStep(state, connection == LinkState.Live, onSwitchOn, onSwitchOff)
    } else if (connection == LinkState.Live) {
        Paragraph(stringResource(R.string.push_no_server))
    }
}

/** Lies over the end of the page, so that no button moves when it comes or goes. */
@Composable
private fun BannerBelow(cause: Cause, modifier: Modifier, onHeight: (Int) -> Unit) = Box(
    modifier
        .fillMaxWidth()
        .onSizeChanged { onHeight(it.height) }
        .background(JackColors.Screen)
        // A tap on it presses no button that lies under it.
        .pointerInput(Unit) {}
        .windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal))
        .padding(horizontal = 14.dp, vertical = 8.dp)
        // With large letters it could take the whole page. Then it scrolls.
        .layout { banner, room ->
            val placed = banner.measure(room.copy(minHeight = 0, maxHeight = room.maxHeight / 2))
            layout(placed.width, placed.height) { placed.place(0, 0) }
        }
        .verticalScroll(rememberScrollState()),
) {
    ConnectionBanner(cause)
}

@Composable
private fun Steps(state: PushState, server: String, onCopy: (String) -> Unit) {
    Step(1, R.string.push_app_title) {
        Paragraph(stringResource(R.string.push_app_text))
        Check(state.app.isThere, R.string.push_app_done, R.string.push_app_open)
    }
    Step(2, R.string.push_server_title) {
        Paragraph(stringResource(R.string.push_server_text))
        Text(shown(server), color = JackColors.Text, style = JackType.BodyStrong)
        JackButton(stringResource(R.string.push_server_copy), { onCopy(server) })
        // The Mac has only an address that was compared with its server.
        Check(state.isServerChecked, R.string.push_server_done, R.string.push_server_open)
    }
    Step(3, R.string.push_user_title) {
        Paragraph(stringResource(R.string.push_user_text))
        Check(false, R.string.push_user_open, R.string.push_user_open)
    }
    Step(4, R.string.push_battery_title) {
        Paragraph(stringResource(R.string.push_battery_text))
        Check(state.app.mayRunFreely, R.string.push_battery_done, R.string.push_battery_open)
    }
}

@Composable
private fun SwitchStep(
    state: PushState,
    isLive: Boolean,
    onSwitchOn: () -> Unit,
    onSwitchOff: () -> Unit,
) = Step(5, R.string.push_switch_title) {
    val isDone = state.isDone
    val words = state.words
    Column(Modifier.semantics { liveRegion = LiveRegionMode.Polite }) { Check(isDone, words, words) }
    state.onButton?.let {
        JackButton(stringResource(it), onSwitchOn, Modifier.fillMaxWidth(), enabled = isLive)
    }
    // Also without a connection: the Mac hears of it with the next one.
    if (state.isOn) {
        JackButton(
            stringResource(R.string.push_switch_off),
            onSwitchOff,
            Modifier.fillMaxWidth(),
            kind = ButtonKind.Deny,
        )
    }
}

@Composable
private fun Step(number: Int, title: Int, content: @Composable () -> Unit) = Column(
    Modifier
        .fillMaxWidth()
        .background(JackColors.Row, JackShapes.Row)
        .padding(horizontal = 15.dp, vertical = 13.dp),
    verticalArrangement = Arrangement.spacedBy(8.dp),
) {
    Text(
        stringResource(R.string.push_step, number, stringResource(title)),
        modifier = Modifier.semantics { heading() },
        color = JackColors.Text,
        style = JackType.BodyStrong,
    )
    content()
}

/** How to see that a step is done, or that the app has seen it. */
@Composable
private fun Check(isDone: Boolean, done: Int, open: Int) = Row(
    horizontalArrangement = Arrangement.spacedBy(8.dp),
    verticalAlignment = Alignment.CenterVertically,
) {
    if (isDone) InlineIcon(JackIcons.Check, description = null, tint = JackColors.Safe)
    Text(
        stringResource(if (isDone) done else open),
        color = if (isDone) JackColors.Text else JackColors.SecondaryText,
        style = JackType.Small,
    )
}

@Composable
private fun Paragraph(text: String) = Text(text, color = JackColors.Text, style = JackType.Body)

@Preview(heightDp = 1200)
@Composable
private fun PushScreenPreview() {
    val state = PushState(
        "https://ntfy.example.internal", isOn = false, isRegistered = false,
        PushProblem.OtherServer, PushApp(isThere = true),
    )
    JackPilotTheme { PushScreen(state, LinkState.Live, null, {}, {}, {}, {}) }
}

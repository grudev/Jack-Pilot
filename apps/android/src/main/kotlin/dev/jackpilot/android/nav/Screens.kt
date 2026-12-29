package dev.jackpilot.android.nav

import androidx.activity.compose.BackHandler
import androidx.annotation.StringRes
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.Saver
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
import dev.jackpilot.android.audit.AuditScreen
import dev.jackpilot.android.chat.ChatScreen
import dev.jackpilot.android.devices.DevicesScreen
import dev.jackpilot.android.home.AddressModel
import dev.jackpilot.android.home.HomeModel
import dev.jackpilot.android.home.HomeScreen
import dev.jackpilot.android.notify.Target
import dev.jackpilot.android.push.Push
import dev.jackpilot.android.push.PushScreen
import dev.jackpilot.android.service.Connection
import dev.jackpilot.core.session.LinkState

internal sealed interface Screen {
    data object Home : Screen

    data class Chat(val session: String, val name: String) : Screen

    data object Devices : Screen

    data object Audit : Screen

    data object Push : Screen
}

/** The message of a session that a tap on a notification leads to. */
internal class Goal(val session: String, val seq: Long)

/** Under which the saved place of a screen is kept. */
private val Screen.placeKey: String get() = toString()

/** The places of the screens that are in [before] and no longer in [now]. */
internal fun left(before: List<Screen>, now: List<Screen>): List<String> =
    (before - now.toSet()).map { it.placeKey }

/** The screens that are open, the one in front last. Home is always at the bottom. */
internal class Navigator(stack: List<Screen> = listOf(Screen.Home)) {
    var stack by mutableStateOf(stack)
        private set

    val current: Screen get() = stack.last()

    /** Until the chat has taken it over. */
    var goal by mutableStateOf<Goal?>(null)
        private set

    fun open(screen: Screen) {
        // A second tap before the screen has changed.
        if (screen != current) stack = stack + screen
    }

    /** After a tap on a notification. It only shows something. */
    fun go(target: Target) {
        when (target) {
            Target.App -> Unit
            Target.Devices -> open(Screen.Devices)
            is Target.Session -> {
                // The same chat stays as it is, also if the session has another name by now.
                val at = stack.indexOfLast { it is Screen.Chat && it.session == target.id }
                stack = if (at >= 0) {
                    stack.take(at + 1)
                } else {
                    listOf(Screen.Home, Screen.Chat(target.id, target.name))
                }
                goal = Goal(target.id, target.seq)
            }
        }
    }

    fun arrived() {
        goal = null
    }

    fun back() {
        if (stack.size > 1) stack = stack.dropLast(1)
    }

    fun reset() {
        stack = listOf(Screen.Home)
        goal = null
    }

    /** As text, to live through a rotation and the end of the process. */
    fun save(): List<String> = stack.flatMap { screen ->
        when (screen) {
            Screen.Home -> listOf("home")
            is Screen.Chat -> listOf("chat", screen.session, screen.name)
            Screen.Devices -> listOf("devices")
            Screen.Audit -> listOf("audit")
            Screen.Push -> listOf("push")
        }
    }

    companion object {
        fun restore(saved: List<String>): Navigator {
            val words = saved.iterator()
            val stack = buildList {
                while (words.hasNext()) {
                    add(
                        when (words.next()) {
                            "chat" -> Screen.Chat(words.next(), words.next())
                            "devices" -> Screen.Devices
                            "audit" -> Screen.Audit
                            "push" -> Screen.Push
                            else -> Screen.Home
                        },
                    )
                }
            }
            return Navigator(stack.ifEmpty { listOf(Screen.Home) })
        }

        val Saver: Saver<Navigator, Any> = listSaver(save = { it.save() }, restore = ::restore)
    }
}

/**
 * What a paired phone shows.
 *
 * @param refused what does not work without a permission, for the home screen
 */
@Composable
internal fun Screens(
    navigator: Navigator,
    home: HomeModel,
    address: AddressModel,
    connection: LinkState,
    @StringRes refused: Int?,
) {
    // Before the screen, so that what it has open closes first.
    BackHandler(enabled = navigator.stack.size > 1, onBack = navigator::back)
    val screen = navigator.current
    // So that a list keeps its place while another screen is in front of it.
    val places = rememberSaveableStateHolder()
    val push = Push.registration(LocalContext.current)
    // A screen that was left starts afresh: a chat opened again is at its end, not where it was.
    var open by remember { mutableStateOf(navigator.stack) }
    LaunchedEffect(navigator.stack) {
        left(open, navigator.stack).forEach(places::removeState)
        open = navigator.stack
    }
    places.SaveableStateProvider(screen.placeKey) {
        when (screen) {
            Screen.Home -> HomeScreen(
                home,
                connection,
                Connection.causeOf(connection),
                onChat = { navigator.open(Screen.Chat(it.session, it.name)) },
                onDevices = { navigator.open(Screen.Devices) },
                onAudit = { navigator.open(Screen.Audit) },
                onAddress = address::open,
                // Only if the Mac can push.
                onPush = push.server?.let { { navigator.open(Screen.Push) } },
                refused = refused,
                notifier = Connection.notifier,
            )
            is Screen.Chat -> ChatScreen(
                screen.session,
                screen.name,
                address::open,
                navigator::back,
                navigator.goal,
                navigator::arrived,
            )
            Screen.Devices -> DevicesScreen(navigator::back)
            Screen.Audit -> AuditScreen(navigator::back)
            Screen.Push -> PushScreen(navigator::back)
        }
    }
}

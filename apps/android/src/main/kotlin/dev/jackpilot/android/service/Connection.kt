package dev.jackpilot.android.service

import android.app.ForegroundServiceStartNotAllowedException
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.jackpilot.android.chat.OpenSession
import dev.jackpilot.android.chat.SavedPrompts
import dev.jackpilot.android.net.Cause
import dev.jackpilot.android.net.PhoneNetwork
import dev.jackpilot.android.net.causeOf
import dev.jackpilot.android.notify.AndroidTray
import dev.jackpilot.android.notify.DenialEnd
import dev.jackpilot.android.notify.DenyReceiver.Companion.put
import dev.jackpilot.android.notify.Note
import dev.jackpilot.android.notify.NoteButton
import dev.jackpilot.android.notify.Notifier
import dev.jackpilot.android.notify.SavedEvents
import dev.jackpilot.android.push.Push
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.OfflineReason
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.session.TriedAddress
import dev.jackpilot.core.wire.ControlEvent
import dev.jackpilot.core.wire.ControlOp
import java.net.InetAddress
import java.time.Duration

/**
 * The one connection to a Mac, for the screens. [ConnectionService] owns it, and is there while a
 * screen is open or a session is active. Main thread only.
 */
object Connection {
    /** Hears everything, also when no screen is open. */
    interface Observer {
        fun onState(state: LinkState)
        fun onEvent(event: ServiceEvent)
    }

    internal val Off = LinkState.Offline(OfflineReason.Off)

    /**
     * [LinkState.NotPaired] means that the Mac has removed this phone. The connection is forgotten
     * then, and this stays until [open] or [close]. After a restart of the app, [resume] brings it
     * back.
     */
    var state by mutableStateOf<LinkState>(Off)
        internal set

    /** What Android says about the phone's networks. Null until it has. */
    internal var networks by mutableStateOf<List<PhoneNetwork>?>(null)

    /** Where the Mac may be, as it is stored. */
    internal var addresses by mutableStateOf<List<InetAddress>>(emptyList())

    /** Why there is no connection. Null if there is one, or if nobody knows yet. */
    internal val cause: Cause? get() = causeOf(state)

    /** For the connection of a session too. */
    internal fun causeOf(state: LinkState): Cause? = causeOf(state, networks, addresses)

    var observer: Observer? = null

    /** What the app is told apart from a chat. Null until the service is there. */
    internal var notifier by mutableStateOf<Notifier?>(null)

    /** An activity is in front. */
    internal val isInFront: Boolean get() = OpenScreens.isAnyOpen

    /** Whether a session has become active while the app was in use, and one still is. */
    internal var hasNewSession by mutableStateOf(false)

    /** Whether to stay connected without a session. Only a debug build asks, for measurements. */
    internal var isHeld: () -> Boolean = { false }

    internal var service: ConnectionService? = null

    /** Call it when an activity starts, and [screenClosed] when it stops. */
    fun screenOpened(context: Context) {
        OpenScreens.opened(context.applicationContext)
        service?.screenShown()
    }

    fun screenClosed() = OpenScreens.closed()

    /** Call it when an activity comes to the front, also from a question of Android's. */
    fun screenResumed() {
        service?.screenResumed()
    }

    /** What [isHeld] says has changed. */
    internal fun holdChanged() {
        service?.settle()
    }

    /** Without an open screen, the next one connects. */
    fun open(context: Context, connection: SavedConnection) {
        val preferences = SavedConnection.preferences(context)
        val isOther = SavedConnection.load(preferences)?.daemon != connection.daemon
        // While the old Mac can still hear that it has no address of this phone any more.
        if (isOther) Push.registration(context).forget()
        // The old one may not write over what is saved now.
        service?.disconnect()
        // Prompts for one Mac are never shown for another.
        if (isOther) SavedPrompts.clear(SavedPrompts.preferences(context))
        SavedConnection.save(preferences, connection)
        service?.connect()
    }

    /** Goes back to the saved connection, if there is one. */
    fun resume(context: Context) {
        val preferences = SavedConnection.preferences(context)
        if (SavedConnection.load(preferences) != null) {
            // If it is only just being made for the screen, it connects by itself.
            service?.connect()
        } else if (SavedConnection.wasRemoved(preferences)) {
            state = LinkState.NotPaired
        }
    }

    /**
     * Connects for a moment after a push, also without a screen. Android may not allow that, and
     * throws.
     */
    fun look(context: Context) {
        val service = service
        if (service != null) {
            service.look()
        } else if (SavedConnection.load(SavedConnection.preferences(context)) != null) {
            val look = Intent(context, ConnectionService::class.java)
                .setAction(ConnectionService.LOOK)
            context.startForegroundService(look)
        }
    }

    /**
     * Shows what came by push, by the same rules as an event from the connection. Nothing else comes
     * of what a push says. False without a paired Mac.
     */
    internal fun showPushed(context: Context, event: ControlEvent.Attention): Boolean {
        val mac = SavedConnection.load(SavedConnection.preferences(context))?.daemon ?: return false
        // Without the service no chat is open, and the next one reads what is stored now.
        val notifier = notifier
            ?: Notifier(SavedEvents.of(context), AndroidTray(context), NoService)
        notifier.belongTo(mac)
        notifier.hint(event)
        return true
    }

    /** Forgets the Mac, or that it has removed this phone. */
    fun close(context: Context) {
        // Before the connection ends, so that the Mac still hears of it.
        Push.registration(context).forget()
        service?.disconnect()
        SavedConnection.forget(SavedConnection.preferences(context), removed = false)
        SavedPrompts.clear(SavedPrompts.preferences(context))
        ActiveSessions.of(context).clear()
        SavedEvents.of(context).clear()
        AndroidTray(context).takeAwayAll("")
        state = Off
        service?.forget()
    }

    /** Asks the Mac. [onAnswer] is called once, on the main thread. */
    fun request(op: ControlOp, onAnswer: (Answer) -> Unit) {
        val service = service
        if (service == null) onAnswer(Answer.NotSent) else service.request(op, onAnswer)
    }

    /**
     * Tries another address of the Mac. It is kept only if the right key answers there. [onResult] is
     * called once, on the main thread.
     */
    internal fun tryAddress(address: InetAddress, onResult: (TriedAddress) -> Unit) {
        val service = service
        if (service == null) onResult(TriedAddress.NotTried) else service.tryAddress(address, onResult)
    }

    /**
     * The chat of a session, which closes the one that was open. Null without a paired Mac, and
     * until the service has loaded the phone's key: ask again when [state] changes.
     */
    fun openSession(id: String, name: String): OpenSession? = service?.openSession(id, name)

    /** A tap on Deny in a notification. Says there what went wrong, if something does. */
    internal fun deny(context: Context, button: NoteButton.Deny) {
        val service = service
        if (service != null) return service.deny(button)
        val start = Intent(context, ConnectionService::class.java)
            .setAction(ConnectionService.DENY)
            .put(button)
        try {
            context.startForegroundService(start)
        } catch (_: ForegroundServiceStartNotAllowedException) {
            val mac = SavedConnection.load(SavedConnection.preferences(context))?.daemon ?: return
            val events = SavedEvents.of(context)
            events.belongTo(mac)
            val event = events.question(button.event) ?: return
            AndroidTray(context).show(Note.ofSession(event, DenialEnd.NotSent))
        }
    }
}

/** For what is shown while there is neither a connection nor a screen. */
internal object NoService : Notifier.Host {
    override val isInFront = false
    override val openChat: String? = null
    override val turn: String? = null
    override fun isActive(session: String) = false
    override fun request(op: ControlOp, onAnswer: (Answer) -> Unit) = onAnswer(Answer.NotSent)
    override fun after(delay: Duration, task: () -> Unit) = Scheduler.Timer {}
    override fun main(task: () -> Unit) = task()
}

/** Whether opening the app has to connect: nothing else does it in these states. */
internal fun needsNewTry(state: LinkState): Boolean =
    state == Connection.Off || state == LinkState.WrongVersion

/** Keeps the service bound while a screen is open. */
private object OpenScreens {
    /** The next screen opens in this time when the phone is turned, or one follows another. */
    private const val PAUSE_MS = 2_000L

    private val main = Handler(Looper.getMainLooper())
    private var count = 0
    val isAnyOpen get() = count > 0
    private var boundBy: Context? = null
    private val unbind = Runnable {
        boundBy?.unbindService(binding)
        boundBy = null
    }

    fun opened(app: Context) {
        count++
        main.removeCallbacks(unbind)
        if (boundBy != null) return
        boundBy = app
        val service = Intent(app, ConnectionService::class.java)
        app.bindService(service, binding, Context.BIND_AUTO_CREATE)
    }

    fun closed() {
        count--
        if (count == 0) main.postDelayed(unbind, PAUSE_MS)
    }

    /** Only holds on to the service: it is in the same process. */
    private val binding = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, binder: IBinder) = Unit
        override fun onServiceDisconnected(name: ComponentName) = Unit
    }
}

enum class ServiceEvent {
    /** In the foreground now, so it lives on without a screen. */
    Started,

    /** No reason to live on without a screen any more. */
    LeftForeground,

    /** The Mac was away for too long. */
    GivenUp,

    /** Android had ended the process, and started the service again by itself. */
    Restarted,

    /** Android did not let the service run in the foreground. */
    NotAllowed,

    /** The phone's key can't be used, so there is nothing to connect with. */
    NoKey,

    /** The user closed the app in the list of recent apps. The service goes on. */
    TaskRemoved,

    NewNetwork,
    NetworkLost,

    /** Another machine has an address of the Mac now. It got nothing from us. */
    WrongKey,
    NotificationShown,
    NotificationBlocked,
    Ended,
}

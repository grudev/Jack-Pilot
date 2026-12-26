package dev.jackpilot.android.service

import android.content.Context
import android.content.Intent
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.jackpilot.android.chat.OpenSession
import dev.jackpilot.android.chat.SavedPrompts
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.OfflineReason
import dev.jackpilot.core.wire.ControlOp

/** The one connection to a Mac, for the screens. [ConnectionService] owns it. Main thread only. */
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

    var observer: Observer? = null

    internal var service: ConnectionService? = null

    /** Call it while a screen is open: Android rarely lets the background start a service. */
    fun open(context: Context, connection: SavedConnection) {
        // The old one may not write over what is saved now.
        service?.disconnect()
        val preferences = SavedConnection.preferences(context)
        // Prompts for one Mac are never shown for another.
        if (SavedConnection.load(preferences)?.daemon != connection.daemon) {
            SavedPrompts.clear(SavedPrompts.preferences(context))
        }
        SavedConnection.save(preferences, connection)
        start(context)
    }

    /** Goes back to the saved connection, if there is one. */
    fun resume(context: Context) {
        val preferences = SavedConnection.preferences(context)
        if (SavedConnection.load(preferences) != null) {
            start(context)
        } else if (SavedConnection.wasRemoved(preferences)) {
            state = LinkState.NotPaired
        }
    }

    /** Forgets the Mac, or that it has removed this phone. */
    fun close(context: Context) {
        service?.disconnect()
        SavedConnection.forget(SavedConnection.preferences(context), removed = false)
        SavedPrompts.clear(SavedPrompts.preferences(context))
        state = Off
        // If the service is only just starting, it finds nothing saved and ends by itself.
        service?.stopSelf()
    }

    /** Asks the Mac. [onAnswer] is called once, on the main thread. */
    fun request(op: ControlOp, onAnswer: (Answer) -> Unit) {
        val service = service
        if (service == null) onAnswer(Answer.NotSent) else service.request(op, onAnswer)
    }

    /**
     * The chat of a session, which closes the one that was open. Null without a paired Mac, and
     * until the service has loaded the phone's key: ask again when [state] changes.
     */
    fun openSession(id: String, name: String): OpenSession? = service?.openSession(id, name)

    /** Tells the user that something happened. */
    fun showEvent() {
        service?.showEvent()
    }

    private fun start(context: Context) {
        context.startForegroundService(Intent(context, ConnectionService::class.java))
    }
}

enum class ServiceEvent {
    Started,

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

package dev.jackpilot.android.service

import android.content.Context
import android.content.Intent
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue

/** The one connection to a Mac, for the screens. [ConnectionService] owns it. Main thread only. */
object Connection {
    /** Hears everything, also when no screen is open. */
    interface Observer {
        fun onState(state: ConnectionState)
        fun onEvent(event: ServiceEvent)
        fun onMessage(text: String)
    }

    var state by mutableStateOf<ConnectionState>(ConnectionState.Off)
        internal set

    var observer: Observer? = null

    internal var service: ConnectionService? = null

    /** Call it while a screen is open: Android rarely lets the background start a service. */
    fun open(context: Context, connection: SavedConnection) {
        SavedConnection.save(context, connection)
        start(context)
    }

    /** Goes back to the saved connection, if there is one. */
    fun resume(context: Context) {
        if (SavedConnection.load(context) != null) start(context)
    }

    fun close(context: Context) {
        SavedConnection.clear(context)
        // If the service is only just starting, it finds nothing saved and ends by itself.
        service?.stopSelf()
    }

    fun send(text: String): Boolean = service?.send(text) == true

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
    NotificationShown,
    NotificationBlocked,
    Ended,
}

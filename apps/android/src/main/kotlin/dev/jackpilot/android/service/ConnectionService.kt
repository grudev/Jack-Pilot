package dev.jackpilot.android.service

import android.app.ForegroundServiceStartNotAllowedException
import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.util.Log
import dev.jackpilot.android.net.ConnectionProblem
import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.net.PhoneIdentity
import dev.jackpilot.android.net.PhoneKeyStore
import kotlin.concurrent.thread

/**
 * Owns the connection, so that it lives on without a screen. It connects to what
 * [SavedConnection] holds, each time it is started.
 */
class ConnectionService : Service() {
    private val main = Handler(Looper.getMainLooper())
    private lateinit var scheduler: SystemScheduler
    private lateinit var notifications: Notifications
    private lateinit var connectivity: ConnectivityManager
    private lateinit var awake: PowerManager.WakeLock
    private var keeper: ConnectionKeeper? = null
    private var network: Network? = null
    private var inForeground = false

    /** Tells the latest start from an earlier one whose key was still loading. */
    private var latestStart: Any? = null

    override fun onCreate() {
        super.onCreate()
        scheduler = SystemScheduler(this)
        notifications = Notifications(this)
        connectivity = getSystemService(ConnectivityManager::class.java)
        awake = getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "jackpilot:connect")
            .apply { setReferenceCounted(false) }
        inForeground = goToForeground()
        if (!inForeground) return
        Connection.service = this
        network = connectivity.activeNetwork
        connectivity.registerDefaultNetworkCallback(networks, main)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val saved = SavedConnection.load(this)
        if (!inForeground || saved == null) {
            stopSelf()
            return START_NOT_STICKY
        }
        tell(if (intent == null) ServiceEvent.Restarted else ServiceEvent.Started)
        connect(saved)
        return START_STICKY
    }

    override fun onTaskRemoved(rootIntent: Intent?) = tell(ServiceEvent.TaskRemoved)

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        if (inForeground) {
            connectivity.unregisterNetworkCallback(networks)
            Connection.service = null
        }
        latestStart = null
        keeper?.stop()
        keeper = null
        if (awake.isHeld) awake.release()
        Connection.state = ConnectionState.Off
        tell(ServiceEvent.Ended)
        super.onDestroy()
    }

    fun send(text: String): Boolean = keeper?.send(text) == true

    fun showEvent() {
        val shown = notifications.showEvent()
        tell(if (shown) ServiceEvent.NotificationShown else ServiceEvent.NotificationBlocked)
    }

    private fun goToForeground(): Boolean = try {
        startForeground(
            Notifications.CONNECTION_ID,
            notifications.connection(Connection.state),
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
        )
        true
    } catch (e: ForegroundServiceStartNotAllowedException) {
        // Possible after a restart in the background. Opening the app starts the service again.
        Log.w(TAG, "not allowed in the foreground", e)
        tell(ServiceEvent.NotAllowed)
        false
    }

    private fun connect(saved: SavedConnection) {
        keeper?.stop()
        keeper = null
        val start = Any()
        latestStart = start
        show(ConnectionState.Connecting)
        thread {
            val identity = runCatching { PhoneKeyStore.loadOrCreate() }
            main.post {
                if (latestStart !== start) return@post
                identity
                    .onSuccess { keeper = keeper(saved, it).apply { start() } }
                    .onFailure {
                        Log.w(TAG, "no key", it)
                        tell(ServiceEvent.NoKey)
                        stopSelf()
                    }
            }
        }
    }

    private fun keeper(saved: SavedConnection, identity: PhoneIdentity): ConnectionKeeper {
        val client = DaemonClient(identity, saved.pingInterval)
        return ConnectionKeeper(saved.addresses, scheduler, events) { address, listener ->
            client.connect(address, saved.port, "/", saved.daemon, listener)
        }
    }

    private fun show(state: ConnectionState) {
        // The phone may have woken up only for this try, and would fall asleep in the middle.
        if (state == ConnectionState.Connecting) {
            awake.acquire(LONGEST_TRY_MS)
        } else if (awake.isHeld) {
            awake.release()
        }
        val old = Connection.state
        Connection.state = state
        Connection.observer?.onState(state)
        if (Notifications.connectionText(old) != Notifications.connectionText(state)) {
            notifications.showConnection(state)
        }
    }

    private fun tell(event: ServiceEvent) {
        Connection.observer?.onEvent(event)
    }

    private val events = object : ConnectionKeeper.Listener {
        override fun onState(state: ConnectionState) = show(state)

        override fun onMessage(text: String) {
            Connection.observer?.onMessage(text)
        }

        override fun onProblem(problem: ConnectionProblem, error: Throwable) {
            // Not the message, which can contain an address.
            Log.w(TAG, "$problem: ${error.javaClass.name}")
        }
    }

    private val networks = object : ConnectivityManager.NetworkCallback() {
        // Also called once right after registering, with the network that is already there.
        override fun onAvailable(network: Network) {
            if (network == this@ConnectionService.network) return
            this@ConnectionService.network = network
            tell(ServiceEvent.NewNetwork)
            keeper?.networkChanged()
        }

        override fun onLost(network: Network) {
            this@ConnectionService.network = null
            tell(ServiceEvent.NetworkLost)
        }
    }

    private companion object {
        const val TAG = "JackConnection"

        /** For one address: 10 seconds each to connect, for TLS and for the first answer. */
        const val LONGEST_TRY_MS = 30_000L
    }
}

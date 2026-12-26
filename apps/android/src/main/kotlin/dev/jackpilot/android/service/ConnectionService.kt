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
import dev.jackpilot.android.BuildConfig
import dev.jackpilot.android.chat.OpenSession
import dev.jackpilot.android.chat.SavedPrompts
import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.net.PhoneIdentity
import dev.jackpilot.android.net.PhoneKeyStore
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.wire.ControlOp
import java.io.File
import kotlin.concurrent.thread

/**
 * Owns the connection, so that it lives on without a screen. It connects to what
 * [SavedConnection] holds, each time it is started, and ends when the Mac has removed this phone.
 */
class ConnectionService : Service() {
    private val main = Handler(Looper.getMainLooper())
    private lateinit var scheduler: SystemScheduler
    private lateinit var notifications: Notifications
    private lateinit var connectivity: ConnectivityManager
    private lateinit var awake: PowerManager.WakeLock
    private var link: MacLink? = null
    private var network: Network? = null
    private var inForeground = false

    /** Tells the latest start from an earlier one whose key was still loading. */
    private var latestStart: Any? = null

    override fun onCreate() {
        super.onCreate()
        scheduler = SystemScheduler(this)
        notifications = Notifications(this)
        // Left behind by a process that ended in the middle of a chat. No chat is open yet.
        val texts = chatTexts()
        scheduler.post { texts.deleteRecursively() }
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
        val saved = SavedConnection.load(SavedConnection.preferences(this))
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
        disconnect()
        scheduler.quit()
        if (awake.isHeld) awake.release()
        // A screen still has to say that the Mac has removed this phone.
        if (Connection.state != LinkState.NotPaired) Connection.state = Connection.Off
        tell(ServiceEvent.Ended)
        super.onDestroy()
    }

    /** From here on, nothing that the old connection reports counts any more. */
    fun disconnect() {
        latestStart = null
        link?.stop()
        link = null
    }

    fun request(op: ControlOp, onAnswer: (Answer) -> Unit) {
        val link = link
        // While the key loads there is no link, and so no connection.
        if (link == null) onAnswer(Answer.NotSent) else link.request(op, onAnswer)
    }

    /** Null while there is no connection to open it on: before the key is loaded. */
    fun openSession(id: String, name: String): OpenSession? =
        link?.openSession(id, name, chatTexts())

    private fun chatTexts() = File(cacheDir, "chat")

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
        val old = link
        // A push, for example, starts the service again. An open chat lives through that.
        if (old?.isKeeping(saved.daemon) == true && Connection.state != LinkState.WrongVersion) {
            if (network != null) old.networkChanged()
            return
        }
        disconnect()
        val start = Any()
        latestStart = start
        stayAwake()
        show(LinkState.Connecting)
        thread {
            val identity = runCatching { PhoneKeyStore.loadOrCreate() }
            main.post {
                if (latestStart !== start) return@post
                identity
                    .onSuccess { key ->
                        link = linkTo(saved, key).apply { start(hasNetwork = network != null) }
                    }
                    .onFailure {
                        Log.w(TAG, "no key", it)
                        tell(ServiceEvent.NoKey)
                        stopSelf()
                    }
            }
        }
    }

    private fun linkTo(saved: SavedConnection, identity: PhoneIdentity): MacLink {
        val client = DaemonClient(identity, saved.pingInterval) { problem, error ->
            // Not the message, which can contain an address.
            Log.w(TAG, "${problem.javaClass.simpleName}: ${error.javaClass.name}")
        }
        return MacLink(
            saved,
            clientName = "Android ${BuildConfig.VERSION_NAME}",
            transport = client,
            allowLoopback = BuildConfig.DEBUG,
            preferences = SavedConnection.preferences(this),
            scheduler = scheduler,
            main = { main.post(it) },
            listener = events,
            prompts = SavedPrompts.preferences(this),
        )
    }

    private fun show(state: LinkState) {
        val old = Connection.state
        Connection.state = state
        Connection.observer?.onState(state)
        if (Notifications.connectionText(old) != Notifications.connectionText(state)) {
            notifications.showConnection(state)
        }
    }

    /** The phone may have woken up only for this try, and would fall asleep in the middle. */
    private fun stayAwake() = awake.acquire(LONGEST_TRY_MS)

    private fun tell(event: ServiceEvent) {
        Connection.observer?.onEvent(event)
    }

    private val events = object : MacLink.Listener {
        override fun onState(state: LinkState) {
            show(state)
            // Nothing is saved any more, so there is nothing left to do.
            if (state == LinkState.NotPaired) stopSelf()
        }

        override fun onWrongKey() = tell(ServiceEvent.WrongKey)

        override fun onTrying(isTrying: Boolean) {
            if (isTrying) stayAwake() else if (awake.isHeld) awake.release()
        }
    }

    private val networks = object : ConnectivityManager.NetworkCallback() {
        // Also called once right after registering, with the network that is already there.
        override fun onAvailable(network: Network) {
            if (network == this@ConnectionService.network) return
            this@ConnectionService.network = network
            tell(ServiceEvent.NewNetwork)
            link?.networkChanged()
        }

        override fun onLost(network: Network) {
            this@ConnectionService.network = null
            tell(ServiceEvent.NetworkLost)
            link?.networkLost()
        }
    }

    private companion object {
        const val TAG = "JackConnection"

        /** As long as the core waits for one round. */
        const val LONGEST_TRY_MS = 30_000L
    }
}

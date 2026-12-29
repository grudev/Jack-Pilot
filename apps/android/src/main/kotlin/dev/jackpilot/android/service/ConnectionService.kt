package dev.jackpilot.android.service

import android.app.Service
import android.app.ServiceStartNotAllowedException
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.os.Binder
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import dev.jackpilot.android.BuildConfig
import dev.jackpilot.android.chat.OpenSession
import dev.jackpilot.android.chat.SavedPrompts
import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.net.NetworkWatch
import dev.jackpilot.android.net.PhoneIdentity
import dev.jackpilot.android.net.PhoneKeyStore
import dev.jackpilot.core.session.AddressBook
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.session.TriedAddress
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.WirePath
import java.io.File
import java.net.InetAddress
import java.time.Duration
import kotlin.concurrent.thread

/**
 * Owns the connection to what [SavedConnection] holds. An open screen binds to it, and has the
 * connection with or without a session. Without a screen it lives on in the foreground while a
 * session is active: [ServiceLife] decides that.
 */
class ConnectionService : Service() {
    private val main = Handler(Looper.getMainLooper())
    private lateinit var scheduler: SystemScheduler
    private lateinit var notifications: Notifications
    private lateinit var connectivity: ConnectivityManager
    private lateinit var awake: PowerManager.WakeLock
    private lateinit var asking: PowerManager.WakeLock
    private lateinit var sessions: ActiveSessions
    private lateinit var life: ServiceLife
    private var link: MacLink? = null
    private var network: Network? = null

    /** Started, and not only bound to a screen. */
    private var isStarted = false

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
        awake = wakeLock("jackpilot:connect")
        asking = wakeLock("jackpilot:ask")
        sessions = ActiveSessions.of(this)
        life = ServiceLife(sessions, host) { Duration.ofMillis(SystemClock.elapsedRealtime()) }
        Connection.service = this
        network = connectivity.activeNetwork
        connectivity.registerDefaultNetworkCallback(networks, main)
        connectivity.registerNetworkCallback(NetworkWatch.REQUEST, watch, main)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when {
            intent == null -> restarted()
            intent.action == LOOK -> look()
            // Our own start, from when it went to the foreground. It may be over again by now.
            else -> Unit
        }
        return if (life.isStaying) START_STICKY else START_NOT_STICKY
    }

    /** By Android, after it had ended the process. */
    private fun restarted() {
        isStarted = true
        tell(ServiceEvent.Restarted)
        val saved = saved()
        if (saved != null) sessions.belongTo(saved.daemon)
        settle()
        if (life.isStaying) connect()
    }

    /** After a push. Android wants to see the service in the foreground at once. */
    private fun look() {
        isStarted = true
        if (life.isStaying) goToForeground()
        life.look()
        if (!connect()) life.endLook()
    }

    override fun onTaskRemoved(rootIntent: Intent?) = tell(ServiceEvent.TaskRemoved)

    override fun onBind(intent: Intent?): IBinder {
        screenOpened()
        return Binder()
    }

    override fun onRebind(intent: Intent?) = screenOpened()

    override fun onUnbind(intent: Intent?): Boolean {
        life.screenClosed()
        // So that the next screen is told to onRebind.
        return true
    }

    private fun screenOpened() {
        life.screenOpened()
        if (link == null && latestStart == null) connect()
    }

    fun screenResumed() = life.screenResumed()

    override fun onDestroy() {
        connectivity.unregisterNetworkCallback(networks)
        connectivity.unregisterNetworkCallback(watch)
        Connection.networks = null
        Connection.service = null
        Connection.hasNewSession = false
        life.close()
        disconnect()
        scheduler.quit()
        if (awake.isHeld) awake.release()
        if (asking.isHeld) asking.release()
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
        if (link == null) return onAnswer(Answer.NotSent)
        val note = sessions.asked(op)
        // A start is a reason to stay before its answer comes: the screen may be gone by then.
        settle()
        link.request(op) { answer ->
            note(answer)
            settle()
            onAnswer(answer)
        }
    }

    fun tryAddress(address: InetAddress, onResult: (TriedAddress) -> Unit) {
        val link = link
        if (link == null) onResult(TriedAddress.NotTried) else link.tryAddress(address, onResult)
    }

    /** After what can change which sessions are active, or whether a test holds the connection. */
    fun settle() {
        life.decide()
        Connection.hasNewSession = sessions.hasNew
    }

    /** The Mac is not to be known any more. */
    fun forget() {
        disconnect()
        sessions.clear()
        settle()
    }

    /** Null while there is no connection to open it on: before the key is loaded. */
    fun openSession(id: String, name: String): OpenSession? {
        val chat = link?.openSession(id, name, chatTexts()) ?: return null
        sessions.opened(id)
        settle()
        return chat
    }

    private fun chatTexts() = File(cacheDir, "chat")

    fun showEvent() {
        val shown = notifications.showEvent()
        tell(if (shown) ServiceEvent.NotificationShown else ServiceEvent.NotificationBlocked)
    }

    private fun wakeLock(tag: String) = getSystemService(PowerManager::class.java)
        .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, tag)
        .apply { setReferenceCounted(false) }

    private fun saved() = SavedConnection.load(SavedConnection.preferences(this))

    private fun goToForeground() = startForeground(
        Notifications.CONNECTION_ID,
        notifications.connection(Connection.state),
        ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
    )

    private val host = object : ServiceLife.Host {
        override val isHeld get() = BuildConfig.DEBUG && Connection.isHeld() && saved() != null

        override val heard get() = link?.heard

        override fun stay(): Boolean = try {
            goToForeground()
            val context = this@ConnectionService
            // Or it would end with the screen that it is bound to.
            if (!isStarted) startService(Intent(context, ConnectionService::class.java))
            isStarted = true
            tell(ServiceEvent.Started)
            true
        } catch (e: ServiceStartNotAllowedException) {
            // Possible after a restart in the background. Opening the app starts the service again.
            Log.w(TAG, "not allowed in the foreground", e)
            stopForeground(STOP_FOREGROUND_REMOVE)
            tell(ServiceEvent.NotAllowed)
            false
        }

        override fun showAgain() = notifications.showConnection(Connection.state)

        override fun leave() {
            stopForeground(STOP_FOREGROUND_REMOVE)
            stop()
            tell(ServiceEvent.LeftForeground)
        }

        override fun end() {
            disconnect()
            // A screen still has to say that the Mac has removed this phone.
            if (Connection.state != LinkState.NotPaired) show(Connection.Off)
            stop()
        }

        override fun ask() {
            // The phone may only be awake for the ping.
            asking.acquire(LONGEST_QUESTION_MS)
            request(ControlOp.ListSessions) { if (asking.isHeld) asking.release() }
        }

        override fun sayGivenUp() {
            notifications.showGivenUp()
            tell(ServiceEvent.GivenUp)
        }

        override fun after(delay: Duration, task: () -> Unit): Scheduler.Timer =
            scheduler.after(delay) { main.post(task) }

        private fun stop() {
            isStarted = false
            stopSelf()
        }
    }

    /** False if there is nothing to connect to. A connection that is alive goes on. */
    fun connect(): Boolean {
        val saved = saved() ?: return false
        sessions.belongTo(saved.daemon)
        Connection.addresses = saved.addresses.all
        life.pingInterval = saved.pingInterval
        life.connecting()
        notifications.hideGivenUp()
        connect(saved)
        settle()
        return true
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
                        latestStart = null
                        show(Connection.Off)
                        life.giveUp()
                    }
            }
        }
    }

    private fun linkTo(saved: SavedConnection, identity: PhoneIdentity): MacLink {
        val client = DaemonClient(
            identity,
            saved.pingInterval,
            onPing = { path -> if (path == WirePath.CONTROL) main.post(life::onPing) },
            onError = { problem, error ->
                // Not the message, which can contain an address.
                Log.w(TAG, "${problem.javaClass.simpleName}: ${error.javaClass.name}")
            },
        )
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
        val isNews = Notifications.connectionText(old) != Notifications.connectionText(state)
        if (isNews && life.isStaying) {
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
            if (state == LinkState.NotPaired) forget() else life.onState(state)
        }

        override fun onRuns(session: String, runs: Boolean) {
            sessions.heard(session, runs)
            settle()
        }

        override fun onAddresses(addresses: AddressBook) {
            Connection.addresses = addresses.all
        }

        override fun onWrongKey() = tell(ServiceEvent.WrongKey)

        override fun onTrying(isTrying: Boolean) {
            if (isTrying) stayAwake() else if (awake.isHeld) awake.release()
        }
    }

    /** Only to say why there is no connection. The one below decides when to connect. */
    private val watch = NetworkWatch { Connection.networks = it }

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

    companion object {
        /** What a push starts the service with. */
        internal const val LOOK = "dev.jackpilot.android.LOOK"
        private const val TAG = "JackConnection"

        /** As long as the core waits for one round. */
        private const val LONGEST_TRY_MS = 30_000L

        /** For the way to the Mac and back. */
        private const val LONGEST_QUESTION_MS = 5_000L
    }
}

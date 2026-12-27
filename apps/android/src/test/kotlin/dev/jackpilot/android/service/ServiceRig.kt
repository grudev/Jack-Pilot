package dev.jackpilot.android.service

import dev.jackpilot.android.chat.OpenSession
import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.net.FakeDaemon
import dev.jackpilot.android.net.FakeHistory
import dev.jackpilot.android.net.JAVAS_REFUSAL
import dev.jackpilot.android.net.keyFingerprint
import dev.jackpilot.android.net.loopback
import dev.jackpilot.android.net.toIdentity
import dev.jackpilot.core.PROTO
import dev.jackpilot.core.session.AddressBook
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.wire.ControlLink
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlReply
import dev.jackpilot.core.wire.ControlRequest
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.Incoming
import dev.jackpilot.core.wire.SessionInfo
import dev.jackpilot.core.wire.WirePath
import java.io.File
import java.nio.file.Files
import java.time.Duration
import java.util.concurrent.Callable
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledThreadPoolExecutor
import java.util.concurrent.TimeUnit
import mockwebserver3.MockResponse
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.tls.HeldCertificate

fun info(id: String, running: Boolean) =
    SessionInfo(id, "name of $id", "shop-api", startedAt = 1, running = running, seq = 0)

/** A Mac with sessions, and what one phone stores. The history of `s1` can be followed. */
class ServiceRig : AutoCloseable {
    private val mac = HeldCertificate.Builder().build()
    private val identity = HeldCertificate.Builder().build().toIdentity()
    private val connection = FakePreferences()
    val active = FakePreferences()
    private val folder: File = Files.createTempDirectory("service").toFile()
    private val phones = mutableListOf<Phone>()

    /** Whether each session on the Mac runs. */
    val sessions = ConcurrentHashMap<String, Boolean>()

    /** What the Mac was asked, but for the names of devices. */
    val asked = CopyOnWriteArrayList<ControlOp>()

    /** The Mac takes requests and does not answer. */
    @Volatile
    var isMute = false

    /** The answer to a start, in place of one. */
    @Volatile
    var error: ControlResult? = null

    /** Nobody gets through. */
    @Volatile
    var isAway = false

    /** Only the chats don't get through. */
    @Volatile
    var isChatShut = false

    /** The version that the Mac speaks. */
    @Volatile
    var proto = PROTO

    /** The phone's clock. The pings come all the time, whatever it says. */
    @Volatile
    var now: Duration = Duration.ofHours(1)

    private lateinit var server: FakeDaemon
    val daemon: FakeDaemon get() = server
    val history = FakeHistory { server.breakAll() }

    init {
        server = FakeDaemon(mac, identity.fingerprint) { request ->
            val path = request.url.encodedPath
            when {
                isAway -> MockResponse.Builder().code(404).build()
                path == "/control" -> MockResponse.Builder().webSocketUpgrade(Control()).build()
                path == "/session/s1" && !isChatShut ->
                    MockResponse.Builder().webSocketUpgrade(history.listener()).build()
                else -> MockResponse.Builder().code(404).build()
            }
        }
        val key = mac.certificate.keyFingerprint()
        SavedConnection.save(
            connection, SavedConnection(key, AddressBook(listOf(loopback)), server.port),
        )
    }

    /** From here on the Mac is not there. */
    fun goAway() {
        isAway = true
        server.breakAll()
    }

    override fun close() {
        phones.forEach { it.kill() }
        server.close()
        folder.deleteRecursively()
    }

    /** One run of the app's process, joined together as [ConnectionService] does it. */
    inner class Phone {
        private val main = Executors.newSingleThreadExecutor()
        private val scheduler = QuickScheduler()
        private val sessions = ActiveSessions(active) { now }
        private var link: MacLink? = null
        private var isDead = false

        @Volatile
        var state: LinkState = Connection.Off

        @Volatile
        var isInForeground = false

        /** What the user has said to notifications. */
        @Volatile
        var isNotificationAllowed = true

        /** The permanent one. As Android does it, one that is not allowed never comes later. */
        @Volatile
        var isNotificationShown = false

        /** How often it went there. */
        @Volatile
        var stays = 0

        @Volatile
        var hasEnded = false

        @Volatile
        var hasGivenUp = false

        /** What was waited for. */
        val waits = CopyOnWriteArrayList<Duration>()

        private val host = object : ServiceLife.Host {
            override val isHeld = false
            override val heard get() = link?.heard

            override fun stay(): Boolean {
                isInForeground = true
                showAgain()
                stays++
                return true
            }

            override fun showAgain() {
                isNotificationShown = isNotificationAllowed
            }

            override fun leave() {
                isInForeground = false
                isNotificationShown = false
            }

            override fun end() {
                link?.stop()
                link = null
                hasEnded = true
            }

            override fun ask() = send(ControlOp.ListSessions) {}

            override fun sayGivenUp() {
                hasGivenUp = true
            }

            override fun after(delay: Duration, task: () -> Unit): Scheduler.Timer {
                waits += delay
                return scheduler.after(delay) { post(task) }
            }
        }
        private val life = ServiceLife(sessions, host) { now }

        private val events = object : MacLink.Listener {
            override fun onState(state: LinkState) {
                this@Phone.state = state
                life.onState(state)
            }

            override fun onRuns(session: String, runs: Boolean) {
                sessions.heard(session, runs)
                life.decide()
            }

            override fun onWrongKey() = Unit
            override fun onTrying(isTrying: Boolean) = Unit
        }

        init {
            phones += this
        }

        private fun post(task: () -> Unit) {
            if (!main.isShutdown) main.execute(task)
        }

        private fun connect() {
            val saved = checkNotNull(SavedConnection.load(connection, allowLoopback = true))
            sessions.belongTo(saved.daemon)
            life.pingInterval = saved.pingInterval
            life.connecting()
            link?.stop()
            // OkHttp's own clock is the real one, so the replies to its pings come quickly.
            val client = DaemonClient(
                identity, Duration.ofMillis(50), JAVAS_REFUSAL,
                onPing = { path -> if (path == WirePath.CONTROL) post(life::onPing) },
            )
            link = MacLink(
                saved, "test phone", client, allowLoopback = true,
                connection, scheduler, ::post, events, FakePreferences(),
            ).apply { start(hasNetwork = true) }
            life.decide()
        }

        private fun send(op: ControlOp, onAnswer: (Answer) -> Unit) {
            val link = link ?: return onAnswer(Answer.NotSent)
            val note = sessions.asked(op)
            life.decide()
            link.request(op) {
                note(it)
                life.decide()
                onAnswer(it)
            }
        }

        fun <T> onMain(block: () -> T): T =
            main.submit(Callable { block() }).get(10, TimeUnit.SECONDS)

        fun openScreen() = onMain {
            hasEnded = false
            life.screenOpened()
            // As the service does it when a screen binds to it, and then the activity.
            if (link == null || needsNewTry(state)) connect()
        }

        /** Also after a question of Android's, which does not close the screen behind it. */
        fun resumeScreen() = onMain { life.screenResumed() }

        fun closeScreen() = onMain { life.screenClosed() }

        fun push() = onMain {
            life.look()
            connect()
        }

        fun restartedByAndroid() = onMain {
            sessions.belongTo(checkNotNull(SavedConnection.load(connection, true)).daemon)
            life.decide()
            if (life.isStaying) connect()
        }

        fun request(op: ControlOp) = onMain { send(op) {} }

        fun openChat(id: String): OpenSession = onMain {
            val chat = checkNotNull(checkNotNull(link).openSession(id, "login-fix", folder))
            sessions.opened(id)
            life.decide()
            chat
        }

        /** As when Android ends the process: what is stored stays. */
        fun kill() {
            if (isDead) return
            isDead = true
            onMain {
                link?.stop()
                life.close()
            }
            main.shutdown()
            scheduler.end()
        }

        fun until(what: String, isSo: () -> Boolean) {
            val end = System.nanoTime() + TimeUnit.SECONDS.toNanos(20)
            while (!onMain(isSo)) {
                check(System.nanoTime() < end) { "it never happened: $what" }
                Thread.sleep(10)
            }
        }

        /** Long enough for several pings, and for what they could lead to. */
        fun aWhile() = Thread.sleep(400)
    }

    private inner class Control : WebSocketListener() {
        override fun onMessage(webSocket: WebSocket, text: String) {
            if ("\"op\"" !in text) {
                webSocket.send(ControlLink.Ready(proto).encode())
                return
            }
            val request = (ControlRequest.decode(text) as Incoming.Known).message
            val op = request.op
            if (op != ControlOp.ListDevices) asked += op
            if (isMute) return
            val result = error.takeIf { op is ControlOp.StartSession } ?: when (op) {
                is ControlOp.StartSession -> {
                    val id = "s${sessions.size + 1}"
                    sessions[id] = true
                    ControlResult.Started(info(id, true))
                }
                is ControlOp.ResumeSession -> {
                    sessions[op.session] = true
                    ControlResult.Resumed(info(op.session, true))
                }
                is ControlOp.StopSession -> {
                    sessions[op.session] = false
                    ControlResult.Stopped
                }
                ControlOp.ListSessions -> ControlResult.Sessions(sessions.map { info(it.key, it.value) })
                else -> ControlResult.Devices(emptyList())
            }
            webSocket.send(ControlReply(request.id, result).encode())
        }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
            webSocket.close(code, reason)
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = Unit
    }

    /** One thread, whose clock runs ten times faster. */
    private class QuickScheduler : Scheduler {
        private val thread = ScheduledThreadPoolExecutor(1)

        override fun post(task: () -> Unit) {
            if (!thread.isShutdown) thread.execute(task)
        }

        override fun after(delay: Duration, task: () -> Unit): Scheduler.Timer {
            val timer = thread.schedule(task, delay.toMillis() / 10, TimeUnit.MILLISECONDS)
            return Scheduler.Timer { timer.cancel(false) }
        }

        fun end() {
            thread.submit {}.get(10, TimeUnit.SECONDS)
            thread.shutdownNow()
        }
    }
}

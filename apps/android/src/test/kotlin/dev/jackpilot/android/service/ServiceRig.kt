package dev.jackpilot.android.service

import dev.jackpilot.android.chat.OpenSession
import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.net.FakeDaemon
import dev.jackpilot.android.net.FakeHistory
import dev.jackpilot.android.net.JAVAS_REFUSAL
import dev.jackpilot.android.net.keyFingerprint
import dev.jackpilot.android.net.loopback
import dev.jackpilot.android.net.toIdentity
import dev.jackpilot.android.notify.FakeTray
import dev.jackpilot.android.notify.NoteButton
import dev.jackpilot.android.notify.Notifier
import dev.jackpilot.android.notify.SavedEvents
import dev.jackpilot.android.push.PushSubscription
import dev.jackpilot.android.push.Registration
import dev.jackpilot.android.push.attentionIn
import dev.jackpilot.android.push.isWorthConnecting
import dev.jackpilot.core.PROTO
import dev.jackpilot.core.session.AddressBook
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.wire.ControlEvent
import dev.jackpilot.core.wire.ControlHello
import dev.jackpilot.core.wire.ControlLink
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlReply
import dev.jackpilot.core.wire.ControlRequest
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.DeviceInfo
import dev.jackpilot.core.wire.ErrorCode
import dev.jackpilot.core.wire.Incoming
import dev.jackpilot.core.wire.PushInfo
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
import org.unifiedpush.android.connector.data.PushMessage

fun info(id: String, running: Boolean) =
    SessionInfo(id, "name of $id", "shop-api", startedAt = 1, running = running, seq = 0)

/** A Mac with sessions, and what one phone stores. The history of `s1` can be followed. */
class ServiceRig : AutoCloseable {
    private val mac = HeldCertificate.Builder().build()
    private val identity = HeldCertificate.Builder().build().toIdentity()
    private val connection = FakePreferences()
    val active = FakePreferences()

    /** What the phone has heard from the Mac. */
    val heard = FakePreferences()

    /** What it remembers about push. */
    val pushes = FakePreferences()

    /** The push server of the Mac, if it has one. */
    @Volatile
    var pushServer: String? = null

    /** False for a Mac that can't take an address just now. */
    @Volatile
    var takesAddresses = true

    /** What the Mac has of the phone. */
    @Volatile
    var pushAddress: ControlOp.RegisterPush? = null

    /** The address that the app gives which receives for us. Null for none, and no answer. */
    @Volatile
    var givenAddress: String? = null
    private val folder: File = Files.createTempDirectory("service").toFile()
    private val phones = mutableListOf<Phone>()

    /** Whether each session on the Mac runs. */
    val sessions = ConcurrentHashMap<String, Boolean>()

    /** What the Mac was asked, but for the names of devices. */
    val asked = CopyOnWriteArrayList<ControlOp>()

    /** The hellos of the control connections. */
    val hellos = CopyOnWriteArrayList<ControlHello>()

    /** The events that the Mac keeps, the newest last. */
    private val kept = ArrayList<ControlEvent.Attention>()
    private val controls = LinkedHashSet<WebSocket>()

    /** The Mac doesn't have what a hello names, and sends all that it keeps. */
    @Volatile
    var forgetLastEvent = false

    /** When the phone last connected, by the clock of the Mac. */
    @Volatile
    var lastSeen = 0L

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

    /** The Mac says it to the phone, if it is connected, and keeps it as the daemon does. */
    fun tell(event: ControlEvent) = synchronized(controls) {
        if (event is ControlEvent.Attention) {
            kept.removeAll { it.id == event.id }
            kept += event
        }
        for (socket in controls) socket.send(event.encode())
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
        private var latestStart: Any? = null

        /** How long it takes until there is a link, because the key loads. */
        var keyTakes: Duration = Duration.ZERO

        /** How many links were begun. */
        @Volatile
        var starts = 0
        private var isDead = false
        internal val tray = FakeTray()

        @Volatile
        var isInFront = false
        val turn get() = link?.turn

        internal val notifier = Notifier(
            SavedEvents(heard),
            tray,
            object : Notifier.Host {
                override val isInFront get() = this@Phone.isInFront
                override val openChat get() = link?.openChat
                override val turn get() = link?.turn
                override fun isActive(session: String) = sessions.isActive(session)
                override fun request(op: ControlOp, onAnswer: (Answer) -> Unit) = send(op, onAnswer)
                override fun after(delay: Duration, task: () -> Unit) =
                    scheduler.after(delay) { post(task) }

                override fun main(task: () -> Unit) = post(task)
            },
        )

        @Volatile
        var state: LinkState = Connection.Off

        /** All that the link has said. */
        val states = CopyOnWriteArrayList<LinkState>()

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
                latestStart = null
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
                states += state
                notifier.onState(state)
                if (state != LinkState.Live) registration.offline()
                life.onState(state)
            }

            override fun onRuns(session: String, runs: Boolean) = life.heard(session, runs)

            override fun onEvent(event: ControlEvent) = notifier.onEvent(event)
            override val lastEvent get() = notifier.lastEvent
            override fun onPush(push: PushInfo?) = registration.onReady(push)
            override fun onWrongKey() = Unit
            override fun onTrying(isTrying: Boolean) = Unit
        }

        /** How often the app that receives for us was asked for an address, and got one back. */
        @Volatile
        var addressesAsked = 0

        @Volatile
        var addressesReturned = 0

        internal val registration: Registration = Registration(
            pushes,
            object : Registration.Host {
                override fun register(): Boolean {
                    addressesAsked++
                    givenAddress?.let { address -> post { getsAddress(address) } }
                    return true
                }

                override fun unregister() {
                    addressesReturned++
                }

                override fun request(op: ControlOp, onAnswer: (Answer) -> Unit) = send(op, onAnswer)
            },
        )

        private fun getsAddress(address: String) {
            registration.onAddress(PushSubscription(address, "key", "secret"))
        }

        private val denials = Denials(
            scheduler,
            object : Denials.Host {
                override val link get() = this@Phone.link
                override val isStarting get() = latestStart != null
                override val state get() = this@Phone.state
                override fun connect() = true.also { this@Phone.connect() }
            },
        )

        init {
            phones += this
            onMain {
                SavedConnection.load(connection, true)?.let { notifier.belongTo(it.daemon) }
            }
        }

        private fun post(task: () -> Unit) {
            if (!main.isShutdown) main.execute(task)
        }

        private fun connect() {
            val saved = checkNotNull(SavedConnection.load(connection, allowLoopback = true))
            sessions.belongTo(saved.daemon)
            notifier.belongTo(saved.daemon)
            registration.belongTo(saved.daemon)
            life.pingInterval = saved.pingInterval
            life.connecting()
            link?.stop()
            link = null
            state = LinkState.Connecting
            val start = Any()
            latestStart = start
            starts++
            if (keyTakes.isZero) return linkTo(saved)
            scheduler.after(keyTakes) { post { if (latestStart === start) linkTo(saved) } }
            life.decide()
        }

        private fun linkTo(saved: SavedConnection) {
            // OkHttp's own clock is the real one, so the replies to its pings come quickly.
            val client = DaemonClient(
                identity, Duration.ofMillis(50), JAVAS_REFUSAL,
                onPing = { path -> if (path == WirePath.CONTROL) post(life::onPing) },
            )
            val new = MacLink(
                saved, "test phone", client, allowLoopback = true,
                connection, scheduler, ::post, events, FakePreferences(),
            ).apply { start(hasNetwork = true) }
            link = new
            denials.linked(new)
            life.decide()
        }

        private fun send(op: ControlOp, onAnswer: (Answer) -> Unit) {
            val link = link ?: return onAnswer(Answer.NotSent)
            val note = sessions.asked(op)
            life.decide()
            link.request(op) {
                note(it)
                notifier.heard(it)
                life.decide()
                onAnswer(it)
            }
        }

        fun <T> onMain(block: () -> T): T =
            main.submit(Callable { block() }).get(10, TimeUnit.SECONDS)

        fun openScreen() = onMain {
            hasEnded = false
            isInFront = true
            link?.openChat?.let(notifier::looksAt)
            life.screenOpened()
            // As the service does it when a screen binds to it, and then the activity.
            if (link == null || needsNewTry(state)) connect()
        }

        /** Also after a question of Android's, which does not close the screen behind it. */
        fun resumeScreen() = onMain { life.screenResumed() }

        fun closeScreen() = onMain {
            isInFront = false
            notifier.leftFront()
            life.screenClosed()
        }

        /** A tap on it, given up after [patience] if it is not over by then. */
        internal fun deny(button: NoteButton.Deny, patience: Duration = Duration.ofSeconds(100)): Boolean =
            onMain {
                life.look()
                val denial = notifier.deny(button) ?: return@onMain false
                scheduler.after(patience, denial::giveUp)
                denials.send(denial)
                true
            }

        fun push() = onMain { look() }

        private fun look() {
            life.look()
            if (!denials.wake()) life.endLook()
        }

        /** As the connector brings it. Returns whether it was one of the Mac's events. */
        fun push(message: PushMessage): Boolean = onMain {
            val event = attentionIn(message)
            if (event == null || !registration.isOn) return@onMain false
            notifier.hint(event)
            if (isWorthConnecting(state)) look()
            true
        }

        /** The Mac is forgotten, and the connection ends right after that. */
        fun forgetMac() = onMain {
            registration.forget()
            link?.stop()
            link = null
            state = Connection.Off
        }

        /** Another address than the one before. */
        fun newAddress(address: String) = onMain { getsAddress(address) }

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
            notifier.looksAt(id)
            chat
        }

        /** As when Android ends the process: what is stored stays. */
        fun kill() {
            if (isDead) return
            isDead = true
            onMain {
                link?.stop()
                life.close()
                notifier.close()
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
                val hello = ControlHello.decode(text)
                hellos += hello
                val push = pushServer?.let { PushInfo(it, registered = pushAddress != null) }
                webSocket.send(ControlLink.Ready(proto, push).encode())
                synchronized(controls) {
                    val at =
                        if (forgetLastEvent) -1 else kept.indexOfFirst { it.id == hello.lastEvent }
                    if (hello.lastEvent != null) {
                        kept.drop(at + 1).forEach { webSocket.send(it.encode()) }
                    }
                    controls += webSocket
                }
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
                is ControlOp.ConfirmTest -> ControlResult.Confirmed
                is ControlOp.RegisterPush -> if (pushServer == null || !takesAddresses) {
                    ControlResult.Error(ErrorCode.NOT_RUNNING, "this Mac has no push server")
                } else {
                    pushAddress = op
                    ControlResult.PushRegistered
                }
                ControlOp.UnregisterPush -> {
                    pushAddress = null
                    ControlResult.PushUnregistered
                }
                else -> ControlResult.Devices(
                    listOf(DeviceInfo(identity.fingerprint, "My Android", 0, lastSeen, true, true)),
                )
            }
            webSocket.send(ControlReply(request.id, result).encode())
        }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
            webSocket.close(code, reason)
            gone(webSocket)
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) =
            gone(webSocket)

        private fun gone(socket: WebSocket) {
            synchronized(controls) { controls -= socket }
        }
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

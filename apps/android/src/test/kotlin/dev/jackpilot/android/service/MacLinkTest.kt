package dev.jackpilot.android.service

import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.net.Door
import dev.jackpilot.android.net.FakeDaemon
import dev.jackpilot.android.net.JAVAS_REFUSAL
import dev.jackpilot.android.net.keyFingerprint
import dev.jackpilot.android.net.loopback
import dev.jackpilot.android.net.problemOf
import dev.jackpilot.android.net.toIdentity
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.PROTO
import dev.jackpilot.core.session.AddressBook
import dev.jackpilot.core.session.LinkProblem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.OfflineReason
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.session.Transport
import dev.jackpilot.core.wire.ControlEvent
import dev.jackpilot.core.wire.ControlHello
import dev.jackpilot.core.wire.ControlLink
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlReply
import dev.jackpilot.core.wire.ControlRequest
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.Incoming
import java.net.InetAddress
import java.net.Socket
import java.time.Duration
import java.util.concurrent.Callable
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.Executors
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.ScheduledThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import javax.net.ssl.SSLProtocolException
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import mockwebserver3.MockResponse
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.tls.HeldCertificate

/** From what is stored to the state on the screen, against a server with the daemon's TLS rules. */
class MacLinkTest {
    private val mac = HeldCertificate.Builder().build()
    private val phone = HeldCertificate.Builder().build().toIdentity()
    private val preferences = FakePreferences()
    private val scheduler = QuickScheduler()
    private val screen = Screen()
    private val hellos = LinkedBlockingQueue<Pair<String, String>>()
    private val sockets = LinkedBlockingQueue<WebSocket>()
    private val requests = LinkedBlockingQueue<Pair<WebSocket, ControlRequest>>()
    private var announced = emptyList<InetAddress>()
    private var link: MacLink? = null
    private val daemons = mutableListOf<FakeDaemon>()
    private val doors = mutableListOf<Door>()

    @AfterTest
    fun stop() {
        link?.stop()
        doors.forEach { it.close() }
        daemons.forEach { it.close() }
        scheduler.end()
    }

    @Test
    fun connection_reaches_control_of_the_daemon() {
        val v6 = InetAddress.getByName("::1")
        val public = InetAddress.getByAddress(byteArrayOf(192.toByte(), 0, 2, 10))
        announced = listOf(loopback, v6, public)
        val daemon = serve()
        connect(daemon.port)
        screen.waitFor(LinkState.Live)
        val (path, hello) = assertNotNull(hellos.poll(10, TimeUnit.SECONDS))
        assertEquals("/control", path)
        assertEquals(ControlHello(PROTO, "test phone"), ControlHello.decode(hello))

        // What the Mac says about its addresses is stored for the next start.
        val book = AddressBook(listOf(loopback), listOf(loopback, v6))
        waitUntil { SavedConnection.load(preferences)?.addresses == book }
        assertEquals(listOf(true, false), screen.trying.toList())
    }

    @Test
    fun connection_a_refused_key_means_removed() {
        val daemon = serve()
        connect(daemon.port)
        screen.waitFor(LinkState.Live)
        // As the daemon does it: off the list first, and then the connection ends.
        daemon.paired.clear()
        assertNotNull(sockets.poll(10, TimeUnit.SECONDS)).close(1008, "not paired")
        screen.waitFor(LinkState.NotPaired)
        assertNull(SavedConnection.load(preferences))
        assertTrue(SavedConnection.wasRemoved(preferences))

        // Not even a new network starts another try.
        val knocks = daemon.knocks.get()
        checkNotNull(link).networkChanged()
        Thread.sleep(1_000)
        assertEquals(knocks, daemon.knocks.get())
        assertEquals(LinkState.NotPaired, screen.states.last())
        assertFalse(screen.trying.last())
    }

    @Test
    fun `a phone that was removed while it was away is told so too`() {
        val daemon = serve()
        daemon.paired.clear()
        connect(daemon.port)
        screen.waitFor(LinkState.NotPaired)
        assertNull(SavedConnection.load(preferences))
        assertFalse(LinkState.Live in screen.states)
    }

    @Test
    fun `any other alert from the Mac keeps the pairing`() {
        // As the app is built, and a server that really says no, only with another alert.
        val daemon = serve()
        daemon.paired.clear()
        connect(daemon.port, transport = DaemonClient(phone))
        repeat(2) { screen.waitForProblem(LinkProblem.Unreachable) }
        checkNotNull(link).stop()

        // In Android's words, from a Mac that has proved its key.
        for (alert in listOf("CERTIFICATE_UNKNOWN", "HANDSHAKE_FAILURE")) {
            connect(daemon.port, transport = Saying("error:1:SSL routines:x:SSLV3_ALERT_$alert"))
            repeat(2) { screen.waitForProblem(LinkProblem.Unreachable) }
            checkNotNull(link).stop()
        }
        assertFalse(LinkState.NotPaired in screen.states)
        assertNotNull(SavedConnection.load(preferences))

        connect(daemon.port, transport = Saying("error:1:SSL routines:x:TLSV1_ALERT_ACCESS_DENIED"))
        screen.waitFor(LinkState.NotPaired)
        assertNull(SavedConnection.load(preferences))
    }

    @Test
    fun connection_a_lost_network_is_no_removal() {
        val first = serve()
        val door = Door(first).also { doors += it }
        connect(door.port)
        screen.waitFor(LinkState.Live)
        val stored = assertNotNull(SavedConnection.load(preferences))

        // It breaks, and the daemon says goodbye as it does when it stops.
        first.breakAll()
        screen.waitForProblem(LinkProblem.Lost)
        screen.waitFor(LinkState.Live)
        assertNotNull(sockets.poll(10, TimeUnit.SECONDS))
        assertNotNull(sockets.poll(10, TimeUnit.SECONDS)).close(1001, "")
        screen.waitForProblem(LinkProblem.Lost)
        screen.waitFor(LinkState.Live)

        // The phone leaves the network and comes back.
        checkNotNull(link).networkLost()
        screen.waitFor(LinkState.Offline(OfflineReason.NoNetwork))
        checkNotNull(link).networkChanged()
        screen.waitFor(LinkState.Live)

        // The daemon ends.
        door.behind = ::hangUp
        first.close()
        repeat(2) { screen.waitForProblem(LinkProblem.Unreachable) }

        // Another machine has its address. It would refuse the phone, but is never asked.
        val stranger = serve(HeldCertificate.Builder().build())
        stranger.paired.clear()
        door.leadTo(stranger)
        repeat(2) { screen.waitForProblem(LinkProblem.WrongKey) }
        assertEquals(0, stranger.server.requestCount)
        assertEquals(1, screen.wrongKeys)

        // Somebody on the way says no in the Mac's name, without its key.
        door.behind = ::sayNo
        checkNotNull(link).networkChanged()
        repeat(2) { screen.waitForProblem(LinkProblem.Unreachable) }

        assertFalse(LinkState.NotPaired in screen.states)
        assertEquals(stored, SavedConnection.load(preferences))
        door.leadTo(serve())
        checkNotNull(link).networkChanged()
        screen.waitFor(LinkState.Live)
    }

    @Test
    fun `without a network nothing is tried until there is one`() {
        val daemon = serve()
        connect(daemon.port, hasNetwork = false)
        screen.waitFor(LinkState.Offline(OfflineReason.NoNetwork))
        assertEquals(0, daemon.knocks.get())
        checkNotNull(link).networkChanged()
        screen.waitFor(LinkState.Live)
    }

    @Test
    fun `an old connection says nothing after its end`() {
        val daemon = serve()
        connect(daemon.port)
        screen.waitFor(LinkState.Live)
        val before = screen.states.toList()
        daemon.paired.clear()
        checkNotNull(link).stop()
        daemon.breakAll()
        Thread.sleep(500)
        assertEquals(before, screen.states.toList())
        assertNotNull(SavedConnection.load(preferences))
    }

    @Test
    fun requests_get_one_answer_on_the_main_thread() {
        val main = Executors.newSingleThreadExecutor()
        val mainThread = main.submit(Callable { Thread.currentThread() }).get()
        val answers = LinkedBlockingQueue<Pair<String, Answer>>()
        val wrongThreads = AtomicInteger()
        fun ask(name: String, op: ControlOp = ControlOp.ListProjects) = main.execute {
            checkNotNull(link).request(op) {
                if (Thread.currentThread() !== mainThread) wrongThreads.incrementAndGet()
                answers += name to it
            }
        }
        fun answer() = assertNotNull(answers.poll(10, TimeUnit.SECONDS))
        fun heard() = assertNotNull(requests.poll(10, TimeUnit.SECONDS))
        fun reply(to: Pair<WebSocket, ControlRequest>, result: ControlResult) =
            to.first.send(ControlReply(to.second.id, result).encode())

        val daemon = serve()

        // No connection: nothing is sent.
        connect(daemon.port, hasNetwork = false, main = { main.execute(it) })
        ask("early")
        assertEquals("early" to Answer.NotSent, answer())
        checkNotNull(link).networkChanged()
        screen.waitFor(LinkState.Live)

        ask("one")
        val projects = ControlResult.Projects(listOf("shop-api"))
        reply(heard(), projects)
        assertEquals("one" to Answer.Result(projects), answer())

        // Two at once, answered the other way round.
        ask("first")
        ask("second", ControlOp.ListSessions)
        val first = heard()
        val second = heard()
        val sessions = ControlResult.Sessions(emptyList())
        reply(second, sessions)
        reply(first, projects)
        assertEquals("second" to Answer.Result(sessions), answer())
        assertEquals("first" to Answer.Result(projects), answer())

        // The connection breaks before the answer.
        ask("broken")
        heard()
        daemon.breakAll()
        assertEquals("broken" to Answer.Unknown, answer())

        // The app lets go of the connection before the answer.
        screen.waitFor(LinkState.Live)
        ask("left")
        heard()
        main.submit { checkNotNull(link).stop() }.get()
        assertEquals("left" to Answer.Unknown, answer())

        assertNull(answers.poll(500, TimeUnit.MILLISECONDS))
        assertNull(requests.poll())
        assertEquals(0, wrongThreads.get())
        main.shutdown()
    }

    private fun connect(
        port: Int,
        hasNetwork: Boolean = true,
        transport: Transport = DaemonClient(phone, refusal = JAVAS_REFUSAL),
        main: (() -> Unit) -> Unit = scheduler::post,
    ) {
        val key = mac.certificate.keyFingerprint()
        val saved = SavedConnection(key, AddressBook(listOf(loopback)), port)
        SavedConnection.save(preferences, saved)
        val new = MacLink(
            saved, "test phone", transport, allowLoopback = true,
            preferences, scheduler, main, screen,
        )
        link = new
        screen.forgetNews()
        new.start(hasNetwork)
    }

    private fun serve(mac: HeldCertificate = this.mac) =
        FakeDaemon(mac, phone.fingerprint) { request ->
            val path = request.url.encodedPath
            if (path == "/control") {
                MockResponse.Builder().webSocketUpgrade(Control(path)).build()
            } else {
                MockResponse.Builder().code(404).build()
            }
        }.also { daemons += it }

    /** Nobody is there who could answer. */
    private fun hangUp(phone: Socket) = phone.close()

    /** Answers a hello with an alert, access_denied, that nothing proves. */
    private fun sayNo(phone: Socket) {
        phone.getInputStream().read(ByteArray(4096))
        phone.getOutputStream().write(byteArrayOf(21, 3, 3, 0, 2, 2, 49))
        phone.getInputStream().read()
    }

    /** Every connection ends with this alert, after the Mac has proved its key. */
    private class Saying(private val alert: String) : Transport {
        override fun open(
            address: InetAddress,
            port: Int,
            path: String,
            daemon: Fingerprint,
            listener: Transport.Listener,
        ): Transport.Connection {
            listener.onProblem(problemOf(SSLProtocolException(alert), wasOpen = false, daemon))
            return object : Transport.Connection {
                override fun send(text: String) = false
                override fun close() = Unit
                override fun cancel() = Unit
            }
        }
    }

    private inner class Control(private val path: String) : WebSocketListener() {
        override fun onMessage(webSocket: WebSocket, text: String) {
            // A request, which the test answers when it likes.
            if ("\"op\"" in text) {
                val request = (ControlRequest.decode(text) as Incoming.Known).message
                requests += webSocket to request
                return
            }
            hellos += path to text
            webSocket.send(ControlLink.Ready(PROTO).encode())
            webSocket.send(ControlEvent.Addresses(announced).encode())
            sockets += webSocket
        }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
            webSocket.close(code, reason)
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = Unit
    }

    private class Screen : MacLink.Listener {
        val states: MutableList<LinkState> = CopyOnWriteArrayList()
        val trying: MutableList<Boolean> = CopyOnWriteArrayList()

        @Volatile
        var wrongKeys = 0
        private val news = LinkedBlockingQueue<LinkState>()

        override fun onState(state: LinkState) {
            states += state
            news += state
        }

        override fun onWrongKey() {
            wrongKeys++
        }

        override fun onTrying(isTrying: Boolean) {
            trying += isTrying
        }

        /** What an earlier connection has said does not count for the next one. */
        fun forgetNews() = news.clear()

        fun waitFor(state: LinkState) = waitFor("$state") { it == state }

        /** At the end of a round. */
        fun waitForProblem(problem: LinkProblem) = waitFor("$problem") {
            it is LinkState.Reconnecting && it.problem == problem && it.retryIn != null
        }

        private fun waitFor(what: String, isRight: (LinkState) -> Boolean) {
            // For all of it: a client that tries again and again always has news.
            val end = System.nanoTime() + TimeUnit.SECONDS.toNanos(15)
            while (true) {
                val next = news.poll(end - System.nanoTime(), TimeUnit.NANOSECONDS)
                    ?: error("no $what, only $states")
                if (isRight(next)) return
            }
        }
    }

    private fun waitUntil(isSo: () -> Boolean) {
        repeat(200) { if (isSo()) return else Thread.sleep(50) }
        error("it never happened")
    }

    /** One thread, whose clock runs ten times faster. */
    private class QuickScheduler : Scheduler {
        private val thread = ScheduledThreadPoolExecutor(1)

        override fun post(task: () -> Unit) = thread.execute(task)

        override fun after(delay: Duration, task: () -> Unit): Scheduler.Timer {
            val timer = thread.schedule(task, delay.toMillis() / 10, TimeUnit.MILLISECONDS)
            return Scheduler.Timer { timer.cancel(false) }
        }

        fun end() {
            thread.shutdownNow()
        }
    }
}

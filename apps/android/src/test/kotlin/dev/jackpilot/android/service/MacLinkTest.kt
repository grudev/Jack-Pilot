package dev.jackpilot.android.service

import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.net.FakeDaemon
import dev.jackpilot.android.net.keyFingerprint
import dev.jackpilot.android.net.loopback
import dev.jackpilot.android.net.toIdentity
import dev.jackpilot.core.PROTO
import dev.jackpilot.core.session.AddressBook
import dev.jackpilot.core.session.LinkProblem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.OfflineReason
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.wire.ControlEvent
import dev.jackpilot.core.wire.ControlHello
import dev.jackpilot.core.wire.ControlLink
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.time.Duration
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.ScheduledThreadPoolExecutor
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread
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

    private fun connect(port: Int, hasNetwork: Boolean = true) {
        val key = mac.certificate.keyFingerprint()
        val saved = SavedConnection(key, AddressBook(listOf(loopback)), port)
        SavedConnection.save(preferences, saved)
        val new = MacLink(
            saved, "test phone", DaemonClient(phone), allowLoopback = true,
            preferences, scheduler, main = scheduler::post, screen,
        )
        link = new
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

    /**
     * One address for a whole test, while what is behind it changes. A port that is freed and used
     * again could belong to another program in between.
     */
    private class Door(daemon: FakeDaemon) : AutoCloseable {
        private val server = ServerSocket(0, 50, loopback)
        val port get() = server.localPort

        /** What a new connection meets. It is closed after that. */
        @Volatile
        var behind: (Socket) -> Unit = {}

        init {
            leadTo(daemon)
            thread(isDaemon = true) {
                // Ends when the door is closed.
                runCatching { while (true) enter(server.accept()) }
            }
        }

        fun leadTo(daemon: FakeDaemon) {
            behind = { phone -> Socket(loopback, daemon.port).use { pass(phone, it) } }
        }

        private fun enter(phone: Socket) {
            // Read here, so that a change counts for every connection after it.
            val now = behind
            thread(isDaemon = true) { phone.use { runCatching { now(it) } } }
        }

        /** Until one side ends. Then both do. */
        private fun pass(phone: Socket, daemon: Socket) {
            val back = thread(isDaemon = true) {
                runCatching { daemon.getInputStream().copyTo(phone.getOutputStream()) }
                phone.close()
            }
            runCatching { phone.getInputStream().copyTo(daemon.getOutputStream()) }
            daemon.close()
            back.join()
        }

        override fun close() = server.close()
    }

    /** Nobody is there who could answer. */
    private fun hangUp(phone: Socket) = phone.close()

    /** Answers a hello with an alert, access_denied, that nothing proves. */
    private fun sayNo(phone: Socket) {
        phone.getInputStream().read(ByteArray(4096))
        phone.getOutputStream().write(byteArrayOf(21, 3, 3, 0, 2, 2, 49))
        phone.getInputStream().read()
    }

    private inner class Control(private val path: String) : WebSocketListener() {
        override fun onMessage(webSocket: WebSocket, text: String) {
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

package dev.jackpilot.android.service

import dev.jackpilot.android.R
import dev.jackpilot.android.home.AddressModel
import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.net.FakeDaemon
import dev.jackpilot.android.net.JAVAS_REFUSAL
import dev.jackpilot.android.net.keyFingerprint
import dev.jackpilot.android.net.loopback
import dev.jackpilot.android.net.toIdentity
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.PROTO
import dev.jackpilot.core.parseIpAddress
import dev.jackpilot.core.session.AddressBook
import dev.jackpilot.core.session.LinkProblem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.session.Transport
import dev.jackpilot.core.session.TransportProblem
import dev.jackpilot.core.wire.ControlLink
import java.net.InetAddress
import java.time.Duration
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.ScheduledThreadPoolExecutor
import java.util.concurrent.TimeUnit
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue
import mockwebserver3.MockResponse
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.tls.HeldCertificate

/** From the field to what is stored, with the real key check. */
class TypedAddressTest {
    private val mac = HeldCertificate.Builder().build()
    private val phone = HeldCertificate.Builder().build().toIdentity()
    private val preferences = FakePreferences()
    private val scheduler = QuickScheduler()
    private val daemons = mutableListOf<FakeDaemon>()
    private val net = Net()
    private val screen = Screen()
    private var link: MacLink? = null
    private val model = AddressModel(allowLoopback = false) { address, onResult ->
        checkNotNull(link).tryAddress(address, onResult)
    }

    private val old = ip("192.168.7.10")
    private val new = ip("192.168.7.20")

    private fun ip(text: String) = checkNotNull(parseIpAddress(text))

    @AfterTest
    fun stop() {
        link?.stop()
        daemons.forEach { it.close() }
        scheduler.end()
    }

    @Test
    fun address_typed_by_hand_is_tried_first_and_kept() {
        val before = SavedConnection(mac.certificate.keyFingerprint(), AddressBook(listOf(old)), 7443)
        SavedConnection.save(preferences, before)
        // The Mac has moved while the app was closed.
        net.hosts[new] = serve(mac)
        connect()
        waitUntil { screen.isWaiting(LinkProblem.Unreachable) }
        assertFalse(new in net.opened)

        model.open()
        model.type("192.168.7.20")
        net.opened.clear()
        model.go()
        waitUntil { screen.states.last() == LinkState.Live }
        // In the first round after the tap, and before the old one.
        assertEquals(listOf(new, old), net.opened.toList())
        waitUntil { !model.isOpen && !model.isTrying }

        // Nothing else of the pairing has changed.
        val kept = before.copy(addresses = AddressBook(listOf(old), typed = new))
        waitUntil { SavedConnection.load(preferences, allowLoopback = false) == kept }
        assertEquals(listOf(new, old), screen.addresses)

        // The app starts anew, and knows it.
        checkNotNull(link).stop()
        net.opened.clear()
        connect()
        waitUntil { screen.states.last() == LinkState.Live }
        assertEquals(new, net.opened.first())
    }

    @Test
    fun address_with_another_key_is_forgotten() {
        val before = SavedConnection(mac.certificate.keyFingerprint(), AddressBook(listOf(old)), 7443)
        SavedConnection.save(preferences, before)
        val stranger = serve(HeldCertificate.Builder().build())
        net.hosts[new] = stranger
        connect()
        waitUntil { screen.isWaiting(LinkProblem.Unreachable) }

        model.open()
        model.type("192.168.7.20")
        model.go()
        waitUntil { model.problem == R.string.address_another_key }
        assertTrue(model.isOpen)
        assertFalse(model.isTrying)
        assertEquals(0, stranger.server.requestCount)

        // The next rounds leave it out, and it is not stored.
        net.opened.clear()
        waitUntil { net.opened.size >= 3 }
        assertEquals(setOf(old), net.opened.toSet())
        assertEquals(before, SavedConnection.load(preferences, allowLoopback = false))
        assertNull(screen.addresses)
        assertFalse(LinkState.Live in screen.states)
    }

    @Test
    fun `an address where nobody answers is not kept`() {
        val before = SavedConnection(mac.certificate.keyFingerprint(), AddressBook(listOf(old)), 7443)
        SavedConnection.save(preferences, before)
        connect()
        waitUntil { screen.isWaiting(LinkProblem.Unreachable) }
        model.open()
        model.type("192.168.7.20")
        model.go()
        waitUntil { model.problem == R.string.address_no_answer }
        assertEquals(before, SavedConnection.load(preferences, allowLoopback = false))
        net.opened.clear()
        waitUntil { net.opened.size >= 2 }
        assertEquals(setOf(old), net.opened.toSet())
    }

    /** As with the app in the background: no screen sees the connection, or tells the model of it. */
    @Test
    fun `a try ends without a screen if the Mac is found at an old address`() {
        val before = SavedConnection(mac.certificate.keyFingerprint(), AddressBook(listOf(old)), 7443)
        SavedConnection.save(preferences, before)
        connect()
        waitUntil { screen.isWaiting(LinkProblem.Unreachable) }

        // It is back at the old address in the same round that tries the new one.
        val daemon = serve(mac)
        net.onOpen = { if (it == new) net.hosts[old] = daemon }
        model.open()
        model.type("192.168.7.20")
        model.go()
        waitUntil { screen.states.last() == LinkState.Live }

        // And gone again before anybody looks.
        net.onOpen = {}
        net.hosts.clear()
        daemon.breakAll()
        waitUntil { screen.states.last() != LinkState.Live }
        waitUntil { !model.isTrying }
        assertFalse(model.isOpen)
        assertEquals(before, SavedConnection.load(preferences, allowLoopback = false))

        // Another address can be typed and tried.
        model.open()
        model.type("192.168.7.30")
        assertEquals("192.168.7.30", model.text)
        model.go()
        waitUntil { model.problem == R.string.address_no_answer }
        assertTrue(ip("192.168.7.30") in net.opened)
    }

    private fun connect() {
        val saved = checkNotNull(SavedConnection.load(preferences, allowLoopback = false))
        screen.states.clear()
        screen.states += LinkState.Connecting
        val made = MacLink(
            saved, "test phone", net, allowLoopback = false,
            preferences, scheduler, scheduler::post, screen,
        )
        link = made
        made.start(hasNetwork = true)
    }

    private fun serve(key: HeldCertificate) = FakeDaemon(key, phone.fingerprint) {
        MockResponse.Builder().webSocketUpgrade(Control()).build()
    }.also { daemons += it }

    /** Real connections to the loopback interface, in place of the private addresses in [hosts]. */
    private inner class Net : Transport {
        val hosts = ConcurrentHashMap<InetAddress, FakeDaemon>()
        val opened: MutableList<InetAddress> = CopyOnWriteArrayList()

        /** Before each connection. */
        @Volatile
        var onOpen: (InetAddress) -> Unit = {}
        private val real = DaemonClient(phone, refusal = JAVAS_REFUSAL)

        override fun open(
            address: InetAddress,
            port: Int,
            path: String,
            daemon: Fingerprint,
            listener: Transport.Listener,
        ): Transport.Connection {
            opened += address
            onOpen(address)
            hosts[address]?.let { return real.open(loopback, it.port, path, daemon, listener) }
            listener.onProblem(TransportProblem.Unreachable)
            return object : Transport.Connection {
                override fun send(text: String) = false
                override fun close() = Unit
                override fun cancel() = Unit
            }
        }
    }

    private class Control : WebSocketListener() {
        override fun onMessage(webSocket: WebSocket, text: String) {
            webSocket.send(ControlLink.Ready(PROTO).encode())
        }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
            webSocket.close(code, reason)
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = Unit
    }

    private class Screen : MacLink.Listener {
        val states: MutableList<LinkState> = CopyOnWriteArrayList()

        @Volatile
        var addresses: List<InetAddress>? = null

        override fun onState(state: LinkState) {
            states += state
        }

        override fun onAddresses(addresses: AddressBook) {
            this.addresses = addresses.all
        }

        override fun onWrongKey() = Unit
        override fun onTrying(isTrying: Boolean) = Unit

        fun isWaiting(problem: LinkProblem) =
            states.any { it is LinkState.Reconnecting && it.problem == problem && it.retryIn != null }
    }

    private fun waitUntil(isSo: () -> Boolean) {
        repeat(300) { if (isSo()) return else Thread.sleep(50) }
        error("it never happened, only ${screen.states}")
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

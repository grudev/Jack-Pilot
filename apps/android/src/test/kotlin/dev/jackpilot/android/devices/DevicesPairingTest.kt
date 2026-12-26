package dev.jackpilot.android.devices

import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.net.FakeDaemon
import dev.jackpilot.android.net.JAVAS_REFUSAL
import dev.jackpilot.android.net.keyFingerprint
import dev.jackpilot.android.net.loopback
import dev.jackpilot.android.net.toIdentity
import dev.jackpilot.android.service.FakePreferences
import dev.jackpilot.android.service.MacLink
import dev.jackpilot.android.service.SavedConnection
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
import java.time.Duration
import java.util.concurrent.Callable
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.ScheduledThreadPoolExecutor
import java.util.concurrent.TimeUnit
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue
import mockwebserver3.MockResponse
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.tls.HeldCertificate

/** This phone removes itself, from the screen's model through [MacLink] to a server. */
class DevicesPairingTest {
    private val mac = HeldCertificate.Builder().build()
    private val phone = HeldCertificate.Builder().build().toIdentity()
    private val closers = mutableListOf<() -> Unit>()

    @AfterTest
    fun stop() = closers.asReversed().forEach { it() }

    @Test
    fun devices_revoking_this_phone_leads_to_the_pairing() {
        // With the last message, and with only the close.
        for (saysRevoked in listOf(true, false)) removesItself(saysRevoked)
    }

    private fun removesItself(saysRevoked: Boolean) {
        val main = ScheduledThreadPoolExecutor(1).also { closers += { it.shutdownNow() } }
        fun <T> onMain(task: () -> T): T = main.submit(Callable(task)).get(10, TimeUnit.SECONDS)
        val scheduler = object : Scheduler {
            override fun post(task: () -> Unit) = main.execute(task)

            override fun after(delay: Duration, task: () -> Unit): Scheduler.Timer {
                val timer = main.schedule(task, delay.toMillis() / 10, TimeUnit.MILLISECONDS)
                return Scheduler.Timer { timer.cancel(false) }
            }
        }
        val revoked = CopyOnWriteArrayList<ControlOp>()
        lateinit var daemon: FakeDaemon
        val control = object : WebSocketListener() {
            override fun onMessage(webSocket: WebSocket, text: String) {
                if ("\"op\"" !in text) {
                    webSocket.send(ControlLink.Ready(PROTO).encode())
                    return
                }
                val request = (ControlRequest.decode(text) as Incoming.Known).message
                if (request.op == ControlOp.ListDevices) {
                    val me = device(1, "test phone", thisDevice = true)
                    val result = ControlResult.Devices(listOf(me))
                    webSocket.send(ControlReply(request.id, result).encode())
                } else {
                    revoked += request.op
                    daemon.paired.clear()
                    if (saysRevoked) {
                        webSocket.send(ControlReply(request.id, ControlResult.Revoked).encode())
                    }
                    webSocket.close(1008, "not paired")
                }
            }

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = Unit
        }
        daemon = FakeDaemon(mac, phone.fingerprint) {
            MockResponse.Builder().webSocketUpgrade(control).build()
        }
        closers += { daemon.close() }

        val preferences = FakePreferences()
        val saved = SavedConnection(
            mac.certificate.keyFingerprint(),
            AddressBook(listOf(loopback)),
            daemon.port,
        )
        SavedConnection.save(preferences, saved)
        val states = CopyOnWriteArrayList<LinkState>()
        var model: DevicesModel? = null
        val link = MacLink(
            saved, "test phone", DaemonClient(phone, refusal = JAVAS_REFUSAL),
            allowLoopback = true, preferences, scheduler, scheduler::post,
            object : MacLink.Listener {
                override fun onState(state: LinkState) {
                    states += state
                    model?.connection(state)
                }

                override fun onWrongKey() = Unit

                override fun onTrying(isTrying: Boolean) = Unit
            },
        )
        closers += { link.stop() }
        val prompt = FakeUnlock()
        val screen = DevicesModel(link::request, prompt)
        model = screen
        onMain { link.start(hasNetwork = true) }

        waitUntil { onMain { screen.devices != null } }
        onMain {
            screen.choose(checkNotNull(screen.devices).single())
            screen.remove()
            prompt.questions.single().step(UnlockStep.Succeeded)
        }
        waitUntil { LinkState.NotPaired in states }
        assertEquals(1, revoked.size)
        assertNull(SavedConnection.load(preferences))
        assertTrue(SavedConnection.wasRemoved(preferences))
        assertNull(onMain { screen.notice })
    }

    private fun waitUntil(isSo: () -> Boolean) {
        repeat(300) { if (isSo()) return else Thread.sleep(50) }
        error("it never happened")
    }
}

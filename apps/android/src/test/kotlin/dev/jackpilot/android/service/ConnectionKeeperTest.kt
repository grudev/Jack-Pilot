package dev.jackpilot.android.service

import dev.jackpilot.android.net.ConnectionProblem
import dev.jackpilot.android.net.ConnectionProblem.Failed
import dev.jackpilot.android.net.ConnectionProblem.Lost
import dev.jackpilot.android.net.ConnectionProblem.Refused
import dev.jackpilot.android.net.ConnectionProblem.Unreachable
import dev.jackpilot.android.net.ConnectionProblem.WrongDaemon
import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.service.ConnectionState.Connected
import dev.jackpilot.android.service.ConnectionState.Connecting
import dev.jackpilot.android.service.ConnectionState.Stopped
import dev.jackpilot.android.service.ConnectionState.Waiting
import java.io.IOException
import java.net.InetAddress
import java.time.Duration
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue
import okhttp3.Request
import okhttp3.WebSocket
import okio.ByteString

class ConnectionKeeperTest {
    private val lan = InetAddress.getByAddress(byteArrayOf(192.toByte(), 0, 2, 10))
    private val vpn = InetAddress.getByAddress(byteArrayOf(192.toByte(), 0, 2, 20))
    private val scheduler = ManualScheduler()
    private val tries = mutableListOf<Try>()
    private val states = mutableListOf<ConnectionState>()
    private val messages = mutableListOf<String>()

    @Test
    fun `the waits double up to a minute`() {
        val keeper = keeper(lan)
        keeper.start()
        val waits = List(9) {
            tries.last().fails(Unreachable)
            scheduler.waitedSeconds().also { scheduler.timePasses() }
        }
        assertEquals(listOf<Long>(1, 2, 4, 8, 16, 32, 60, 60, 60), waits)
        assertEquals(10, tries.size)
    }

    @Test
    fun `after a success the waits start again at one second`() {
        keeper(lan).start()
        repeat(4) {
            tries.last().fails(Unreachable)
            scheduler.timePasses()
        }
        tries.last().opens()
        tries.last().fails(Lost)
        assertEquals(Waiting(Lost, Duration.ofSeconds(1)), states.last())
        scheduler.timePasses()
        tries.last().opens()
        assertEquals(Connected, states.last())
    }

    @Test
    fun `a goodbye from the Mac is also a drop`() {
        keeper(lan).start()
        tries.last().opens()
        tries.last().closes()
        assertEquals(Waiting(null, Duration.ofSeconds(1)), states.last())
        scheduler.timePasses()
        assertEquals(2, tries.size)
    }

    @Test
    fun `a new network ends the wait and resets it`() {
        val keeper = keeper(lan)
        keeper.start()
        repeat(5) {
            tries.last().fails(Unreachable)
            scheduler.timePasses()
        }
        tries.last().fails(Unreachable)
        assertEquals(32, scheduler.waitedSeconds())

        keeper.networkChanged()
        assertEquals(7, tries.size)
        assertNull(scheduler.wait)
        tries.last().fails(Unreachable)
        assertEquals(1, scheduler.waitedSeconds())
    }

    @Test
    fun `a wait that was over just before a new network does not connect twice`() {
        val keeper = keeper(lan)
        keeper.start()
        tries.last().fails(Unreachable)
        val overdue = checkNotNull(scheduler.wait).task
        keeper.networkChanged()
        overdue()
        assertEquals(2, tries.size)
    }

    @Test
    fun `a new network replaces an open connection, whose late failure changes nothing`() {
        val keeper = keeper(lan)
        keeper.start()
        val old = tries.last().apply { opens() }
        keeper.networkChanged()
        assertTrue(old.socket.closed)
        val new = tries.last().apply { opens() }

        val before = states.toList()
        old.says("late")
        old.fails(Lost)
        old.closes()
        assertEquals(before, states)
        assertEquals(emptyList(), messages)
        assertNull(scheduler.wait)
        assertEquals(2, tries.size)
        assertFalse(new.socket.closed || new.socket.cancelled)
        assertTrue(keeper.send("hello"))
        assertEquals(listOf("hello"), new.socket.sent)
    }

    @Test
    fun `an attempt that is not open yet is cut off when it is replaced`() {
        val keeper = keeper(lan)
        keeper.start()
        keeper.networkChanged()
        assertTrue(tries.first().socket.cancelled)
        tries.first().opens()
        assertEquals(listOf<ConnectionState>(Connecting, Connecting), states)
    }

    @Test
    fun `the addresses are tried in turn, and from the first again after the wait`() {
        keeper(lan, vpn).start()
        tries.last().fails(Unreachable)
        assertNull(scheduler.wait)
        tries.last().fails(Failed)
        assertEquals(1, scheduler.waitedSeconds())
        scheduler.timePasses()
        assertEquals(listOf(lan, vpn, lan), tries.map { it.address })
    }

    @Test
    fun `a refusal ends the tries, also at the other addresses`() {
        keeper(lan, vpn).start()
        tries.last().fails(Refused)
        assertEquals(Stopped(Refused), states.last())
        assertNull(scheduler.wait)
        assertEquals(1, tries.size)
    }

    @Test
    fun `an open connection that gets refused is not tried again`() {
        keeper(lan).start()
        tries.last().opens()
        tries.last().fails(Refused)
        assertEquals(Stopped(Refused), states.last())
        assertNull(scheduler.wait)
    }

    @Test
    fun `only strangers at all addresses end the tries`() {
        keeper(lan, vpn).start()
        tries.last().fails(WrongDaemon)
        tries.last().fails(WrongDaemon)
        assertEquals(Stopped(WrongDaemon), states.last())
        assertNull(scheduler.wait)
    }

    @Test
    fun `a stranger at one address is not asked often`() {
        keeper(lan, vpn).start()
        tries.last().fails(WrongDaemon)
        tries.last().fails(Unreachable)
        assertEquals(Waiting(WrongDaemon, Duration.ofSeconds(60)), states.last())
    }

    @Test
    fun `after a refusal a new network is worth one try`() {
        val keeper = keeper(lan)
        keeper.start()
        tries.last().fails(Refused)
        keeper.networkChanged()
        tries.last().fails(Refused)
        assertEquals(2, tries.size)
        assertNull(scheduler.wait)
    }

    @Test
    fun `nothing happens after a stop`() {
        val keeper = keeper(lan)
        keeper.start()
        tries.last().fails(Unreachable)
        val overdue = checkNotNull(scheduler.wait).task
        keeper.stop()
        overdue()
        keeper.networkChanged()
        assertEquals(1, tries.size)
        assertNull(scheduler.wait)
        assertFalse(keeper.send("hello"))
    }

    private fun keeper(vararg addresses: InetAddress): ConnectionKeeper {
        val listener = object : ConnectionKeeper.Listener {
            override fun onState(state: ConnectionState) {
                states += state
            }

            override fun onMessage(text: String) {
                messages += text
            }

            override fun onProblem(problem: ConnectionProblem, error: Throwable) = Unit
        }
        return ConnectionKeeper(addresses.toList(), scheduler, listener) { address, events ->
            Try(address, events).also { tries += it }.connection
        }
    }

    private class Try(val address: InetAddress, private val events: DaemonClient.Listener) {
        val socket = FakeSocket()
        val connection = DaemonClient.Connection(socket)

        fun opens() = events.onOpen()
        fun says(text: String) = events.onMessage(text)
        fun closes() = events.onClosed()
        fun fails(problem: ConnectionProblem) = events.onProblem(problem, IOException())
    }

    private class Wait(val after: Duration, val task: () -> Unit)

    /** Time passes only when the test says so. */
    private class ManualScheduler : ConnectionKeeper.Scheduler {
        var wait: Wait? = null
            private set

        fun waitedSeconds(): Long = checkNotNull(wait).after.seconds

        fun timePasses() {
            val over = checkNotNull(wait)
            wait = null
            over.task()
        }

        override fun post(task: () -> Unit) = task()

        override fun wake(after: Duration, task: () -> Unit) {
            wait = Wait(after, task)
        }

        override fun cancelWake() {
            wait = null
        }
    }

    private class FakeSocket : WebSocket {
        val sent = mutableListOf<String>()
        var closed = false
            private set
        var cancelled = false
            private set

        override fun request(): Request = error("not used")
        override fun queueSize(): Long = 0
        override fun send(text: String): Boolean = sent.add(text)
        override fun send(bytes: ByteString): Boolean = error("not used")

        override fun close(code: Int, reason: String?): Boolean {
            closed = true
            return true
        }

        override fun cancel() {
            cancelled = true
        }
    }
}

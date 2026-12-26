package dev.jackpilot.android.pairing

import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.session.Transport
import dev.jackpilot.core.session.TransportProblem
import java.net.InetAddress
import java.time.Duration

/**
 * Tries all addresses of a Mac together and keeps the first one that has the right key, as the core
 * does for a paired phone. Only for one connection, and it does not try again.
 *
 * Use it on the thread of the [scheduler]. The [owner] is called there too, and never after [cancel].
 */
internal class Round(
    private val mac: Fingerprint,
    private val scheduler: Scheduler,
    private val owner: Owner,
) {
    interface Owner {
        /** The other side has proved that it has the key of the Mac. Nothing was sent yet. */
        fun onOpen()
        fun onMessage(text: String)
        fun onEnd(end: End)
    }

    enum class End {
        /** It was open. */
        Lost,

        /** Somebody has answered, but not the Mac. */
        Stranger,

        /** The Mac itself does not let this phone in. */
        Refused,
        Unreachable,
    }

    private val tries = mutableListOf<Try>()
    private var taken: Try? = null
    private var sawStranger = false
    private var patience: Scheduler.Timer? = null

    fun open(transport: Transport, addresses: List<InetAddress>, port: Int, path: String) {
        tries += List(addresses.size) { Try() }
        patience = scheduler.after(PATIENCE) { if (taken == null && tries.isNotEmpty()) end() }
        for ((address, each) in addresses.zip(tries)) {
            each.connection = transport.open(address, port, path, mac, each)
        }
    }

    /** Only after [Owner.onOpen]. */
    fun send(text: String) {
        taken?.connection?.send(text)
    }

    fun cancel() {
        patience?.cancel()
        val old = tries.toList()
        val open = taken
        tries.clear()
        taken = null
        for (each in old) if (each === open) each.connection?.close() else each.connection?.cancel()
    }

    private fun end(end: End = if (sawStranger) End.Stranger else End.Unreachable) {
        cancel()
        owner.onEnd(end)
    }

    private inner class Try : Transport.Listener {
        var connection: Transport.Connection? = null

        // The transport has checked the key. This is the last look before anything is said.
        override fun onOpen(daemon: Fingerprint) = ifCurrent {
            if (daemon != mac) {
                connection?.cancel()
                return@ifCurrent failed(isStranger = true)
            }
            patience?.cancel()
            taken = this
            for (other in tries) if (other !== this) other.connection?.cancel()
            tries.retainAll { it === this }
            owner.onOpen()
        }

        override fun onMessage(text: String) = ifCurrent {
            if (taken === this) owner.onMessage(text)
        }

        override fun onClosed() = ifCurrent { failed() }

        override fun onProblem(problem: TransportProblem) = ifCurrent {
            when (problem) {
                TransportProblem.WrongKey -> failed(isStranger = true)
                is TransportProblem.KeyRefused ->
                    if (problem.daemon == mac) end(End.Refused) else failed(isStranger = true)
                else -> failed()
            }
        }

        private fun failed(isStranger: Boolean = false) {
            if (isStranger) sawStranger = true
            tries.remove(this)
            when {
                taken === this -> end(End.Lost)
                // Another address can still be the right one.
                tries.isEmpty() -> end()
            }
        }

        private fun ifCurrent(action: () -> Unit) = scheduler.post {
            if (this in tries) action()
        }
    }

    private companion object {
        /** A server that accepts and then says nothing would hold us for longer. */
        val PATIENCE: Duration = Duration.ofSeconds(15)
    }
}

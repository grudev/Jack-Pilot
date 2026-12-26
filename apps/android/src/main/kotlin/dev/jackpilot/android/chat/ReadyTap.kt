package dev.jackpilot.android.chat

import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.session.Transport
import dev.jackpilot.core.wire.AgentFrame
import dev.jackpilot.core.wire.ClientFrame
import dev.jackpilot.core.wire.Incoming
import dev.jackpilot.core.wire.WireException
import dev.jackpilot.core.wire.WirePath
import java.net.InetAddress

/**
 * Tells a chat what the core does not. [onReady] has the newest number out of each `ready` of a
 * session, before the core hears the message: then the chat knows when it has all that the Mac had.
 * [onSaid] has the id of each prompt that has gone out, on the thread that sent it.
 */
internal class ReadyTap(
    private val real: Transport,
    private val onReady: (path: String, seq: Long) -> Unit,
    private val onSaid: (path: String, promptId: String) -> Unit,
) : Transport {
    override fun open(
        address: InetAddress,
        port: Int,
        path: String,
        daemon: Fingerprint,
        listener: Transport.Listener,
    ): Transport.Connection {
        if (path == WirePath.CONTROL) return real.open(address, port, path, daemon, listener)
        val tapped = object : Transport.Listener by listener {
            private var isFirst = true

            override fun onMessage(text: String) {
                // Only the first one, which is `ready`: the others can be large.
                if (isFirst) peek(path, text)
                isFirst = false
                listener.onMessage(text)
            }
        }
        val connection = real.open(address, port, path, daemon, tapped)
        return object : Transport.Connection by connection {
            override fun send(text: String): Boolean {
                val isSent = connection.send(text)
                if (isSent) noteSaid(path, text)
                return isSent
            }
        }
    }

    private fun noteSaid(path: String, text: String) {
        val incoming = try {
            ClientFrame.decode(text)
        } catch (_: WireException) {
            return
        }
        val say = (incoming as? Incoming.Known)?.message as? ClientFrame.Say ?: return
        onSaid(path, say.id)
    }

    private fun peek(path: String, text: String) {
        val incoming = try {
            AgentFrame.decode(text)
        } catch (_: WireException) {
            return
        }
        val ready = (incoming as? Incoming.Known)?.message as? AgentFrame.Ready ?: return
        onReady(path, ready.seq)
    }
}

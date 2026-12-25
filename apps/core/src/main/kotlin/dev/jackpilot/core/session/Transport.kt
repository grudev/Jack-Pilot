package dev.jackpilot.core.session

import dev.jackpilot.core.Fingerprint
import java.net.InetAddress

/** Opens WebSockets over mutual TLS 1.3. The app supplies it, so nothing here knows the network. */
fun interface Transport {
    /**
     * Returns at once, and never throws because of the network: [listener] hears how it went.
     *
     * The transport checks that the other side has the key [daemon] before it sends anything.
     */
    fun open(
        address: InetAddress,
        port: Int,
        path: String,
        daemon: Fingerprint,
        listener: Listener,
    ): Connection

    interface Connection {
        /** False if the connection is closed or closing. True does not mean that it arrived. */
        fun send(text: String): Boolean

        /** Says goodbye, after what is still waiting to be sent. */
        fun close()

        /** Ends it at once, also before it is open. */
        fun cancel()
    }

    /** Called on any thread, but in order. After [onClosed] or [onProblem] nothing more comes. */
    interface Listener {
        /** [daemon] is the key that the other side has shown and proved, not the expected one. */
        fun onOpen(daemon: Fingerprint)
        fun onMessage(text: String)
        fun onClosed()
        fun onProblem(problem: TransportProblem)
    }
}

sealed interface TransportProblem {
    /** No answer, or anything else that went wrong before the connection was open. */
    data object Unreachable : TransportProblem

    /** Something answered, but not with the expected key. Nothing was sent to it. */
    data object WrongKey : TransportProblem

    /**
     * The other side does not let this phone in. With TLS 1.3 this can come after
     * [Transport.Listener.onOpen], in place of the first message.
     *
     * @property daemon the key that the other side has proved before. Without one, anybody on the
     * way could have sent the refusal: then it is [Unreachable].
     */
    data class KeyRefused(val daemon: Fingerprint) : TransportProblem

    /** The other side sent a message over the limit. It was not read, and the connection ended. */
    data object TooLarge : TransportProblem

    /** It was open, and then it broke. */
    data object Broken : TransportProblem
}

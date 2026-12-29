package dev.jackpilot.core.session

import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.PROTO
import dev.jackpilot.core.wire.ControlEvent
import dev.jackpilot.core.wire.ControlHello
import dev.jackpilot.core.wire.ControlLink
import dev.jackpilot.core.wire.ControlMessage
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlReply
import dev.jackpilot.core.wire.ControlRequest
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.ErrorCode
import dev.jackpilot.core.wire.Incoming
import dev.jackpilot.core.wire.PushInfo
import dev.jackpilot.core.wire.WireException
import dev.jackpilot.core.wire.WirePath
import dev.jackpilot.core.wire.numberOrNull
import dev.jackpilot.core.wire.parseObject
import java.net.InetAddress

/**
 * One paired Mac: its control connection, and one connection for each session that is followed.
 * Each of them reconnects by itself.
 *
 * **One thread owns all state here**, the one that [Scheduler] runs its tasks on. Call every
 * function of this class and of [SessionClient] on it. The listeners are called on it, and may call
 * back. Only the [Transport] may call from any thread, because what it reports is posted first.
 * There are no locks.
 *
 * @param daemon the key from the pairing code. Nothing else decides who is the Mac.
 * @param newId makes an id that never comes again, from at least 128 random bits
 * @param allowLoopback only for a debug build
 */
class MacClient(
    daemon: Fingerprint,
    port: Int,
    addresses: AddressBook,
    private val clientName: String,
    transport: Transport,
    scheduler: Scheduler,
    private val newId: () -> String,
    private val listener: Listener,
    private val allowLoopback: Boolean = false,
) {
    interface Listener {
        /** Of the control connection. */
        fun onState(state: LinkState)

        /** Store them, and give them to the next [MacClient]. */
        fun onAddresses(addresses: AddressBook)

        /**
         * Another machine has this address now. It got nothing from us. Each connection says so, in
         * each round.
         */
        fun onWrongKey(address: InetAddress)

        /**
         * The end of a [request].
         *
         * @param result null if there is no answer that this version can read, or if the connection
         * was lost before it came. Then the Mac may have done it all the same.
         */
        fun onReply(requestId: Long, result: ControlResult?)

        /** What became of [tryAddress], once for each address that was tried. */
        fun onTried(address: InetAddress, result: TriedAddress) = Unit

        /** Everything that the Mac says by itself, but for its addresses. It can come again. */
        fun onEvent(event: ControlEvent) = Unit

        /**
         * What the next hello names as [ControlHello.lastEvent]: the largest id that the app has
         * stored. The Mac sends again what came after it.
         */
        fun lastEvent(): Long? = null

        /** Once for each connection, after [LinkState.Live]. Null if the Mac has no push server. */
        fun onPush(push: PushInfo?) = Unit
    }

    private val mac = Mac(
        daemon, port, transport, scheduler, addresses,
        onRightKey = ::rightKeyAt,
        onWrongKey = ::wrongKeyAt,
        onRefused = ::stopAll,
    )
    private val control = Link(mac, WirePath.CONTROL, ControlOwner())
    private val sessions = LinkedHashMap<String, SessionClient>()

    /** What every connection shows while there is a reason not to try. Null when they may run. */
    private var stopped: LinkState? = LinkState.Offline(OfflineReason.Off)

    private var lastRequest = 0L
    private val requests = LinkedHashSet<Long>()

    val addresses: AddressBook get() = mac.addresses

    /** Also the way to try again after [LinkState.NotPaired] and [LinkState.WrongVersion]. */
    fun start() {
        stopped = null
        for (link in links()) if (stopped == null) link.start()
    }

    fun stop() = stopAll(LinkState.Offline(OfflineReason.Off))

    /** There is a network, and it may be another one. Everything connects again at once. */
    fun networkChanged() {
        mac.hasNetwork = true
        links().forEach(Link::networkChanged)
    }

    fun networkLost() {
        mac.hasNetwork = false
        links().forEach(Link::networkLost)
        tried(TriedAddress.NotTried)
    }

    /** Ends the waits for a next try. What is connected, or being tried, goes on. */
    fun tryNow() = links().forEach(Link::tryNow)

    /**
     * Tries an address that a person has typed, at once and before the others. It is kept once the
     * right key has answered there, and is forgotten otherwise. False if nothing is tried: the
     * address is not private, there is no network, or the Mac is connected.
     */
    fun tryAddress(address: InetAddress): Boolean {
        val canTry = stopped == null && mac.hasNetwork && !control.isReady
        if (!canTry || !isPrivate(address, allowLoopback)) return false
        tried(TriedAddress.NotTried)
        mac.candidate = address
        for (link in links()) if (!link.isReady) link.networkChanged()
        return true
    }

    /**
     * Follows a session, from where [saved] ends. If it is followed already, the old
     * [SessionClient] ends first. Null if no session can have this [id].
     */
    fun follow(id: String, saved: SavedSession, listener: SessionClient.Listener): SessionClient? {
        val path = WirePath.session(id) ?: return null
        unfollow(id)
        val session = SessionClient(id, path, mac, clientName, newId, saved, listener)
        sessions[id] = session
        // Posted, so that the caller has the result before the listener hears anything.
        mac.scheduler.post {
            if (sessions[id] === session) {
                stopped?.let(session.link::stop) ?: session.link.start()
            }
        }
        return session
    }

    fun unfollow(id: String) {
        sessions.remove(id)?.link?.stop(OfflineReason.Off)
    }

    /**
     * Sends a request, and returns the number that the answer will have. Null without a connection.
     * It is never sent again by itself, because starting a session twice makes two.
     */
    fun request(op: ControlOp): Long? {
        if (!control.isReady) return null
        val id = ++lastRequest
        if (!control.send(ControlRequest(id, op).encode())) return null
        requests += id
        return id
    }

    private fun links() = listOf(control) + sessions.values.map { it.link }

    private fun stopAll(reason: LinkState) {
        stopped = reason
        // A listener may start again in the middle of this.
        for (link in links()) if (stopped === reason) link.stop(reason)
        tried(TriedAddress.NotTried)
    }

    private fun tried(result: TriedAddress) {
        val address = mac.candidate ?: return
        mac.candidate = null
        listener.onTried(address, result)
    }

    private fun rightKeyAt(address: InetAddress) {
        val isTyped = address == mac.candidate
        // One that was typed may be given up already, and answer on the connection of a session.
        if (!isTyped && address in mac.addresses.all) return
        val book = mac.addresses.copy(typed = address)
        if (book != mac.addresses) {
            mac.addresses = book
            listener.onAddresses(book)
        }
        if (isTyped) tried(TriedAddress.Kept)
    }

    private fun wrongKeyAt(address: InetAddress) {
        if (address == mac.candidate) {
            if (address == mac.addresses.typed) {
                mac.addresses = mac.addresses.copy(typed = null)
                listener.onAddresses(mac.addresses)
            }
            tried(TriedAddress.AnotherKey)
        }
        listener.onWrongKey(address)
    }

    private fun answered(id: Long, result: ControlResult?) {
        if (requests.remove(id)) listener.onReply(id, result)
    }

    private fun learn(addresses: List<InetAddress>) {
        val book = mac.addresses.learn(addresses, allowLoopback)
        if (book == mac.addresses) return
        mac.addresses = book
        listener.onAddresses(book)
    }

    private inner class ControlOwner : Link.Owner {
        override fun hello(): String =
            ControlHello(PROTO, clientName, listener.lastEvent()).encode()

        override fun onState(state: LinkState) {
            val unanswered = if (state == LinkState.Live) emptyList() else requests.toList()
            requests.removeAll(unanswered.toSet())
            listener.onState(state)
            when {
                // This one doesn't matter any more.
                state == LinkState.Live -> tried(TriedAddress.FoundElsewhere)
                // The round is over.
                state is LinkState.Reconnecting && state.retryIn != null ->
                    tried(TriedAddress.NoAnswer)
            }
            for (id in unanswered) listener.onReply(id, null)
        }

        override fun onMessage(text: String) {
            val incoming = try {
                ControlMessage.decode(text)
            } catch (_: WireException) {
                return onUnreadable(text)
            }
            when (incoming) {
                is Incoming.Unknown -> incoming.requestId?.let { answered(it, null) }
                is Incoming.Known -> when (val message = incoming.message) {
                    is ControlLink.Ready -> onReady(message)
                    is ControlLink.Error -> onError(message)
                    is ControlReply -> answered(message.id, message.result)
                    is ControlEvent.Addresses -> if (control.isReady) learn(message.addresses)
                    is ControlEvent -> if (control.isReady) listener.onEvent(message)
                }
            }
        }

        private fun onReady(ready: ControlLink.Ready) {
            when {
                ready.proto != PROTO -> mac.refused(LinkState.WrongVersion)
                control.isReady -> control.complain()
                else -> {
                    control.ready()
                    // Whoever heard of the state may have ended it.
                    if (control.isReady) listener.onPush(ready.push)
                }
            }
        }

        private fun onError(error: ControlLink.Error) {
            when {
                error.code == ErrorCode.PROTO_MISMATCH -> mac.refused(LinkState.WrongVersion)
                !control.isReady -> control.complain()
                // It names no request. If it is a bad one, the Mac closes the connection.
                else -> Unit
            }
        }

        /** Nothing is numbered here, so one bad message does not make the others wrong. */
        private fun onUnreadable(text: String) {
            if (!control.isReady) return control.complain()
            val raw = try {
                parseObject(text)
            } catch (_: WireException) {
                return
            }
            if ("result" in raw) numberOrNull(raw["id"])?.let { answered(it, null) }
        }
    }
}

/** What became of an address that a person typed. */
enum class TriedAddress {
    /** The Mac has shown its key there. */
    Kept,

    /** Another machine is there. It got nothing from us, and the address is forgotten. */
    AnotherKey,

    /** Nobody answered in this round. The address is forgotten. */
    NoAnswer,

    /** The Mac was found at another address first, and is connected. This one is forgotten. */
    FoundElsewhere,

    /** The try was not made, or not to its end. The address is forgotten. */
    NotTried,
}

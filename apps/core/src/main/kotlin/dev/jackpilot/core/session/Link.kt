package dev.jackpilot.core.session

import dev.jackpilot.core.Fingerprint
import java.net.InetAddress
import java.time.Duration

/** What all connections to one Mac share. */
internal class Mac(
    val key: Fingerprint,
    val port: Int,
    val transport: Transport,
    val scheduler: Scheduler,
    var addresses: AddressBook,
    private val onRightKey: (InetAddress) -> Unit,
    private val onWrongKey: (InetAddress) -> Unit,
    private val onRefused: (LinkState) -> Unit,
) {
    var hasNetwork = true

    /** A person typed it, and nobody knows yet who answers there. */
    var candidate: InetAddress? = null

    /** What a round tries, in this order. */
    val tried: List<InetAddress> get() = (listOfNotNull(candidate) + addresses.all).distinct()

    fun rightKeyAt(address: InetAddress) = onRightKey(address)

    fun wrongKeyAt(address: InetAddress) = onWrongKey(address)

    /** The Mac does not want this phone or this version, so no connection makes sense. */
    fun refused(state: LinkState) = onRefused(state)
}

/**
 * Keeps one connection to the Mac: tries all addresses together, takes the first that has the right
 * key, and after a drop waits and tries again. Callbacks of older connections are ignored.
 *
 * The owner decides what is said on it. It may call back, so every call to it is the last thing
 * that a function does, or does not matter for what follows.
 */
internal class Link(private val mac: Mac, private val path: String, private val owner: Owner) {
    interface Owner {
        /** The first message. Asked for only when the key was checked. */
        fun hello(): String

        fun onState(state: LinkState)

        /** Only from the address that was taken. Answer the right first one with [ready]. */
        fun onMessage(text: String)
    }

    private val delay = RetryDelay()

    /** The end of the wait, of the patience with the current round, or of the doubt after it. */
    private val alarm = Alarm(mac.scheduler)
    private var state: LinkState = LinkState.Offline(OfflineReason.Off)

    /** Those that still count. */
    private val tries = mutableListOf<Try>()
    private var taken: Try? = null
    private var onlyWrongKeys = true

    /** The last connection sent nonsense, and nothing good has come since. */
    private var doubtful = false

    var isReady = false
        private set

    private val isRunning: Boolean
        get() = when (val now = state) {
            LinkState.Connecting, LinkState.Live, is LinkState.Reconnecting -> true
            is LinkState.Offline -> now.reason == OfflineReason.NoNetwork
            LinkState.NotPaired, LinkState.WrongVersion -> false
        }

    /** Does nothing if it already runs. */
    fun start() {
        if (isRunning) return
        delay.reset()
        doubtful = false
        if (mac.hasNetwork) startRound(LinkState.Connecting) else stop(OfflineReason.NoNetwork)
    }

    fun stop(reason: OfflineReason) = stop(LinkState.Offline(reason))

    fun stop(end: LinkState) {
        drop()
        show(end)
    }

    /**
     * Starts again at once, also when connected: the old connection may be dead without knowing it.
     */
    fun networkChanged() {
        if (!isRunning) return
        delay.reset()
        startRound(LinkState.Reconnecting(problem = null, retryIn = null))
    }

    /** Only if it waits for its next try. */
    fun tryNow() {
        if ((state as? LinkState.Reconnecting)?.retryIn != null) networkChanged()
    }

    fun networkLost() {
        if (isRunning) stop(OfflineReason.NoNetwork)
    }

    fun send(text: String): Boolean = taken?.connection?.send(text) == true

    /**
     * The Mac has answered the hello. That alone does not make the waits short again, or a Mac that is
     * ready and then drops would be tried every second. The connection has to hold for a while, or
     * [worked] says that it was good for something.
     */
    fun ready() {
        isReady = true
        alarm.set(STEADY) { if (!doubtful) delay.reset() }
        show(LinkState.Live)
    }

    /** Something new and right came. */
    fun worked() {
        doubtful = false
        delay.reset()
    }

    /** Connects again, because what came can't be right. */
    fun complain() {
        doubtful = true
        fail(LinkProblem.BadMessage)
    }

    private fun startRound(shown: LinkState) {
        drop()
        onlyWrongKeys = true
        tries += mac.tried.map(::Try)
        alarm.set(PATIENCE) { fail(LinkProblem.Unreachable) }
        for (each in tries) {
            each.connection = mac.transport.open(each.address, mac.port, path, mac.key, each)
        }
        show(shown)
    }

    private fun drop() {
        alarm.cancel()
        isReady = false
        val old = tries.toList()
        val open = taken
        tries.clear()
        taken = null
        for (each in old) if (each === open) each.connection?.close() else each.connection?.cancel()
    }

    private fun fail(problem: LinkProblem) {
        drop()
        val wait = delay.next()
        alarm.set(wait) { startRound(LinkState.Reconnecting(problem, retryIn = null)) }
        show(LinkState.Reconnecting(problem, wait))
    }

    private fun show(next: LinkState) {
        if (state == next) return
        state = next
        owner.onState(next)
    }

    private fun take(one: Try) {
        taken = one
        for (other in tries) if (other !== one) other.connection?.cancel()
        tries.retainAll { it === one }
        send(owner.hello())
        mac.rightKeyAt(one.address)
    }

    private fun wrongKey(one: Try) {
        one.connection?.cancel()
        // Before the round can end, or its end would say that nobody has answered there.
        mac.wrongKeyAt(one.address)
        if (one in tries) ended(one, isWrongKey = true)
    }

    /** The round goes on while another address can still answer. */
    private fun ended(one: Try, isWrongKey: Boolean = false) {
        if (!isWrongKey) onlyWrongKeys = false
        tries.remove(one)
        when {
            taken === one -> fail(if (isWrongKey) LinkProblem.WrongKey else LinkProblem.Lost)
            tries.isNotEmpty() -> Unit
            onlyWrongKeys -> fail(LinkProblem.WrongKey)
            else -> fail(LinkProblem.Unreachable)
        }
    }

    private inner class Try(val address: InetAddress) : Transport.Listener {
        var connection: Transport.Connection? = null

        // The transport has checked the key too. This is the last look before anything is said.
        override fun onOpen(daemon: Fingerprint) = ifCurrent {
            if (daemon == mac.key) take(this) else wrongKey(this)
        }

        override fun onMessage(text: String) = ifCurrent {
            if (taken === this) owner.onMessage(text)
        }

        override fun onClosed() = ifCurrent { ended(this) }

        override fun onProblem(problem: TransportProblem) = ifCurrent {
            when (problem) {
                TransportProblem.WrongKey -> wrongKey(this)
                // A stranger's "no" says nothing about the pairing.
                is TransportProblem.KeyRefused -> when (problem.daemon) {
                    mac.key -> mac.refused(LinkState.NotPaired)
                    else -> wrongKey(this)
                }
                // The Mac would send the same again, so it counts like any other nonsense.
                TransportProblem.TooLarge -> if (taken === this) complain() else ended(this)
                TransportProblem.Unreachable, TransportProblem.Broken -> ended(this)
            }
        }

        private fun ifCurrent(action: () -> Unit) = mac.scheduler.post {
            if (this in tries) action()
        }
    }

    private companion object {
        /** For everything up to `ready`, or a server that says nothing would hold us forever. */
        val PATIENCE: Duration = Duration.ofSeconds(30)

        /** How long a connection has to hold before the next wait is the shortest one again. */
        val STEADY: Duration = Duration.ofSeconds(30)
    }
}

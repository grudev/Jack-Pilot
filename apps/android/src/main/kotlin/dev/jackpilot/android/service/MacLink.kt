package dev.jackpilot.android.service

import android.content.SharedPreferences
import dev.jackpilot.android.chat.OpenSession
import dev.jackpilot.android.chat.ReadyTap
import dev.jackpilot.android.chat.SavedPrompts
import dev.jackpilot.android.notify.Denial
import dev.jackpilot.android.notify.DenyLine
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.session.AddressBook
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.MacClient
import dev.jackpilot.core.session.OfflineReason
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.session.Transport
import dev.jackpilot.core.session.TriedAddress
import dev.jackpilot.core.wire.ControlEvent
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.PushInfo
import java.io.File
import java.net.InetAddress
import java.security.SecureRandom

/**
 * Joins the core's client for one Mac to what the app stores and shows. A Mac that no longer lets
 * this phone in is forgotten here.
 *
 * Use it on the main thread, where [main] runs its tasks. The client itself lives on the thread of
 * the [scheduler].
 */
internal class MacLink(
    saved: SavedConnection,
    clientName: String,
    transport: Transport,
    allowLoopback: Boolean,
    private val preferences: SharedPreferences,
    private val scheduler: Scheduler,
    private val main: (() -> Unit) -> Unit,
    private val listener: Listener,
    /** Where the unsent prompts of all sessions are. Without it no chat can be opened. */
    private val prompts: SharedPreferences? = null,
) {
    interface Listener {
        /** With [LinkState.NotPaired], what was stored is gone already. */
        fun onState(state: LinkState)

        /** Another machine has an address of the Mac now. Told once for each address and network. */
        fun onWrongKey()

        /**
         * Whether a try is on its way, during which the phone must not fall asleep. Called on the
         * thread of the scheduler: the alarm that begins a try keeps the phone awake only there.
         */
        fun onTrying(isTrying: Boolean)

        /** What the open chat hears: whether Jack runs in its session. */
        fun onRuns(session: String, runs: Boolean) = Unit

        /** Where the Mac may be is another list now. It is stored already. */
        fun onAddresses(addresses: AddressBook) = Unit

        /** Something that the Mac says by itself. It can come again. */
        fun onEvent(event: ControlEvent) = Unit

        /** See [MacClient.Listener.lastEvent]. Called on the thread of the scheduler. */
        val lastEvent: Long? get() = null

        /** See [MacClient.Listener.onPush]. */
        fun onPush(push: PushInfo?) = Unit
    }

    /** What is still on its way to the main thread then belongs to an older connection. */
    @Volatile
    private var isOver = false
    private var saved = saved
    private val strangers = mutableSetOf<InetAddress>()
    private val random = SecureRandom()

    /** The one chat that is open. Written on the main thread. */
    @Volatile
    private var session: OpenSession? = null
    private var hasAskedName = false

    /** The session whose chat is open, connected and caught up, so it says by itself when it ends. */
    var heard: String? = null
        private set

    /** The session whose chat is open, connected or not. */
    val openChat: String? get() = session?.id

    /** The same, if a turn runs there, see [OpenSession.isTurnKnown]. */
    val turn: String? get() = session?.takeIf { it.isTurnKnown }?.id

    /** Who waits for each request. Only on the thread of the [scheduler]. */
    private val waiting = mutableMapOf<Long, (Answer) -> Unit>()

    /** By session. Only on the thread of the [scheduler]. */
    private val denyLines = HashMap<String, DenyLine>()

    /** Who waits for what becomes of a typed address. Only on the thread of the [scheduler]. */
    private var onTried: ((TriedAddress) -> Unit)? = null

    private val mac = MacClient(
        saved.daemon, saved.port, saved.addresses, clientName,
        // The core says neither up to where the history went when a connection began, nor which
        // prompts have gone out.
        ReadyTap(
            transport,
            onReady = { path, seq -> scheduler.post { session?.readyAt(path, seq) } },
            // Already on the thread of the scheduler, and a withdrawal must not overtake it.
            onSaid = { path, id -> session?.said(path, id) },
        ),
        scheduler,
        newId = { ByteArray(16).also(random::nextBytes).toHexString() },
        listener = Events(),
        allowLoopback = allowLoopback,
    )

    fun start(hasNetwork: Boolean) = scheduler.post {
        if (!hasNetwork) mac.networkLost()
        mac.start()
    }

    /**
     * Opens a chat, and closes the one that was open. Its large texts go into a folder of its own
     * below [texts]. Null after [stop].
     */
    fun openSession(id: String, name: String, texts: File): OpenSession? {
        val unsent = prompts ?: return null
        if (isOver) return null
        session?.close()
        heard = null
        val folder = File(texts, random.nextLong().toULong().toString(16))
        val new = OpenSession(
            id, name, mac, scheduler, main, SavedPrompts(unsent), folder, saved.myName,
            onClosed = {
                if (session === it) {
                    session = null
                    heard = null
                }
            },
            onRuns = { runs ->
                if (!isOver) {
                    heard = id.takeIf { runs != null }
                    runs?.let { listener.onRuns(id, it) }
                }
            },
        )
        session = new
        askName()
        return new
    }

    /** Over the connection of the open chat if it is of this session: a second one would end it. */
    fun deny(denial: Denial) {
        val chat = session
        when {
            isOver -> scheduler.post(denial::giveUp)
            chat?.id == denial.session -> chat.deny(denial)
            else -> scheduler.post { denyLine(denial.session).add(denial) }
        }
    }

    private fun denyLine(session: String): DenyLine {
        denyLines.values.removeAll { it.isOver }
        return denyLines.getOrPut(session) { DenyLine(mac, session) }
    }

    /** Whether a chat is open that a new link would end, although this one is for the same Mac. */
    fun isKeeping(daemon: Fingerprint) = session != null && saved.daemon == daemon

    /** Once for each connection, and only when a chat needs it. */
    private fun askName() {
        if (hasAskedName) return
        hasAskedName = true
        request(ControlOp.ListDevices) { answer ->
            val result = (answer as? Answer.Result)?.result as? ControlResult.Devices
            val name = result?.devices?.firstOrNull { it.thisDevice }?.name
            if (result == null) hasAskedName = false
            if (isOver || name == null) return@request
            saved = saved.copy(myName = name)
            SavedConnection.save(preferences, saved)
            session?.setName(name)
        }
    }

    /** For good. The listener hears nothing more. */
    fun stop() {
        isOver = true
        session?.end(LinkState.Offline(OfflineReason.Off))
        session = null
        heard = null
        scheduler.post(mac::stop)
    }

    fun networkChanged() {
        strangers.clear()
        scheduler.post(mac::networkChanged)
    }

    fun networkLost() = scheduler.post(mac::networkLost)

    /** See [MacClient.tryNow]. */
    fun tryNow() = scheduler.post(mac::tryNow)

    /** [onAnswer] is called once, on the main thread. */
    fun request(op: ControlOp, onAnswer: (Answer) -> Unit) = scheduler.post {
        val id = mac.request(op)
        if (id == null) answer(onAnswer, Answer.NotSent) else waiting[id] = onAnswer
    }

    /**
     * Tries an address that a person has typed, see [MacClient.tryAddress]. [onResult] is called
     * once, on the main thread.
     */
    fun tryAddress(address: InetAddress, onResult: (TriedAddress) -> Unit) = scheduler.post {
        val isTried = mac.tryAddress(address)
        if (isTried) onTried = onResult else main { onResult(TriedAddress.NotTried) }
    }

    private fun tell(action: () -> Unit) = main { if (!isOver) action() }

    /** Unlike [tell], never dropped: somebody waits for it. */
    private fun answer(onAnswer: (Answer) -> Unit, answer: Answer) =
        main { onAnswer(if (isOver) Answer.Unknown else answer) }

    private inner class Events : MacClient.Listener {
        override fun onState(state: LinkState) {
            if (!isOver) listener.onTrying(state.isTrying)
            tell {
                if (state == LinkState.NotPaired) {
                    SavedConnection.forget(preferences, removed = true)
                    session?.end(state)
                    session = null
                    heard = null
                    prompts?.let(SavedPrompts::clear)
                }
                // Not Live when the chat was opened, so nobody could be asked.
                if (state == LinkState.Live && session != null) askName()
                listener.onState(state)
            }
        }

        override fun onAddresses(addresses: AddressBook) = tell {
            saved = saved.copy(addresses = addresses)
            SavedConnection.save(preferences, saved)
            listener.onAddresses(addresses)
        }

        override fun onEvent(event: ControlEvent) = tell { listener.onEvent(event) }

        override fun lastEvent(): Long? = listener.lastEvent

        override fun onPush(push: PushInfo?) = tell { listener.onPush(push) }

        override fun onTried(address: InetAddress, result: TriedAddress) {
            val onResult = onTried ?: return
            onTried = null
            main { onResult(if (isOver) TriedAddress.NotTried else result) }
        }

        override fun onWrongKey(address: InetAddress) = tell {
            if (strangers.add(address)) listener.onWrongKey()
        }

        override fun onReply(requestId: Long, result: ControlResult?) {
            val onAnswer = waiting.remove(requestId) ?: return
            answer(onAnswer, result?.let { Answer.Result(it) } ?: Answer.Unknown)
        }
    }
}

/** Not while it waits for the next try. */
internal val LinkState.isTrying: Boolean
    get() = this == LinkState.Connecting || (this is LinkState.Reconnecting && retryIn == null)

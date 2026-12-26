package dev.jackpilot.android.service

import android.content.SharedPreferences
import dev.jackpilot.core.session.AddressBook
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.MacClient
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.session.Transport
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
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
    }

    /** What is still on its way to the main thread then belongs to an older connection. */
    @Volatile
    private var isOver = false
    private var saved = saved
    private val strangers = mutableSetOf<InetAddress>()
    private val random = SecureRandom()

    /** Who waits for each request. Only on the thread of the [scheduler]. */
    private val waiting = mutableMapOf<Long, (Answer) -> Unit>()

    private val mac = MacClient(
        saved.daemon, saved.port, saved.addresses, clientName, transport, scheduler,
        newId = { ByteArray(16).also(random::nextBytes).toHexString() },
        listener = Events(),
        allowLoopback = allowLoopback,
    )

    fun start(hasNetwork: Boolean) = scheduler.post {
        if (!hasNetwork) mac.networkLost()
        mac.start()
    }

    /** For good. The listener hears nothing more. */
    fun stop() {
        isOver = true
        scheduler.post(mac::stop)
    }

    fun networkChanged() {
        strangers.clear()
        scheduler.post(mac::networkChanged)
    }

    fun networkLost() = scheduler.post(mac::networkLost)

    /** [onAnswer] is called once, on the main thread. */
    fun request(op: ControlOp, onAnswer: (Answer) -> Unit) = scheduler.post {
        val id = mac.request(op)
        if (id == null) answer(onAnswer, Answer.NotSent) else waiting[id] = onAnswer
    }

    private fun tell(action: () -> Unit) = main { if (!isOver) action() }

    /** Unlike [tell], never dropped: somebody waits for it. */
    private fun answer(onAnswer: (Answer) -> Unit, answer: Answer) =
        main { onAnswer(if (isOver) Answer.Unknown else answer) }

    private inner class Events : MacClient.Listener {
        override fun onState(state: LinkState) {
            if (!isOver) listener.onTrying(state.isTrying)
            tell {
                if (state == LinkState.NotPaired) SavedConnection.forget(preferences, removed = true)
                listener.onState(state)
            }
        }

        override fun onAddresses(addresses: AddressBook) = tell {
            saved = saved.copy(addresses = addresses)
            SavedConnection.save(preferences, saved)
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

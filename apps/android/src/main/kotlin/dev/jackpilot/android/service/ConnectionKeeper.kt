package dev.jackpilot.android.service

import dev.jackpilot.android.net.ConnectionProblem
import dev.jackpilot.android.net.DaemonClient
import java.net.InetAddress
import java.time.Duration

/**
 * Keeps one connection to a Mac: tries its [addresses] in turn, and after a drop waits and tries
 * again. There is never more than one attempt that counts; what older ones still report is ignored.
 *
 * Use it only on the thread that [scheduler] runs its tasks on.
 */
internal class ConnectionKeeper(
    private val addresses: List<InetAddress>,
    private val scheduler: Scheduler,
    private val listener: Listener,
    private val open: (InetAddress, DaemonClient.Listener) -> DaemonClient.Connection,
) {
    interface Scheduler {
        /** Can be called on any thread. */
        fun post(task: () -> Unit)

        /** Runs [task] once, after a time that includes sleep. Replaces an earlier wait. */
        fun wake(after: Duration, task: () -> Unit)

        fun cancelWake()
    }

    interface Listener {
        fun onState(state: ConnectionState)
        fun onMessage(text: String)
        fun onProblem(problem: ConnectionProblem, error: Throwable)
    }

    private val delay = ReconnectDelay()
    private var running = false
    private var attempt: Attempt? = null

    /** Tells the current wait from one that was cancelled when its task was already on its way. */
    private var wait: Any? = null

    /** What went wrong at the addresses tried since the last wait. */
    private val problems = mutableListOf<ConnectionProblem>()

    fun start() {
        running = true
        startRound()
    }

    fun stop() {
        running = false
        endWait()
        dropAttempt()
    }

    /**
     * Connects again at once, also when connected or stopped: the old connection may be dead
     * without knowing it, and at the same address there may now be another machine.
     */
    fun networkChanged() {
        if (!running) return
        delay.reset()
        startRound()
    }

    fun send(text: String): Boolean = attempt?.takeIf { it.isOpen }?.connection?.send(text) == true

    private fun startRound() {
        endWait()
        dropAttempt()
        problems.clear()
        tryAddress(0)
    }

    private fun tryAddress(index: Int) {
        listener.onState(ConnectionState.Connecting)
        val next = Attempt(index)
        attempt = next
        next.connection = open(addresses[index], next)
    }

    private fun dropAttempt() {
        val old = attempt ?: return
        attempt = null
        // Before it is open, a polite close would wait for the handshake to finish.
        if (old.isOpen) old.connection?.close() else old.connection?.cancel()
    }

    private fun attemptFailed(index: Int, problem: ConnectionProblem) {
        problems += problem
        when {
            // It is the right Mac that says no, so its other addresses would say the same.
            problem == ConnectionProblem.Refused -> stopTrying(problem)
            index + 1 < addresses.size -> tryAddress(index + 1)
            ConnectionProblem.WrongDaemon !in problems -> waitThenRetry(problem, delay.next())
            problems.all { it == ConnectionProblem.WrongDaemon } -> stopTrying(problem)
            // The Mac may still come back at another address, but don't bother the stranger often.
            else -> waitThenRetry(ConnectionProblem.WrongDaemon, ReconnectDelay.LONGEST)
        }
    }

    private fun stopTrying(problem: ConnectionProblem) {
        listener.onState(ConnectionState.Stopped(problem))
    }

    private fun waitThenRetry(problem: ConnectionProblem?, after: Duration) {
        val current = Any()
        wait = current
        scheduler.wake(after) { if (wait === current) startRound() }
        listener.onState(ConnectionState.Waiting(problem, after))
    }

    private fun endWait() {
        wait = null
        scheduler.cancelWake()
    }

    private inner class Attempt(private val index: Int) : DaemonClient.Listener {
        var connection: DaemonClient.Connection? = null
        var isOpen = false
            private set

        override fun onOpen() = ifCurrent {
            isOpen = true
            delay.reset()
            listener.onState(ConnectionState.Connected)
        }

        override fun onMessage(text: String) = ifCurrent { listener.onMessage(text) }

        override fun onClosed() = ifCurrent {
            attempt = null
            waitThenRetry(problem = null, delay.next())
        }

        override fun onProblem(problem: ConnectionProblem, error: Throwable) = ifCurrent {
            attempt = null
            listener.onProblem(problem, error)
            if (isOpen && problem != ConnectionProblem.Refused) {
                waitThenRetry(problem, delay.next())
            } else {
                attemptFailed(index, problem)
            }
        }

        private fun ifCurrent(action: () -> Unit) = scheduler.post {
            if (attempt === this) action()
        }
    }
}

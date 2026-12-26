package dev.jackpilot.core.session

import java.time.Duration

/** The one thread that owns the state in this package, and its clock. See [MacClient]. */
interface Scheduler {
    /** Runs [task] on the thread, after those posted before. Can be called on any thread. */
    fun post(task: () -> Unit)

    /** Runs [task] once on the thread, never before this returns. The time should include sleep. */
    fun after(delay: Duration, task: () -> Unit): Timer

    fun interface Timer {
        fun cancel()
    }
}

/** One timer at a time. A task that was already on its way when it was cancelled does nothing. */
internal class Alarm(private val scheduler: Scheduler) {
    private var current: Any? = null
    private var timer: Scheduler.Timer? = null

    /** Replaces an earlier one. */
    fun set(delay: Duration, task: () -> Unit) {
        cancel()
        val mine = Any()
        current = mine
        timer = scheduler.after(delay) {
            if (current === mine) {
                cancel()
                task()
            }
        }
    }

    fun cancel() {
        current = null
        timer?.cancel()
        timer = null
    }
}

/** How long to wait before each new try: 1, 2, 4 … up to 60 seconds. */
internal class RetryDelay {
    private var seconds = FIRST

    fun next(): Duration {
        val delay = Duration.ofSeconds(seconds)
        seconds = (seconds * 2).coerceAtMost(LONGEST)
        return delay
    }

    fun reset() {
        seconds = FIRST
    }

    private companion object {
        const val FIRST = 1L
        const val LONGEST = 60L
    }
}

package dev.jackpilot.android.service

import java.time.Duration

/** How long to wait before each new try: 1, 2, 4 … up to 60 seconds. */
internal class ReconnectDelay {
    private var seconds = FIRST

    fun next(): Duration {
        val delay = Duration.ofSeconds(seconds)
        seconds = (seconds * 2).coerceAtMost(LONGEST.seconds)
        return delay
    }

    fun reset() {
        seconds = FIRST
    }

    companion object {
        private const val FIRST = 1L
        val LONGEST: Duration = Duration.ofSeconds(60)
    }
}

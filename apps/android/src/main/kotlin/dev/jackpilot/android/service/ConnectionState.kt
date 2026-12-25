package dev.jackpilot.android.service

import dev.jackpilot.android.net.ConnectionProblem
import java.time.Duration

sealed interface ConnectionState {
    /** Nobody asked for a connection. */
    data object Off : ConnectionState

    data object Connecting : ConnectionState

    data object Connected : ConnectionState

    /** The next try comes after [delay]. Without a [problem], the Mac closed the connection. */
    data class Waiting(val problem: ConnectionProblem?, val delay: Duration) : ConnectionState

    /** Trying again would change nothing. Only a new network or the user starts another try. */
    data class Stopped(val problem: ConnectionProblem) : ConnectionState
}

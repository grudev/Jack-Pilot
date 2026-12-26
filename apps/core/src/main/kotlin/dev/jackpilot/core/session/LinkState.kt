package dev.jackpilot.core.session

import java.time.Duration

/** How one connection to the Mac is: the control connection, or the one of a session. */
sealed interface LinkState {
    /** Nothing is tried. */
    data class Offline(val reason: OfflineReason) : LinkState

    /** The first try. */
    data object Connecting : LinkState

    /** The Mac has said that it is ready. */
    data object Live : LinkState

    /**
     * It did not work, or no longer does, and goes on by itself.
     *
     * @property problem null if only the network changed
     * @property retryIn how long until the next try, or null while one runs
     */
    data class Reconnecting(val problem: LinkProblem?, val retryIn: Duration?) : LinkState

    /** The Mac does not let this phone in. Only [MacClient.start] tries again. */
    data object NotPaired : LinkState

    /** The Mac speaks another protocol version. Only [MacClient.start] tries again. */
    data object WrongVersion : LinkState
}

enum class OfflineReason {
    /** Nobody asked for a connection. */
    Off,

    /** The phone has no network. [MacClient.networkChanged] ends this. */
    NoNetwork,

    /** The Mac has no session with this id. Only for the connection of a session. */
    NoSuchSession,
}

enum class LinkProblem {
    /** No address answered in time. */
    Unreachable,

    /** Something answered at every address, and none of them is the Mac. */
    WrongKey,

    /** The connection was open, and ended. */
    Lost,

    /** The Mac sent something that can't be right: numbers with a hole in them, or far too much. */
    BadMessage,
}

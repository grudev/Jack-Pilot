package dev.jackpilot.core.wire

/** Paths of the WebSocket request. */
object WirePath {
    /** On the pairing port. The other paths are on the main port. */
    const val PAIR = "/pair"
    const val CONTROL = "/control"

    /** Null if no session can have this id, so that nothing in a path is ever escaped. */
    fun session(id: String): String? {
        val plain = id.all { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' || it in "-_" }
        return if (plain && id.isNotEmpty()) "/session/$id" else null
    }
}

/**
 * Values of `code` in an error. The list is open: treat an unknown code as a plain failure and show
 * the message. What each one means is in `fixtures/README.md`.
 */
object ErrorCode {
    const val PROTO_MISMATCH = "proto_mismatch"
    const val BAD_FRAME = "bad_frame"
    const val TOO_LARGE = "too_large"
    const val UNKNOWN_OP = "unknown_op"
    const val NO_SUCH_PROJECT = "no_such_project"
    const val NO_SUCH_SESSION = "no_such_session"

    /** Also for a device that was revoked a moment ago. */
    const val NO_SUCH_DEVICE = "no_such_device"
    const val NOT_RUNNING = "not_running"
    const val BUSY = "busy"

    /** Show it as "already answered", not as a failure. */
    const val NOT_PENDING = "not_pending"

    /** The push endpoint is not on the daemon's push server, or it is not a topic of ntfy. */
    const val BAD_ENDPOINT = "bad_endpoint"

    /** An interrupt had no effect. The message says so for a person, and what became of the open request. */
    const val CANNOT_INTERRUPT = "cannot_interrupt"
}

/** Values of `by` that are not the name of a device. No device name starts with `@`. */
object ResolvedBy {
    /** The person at the Mac. */
    const val MAC = "@mac"

    /** The daemon itself, because nobody could answer any more. Always a `deny` or `declined`. */
    const val DAEMON = "@daemon"
}

/**
 * Values of `kind` in [ControlEvent.Attention]. The list is open: with an unknown one, still say that the
 * session wants to be looked at.
 */
object AttentionKind {
    /** A turn has finished. */
    const val DONE = "done"

    /** A turn ended with an error, or its answer never came. */
    const val PROBLEM = "problem"

    /** Jack asks something, or needs a yes, and waits. The only kind that is ever handled. */
    const val QUESTION = "question"
}

/**
 * Values of `why` in [PilotMessage.LineDropped]. The list is open: with an unknown one, still show
 * that something is missing, just not why.
 */
object DropReason {
    /** Over the limit for one line. */
    const val TOO_LONG = "too_long"
    const val NOT_UTF8 = "not_utf8"

    /** Not a JSON object, one that a client could not read, or one that poses as the daemon's own. */
    const val NOT_A_MESSAGE = "not_a_message"
}

/** Values of `was` in [PilotMessage.LineDropped]. Treat an unknown one like an absent one. */
object DroppedType {
    /** A turn began. */
    const val INIT = "init"

    /** The turn is over, and nothing else will say so. */
    const val RESULT = "result"
}

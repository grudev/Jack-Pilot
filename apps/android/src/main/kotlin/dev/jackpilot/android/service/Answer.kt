package dev.jackpilot.android.service

import dev.jackpilot.core.wire.ControlResult

/** What came of one request to the Mac. Nothing is ever sent a second time by itself. */
sealed interface Answer {
    data class Result(val result: ControlResult) : Answer

    /** There is no connection, so nothing happened. */
    data object NotSent : Answer

    /**
     * The connection was lost before the answer, or this version can't read it. The Mac may have done
     * it all the same.
     */
    data object Unknown : Answer
}

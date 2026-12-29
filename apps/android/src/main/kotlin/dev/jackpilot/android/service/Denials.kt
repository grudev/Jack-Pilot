package dev.jackpilot.android.service

import dev.jackpilot.android.notify.Denial
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.Scheduler

/**
 * Brings the taps on Deny to the link: to the one that is there, also if it is still on its way to the
 * Mac, and otherwise to a new one. A new link ends the old one, with each Deny that it has. So a push
 * connects through here too, see [wake].
 *
 * Main thread only. A [Denial] is ended on the thread of the [scheduler].
 */
internal class Denials(private val scheduler: Scheduler, private val host: Host) {
    interface Host {
        val link: MacLink?

        /** There is no link yet, but one is coming: the phone's key loads. */
        val isStarting: Boolean

        val state: LinkState

        /** Makes a new link, now or soon, see [linked]. False if there is nothing to connect to. */
        fun connect(): Boolean
    }

    /** From before there was a link. */
    private val waiting = mutableListOf<Denial>()

    fun send(denial: Denial) {
        if (!wake()) {
            scheduler.post(denial::giveUp)
            return
        }
        val link = host.link
        if (link == null) waiting += denial else link.deny(denial)
    }

    /**
     * Tries at once, over the link that is there or on its way, and makes a new one only without it.
     * False if there is nothing to connect to.
     */
    fun wake(): Boolean {
        val goesOn = if (host.link == null) host.isStarting else !needsNewTry(host.state)
        if (!goesOn && !host.connect()) return false
        host.link?.tryNow()
        return true
    }

    fun linked(link: MacLink) {
        waiting.forEach(link::deny)
        waiting.clear()
    }

    /** No link comes any more. */
    fun giveUp() {
        waiting.forEach { scheduler.post(it::giveUp) }
        waiting.clear()
    }
}

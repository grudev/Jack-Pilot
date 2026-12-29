package dev.jackpilot.android.service

import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.Scheduler
import java.time.Duration

/**
 * Decides when [ConnectionService] stays without a screen, when it asks the Mac what still runs, and
 * when it ends. Main thread only.
 *
 * @param clock goes on while the phone sleeps
 */
internal class ServiceLife(
    private val sessions: ActiveSessions,
    private val host: Host,
    private val clock: () -> Duration,
) {
    interface Host {
        /** Whether a test wants the connection without a session. Never in a release build. */
        val isHeld: Boolean

        /** The session whose open chat is connected, and says by itself when it ends. */
        val heard: String?

        /** Goes to the foreground, to live on without a screen. False if Android doesn't allow it. */
        fun stay(): Boolean

        /** Shows the notification of [stay] again. */
        fun showAgain()

        /** Leaves the foreground. From here on only an open screen keeps the service. */
        fun leave()

        /** Ends the connection and the service. */
        fun end()

        /** Asks the Mac for its sessions. The answer goes to the [ActiveSessions]. */
        fun ask()

        /** Says that the Mac was away for too long. */
        fun sayGivenUp()

        /** On the main thread, also if the phone sleeps then. */
        fun after(delay: Duration, task: () -> Unit): Scheduler.Timer
    }

    /** How often the Mac is asked at most. */
    var pingInterval: Duration = Duration.ZERO

    var isStaying = false
        private set
    private var hasScreen = false
    private var hasEnded = false
    private var hasGivenUp = false
    private var look: Scheduler.Timer? = null
    private var isLive = false

    /** The Mac speaks another version. Nothing is tried then. */
    private var isRefused = false
    private var patience: Scheduler.Timer? = null
    private var askedAt: Duration? = null

    /** Since when the Mac could have let us in, and didn't. */
    private var silentSince: Duration? = null

    fun screenOpened() {
        hasScreen = true
        hasEnded = false
        decide()
    }

    /**
     * A screen is in front, maybe with a yes to notifications behind it. Android drops one that came
     * before the yes, and does not show it later.
     */
    fun screenResumed() {
        if (isStaying) host.showAgain()
    }

    fun screenClosed() {
        hasScreen = false
        decide()
        if (isRefused) silent()
    }

    /** A new connection is being made. */
    fun connecting() {
        hasGivenUp = false
        hasEnded = false
        silentSince = null
        isLive = false
        isRefused = false
        patience?.cancel()
    }

    /** Stays for a moment after a push, whatever runs. */
    fun look() {
        look?.cancel()
        look = host.after(LOOK, ::endLook)
        decide()
    }

    fun endLook() {
        look?.cancel()
        look = null
        decide()
    }

    /**
     * What the open chat hears about its session. When Jack ends, the chat can hear it before the event
     * with the problem has come over the other connection, so there is a moment left for that.
     */
    fun heard(session: String, runs: Boolean) {
        if (!runs && isStaying && !hasScreen && look == null && sessions.isActive(session)) {
            look = host.after(LAST_EVENT, ::endLook)
        }
        sessions.heard(session, runs)
        decide()
    }

    /** There is nothing to connect with, so nothing is a reason to stay. */
    fun giveUp() {
        hasGivenUp = true
        decide()
    }

    /** Call it after everything that can change whether there is a reason to stay. */
    fun decide() {
        val hasReason = !hasGivenUp && (sessions.isActive || look != null || host.isHeld)
        if (hasReason && !isStaying) {
            isStaying = host.stay()
        } else if (!hasReason && isStaying) {
            isStaying = false
            host.leave()
        }
        if (isStaying || hasScreen || hasEnded) return
        hasEnded = true
        host.end()
    }

    fun onState(state: LinkState) {
        val wasLive = isLive
        isLive = state == LinkState.Live
        isRefused = state == LinkState.WrongVersion
        when {
            isLive -> {
                silentSince = null
                // Something may have ended while there was no connection.
                if (!wasLive) askIfDue()
            }
            isRefused || state is LinkState.Reconnecting && state.problem != null -> silent()
            // No network, or a new one. The Mac can't be blamed for that time.
            state != LinkState.Connecting -> silentSince = null
        }
    }

    /**
     * The Mac has sent a ping, or an answer to one. The phone is awake for it and the radio is on, so
     * this is the moment to ask. There is no timer for it.
     */
    fun onPing() = askIfDue()

    private fun askIfDue() {
        // With a screen, the home screen asks.
        if (!isLive || hasScreen || !sessions.needsList(host.heard)) return
        val now = clock()
        val last = askedAt
        if (last != null && now - last < pingInterval - EARLY) return
        askedAt = now
        host.ask()
    }

    private fun silent() {
        val since = silentSince ?: clock().also { silentSince = it }
        if (hasScreen || !isStaying) return
        val left = LONGEST_SILENCE - (clock() - since)
        if (left > Duration.ZERO) {
            // Otherwise the next try comes by here.
            if (isRefused) waitFor(left)
            return
        }
        // What was active stays stored: nobody has said that it ended.
        host.sayGivenUp()
        giveUp()
    }

    private fun waitFor(left: Duration) {
        patience?.cancel()
        patience = host.after(left) { if (isRefused) silent() }
    }

    fun close() {
        look?.cancel()
        look = null
        patience?.cancel()
    }

    companion object {
        /** Long enough to connect. */
        val LOOK: Duration = Duration.ofSeconds(30)

        /** For the event about a session that has just ended. */
        val LAST_EVENT: Duration = Duration.ofSeconds(10)

        /** A night, or a day away from the Mac. */
        val LONGEST_SILENCE: Duration = Duration.ofHours(12)

        /** A ping that comes a little early still counts, or only every second one would. */
        private val EARLY: Duration = Duration.ofSeconds(5)
    }
}

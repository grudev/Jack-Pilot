package dev.jackpilot.android.notify

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.jackpilot.android.service.Answer
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.OfflineReason
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.wire.AttentionKind
import dev.jackpilot.core.wire.ControlEvent
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
import java.time.Duration

/** Where notifications are shown: Android, or a test. */
internal interface Tray {
    /** False if Android doesn't show it, because the user has switched it off. */
    fun show(note: Note): Boolean

    fun takeAway(tag: String)

    /** All whose tag begins like this. */
    fun takeAwayAll(prefix: String)
}

/**
 * Decides what the user is told outside of the app, and once only. It has the cards that the app
 * shows, too. Main thread only.
 */
internal class Notifier(
    private val saved: SavedEvents,
    private val tray: Tray,
    private val host: Host,
) {
    interface Host {
        /** A screen of the app is in front. */
        val isInFront: Boolean

        /** The session whose chat is open, also while the app is in the background. */
        val openChat: String?

        /** The session of the open chat, if a turn runs there, as far as the chat has heard. */
        val turn: String?

        /** Whether this phone stays connected for the session. */
        fun isActive(session: String): Boolean

        /** [onAnswer] is called once, on the main thread. */
        fun request(op: ControlOp, onAnswer: (Answer) -> Unit)

        /** On the main thread, also if the phone sleeps then. */
        fun after(delay: Duration, task: () -> Unit): Scheduler.Timer

        /** Runs [task] on the main thread. */
        fun main(task: () -> Unit)
    }

    /** The test message that the app shows now. */
    var message by mutableStateOf<ControlEvent.TestMessage?>(null)
        private set
    private var confirmedMessage: String? = null

    /** The new devices that the home screen tells of. */
    var cards by mutableStateOf(saved.cards)
        private set

    /** The sessions that make no notification. */
    var muted by mutableStateOf(saved.muted)
        private set

    /** See [SavedEvents.forHello]. On any thread. */
    val lastEvent: Long? get() = saved.forHello

    private var wasLive = false

    /** Runs from the moment in which a turn lost its connection. */
    private var outage: Scheduler.Timer? = null

    /** The questions for which a Deny is on its way. */
    private val denying = HashSet<Long>()

    fun belongTo(mac: Fingerprint) {
        if (!saved.belongTo(mac)) tray.takeAwayAll("")
        refresh()
    }

    /** The Mac is not to be known any more. */
    fun forget() {
        close()
        saved.clear()
        tray.takeAwayAll("")
        message = null
        refresh()
    }

    /** The service ends. What is shown stays. */
    fun close() {
        wasLive = false
        endOutage()
    }

    private fun refresh() {
        cards = saved.cards
        muted = saved.muted
    }

    fun onEvent(event: ControlEvent) {
        when (event) {
            is ControlEvent.Attention -> attention(event)
            is ControlEvent.DevicePaired -> devicePaired(event)
            is ControlEvent.TestNotification -> test(event.id, event.text)
            is ControlEvent.TestMessage ->
                if (host.isInFront) message = event else test(event.id, event.text)
            is ControlEvent.Addresses -> Unit
        }
    }

    // Sessions.

    private fun attention(event: ControlEvent.Attention) {
        val isNews = saved.receive(event)
        if (event.handled) tray.takeAway(Note.tagOf(event))
        if (isNews) tell(event)
    }

    /**
     * The same from a push, which is only a hint: it can be late, and others can be missing. So it
     * takes nothing away, and the connection still has to say what is so.
     */
    fun hint(event: ControlEvent.Attention) {
        if (saved.hint(event)) tell(event)
    }

    private fun tell(event: ControlEvent.Attention) {
        if (event.session in saved.muted) return
        if (isOnScreen(event.session)) {
            if (event.kind == AttentionKind.QUESTION) saved.hold(listOf(event.id))
        } else {
            tray.show(Note.ofSession(event))
        }
    }

    /**
     * The chat of this session is on the screen, so its notifications have done their work. Those of
     * questions come back if they are still open when the app is left.
     */
    fun looksAt(session: String) {
        if (!host.isInFront) return
        tray.takeAwayAll(Note.tagsOf(session))
        saved.hold(saved.questionsOf(session).map { it.id })
    }

    /** The app is not in front any more, or the service begins without a screen. */
    fun leftFront() {
        if (host.isInFront) return
        for (event in saved.release()) {
            if (event.session !in saved.muted) tray.show(Note.ofSession(event))
        }
    }

    fun mute(session: String, isMuted: Boolean) {
        saved.mute(session, isMuted)
        refresh()
    }

    /** What the Mac says to a request of the app: with a list of sessions it says which are gone. */
    fun heard(answer: Answer) {
        val list = (answer as? Answer.Result)?.result as? ControlResult.Sessions ?: return
        saved.sessionsAre(list.sessions.mapTo(HashSet()) { it.session })
        refresh()
    }

    /**
     * A tap on Deny. Null if there is nothing to deny any more, or if it is on its way already. The
     * caller begins what it gets, and gives it up when it takes too long.
     */
    fun deny(button: NoteButton.Deny): Denial? {
        if (button.event in denying) return null
        val event = saved.question(button.event)
        if (event == null || event.session != button.session) {
            tray.takeAway(Note.tagsOf(button.session) + button.event)
            return null
        }
        denying += event.id
        return Denial(event.session, event.seq) { end -> host.main { denied(event, end) } }
    }

    private fun denied(event: ControlEvent.Attention, end: DenialEnd) {
        denying -= event.id
        when {
            end.words == null -> {
                saved.close(event.id)
                tray.takeAway(Note.tagOf(event))
            }
            // Somebody has answered meanwhile, or the pairing is over.
            saved.question(event.id) == null -> Unit
            // The sheet there shows whether the request is still open.
            isOnScreen(event.session) -> saved.hold(listOf(event.id))
            else -> tray.show(Note.ofSession(event, end))
        }
    }

    private fun isOnScreen(session: String) = host.isInFront && host.openChat == session

    // The connection.

    fun onState(state: LinkState) {
        val isLive = state == LinkState.Live
        val goesOn = state == LinkState.Connecting || state is LinkState.Reconnecting ||
            state == LinkState.Offline(OfflineReason.NoNetwork)
        if (isLive || !goesOn) endOutage()
        if (isLive) {
            // Also one from before the app was started again.
            tray.takeAway(Note.UNREACHABLE)
            if (saved.since == null) askSince()
        }
        if (wasLive && goesOn && hasTurn()) {
            outage = host.after(PATIENCE) {
                outage = null
                // In front of the app, the banner says it.
                if (!host.isInFront) tray.show(Note.unreachable())
            }
        }
        wasLive = isLive
    }

    /**
     * Whether a turn runs in an active session, as far as this phone knows. The open chat says it, and
     * a question that is open is a part of a turn. The Mac's list says only whether Jack runs, so a
     * turn whose chat was left is not known here.
     */
    private fun hasTurn() = (saved.asking + listOfNotNull(host.turn))
        .any { it !in saved.muted && host.isActive(it) }

    private fun endOutage() {
        outage?.cancel()
        outage = null
    }

    private fun askSince() {
        val mac = saved.owner
        host.request(ControlOp.ListDevices) { answer ->
            val result = (answer as? Answer.Result)?.result as? ControlResult.Devices
            val mine = result?.devices?.firstOrNull { it.thisDevice }
            // The Mac has just noted this very connection.
            val ts = mine?.lastSeen ?: mine?.pairedAt
            if (ts != null && mac != null && saved.owner == mac) saved.begin(ts)
        }
    }

    // Tests from the setup.

    private fun test(id: String, text: String) {
        if (tray.show(Note.test(text))) confirm(id)
    }

    /** The card of [message] is drawn. It can be seen only if nothing lies over the app's window. */
    fun messageShown(shown: ControlEvent.TestMessage, isInFront: Boolean) {
        if (!isInFront || message != shown || confirmedMessage == shown.id) return
        confirmedMessage = shown.id
        confirm(shown.id)
    }

    fun closeMessage() {
        message = null
    }

    /** If the Mac doesn't wait for it any more, that is no error. */
    private fun confirm(id: String) = host.request(ControlOp.ConfirmTest(id)) {}

    // New devices.

    private fun devicePaired(event: ControlEvent.DevicePaired) {
        if (!saved.tell(event)) return
        refresh()
        if (!host.isInFront) tray.show(Note.ofDevice(event))
    }

    fun closeCard(event: ControlEvent.DevicePaired) {
        saved.closeCard(event)
        tray.takeAway(Note.tagOf(event))
        refresh()
    }

    companion object {
        /** How long a turn is without a connection before the user is told. */
        val PATIENCE: Duration = Duration.ofMinutes(2)
    }
}

package dev.jackpilot.android.pairing

import dev.jackpilot.android.net.PhoneIdentity
import dev.jackpilot.android.net.strangerIn
import dev.jackpilot.android.service.SavedConnection
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.PairingCode
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.session.Transport
import dev.jackpilot.core.wire.Incoming
import dev.jackpilot.core.wire.PairReply
import dev.jackpilot.core.wire.PairRequest
import dev.jackpilot.core.wire.WireException
import dev.jackpilot.core.wire.WirePath
import java.time.Duration

/**
 * One try to pair with the Mac of one code.
 *
 * 1. Connect, and check in TLS that whoever answers has the key in the code. Nothing is sent yet.
 * 2. Show both keys, and wait for [agree].
 * 3. Send the secret, over a connection whose key was checked in the same way.
 * 4. Wait until somebody at the Mac has compared this phone's key and said yes.
 *
 * With another key it stops at 2, and [agree] does nothing.
 *
 * **The main port of the Mac** says what the pairing port can't, because it only lets paired phones in:
 * whether the Mac is there although it doesn't wait for a phone, and whether the answer was a yes when
 * the connection broke before it came.
 *
 * Use it on the thread of the [scheduler], where [show] is called too.
 *
 * @param clientWith makes the client for this phone's key, and says what is behind each problem
 */
internal class Pairing(
    code: PairingCode,
    private val saved: SavedConnection,
    private val identity: PhoneIdentity,
    deviceName: String,
    private val known: KnownCodes.Known,
    private val scheduler: Scheduler,
    private val clock: () -> Duration,
    clientWith: (onError: (Throwable) -> Unit) -> Transport,
    private val show: (PairingState) -> Unit,
) {
    /** The only place for the secret. Null once it was sent, or when this is over. */
    private var request: PairRequest? = PairRequest(code, deviceName)
    private val pairPort = code.pairPort
    private val macName = macName(code.name)
    private val mac = saved.daemon

    /** The last wrong key that was seen. */
    private var stranger: Fingerprint? = null
    private val client = clientWith { error ->
        strangerIn(error)?.let { key -> scheduler.post { stranger = key } }
    }

    private var round: Round? = null
    private var timer: Scheduler.Timer? = null
    private var isOver = false

    /** Whether [agree] can be called now. */
    private var isReady = false
    private var hasAgreed = false

    /** The Mac has this phone on its list already, for example because its yes never arrived. */
    private var isAllowed = false

    /** The Mac has taken the code, and asks. */
    private var isAsking = false
    private var connectedAt = Duration.ZERO
    private var sentAt = Duration.ZERO

    fun start() = checkMac()

    /** The user has seen both keys and wants to pair. */
    fun agree() {
        if (!isReady || isOver) return
        isReady = false
        val problem = known.problem
        when {
            isAllowed -> finish(PairingState.Paired(macName))
            problem != null -> fail(problem)
            else -> {
                hasAgreed = true
                // The Mac soon hangs up on somebody who says nothing. A new connection is checked again.
                val isFresh = clock() - connectedAt < FRESH
                if (round != null && isFresh) send() else checkMac()
            }
        }
    }

    /** For good. Nothing is shown any more. */
    fun stop() {
        isOver = true
        request = null
        timer?.cancel()
        round?.cancel()
        round = null
    }

    private fun checkMac() {
        show(check(onNetwork = null))
        connectedAt = clock()
        connect(
            pairPort,
            WirePath.PAIR,
            onOpen = { if (hasAgreed) send() else becomeReady() },
            onMessage = ::onReply,
            onEnd = { end ->
                when {
                    request == null -> askMainPort()
                    end == Round.End.Stranger -> show(check(stranger))
                    // It has waited too long for the user. That is no problem: see [agree].
                    isReady -> Unit
                    else -> askMainPort()
                }
            },
        )
    }

    private fun becomeReady() {
        isReady = true
        show(check(mac, isReady = true))
    }

    private fun send() {
        val message = request?.encode() ?: return
        request = null
        sentAt = clock()
        show(check(mac))
        // Longer than the Mac waits for its user, so this only ends a connection that is dead.
        timer = scheduler.after(ANSWER_TIME) { askMainPort() }
        round?.send(message)
    }

    private fun onReply(text: String) {
        // It answers nothing that we have said, so the Mac only hangs up on us.
        if (request != null) return
        val reply = try {
            PairReply.decode(text)
        } catch (_: WireException) {
            return askMainPort()
        }
        when (val message = (reply as? Incoming.Known)?.message) {
            PairReply.Confirming -> {
                known.isUsed = true
                isAsking = true
                show(PairingState.Confirm(identity.fingerprint))
            }
            is PairReply.Paired -> finish(PairingState.Paired(macName(message.daemonName)))
            // Its reason is a sentence for people, and the same one for different things.
            is PairReply.Refused -> fail(if (isAsking) PairingProblem.Refused else codeProblem())
            null -> Unit
        }
    }

    /** Asks whether the Mac lets this phone in. It gets no message, only the handshake. */
    private fun askMainPort() {
        val wasSent = request == null
        if (wasSent) show(PairingState.Confirm(identity.fingerprint))
        connect(
            saved.port,
            WirePath.CONTROL,
            onOpen = {
                if (wasSent) {
                    finish(PairingState.Paired(macName))
                } else {
                    isAllowed = true
                    disconnect()
                    becomeReady()
                }
            },
            onMessage = {},
            onEnd = { end ->
                when {
                    // The user of the Mac may still be reading the question.
                    wasSent && clock() - sentAt < ANSWER_TIME ->
                        timer = scheduler.after(ASK_AGAIN) { askMainPort() }
                    wasSent -> fail(PairingProblem.NoAnswer)
                    end == Round.End.Stranger -> show(check(stranger))
                    end == Round.End.Refused -> fail(codeProblem())
                    else -> fail(PairingProblem.Unreachable)
                }
            },
        )
    }

    private fun codeProblem() = known.problem ?: PairingProblem.NotAccepted

    private fun check(onNetwork: Fingerprint?, isReady: Boolean = false) =
        PairingState.Check(macName, mac, onNetwork, isReady)

    private fun fail(problem: PairingProblem) = finish(PairingState.Start(problem))

    private fun finish(end: PairingState) {
        stop()
        show(end)
    }

    private fun disconnect() {
        timer?.cancel()
        round?.cancel()
        round = null
    }

    private fun connect(
        port: Int,
        path: String,
        onOpen: () -> Unit,
        onMessage: (String) -> Unit,
        onEnd: (Round.End) -> Unit,
    ) {
        disconnect()
        if (isOver) return
        val owner = object : Round.Owner {
            override fun onOpen() = onOpen()
            override fun onMessage(text: String) = onMessage(text)
            override fun onEnd(end: Round.End) {
                round = null
                onEnd(end)
            }
        }
        round = Round(mac, scheduler, owner).apply { open(client, saved.addresses.all, port, path) }
    }

    private companion object {
        /** The Mac waits 10 seconds for the request, counted from the start of the connection. */
        val FRESH: Duration = Duration.ofSeconds(7)

        /** The Mac waits a minute for its user. */
        val ANSWER_TIME: Duration = Duration.ofSeconds(70)
        val ASK_AGAIN: Duration = Duration.ofSeconds(5)
    }
}

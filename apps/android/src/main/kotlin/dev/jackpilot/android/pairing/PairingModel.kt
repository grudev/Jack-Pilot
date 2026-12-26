package dev.jackpilot.android.pairing

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.ViewModel
import dev.jackpilot.android.net.PhoneIdentity
import dev.jackpilot.android.service.SavedConnection
import dev.jackpilot.core.PairingCode
import dev.jackpilot.core.PairingCodeException
import dev.jackpilot.core.PairingCodeProblem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.session.Transport
import java.time.Duration

/** What pairing needs from the phone. */
internal interface PairingHost {
    val deviceName: String

    /** The thread that everything here runs on. */
    val scheduler: Scheduler
    val clock: () -> Duration
    val codes: KnownCodes
    val isPaired: Boolean

    /** [then] is called on the thread of the [scheduler]. */
    fun loadKey(then: (Result<PhoneIdentity>) -> Unit)

    /** @param onError hears what is behind each problem, on any thread */
    fun client(key: PhoneIdentity, onError: (Throwable) -> Unit): Transport

    /**
     * Stores the Mac and connects to it. If Android does not let the background start the service, it
     * throws an [IllegalStateException] after the Mac is stored.
     */
    fun connect(mac: SavedConnection)

    /** Forgets the Mac, or that it has removed this phone. */
    fun forget()
}

/** From the first screen to a paired Mac. A code is only in memory here, never in a saved state. */
class PairingModel internal constructor(private val host: PairingHost) : ViewModel() {
    /** Null if there is nothing to pair. */
    var state by mutableStateOf<PairingState?>(null)
        private set

    /** What is in the text field. */
    var pasted by mutableStateOf("")

    private var pairing: Pairing? = null

    /** Tells the latest code from an earlier one, for which the key was still loading. */
    private var latest: Any? = null

    /** What to show while the connection is like this. Null if it is not about pairing. */
    fun stateWith(connection: LinkState): PairingState? =
        if (connection == LinkState.NotPaired) PairingState.Removed else state

    /** Call it whenever the app comes to the front. */
    fun refresh() {
        if (state == null && !host.isPaired) state = PairingState.Start()
    }

    fun usePasted() {
        val text = pasted
        start(read(text))
    }

    fun openCamera() {
        pasted = ""
        state = PairingState.Scan()
    }

    fun cameraRefused() = start(PairingProblem.CameraRefused)

    fun cameraFailed() {
        if (state is PairingState.Scan) start(PairingProblem.CameraFailed)
    }

    /** With the text of any QR code. The camera can deliver one more after we have left it. */
    fun scanned(text: String) {
        if (state !is PairingState.Scan) return
        val problem = read(text)
        if (problem == PairingProblem.NotACode) {
            state = PairingState.Scan(isForeign = true)
        } else {
            start(problem)
        }
    }

    fun agree() {
        pairing?.agree()
    }

    /** Leaves whatever is going on. Never a yes. */
    fun back() {
        val isDone = state is PairingState.Paired
        restart()
        if (isDone) state = null
    }

    /** After the Mac has removed this phone. */
    fun pairAgain() {
        host.forget()
        restart()
    }

    override fun onCleared() = stop()

    private fun restart() {
        stop()
        state = PairingState.Start()
    }

    /** Back to the first screen if there is a [problem]. */
    private fun start(problem: PairingProblem?) {
        pasted = ""
        if (problem != null) state = PairingState.Start(problem)
    }

    /** Begins to pair with this code, or says why not. */
    private fun read(text: String): PairingProblem? {
        val code = try {
            // Some terminals put line breaks into a long line that is copied. A code has none.
            PairingCode.parse(text.filterNot(Char::isWhitespace))
        } catch (e: PairingCodeException) {
            return when (e.problem) {
                PairingCodeProblem.NotACode -> PairingProblem.NotACode
                PairingCodeProblem.OtherVersion -> PairingProblem.OtherVersion
                PairingCodeProblem.Damaged -> PairingProblem.Damaged
            }
        }
        // The parser takes port 0, as the Mac's does, but nothing can listen there.
        if (code.port == 0 || code.pairPort == 0) return PairingProblem.Damaged
        val mac = SavedConnection.of(code) ?: return PairingProblem.NoPrivateAddress
        begin(code, mac)
        return null
    }

    private fun begin(code: PairingCode, mac: SavedConnection) {
        stop()
        val known = host.codes.read(code)
        val mine = Any()
        latest = mine
        state = PairingState.Check(macName(code.name), code.fingerprint)
        host.loadKey { result ->
            if (latest !== mine) return@loadKey
            result
                .onSuccess { key ->
                    pairing = Pairing(
                        code, mac, key, host.deviceName, known, host.scheduler, host.clock,
                        clientWith = { onError -> host.client(key, onError) },
                        show = { show(it, mac) },
                    ).also(Pairing::start)
                }
                .onFailure { state = PairingState.Start(PairingProblem.NoKey) }
        }
    }

    private fun show(next: PairingState, mac: SavedConnection) {
        if (next is PairingState.Paired) connect(mac)
        state = next
    }

    /** The yes often comes while the user is in another app, for example the one with the terminal. */
    private fun connect(mac: SavedConnection) {
        try {
            host.connect(mac)
        } catch (e: IllegalStateException) {
            // It is paired all the same, and connects when the app comes to the front.
            if (!host.isPaired) throw e
        }
    }

    private fun stop() {
        latest = null
        pasted = ""
        pairing?.stop()
        pairing = null
    }
}

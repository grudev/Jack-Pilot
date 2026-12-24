package dev.jackpilot.android.connect

import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.security.keystore.KeyProperties
import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.ViewModel
import dev.jackpilot.android.net.ConnectionProblem
import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.net.PhoneIdentity
import dev.jackpilot.android.net.PhoneKeyStore
import dev.jackpilot.android.ui.components.ConnectionStatus
import dev.jackpilot.core.PairingCode
import dev.jackpilot.core.PairingCodeException
import dev.jackpilot.core.PairingCodeProblem
import kotlin.concurrent.thread
import org.json.JSONException
import org.json.JSONObject

/** Lives through a rotation, and so does the connection. All state changes on the main thread. */
class ConnectModel : ViewModel() {
    var identity by mutableStateOf<PhoneIdentity?>(null)
        private set
    var keyPlace by mutableStateOf("Preparing the key…")
        private set
    var status by mutableStateOf(ConnectionStatus.Offline)
        private set
    var problem by mutableStateOf<String?>(null)
        private set
    val log = mutableStateListOf<String>()

    private val main = Handler(Looper.getMainLooper())
    private var attempt: Attempt? = null

    init {
        thread {
            val result = runCatching {
                PhoneKeyStore.loadOrCreate().let { it to PhoneKeyStore.securityLevel(it) }
            }
            main.post {
                result.onSuccess { (loaded, level) ->
                    identity = loaded
                    keyPlace = "Key kept in: ${describeLevel(level)}"
                }.onFailure {
                    Log.w(TAG, "no key", it)
                    keyPlace = "The key can’t be used: $it"
                }
            }
        }
    }

    fun connect(text: String) {
        val identity = identity ?: return
        disconnect()
        problem = null
        val code = try {
            PairingCode.parse(text)
        } catch (e: PairingCodeException) {
            problem = describe(e.problem)
            return
        }
        // The parser takes 0, as the Mac's does, but nothing can listen there.
        if (code.port == 0) {
            problem = describe(PairingCodeProblem.Damaged)
            return
        }
        note("Mac in the code: ${code.fingerprint.short}")
        status = ConnectionStatus.Connecting
        attempt = Attempt(DaemonClient(identity), code).also { it.tryNext() }
    }

    fun send(text: String): Boolean {
        val sent = attempt?.send(text) == true
        if (sent) note("→ $text")
        return sent
    }

    fun disconnect() {
        attempt?.drop()
        attempt = null
        status = ConnectionStatus.Offline
    }

    override fun onCleared() = disconnect()

    private fun note(line: String) {
        log.add(line)
    }

    /** Tries the addresses of one code in turn. */
    private inner class Attempt(private val client: DaemonClient, private val code: PairingCode) :
        DaemonClient.Listener {
        private val addresses = code.addresses.iterator()
        private var connection: DaemonClient.Connection? = null
        private var startedAt = 0L
        private var sentAt = 0L

        fun tryNext() {
            startedAt = SystemClock.elapsedRealtime()
            connection = client.connect(addresses.next(), code.port, "/", code.fingerprint, this)
        }

        fun send(text: String): Boolean {
            sentAt = SystemClock.elapsedRealtime()
            return connection?.send(text) == true
        }

        fun drop() {
            connection?.close()
        }

        override fun onOpen() = onMain { now ->
            status = ConnectionStatus.Connected
            note("Connected in ${now - startedAt} ms")
        }

        override fun onMessage(text: String) = onMain { now ->
            note("← ${describeMessage(text)} (${now - sentAt} ms after the last send)")
        }

        override fun onClosed() = onMain {
            status = ConnectionStatus.Offline
            note("Closed by the Mac")
        }

        override fun onProblem(problem: ConnectionProblem, error: Throwable) = onMain {
            Log.w(TAG, "$problem", error)
            if (problem == ConnectionProblem.Unreachable && addresses.hasNext()) {
                note("No answer, trying the next address")
                tryNext()
            } else {
                status = ConnectionStatus.Offline
                this@ConnectModel.problem = describe(problem)
                note("$problem: ${error.message?.lineSequence()?.first()}")
            }
        }

        /** Drops what an earlier attempt still reports. The time is taken before the wait. */
        private fun onMain(action: (Long) -> Unit) {
            val now = SystemClock.elapsedRealtime()
            main.post { if (attempt === this) action(now) }
        }
    }

    private companion object {
        const val TAG = "ConnectTest"
    }
}

private fun describeLevel(level: Int): String = when (level) {
    KeyProperties.SECURITY_LEVEL_STRONGBOX -> "secure hardware, its own chip (StrongBox)"
    KeyProperties.SECURITY_LEVEL_TRUSTED_ENVIRONMENT ->
        "secure hardware, inside the processor (TRUSTED_ENVIRONMENT)"
    KeyProperties.SECURITY_LEVEL_UNKNOWN_SECURE -> "secure hardware of an unknown kind"
    KeyProperties.SECURITY_LEVEL_SOFTWARE -> "software only, NOT secure hardware"
    else -> "unknown (level $level)"
}

private fun describe(problem: PairingCodeProblem): String = when (problem) {
    PairingCodeProblem.NotACode -> "This is not a Jack Pilot code."
    PairingCodeProblem.OtherVersion ->
        "The Mac uses another protocol version. Update Jack Pilot on both sides."
    PairingCodeProblem.Damaged -> "The code is damaged or incomplete. Copy it again."
}

private fun describe(problem: ConnectionProblem): String = when (problem) {
    ConnectionProblem.WrongDaemon ->
        "Wrong Mac: its fingerprint doesn’t match the code. Nothing was sent."
    ConnectionProblem.Refused -> "Refused: the Mac doesn’t allow this phone."
    ConnectionProblem.Unreachable -> "Can’t reach the Mac. Is it on, and on the same network?"
    ConnectionProblem.Failed ->
        "The connection broke before it was ready, and the Mac gave no reason."
    ConnectionProblem.Lost -> "The connection was lost."
}

/** The test server wraps the echoed text in a frame. Anything else is shown as it came. */
private fun describeMessage(text: String): String = try {
    val json = JSONObject(text)
    if (json.optString("type") == "frame") json.getString("msg") else text
} catch (_: JSONException) {
    text
}

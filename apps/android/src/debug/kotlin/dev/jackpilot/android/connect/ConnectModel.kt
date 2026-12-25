package dev.jackpilot.android.connect

import android.Manifest
import android.app.Application
import android.content.pm.PackageManager
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.security.keystore.KeyProperties
import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import dev.jackpilot.android.net.ConnectionProblem
import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.net.PhoneIdentity
import dev.jackpilot.android.net.PhoneKeyStore
import dev.jackpilot.android.service.Connection
import dev.jackpilot.android.service.ConnectionState
import dev.jackpilot.android.service.SavedConnection
import dev.jackpilot.core.PairingCode
import dev.jackpilot.core.PairingCodeException
import dev.jackpilot.core.PairingCodeProblem
import java.time.Duration
import kotlin.concurrent.thread

/** What the test screen shows and does. The connection itself belongs to the service. */
class ConnectModel(private val app: Application) : AndroidViewModel(app) {
    var identity by mutableStateOf<PhoneIdentity?>(null)
        private set
    var keyPlace by mutableStateOf("Preparing the key…")
        private set
    var mayNotify by mutableStateOf(false)
        private set
    var mayRunFreely by mutableStateOf(false)
        private set
    var pingInterval by mutableStateOf(DaemonClient.DEFAULT_PING_INTERVAL)
        private set
    var exported by mutableStateOf<String?>(null)
        private set
    private var codeProblem by mutableStateOf<String?>(null)

    val state get() = Connection.state
    val problem get() = codeProblem ?: describe(state)
    val log = (app as DebugApp).log
    val push = (app as DebugApp).push

    private val main = Handler(Looper.getMainLooper())

    init {
        SavedConnection.load(app)?.let { pingInterval = it.pingInterval }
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

    fun onResume() {
        mayNotify = app.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) ==
            PackageManager.PERMISSION_GRANTED
        mayRunFreely = app.getSystemService(PowerManager::class.java)
            .isIgnoringBatteryOptimizations(app.packageName)
        // After a reboot, for example, nothing else starts the service again.
        if (state == ConnectionState.Off) Connection.resume(app)
    }

    fun connect(text: String) {
        codeProblem = null
        val code = try {
            PairingCode.parse(text)
        } catch (e: PairingCodeException) {
            codeProblem = describe(e.problem)
            return
        }
        // The parser takes 0, as the Mac's does, but nothing can listen there.
        if (code.port == 0) {
            codeProblem = describe(PairingCodeProblem.Damaged)
            return
        }
        Connection.open(app, SavedConnection(code, pingInterval))
    }

    fun tryAgain() = Connection.resume(app)

    fun disconnect() = Connection.close(app)

    fun send(text: String): Boolean {
        val sent = Connection.send(text)
        if (sent) log.sent(text)
        return sent
    }

    /** Takes effect at once, with a new connection if there is one. */
    fun changePingInterval(interval: Duration) {
        pingInterval = interval
        val saved = SavedConnection.load(app) ?: return
        Connection.open(
            app,
            SavedConnection(saved.daemon, saved.addresses, saved.port, interval),
        )
    }

    fun exportLog() {
        val content = log.read()
        thread {
            val result = runCatching { saveToDownloads(app, content) }
            main.post {
                exported = result.fold(
                    { "Saved in Downloads as $it" },
                    {
                        Log.w(TAG, "no export", it)
                        "The log could not be saved: $it"
                    },
                )
            }
        }
    }

    companion object {
        val PING_INTERVALS: List<Duration> = listOf(25L, 45L, 120L).map(Duration::ofSeconds)
        private const val TAG = "ConnectTest"
    }
}

private fun describe(state: ConnectionState): String? = when (state) {
    is ConnectionState.Waiting -> {
        val reason = state.problem?.let(::describe) ?: "The Mac closed the connection."
        "$reason The next try is ${state.delay.seconds} s after the last."
    }
    is ConnectionState.Stopped ->
        "${describe(state.problem)} No new try until the network changes or you ask for one."
    else -> null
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

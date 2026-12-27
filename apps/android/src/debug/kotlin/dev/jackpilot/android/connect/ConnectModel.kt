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
import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.net.PhoneIdentity
import dev.jackpilot.android.net.PhoneKeyStore
import dev.jackpilot.android.service.Connection
import dev.jackpilot.android.service.SavedConnection
import dev.jackpilot.core.PairingCode
import dev.jackpilot.core.PairingCodeException
import dev.jackpilot.core.PairingCodeProblem
import dev.jackpilot.core.session.LinkProblem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.OfflineReason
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
    var isHeld by mutableStateOf((app as DebugApp).isHeld)
        private set
    private var codeProblem by mutableStateOf<String?>(null)

    val state get() = Connection.state
    val problem get() = codeProblem ?: describe(state)
    val log = (app as DebugApp).log
    val push = (app as DebugApp).push

    private val main = Handler(Looper.getMainLooper())

    init {
        saved()?.let { pingInterval = it.pingInterval }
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
        // Also says it if the Mac has removed this phone.
        if (state == Connection.Off) Connection.resume(app)
    }

    fun connect(text: String) {
        codeProblem = null
        val code = try {
            PairingCode.parse(text)
        } catch (e: PairingCodeException) {
            codeProblem = describe(e.problem)
            return
        }
        val connection = SavedConnection.of(code)
        if (connection == null) {
            codeProblem = "The code has no private address in it, or no port."
            return
        }
        hold(true)
        Connection.open(app, connection.copy(pingInterval = pingInterval))
    }

    /** Stays connected without a session, also when the app is closed. */
    fun hold(value: Boolean) {
        isHeld = value
        (app as DebugApp).isHeld = value
    }

    fun tryAgain() = Connection.resume(app)

    fun disconnect() {
        hold(false)
        Connection.close(app)
    }

    /** Takes effect at once, with a new connection if there is one. */
    fun changePingInterval(interval: Duration) {
        pingInterval = interval
        val saved = saved() ?: return
        Connection.open(app, saved.copy(pingInterval = interval))
    }

    private fun saved() = SavedConnection.load(SavedConnection.preferences(app))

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

private fun describe(state: LinkState): String? = when (state) {
    is LinkState.Reconnecting -> listOfNotNull(
        state.problem?.let(::describe),
        state.retryIn?.let { "The next try is ${it.seconds} s after the last." },
    ).joinToString(" ").ifEmpty { null }
    is LinkState.Offline ->
        if (state.reason == OfflineReason.NoNetwork) "The phone has no network." else null
    LinkState.NotPaired -> "Removed: the Mac doesn’t allow this phone. The connection is forgotten."
    LinkState.WrongVersion ->
        "The Mac uses another protocol version. Update Jack Pilot on both sides."
    LinkState.Connecting, LinkState.Live -> null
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

private fun describe(problem: LinkProblem): String = when (problem) {
    LinkProblem.Unreachable -> "Can’t reach the Mac. Is it on, and on the same network?"
    LinkProblem.WrongKey ->
        "Wrong Mac: its fingerprint doesn’t match the code. Nothing was sent."
    LinkProblem.Lost -> "The connection was lost."
    LinkProblem.BadMessage -> "The Mac sent something that can’t be right."
}

package dev.jackpilot.android.pairing

import android.app.Application
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.net.PhoneIdentity
import dev.jackpilot.android.net.PhoneKeyStore
import dev.jackpilot.android.service.Connection
import dev.jackpilot.android.service.SavedConnection
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.session.Transport
import java.time.Duration
import kotlin.concurrent.thread

internal class AndroidHost(private val app: Application) : PairingHost {
    override val deviceName = deviceName(Build.MODEL)
    override val scheduler: Scheduler = MainThread
    override val clock = ::sinceBoot
    override val codes = Codes
    override val isPaired: Boolean
        get() = SavedConnection.load(SavedConnection.preferences(app)) != null

    override fun loadKey(then: (Result<PhoneIdentity>) -> Unit) {
        thread {
            val key = runCatching { PhoneKeyStore.loadOrCreate() }
                .onFailure { Log.w("JackPairing", "no key", it) }
            scheduler.post { then(key) }
        }
    }

    override fun client(key: PhoneIdentity, onError: (Throwable) -> Unit): Transport =
        DaemonClient(key) { _, error -> onError(error) }

    override fun connect(mac: SavedConnection) = Connection.open(app, mac)

    override fun forget() = Connection.close(app)

    private companion object {
        /** As long as the process, so that a code is still known after the screen was closed. */
        val Codes = KnownCodes(::sinceBoot)

        fun sinceBoot(): Duration = Duration.ofMillis(SystemClock.elapsedRealtime())
    }
}

/** For a screen: unlike the service's, it lets the phone sleep, and its timers wait then. */
private object MainThread : Scheduler {
    private val handler = Handler(Looper.getMainLooper())

    override fun post(task: () -> Unit) {
        handler.post(task)
    }

    override fun after(delay: Duration, task: () -> Unit): Scheduler.Timer {
        val timer = Runnable(task)
        handler.postDelayed(timer, delay.toMillis())
        return Scheduler.Timer { handler.removeCallbacks(timer) }
    }
}

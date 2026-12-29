package dev.jackpilot.android.connect

import android.app.Application
import androidx.core.content.edit
import dev.jackpilot.android.push.Push
import dev.jackpilot.android.service.Connection
import java.io.File

/** Listens from the start of the process, so the log also covers a restart without a screen. */
class DebugApp : Application() {
    lateinit var log: ConnectionLog
        private set
    lateinit var push: PushProbe
        private set

    /** Stay connected without a session. Stored, because Android ends the process during a night. */
    var isHeld: Boolean
        get() = settings.getBoolean(HELD, false)
        set(value) {
            settings.edit { putBoolean(HELD, value) }
            Connection.holdChanged()
        }
    private val settings get() = getSharedPreferences("connect", MODE_PRIVATE)

    override fun onCreate() {
        super.onCreate()
        // The pretend distributor has a process of its own, and nothing of this.
        if (getProcessName() != packageName) return
        log = ConnectionLog(File(filesDir, "connection.log"))
        Connection.observer = log
        Connection.isHeld = { isHeld }
        push = PushProbe(this, log)
        Push.observer = push
    }

    private companion object {
        const val HELD = "held"
    }
}

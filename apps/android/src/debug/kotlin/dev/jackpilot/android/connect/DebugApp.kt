package dev.jackpilot.android.connect

import android.app.Application
import dev.jackpilot.android.push.Push
import dev.jackpilot.android.service.Connection
import java.io.File

/** Listens from the start of the process, so the log also covers a restart without a screen. */
class DebugApp : Application() {
    lateinit var log: ConnectionLog
        private set
    lateinit var push: PushProbe
        private set

    override fun onCreate() {
        super.onCreate()
        log = ConnectionLog(File(filesDir, "connection.log"))
        Connection.observer = log
        push = PushProbe(this, log)
        Push.observer = push
    }
}

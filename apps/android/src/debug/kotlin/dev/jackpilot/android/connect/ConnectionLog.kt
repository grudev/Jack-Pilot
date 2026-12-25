package dev.jackpilot.android.connect

import android.os.SystemClock
import androidx.compose.runtime.mutableStateListOf
import dev.jackpilot.android.service.Connection
import dev.jackpilot.android.service.ServiceEvent
import dev.jackpilot.android.service.isTrying
import dev.jackpilot.core.session.LinkState
import java.io.File
import java.time.Instant
import java.time.temporal.ChronoUnit

/**
 * Writes connects, drops, pushes and notifications to [file], with times in UTC. No addresses, no
 * fingerprints and no message texts, so the file can be passed on. Main thread only.
 */
class ConnectionLog(private val file: File) : Connection.Observer {
    /** The latest lines, for the screen. */
    val lines = mutableStateListOf<String>()

    private var state: LinkState = Connection.Off
    private var connectingSince = 0L

    override fun onState(state: LinkState) {
        // The service says that it connects, and then the core does.
        if (state == this.state) return
        val now = SystemClock.elapsedRealtime()
        val was = if (this.state == LinkState.Live) "dropped" else "not_connected"
        when {
            state == Connection.Off -> Unit
            state.isTrying -> {
                connectingSince = now
                write("connecting")
            }
            state == LinkState.Live -> write("connected after_ms=${now - connectingSince}")
            state is LinkState.Reconnecting ->
                write("$was reason=${state.problem} retry_s=${state.retryIn?.seconds}")
            state is LinkState.Offline -> write("$was reason=${state.reason} retry=new_network")
            else -> write("$was reason=$state retry=never")
        }
        this.state = state
    }

    override fun onEvent(event: ServiceEvent) {
        if (event == ServiceEvent.Ended) state = Connection.Off
        write("service $event")
    }

    fun push(event: String) = write("push $event")

    fun read(): ByteArray = if (file.exists()) file.readBytes() else ByteArray(0)

    private fun write(event: String) {
        val line = "${Instant.now().truncatedTo(ChronoUnit.MILLIS)} $event"
        file.appendText(line + "\n")
        show(line)
    }

    private fun show(line: String) {
        lines.add(line)
        if (lines.size > SHOWN) lines.removeAt(0)
    }

    private companion object {
        const val SHOWN = 60
    }
}

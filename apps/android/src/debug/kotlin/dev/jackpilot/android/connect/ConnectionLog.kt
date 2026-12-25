package dev.jackpilot.android.connect

import android.os.SystemClock
import androidx.compose.runtime.mutableStateListOf
import dev.jackpilot.android.service.Connection
import dev.jackpilot.android.service.ConnectionState
import dev.jackpilot.android.service.ServiceEvent
import java.io.File
import java.time.Instant
import java.time.temporal.ChronoUnit
import org.json.JSONException
import org.json.JSONObject

/**
 * Writes connects, drops, pushes and notifications to [file], with times in UTC. No addresses, no
 * fingerprints and no message texts, so the file can be passed on. Main thread only.
 */
class ConnectionLog(private val file: File) : Connection.Observer {
    /** The latest lines, for the screen. Here there are also message texts. */
    val lines = mutableStateListOf<String>()

    private var state: ConnectionState = ConnectionState.Off
    private var connectingSince = 0L
    private var sentAt = 0L

    override fun onState(state: ConnectionState) {
        // The addresses of one round follow each other without a wait. They count as one try.
        if (state == this.state) return
        val now = SystemClock.elapsedRealtime()
        val was = if (this.state == ConnectionState.Connected) "dropped" else "not_connected"
        when (state) {
            ConnectionState.Off -> Unit
            ConnectionState.Connecting -> {
                connectingSince = now
                write("connecting")
            }
            ConnectionState.Connected -> write("connected after_ms=${now - connectingSince}")
            is ConnectionState.Waiting ->
                write("$was reason=${state.problem ?: "Closed"} retry_s=${state.delay.seconds}")
            is ConnectionState.Stopped -> write("$was reason=${state.problem} retry=never")
        }
        this.state = state
    }

    override fun onEvent(event: ServiceEvent) {
        if (event == ServiceEvent.Ended) state = ConnectionState.Off
        write("service $event")
    }

    override fun onMessage(text: String) {
        val now = SystemClock.elapsedRealtime()
        val json = try {
            JSONObject(text)
        } catch (_: JSONException) {
            null
        }
        when (json?.optString("type")) {
            "spike_event" -> {
                write("spike_event")
                Connection.showEvent()
            }
            // The test server wraps the echoed text in a frame.
            "frame" -> show("← ${json.optString("msg")} (${now - sentAt} ms after the last send)")
            else -> show("← $text")
        }
    }

    fun push(event: String) = write("push $event")

    fun sent(text: String) {
        sentAt = SystemClock.elapsedRealtime()
        show("→ $text")
    }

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

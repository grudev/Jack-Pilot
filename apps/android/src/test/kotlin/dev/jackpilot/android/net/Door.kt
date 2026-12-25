package dev.jackpilot.android.net

import java.net.ServerSocket
import java.net.Socket
import kotlin.concurrent.thread

/**
 * One address for a whole test, while what is behind it changes. A port that is freed and used
 * again could belong to another program in between. Without a [daemon] it hangs up at once.
 */
class Door(daemon: FakeDaemon? = null) : AutoCloseable {
    private val server = ServerSocket(0, 50, loopback)
    val port get() = server.localPort

    /** What a new connection meets. It is closed after that. */
    @Volatile
    var behind: (Socket) -> Unit = {}

    init {
        daemon?.let(::leadTo)
        thread(isDaemon = true) {
            // Ends when the door is closed.
            runCatching { while (true) enter(server.accept()) }
        }
    }

    fun leadTo(daemon: FakeDaemon) {
        behind = { phone -> Socket(loopback, daemon.port).use { pass(phone, it) } }
    }

    private fun enter(phone: Socket) {
        // Read here, so that a change counts for every connection after it.
        val now = behind
        thread(isDaemon = true) { phone.use { runCatching { now(it) } } }
    }

    /** Until one side ends. Then both do. */
    private fun pass(phone: Socket, daemon: Socket) {
        val back = thread(isDaemon = true) {
            runCatching { daemon.getInputStream().copyTo(phone.getOutputStream()) }
            phone.close()
        }
        runCatching { phone.getInputStream().copyTo(daemon.getOutputStream()) }
        daemon.close()
        back.join()
    }

    override fun close() = server.close()
}

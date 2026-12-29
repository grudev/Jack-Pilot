package dev.jackpilot.android.chat

import android.content.SharedPreferences
import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.net.FakeDaemon
import dev.jackpilot.android.net.FakeHistory
import dev.jackpilot.android.net.JAVAS_REFUSAL
import dev.jackpilot.android.net.keyFingerprint
import dev.jackpilot.android.net.loopback
import dev.jackpilot.android.net.toIdentity
import dev.jackpilot.android.service.FakePreferences
import dev.jackpilot.android.service.MacLink
import dev.jackpilot.android.service.SavedConnection
import dev.jackpilot.core.PROTO
import dev.jackpilot.core.chat.ChatLog
import dev.jackpilot.core.chat.ChatRow
import dev.jackpilot.core.chat.Ref
import dev.jackpilot.core.chat.TextStore
import dev.jackpilot.core.session.AddressBook
import dev.jackpilot.core.session.HistoryItem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.wire.ControlLink
import dev.jackpilot.core.wire.ControlReply
import dev.jackpilot.core.wire.ControlRequest
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.DeviceInfo
import dev.jackpilot.core.wire.Incoming
import java.io.File
import java.nio.file.Files
import java.time.Duration
import java.util.concurrent.Callable
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import mockwebserver3.MockResponse
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.tls.HeldCertificate

const val ME = "My Android"

/** A Mac with one session, and the storage of one phone, which lives through restarts of the app. */
class ChatRig : AutoCloseable {
    private val mac = HeldCertificate.Builder().build()
    private val identity = HeldCertificate.Builder().build().toIdentity()
    val connection = FakePreferences()
    val prompts = FakePreferences()

    /** What the app reads and writes, which a test may change. */
    var storage: SharedPreferences = prompts
    val folder: File = Files.createTempDirectory("chat").toFile()

    /** No session connection gets through. */
    @Volatile
    var isShut = false

    /** Answers the session's connections in place of [history]. */
    @Volatile
    var sessionListener: (() -> WebSocketListener)? = null

    private lateinit var server: FakeDaemon
    val history = FakeHistory { server.breakAll() }
    private val phones = mutableListOf<Phone>()

    val daemon: FakeDaemon get() = server

    init {
        server = FakeDaemon(mac, identity.fingerprint) { request ->
            val path = request.url.encodedPath
            val socket = when {
                path == "/control" -> Control()
                path == "/session/s1" && !isShut ->
                    sessionListener?.invoke() ?: history.listener()
                else -> null
            }
            if (socket == null) {
                MockResponse.Builder().code(404).build()
            } else {
                MockResponse.Builder().webSocketUpgrade(socket).build()
            }
        }
    }

    override fun close() {
        phones.forEach { it.kill() }
        server.close()
        folder.deleteRecursively()
    }

    /** One run of the app's process. */
    inner class Phone {
        private val scheduler = QuickScheduler()
        val main = Executors.newSingleThreadExecutor()

        /** How often something came to the main thread. */
        val deliveries = AtomicInteger()
        private var isDead = false
        internal val link: MacLink

        init {
            val key = mac.certificate.keyFingerprint()
            val saved = SavedConnection.load(connection, allowLoopback = true)
                ?: SavedConnection(key, AddressBook(listOf(loopback)), server.port)
                    .also { SavedConnection.save(connection, it) }
            link = MacLink(
                saved, "test phone", DaemonClient(identity, refusal = JAVAS_REFUSAL),
                allowLoopback = true, connection, scheduler,
                main = {
                    deliveries.incrementAndGet()
                    if (!main.isShutdown) main.execute(it)
                },
                listener = object : MacLink.Listener {
                    override fun onState(state: LinkState) = Unit
                    override fun onWrongKey() = Unit
                    override fun onTrying(isTrying: Boolean) = Unit
                },
                prompts = storage,
            )
            link.start(hasNetwork = true)
            phones += this
        }

        fun <T> onMain(block: () -> T): T =
            main.submit(Callable { block() }).get(10, TimeUnit.SECONDS)

        fun open(): OpenSession =
            onMain { checkNotNull(link.openSession("s1", "login-fix", folder)) }

        fun until(what: String, isSo: () -> Boolean) {
            val end = System.nanoTime() + TimeUnit.SECONDS.toNanos(30)
            while (!onMain(isSo)) {
                check(System.nanoTime() < end) { "it never happened: $what" }
                Thread.sleep(10)
            }
        }

        /** Opens the chat, and waits until it has all that the Mac has. */
        fun chat(): OpenSession {
            val session = open()
            until("caught up") { session.isCaughtUp }
            return session
        }

        /** As when Android ends the process: what is stored stays. */
        fun kill() {
            if (isDead) return
            isDead = true
            onMain { link.stop() }
            scheduler.end()
            main.shutdown()
        }
    }

    private inner class Control : WebSocketListener() {
        override fun onMessage(webSocket: WebSocket, text: String) {
            if ("\"op\"" !in text) {
                webSocket.send(ControlLink.Ready(PROTO).encode())
                return
            }
            val request = (ControlRequest.decode(text) as Incoming.Known).message
            val me = DeviceInfo(identity.fingerprint, ME, 0, null, true, true)
            webSocket.send(ControlReply(request.id, ControlResult.Devices(listOf(me))).encode())
        }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
            webSocket.close(code, reason)
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = Unit
    }
}

private class MemoryTexts : TextStore {
    private val texts = HashMap<String, String>()

    override fun put(key: String, text: String): Ref {
        texts[key] = text
        return Ref(key, text.length)
    }

    override fun read(ref: Ref, from: Int, count: Int) =
        texts.getValue(ref.key).drop(from).take(count)
}

/** The rows that these items make, read in one go. */
fun rowsOf(items: List<HistoryItem>): List<ChatRow> {
    val log = ChatLog(MemoryTexts(), ME)
    items.forEach(log::add)
    return log.rows
}

/** One thread, whose clock runs ten times faster. */
private class QuickScheduler : Scheduler {
    private val thread = ScheduledThreadPoolExecutor(1)

    override fun post(task: () -> Unit) {
        if (!thread.isShutdown) thread.execute(task)
    }

    override fun after(delay: Duration, task: () -> Unit): Scheduler.Timer {
        val timer = thread.schedule(task, delay.toMillis() / 10, TimeUnit.MILLISECONDS)
        return Scheduler.Timer { timer.cancel(false) }
    }

    /** After what was posted before, as the real one does. */
    fun end() {
        thread.submit {}.get(10, TimeUnit.SECONDS)
        thread.shutdownNow()
    }
}

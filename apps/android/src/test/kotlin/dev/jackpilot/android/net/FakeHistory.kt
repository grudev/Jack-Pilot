package dev.jackpilot.android.net

import dev.jackpilot.core.PROTO
import dev.jackpilot.core.session.HistoryItem
import dev.jackpilot.core.wire.AgentFrame
import dev.jackpilot.core.wire.ClientFrame
import dev.jackpilot.core.wire.Decision
import dev.jackpilot.core.wire.Incoming
import dev.jackpilot.core.wire.PendingRequest
import dev.jackpilot.core.wire.PermissionRequest
import dev.jackpilot.core.wire.QuestionRequest
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicInteger
import kotlin.concurrent.thread
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonPrimitive
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener

/** What a [FakeHistory] does with the next `say`. */
enum class OnSay {
    /** As the daemon: once for each id, and `accepted`. */
    Run,

    /** Jack gets it, and the answer is lost. */
    RunUnanswered,

    /** It is in the log, Jack never gets it (the audit log failed), and the phone hears nothing. */
    LogUnanswered,

    /** It never arrives. */
    Silent,
    Refuse,
    NotRunning,
}

/** What a [FakeHistory] does with the next `interrupt`. Nothing in the history changes by itself. */
enum class OnInterrupt { Accept, Refuse, /** Until [FakeHistory.answerInterrupt]. */ Hold }

/** One session of a [FakeDaemon]: its history, and what became of the prompts. */
class FakeHistory(private val session: String = "s1", private val cut: () -> Unit) {
    /** With the number of each. */
    private val frames = ArrayList<Pair<Long, AgentFrame>>()
    private val live = LinkedHashMap<WebSocket, Int?>()
    private val logged = HashSet<String>()

    /** Frames before this number are gone. */
    @Volatile
    var oldest = 1L

    @Volatile
    var running = false

    @Volatile
    var onSay = OnSay.Run

    /** Runs when a `say` has arrived, before anything is answered. */
    @Volatile
    var afterSay: () -> Unit = {}

    /** For each coming connection, after how many frames it is cut. */
    val cuts = ConcurrentLinkedQueue<Int>()

    val said = CopyOnWriteArrayList<ClientFrame.Say>()

    @Volatile
    var onInterrupt = OnInterrupt.Accept

    /** Every one that has arrived. */
    val interrupts = CopyOnWriteArrayList<ClientFrame.Interrupt>()
    private var held: () -> Unit = {}
    val ran = ConcurrentHashMap<String, Int>()
    val connections = AtomicInteger()

    /** The open requests, by their id. */
    private val pending = LinkedHashMap<String, PendingRequest>()

    /** Every answer to a request that has arrived. */
    val replies = CopyOnWriteArrayList<ClientFrame>()

    /** Answers to requests arrive, and the phone hears nothing about them. */
    @Volatile
    var isDeaf = false

    val open: Int
        @Synchronized get() = live.size

    @Synchronized
    fun add(msg: String, author: String? = null): AgentFrame.Frame {
        val seq = frames.size + 1L
        val ts = 1_700_000_000_000 + seq
        val frame = AgentFrame.Frame(seq, ts, author, Json.parseToJsonElement(msg))
        put(seq, frame)
        return frame
    }

    private fun put(seq: Long, frame: AgentFrame) {
        frames += seq to frame
        val text = frame.encode()
        for (socket in live.keys.toList()) push(socket, text)
    }

    /** Jack asks, with the number that the message gets. */
    @Synchronized
    fun <T : PendingRequest> asks(request: (Long) -> T): T {
        val asked = request(frames.size + 1L)
        pending[asked.requestId] = asked
        put(asked.seq, asked)
        return asked
    }

    /** Somebody answers it, or nobody can any more. */
    @Synchronized
    fun closes(id: String, by: String = "@mac") {
        val seq = frames.size + 1L
        when (pending.remove(id)) {
            is PermissionRequest -> put(seq, AgentFrame.PermissionResolved(id, Decision.Deny, by, seq))
            is QuestionRequest -> put(seq, AgentFrame.QuestionResolved(id, by, true, seq))
            null -> Unit
        }
    }

    @Synchronized
    private fun reply(socket: WebSocket, message: ClientFrame, ref: String, id: String) {
        replies += message
        if (isDeaf) return
        if (id !in pending) {
            socket.send(AgentFrame.Error("not_pending", ref, "it is closed").encode())
            return
        }
        socket.send(AgentFrame.Accepted(ref).encode())
        closes(id, "My Android")
    }

    fun prompt(id: String, text: String, author: String = "My Android") =
        add("""{"type":"pilot_prompt","id":"$id","text":${JsonPrimitive(text)}}""", author)

    fun started(approvals: Boolean? = null): AgentFrame.Frame {
        val field = approvals?.let { ""","approvals":$it""" }.orEmpty()
        return add("""{"type":"pilot_session_started","resumed":false$field}""")
    }

    fun says(text: String) = add(
        """{"type":"assistant","parent_tool_use_id":null,"message":{"content":[""" +
            """{"type":"text","text":${JsonPrimitive(text)}}]}}""",
    )

    @Synchronized
    fun items(): List<HistoryItem> =
        frames.filter { it.first >= oldest }.map { HistoryItem.Message(it.first, it.second) }

    /** False if the connection was just cut. */
    private fun push(socket: WebSocket, text: String): Boolean {
        val left = live[socket]
        if (left == 0) return false
        socket.send(text)
        if (left != null) {
            live[socket] = left - 1
            // Not at once, so that a part of it arrives.
            if (left == 1) thread {
                Thread.sleep(30)
                cut()
            }
        }
        return true
    }

    private fun hello(socket: WebSocket, hello: ClientFrame.Hello) {
        val budget = cuts.poll()
        connections.incrementAndGet()
        synchronized(this) {
            val open = pending.values.map { Incoming.Known(it) }
            val ready =
                AgentFrame.Ready(PROTO, session, frames.size.toLong(), oldest, running, open)
            socket.send(ready.encode())
            live[socket] = budget
            if (budget != 0) {
                val after = maxOf(hello.fromSeq ?: 0, oldest - 1)
                for ((seq, frame) in frames.toList()) if (seq > after) push(socket, frame.encode())
            }
        }
        if (budget == 0) {
            Thread.sleep(30)
            cut()
        }
    }

    private fun say(socket: WebSocket, say: ClientFrame.Say) {
        said += say
        val now = onSay
        afterSay()
        synchronized(this) {
            fun log() {
                if (logged.add(say.id)) prompt(say.id, say.text)
            }
            when (now) {
                OnSay.Run -> {
                    log()
                    ran.putIfAbsent(say.id, 1)
                    socket.send(AgentFrame.Accepted(say.id).encode())
                }
                OnSay.RunUnanswered -> {
                    log()
                    ran.merge(say.id, 1) { old, _ -> old }
                }
                OnSay.LogUnanswered -> log()
                OnSay.Silent -> Unit
                OnSay.Refuse -> socket.send(
                    AgentFrame.Error("empty_prompt", say.id, "the prompt has no text").encode(),
                )
                OnSay.NotRunning -> socket.send(
                    AgentFrame.Error("not_running", say.id, "Jack does not run").encode(),
                )
            }
        }
    }

    private fun interrupt(socket: WebSocket, message: ClientFrame.Interrupt) {
        interrupts += message
        val accept = { socket.send(AgentFrame.Accepted(message.id).encode()) }
        when (onInterrupt) {
            OnInterrupt.Accept -> accept()
            OnInterrupt.Hold -> synchronized(this) { held = { accept() } }
            OnInterrupt.Refuse ->
                socket.send(AgentFrame.Error("busy", message.id, "the line is busy").encode())
        }
    }

    @Synchronized
    fun answerInterrupt() = held()

    fun listener(): WebSocketListener = object : WebSocketListener() {
        override fun onMessage(webSocket: WebSocket, text: String) {
            when (val message = (ClientFrame.decode(text) as Incoming.Known).message) {
                is ClientFrame.Hello -> hello(webSocket, message)
                is ClientFrame.Say -> say(webSocket, message)
                is ClientFrame.Interrupt -> interrupt(webSocket, message)
                is ClientFrame.PermissionReply -> reply(webSocket, message, message.id, message.requestId)
                is ClientFrame.QuestionReply -> reply(webSocket, message, message.id, message.requestId)
            }
        }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
            webSocket.close(code, reason)
            gone(webSocket)
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) =
            gone(webSocket)
    }

    @Synchronized
    private fun gone(socket: WebSocket) {
        live.remove(socket)
    }
}

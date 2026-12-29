package dev.jackpilot.core.session

import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.PROTO
import dev.jackpilot.core.parseIpAddress
import dev.jackpilot.core.wire.AgentFrame
import dev.jackpilot.core.wire.ClientFrame
import dev.jackpilot.core.wire.ControlEvent
import dev.jackpilot.core.wire.ControlHello
import dev.jackpilot.core.wire.ControlLink
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.Decision
import dev.jackpilot.core.wire.ErrorCode
import dev.jackpilot.core.wire.Incoming
import dev.jackpilot.core.wire.PendingRequest
import dev.jackpilot.core.wire.PermissionRequest
import dev.jackpilot.core.wire.PushInfo
import java.net.InetAddress
import java.time.Duration
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

fun address(text: String): InetAddress = checkNotNull(parseIpAddress(text))

fun key(name: String): Fingerprint = Fingerprint.ofKey(name.toByteArray())

/** A thread and a clock that move only when the test says so. */
class ManualScheduler : Scheduler {
    private class Wait(val at: Duration, val task: () -> Unit)

    private val posted = ArrayDeque<() -> Unit>()
    private val waits = mutableListOf<Wait>()
    private var now = Duration.ZERO

    val hasPosted get() = posted.isNotEmpty()

    /** How long until the next timer, or null. */
    val nextIn: Duration? get() = waits.minOfOrNull { it.at }?.minus(now)

    /** What the next timer runs. A real one can already be on its way when it is cancelled. */
    val nextTask: () -> Unit get() = waits.minBy { it.at }.task

    override fun post(task: () -> Unit) {
        posted += task
    }

    override fun after(delay: Duration, task: () -> Unit): Scheduler.Timer {
        val wait = Wait(now + delay, task)
        waits += wait
        return Scheduler.Timer { waits.remove(wait) }
    }

    fun runOne() = posted.removeFirst()()

    /** Lets the next timer run out. */
    fun timePasses() {
        val next = waits.minBy { it.at }
        waits.remove(next)
        now = next.at
        next.task()
    }
}

/** One WebSocket, with what is on its way in both directions. */
class Socket(
    val address: InetAddress,
    val port: Int,
    val path: String,
    val listener: Transport.Listener,
) : Transport.Connection {
    /** Everything the phone gave to this connection, whether it arrived or not. */
    val sent = mutableListOf<String>()
    val toMac = ArrayDeque<String>()
    val toPhone = ArrayDeque<String>()
    var isOpen = false

    /** Whether the phone has ended it, or heard that it ended. */
    var isOver = false

    /** Whether the phone has ended it with a goodbye. */
    var isClosed = false
    var isServed = false

    override fun send(text: String): Boolean {
        if (isOver) return false
        sent += text
        toMac += text
        return true
    }

    override fun close() {
        isClosed = true
        cancel()
    }

    override fun cancel() {
        isOver = true
        toMac.clear()
        toPhone.clear()
    }

    fun opens(key: Fingerprint) {
        isOpen = true
        listener.onOpen(key)
    }

    /** What is on its way is lost. */
    fun breaks(problem: TransportProblem = TransportProblem.Broken) {
        cancel()
        listener.onProblem(problem)
    }
}

/** A session on the Mac, as `fixtures/README.md` describes it. */
class FakeSession(val id: String) {
    val log = mutableListOf<AgentFrame>()
    var newest = 0L
        private set
    var oldest = 1L
        private set
    val pending = LinkedHashMap<String, PendingRequest>()
    val followers = mutableListOf<Socket>()

    /** The prompts that Jack got: once for each id. */
    val delivered = mutableListOf<Prompt>()

    /** Every `say` that arrived, also a repeated one. */
    val says = mutableListOf<ClientFrame.Say>()

    /** The answer to the next `say` in place of `accepted`. */
    val refusals = ArrayDeque<String>()

    private fun add(frame: AgentFrame) {
        log += frame
        for (each in followers) each.toPhone += frame.encode()
    }

    fun write(text: String, type: String = "assistant") {
        val msg = buildJsonObject {
            put("type", type)
            put("text", text)
        }
        add(AgentFrame.Frame(++newest, 1_000 + newest, null, msg))
    }

    fun asks(requestId: String): PermissionRequest {
        val input = buildJsonObject { put("command", "make") }
        val request =
            PermissionRequest(requestId, "Bash", input, "asks first", 60_000, ++newest, 1_000 + newest)
        pending[requestId] = request
        add(request)
        return request
    }

    fun resolves(requestId: String) {
        pending.remove(requestId)
        val decision = Decision.Deny
        add(AgentFrame.PermissionResolved(requestId, decision, "@mac", ++newest))
    }

    fun forgetsBefore(seq: Long) {
        oldest = seq
        repeat((seq - (newest - log.size + 1)).toInt()) { log.removeAt(0) }
    }

    fun gets(from: Socket, message: ClientFrame) {
        when (message) {
            is ClientFrame.Hello -> {
                val ready = AgentFrame.Ready(
                    PROTO, id, newest, oldest, false, pending.values.map { Incoming.Known(it) },
                )
                from.toPhone += ready.encode()
                val first = maxOf(minOf(message.fromSeq ?: 0, newest) + 1, oldest)
                val held = newest - log.size + 1
                log.drop((first - held).toInt()).forEach { from.toPhone += it.encode() }
                followers += from
            }
            is ClientFrame.Say -> {
                says += message
                val refusal = refusals.removeFirstOrNull()
                if (refusal != null) {
                    from.toPhone += AgentFrame.Error(refusal, message.id, "no").encode()
                    return
                }
                if (delivered.none { it.id == message.id }) {
                    delivered += Prompt(message.id, message.text)
                    write(message.text, "pilot_other")
                    write("answer to ${message.text}")
                }
                from.toPhone += AgentFrame.Accepted(message.id).encode()
            }
            is ClientFrame.PermissionReply ->
                if (message.requestId in pending) {
                    from.toPhone += AgentFrame.Accepted(message.id).encode()
                    resolves(message.requestId)
                } else {
                    from.toPhone += AgentFrame.Error(ErrorCode.NOT_PENDING, message.id, "late").encode()
                }
            is ClientFrame.Interrupt -> from.toPhone += AgentFrame.Accepted(message.id).encode()
            is ClientFrame.QuestionReply ->
                from.toPhone += AgentFrame.Error(ErrorCode.NOT_PENDING, message.id, "late").encode()
        }
    }
}

/** The network, and the Mac in it. */
class FakeNetwork(val scheduler: ManualScheduler) : Transport {
    val macKey = key("the Mac")

    /** Who answers where. No entry: nobody does. */
    val hosts = mutableMapOf<InetAddress, Fingerprint>()
    val sockets = mutableListOf<Socket>()
    val sessions = mutableMapOf<String, FakeSession>()

    /** What the Mac says after `ready` on the control connection. */
    var announced = listOf<InetAddress>()

    /** Off: a test moves everything by hand. */
    var isAutomatic = true

    val live get() = sockets.filter { !it.isOver }

    fun of(path: String) = sockets.filter { it.path == path }

    /** What the Mac says about push. */
    var push: PushInfo? = null

    override fun open(
        address: InetAddress,
        port: Int,
        path: String,
        daemon: Fingerprint,
        listener: Transport.Listener,
    ): Transport.Connection = Socket(address, port, path, listener).also { sockets += it }

    /** The steps that can happen now: one message or one handshake each. */
    fun steps(): List<() -> Unit> = live.flatMap { socket ->
        val host = hosts[socket.address]
        listOfNotNull<() -> Unit>(
            when {
                socket.isOpen -> null
                host == null -> ({ socket.breaks(TransportProblem.Unreachable) })
                else -> ({ socket.opens(host) })
            },
            { macReads(socket) }.takeIf { socket.toMac.isNotEmpty() },
            { socket.listener.onMessage(socket.toPhone.removeFirst()) }
                .takeIf { socket.toPhone.isNotEmpty() },
        )
    }

    private fun macReads(socket: Socket) {
        val text = socket.toMac.removeFirst()
        if (hosts[socket.address] != macKey) return
        if (socket.path == "/control") {
            if (socket.isServed) return
            socket.isServed = true
            ControlHello.decode(text)
            socket.toPhone += ControlLink.Ready(PROTO, push).encode()
            socket.toPhone += ControlEvent.Addresses(announced).encode()
            return
        }
        val session = sessions[socket.path.removePrefix("/session/")]
        if (session == null) {
            socket.toPhone += AgentFrame.Error(ErrorCode.NO_SUCH_SESSION, null, "gone").encode()
            return
        }
        val message = ClientFrame.decode(text) as Incoming.Known
        // The first one is a hello, and nothing else is.
        check(message.message is ClientFrame.Hello != socket.isServed)
        socket.isServed = true
        session.gets(socket, message.message)
    }

    /** Until nothing moves without time. */
    fun settle() {
        do {
            while (scheduler.hasPosted) scheduler.runOne()
            val steps = if (isAutomatic) steps() else emptyList()
            steps.firstOrNull()?.invoke()
        } while (steps.isNotEmpty() || scheduler.hasPosted)
    }

    fun breakAll() = live.forEach { it.breaks() }
}

class MacRecorder : MacClient.Listener {
    val states = mutableListOf<LinkState>()
    val books = mutableListOf<AddressBook>()
    val wrongKeys = mutableListOf<InetAddress>()
    val tried = mutableListOf<Pair<InetAddress, TriedAddress>>()
    val replies = mutableListOf<Pair<Long, ControlResult?>>()
    val events = mutableListOf<ControlEvent>()

    /** What the app has stored. */
    var stored: Long? = null

    override fun onEvent(event: ControlEvent) {
        events += event
    }

    override fun lastEvent() = stored

    /** What the Mac said about push, and the state then. */
    val pushes = mutableListOf<Pair<PushInfo?, LinkState>>()

    override fun onPush(push: PushInfo?) {
        pushes += push to states.last()
    }

    override fun onState(state: LinkState) {
        states += state
    }

    override fun onAddresses(addresses: AddressBook) {
        books += addresses
    }

    override fun onWrongKey(address: InetAddress) {
        wrongKeys += address
    }

    override fun onTried(address: InetAddress, result: TriedAddress) {
        tried += address to result
    }

    override fun onReply(requestId: Long, result: ControlResult?) {
        replies += requestId to result
    }
}

/** What the app shows and stores. */
class SessionRecorder : SessionClient.Listener {
    val states = mutableListOf<LinkState>()
    val history = mutableListOf<HistoryItem>()
    var waiting = listOf<Prompt>()
    val answers = mutableListOf<Pair<String, PromptAnswer>>()
    var requests = OpenRequests(emptyList(), answerable = false)
    val replies = mutableListOf<Pair<String?, ReplyResult>>()

    val openIds get() = requests.requests.map { it.requestId }

    override fun onState(state: LinkState) {
        states += state
    }

    override fun onReady(inTurn: Boolean) = Unit

    override fun onHistory(item: HistoryItem) {
        history += item
    }

    override fun onPrompts(waiting: List<Prompt>) {
        this.waiting = waiting
    }

    override fun onPromptAnswer(id: String, answer: PromptAnswer) {
        answers += id to answer
    }

    override fun onRequests(open: OpenRequests) {
        requests = open
    }

    override fun onReply(requestId: String?, result: ReplyResult) {
        replies += requestId to result
    }
}

/** A phone that is paired over [lan] alone, and follows the session `s1`. */
class Setup(saved: SavedSession = SavedSession(), automatic: Boolean = true) {
    val lan = address("192.168.7.10")
    val vpn = address("10.77.0.1")
    val scheduler = ManualScheduler()
    val network = FakeNetwork(scheduler)
    val daemon = FakeSession("s1")
    val app = MacRecorder()
    val screen = SessionRecorder()
    private var ids = 0

    init {
        network.isAutomatic = automatic
        network.sessions["s1"] = daemon
        network.hosts[lan] = network.macKey
    }

    fun client(vararg addresses: InetAddress = arrayOf(lan)) = MacClient(
        network.macKey, 7443, AddressBook(addresses.toList()), "phone",
        network, scheduler, { "id-${++ids}" }, app,
    )

    val mac = client()
    val session = checkNotNull(mac.follow("s1", saved, screen))

    fun start() {
        mac.start()
        network.settle()
    }

    /** The connection of the session that counts now. */
    val socket get() = network.of("/session/s1").last { !it.isOver }

    fun timePasses() {
        scheduler.timePasses()
        network.settle()
    }

    /**
     * Whether no try and no prompt waits for its time. A live connection has one timer: after that
     * it has held for long enough, and nothing happens.
     */
    fun nothingWaits(): Boolean {
        val before = network.sockets.toList()
        repeat(network.live.size) {
            if (scheduler.nextIn == null) return@repeat
            check(scheduler.nextIn!! <= Duration.ofSeconds(30)) { "a longer wait" }
            timePasses()
        }
        return scheduler.nextIn == null && network.sockets == before
    }

    /** The connections break, and come back after the wait. */
    fun reconnect() {
        network.breakAll()
        network.settle()
        repeat(10) { if (screen.states.last() != LinkState.Live) timePasses() }
        check(screen.states.last() == LinkState.Live) { "never came back" }
    }

    fun macSends(text: String) {
        socket.toPhone += text
        network.settle()
    }
}

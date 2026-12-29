package dev.jackpilot.core.chat

import dev.jackpilot.core.session.HistoryItem
import dev.jackpilot.core.wire.AgentFrame
import dev.jackpilot.core.wire.Decision
import dev.jackpilot.core.wire.Incoming
import dev.jackpilot.core.wire.PermissionRequest
import dev.jackpilot.core.wire.PilotMessage
import dev.jackpilot.core.wire.QuestionRequest
import dev.jackpilot.core.wire.WireException
import dev.jackpilot.core.wire.numberOrNull
import dev.jackpilot.core.wire.textOrNull
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/**
 * The rows of one session's chat, made from its history. Used from one thread.
 *
 * @param myName the name that this phone has at the Mac, or null if it is not known
 */
class ChatLog(private val store: TextStore, private val myName: String? = null) {
    private val list = ArrayList<ChatRow>()

    /** Oldest first. A row only ever changes in its place, and new ones come at the end. */
    val rows: List<ChatRow> get() = list

    private var lastSeq = 0L

    /** The counter of the next key for each number. A history that went back uses numbers again. */
    private val keys = HashMap<Long, Int>()

    /** The rows that the current item added or changed, by their place. */
    private val touched = LinkedHashSet<Int>()

    /** From the id of a tool that runs, and of an open request, to the place of its row. */
    private val tools = HashMap<String, Int>()
    private val requests = HashMap<String, Int>()

    // Counted like `Turns` in the daemon's log, since the last start of Jack.
    private var begun = 0L
    private var answered = 0L
    private var prompts = 0L

    /** Jack has begun a turn by itself, and its result is not there yet. */
    private var isOwn = false

    /** The prompts after the first [answered] ones, each with its place among [prompts]. */
    private val waiting = ArrayDeque<Pair<Long, ChatRow.LostPrompt>>()
    private var isMissing = false
    private var hasEnded = false

    /** The Mac's own word, kept up to date; null while the counts say it. */
    private var told: Boolean? = null

    /** Whether Jack works on something now. */
    val inTurn: Boolean get() = told ?: (!hasEnded && (isOwn || answered < prompts))

    /**
     * Whether a turn of this Jack can be interrupted. Null if it is not known: the Mac didn't say, or
     * a part of the history is missing.
     */
    var canInterrupt: Boolean? = null
        private set

    /** Grows with each end of a turn, and when Jack ends. */
    var turnsEnded = 0L
        private set

    /** Takes the Mac's word, for when a part of the history is missing. */
    fun setInTurn(value: Boolean) {
        told = value
    }

    /** Returns the rows that are new or changed. An item that is here already changes nothing. */
    fun add(item: HistoryItem): List<ChatRow> {
        if (item !is HistoryItem.WentBack && item.seq <= lastSeq) return emptyList()
        // Something before the first item is missing.
        if (lastSeq == 0L && item.seq > 1) isMissing = true
        lastSeq = item.seq
        touched.clear()
        val seq = item.seq
        when (item) {
            is HistoryItem.Message -> onFrame(seq, item.frame)
            is HistoryItem.Unknown -> note(seq, null, ChatRow.Kind.Unknown)
            is HistoryItem.Unreadable -> {
                isMissing = true
                canInterrupt = null
                note(seq, null, ChatRow.Kind.Unreadable)
            }
            is HistoryItem.Gap -> {
                isMissing = true
                canInterrupt = null
                note(seq, null, ChatRow.Kind.Gap(item.first, item.last))
            }
            is HistoryItem.WentBack -> {
                isMissing = true
                canInterrupt = null
                note(seq, null, ChatRow.Kind.WentBack(item.lastSeen))
            }
        }
        return touched.map { list[it] }
    }

    private fun onFrame(seq: Long, frame: AgentFrame) {
        when (frame) {
            is AgentFrame.Frame -> onMsg(seq, frame)
            is PermissionRequest ->
                asked(seq, frame.ts, frame.requestId, false, oneLine(frame.tool))
            is QuestionRequest -> {
                val first = frame.questions.firstOrNull()?.question.orEmpty()
                asked(seq, null, frame.requestId, true, oneLine(first))
            }
            is AgentFrame.PermissionResolved ->
                closed(seq, frame.requestId, frame.by, frame.decision == Decision.Deny)
            is AgentFrame.QuestionResolved ->
                closed(seq, frame.requestId, frame.by, frame.declined)
            else -> note(seq, null, ChatRow.Kind.Unknown)
        }
    }

    private fun asked(seq: Long, ts: Long?, id: String, isQuestion: Boolean, subject: String) {
        requests[id] = list.size
        note(seq, ts, ChatRow.Kind.Asked(isQuestion, subject))
    }

    private fun closed(seq: Long, id: String, by: String, refused: Boolean) {
        val at = requests.remove(id)
        val row = at?.let { list[it] } as? ChatRow.Note
        val asked = row?.kind as? ChatRow.Kind.Asked
        if (at == null || asked == null) {
            return note(seq, null, ChatRow.Kind.Asked(null, null, by, refused))
        }
        change(at, row.copy(kind = asked.copy(by = by, refused = refused)))
    }

    private fun onMsg(seq: Long, frame: AgentFrame.Frame) {
        val msg = frame.msg as? JsonObject ?: return note(seq, frame.ts, ChatRow.Kind.Unknown)
        val type = textOrNull(msg["type"])
        if (type?.startsWith("pilot_") == true) {
            onPilot(seq, frame, msg)
        } else {
            count(msg, type)
            onJack(seq, frame.ts, msg, type)
        }
    }

    /** A turn begins or ends, as `Effect::of` in the daemon reads it. */
    private fun count(msg: JsonObject, type: String?) {
        when {
            type == "system" && textOrNull(msg["subtype"]) == "init" -> onInit()
            type == "result" -> onResult()
        }
    }

    private fun onInit() {
        begun++
        if (told != null) told = true
    }

    private fun onOwnTurn() {
        isOwn = true
        if (told != null) told = true
    }

    private fun onResult() {
        // If nobody said that a turn began, it is about work in the background, and ends none.
        if (begun > answered || isOwn) turnsEnded++
        isOwn = false
        answered = begun
        while (waiting.firstOrNull()?.let { it.first < answered } == true) waiting.removeFirst()
        if (told != null) told = false
    }

    private fun onEnd() {
        turnsEnded++
        hasEnded = true
        if (told != null) told = false
    }

    private fun onPilot(seq: Long, frame: AgentFrame.Frame, msg: JsonObject) {
        val ts = frame.ts
        val read = try {
            PilotMessage.fromMsg(msg)
        } catch (_: WireException) {
            null
        }
        // The daemon counts by the type alone, so a message with wrong fields counts too.
        when (textOrNull(msg["type"])) {
            "pilot_prompt" -> onPrompt(seq, ts, frame.author, read)
            "pilot_session_started" -> onStart()
            "pilot_turn_started" -> onOwnTurn()
            "pilot_session_stopped" -> onEnd()
            "pilot_turn_lost" -> onEnd()
            "pilot_line_dropped" -> when (textOrNull(msg["was"])) {
                "init" -> onInit()
                "result" -> onResult()
            }
        }
        if (read == null) return note(seq, ts, ChatRow.Kind.Unreadable)
        val message = (read as? Incoming.Known)?.message
        when (message) {
            null -> note(seq, ts, ChatRow.Kind.Unknown)
            PilotMessage.ApprovalsLost -> {
                canInterrupt = false
                note(seq, ts, ChatRow.Kind.ApprovalsLost)
            }
            // Has its row already.
            is PilotMessage.Prompt -> Unit
            // What Jack asks or says in it has rows of its own.
            PilotMessage.TurnStarted -> Unit
            PilotMessage.TurnLost -> append(seq) { key ->
                ChatRow.TurnLost(key, ts, waiting.map { it.second }, isMissing)
            }
            is PilotMessage.SessionStarted -> {
                val kind = if (message.resumed) ChatRow.Kind.Resumed else ChatRow.Kind.Started
                note(seq, ts, kind)
                canInterrupt = message.approvals
                // Absent means that nobody knows, so nothing is said.
                if (message.approvals == false) note(seq, ts, ChatRow.Kind.CannotAsk)
            }
            is PilotMessage.SessionStopped -> note(
                seq,
                ts,
                if (message.requested) ChatRow.Kind.Stopped else ChatRow.Kind.StoppedByItself,
            )
            is PilotMessage.LineDropped ->
                note(seq, ts, ChatRow.Kind.LineDropped(message.why, message.bytes))
        }
    }

    private fun onStart() {
        begun = 0
        answered = 0
        prompts = 0
        isOwn = false
        waiting.clear()
        // Their results can't come from the new Jack.
        tools.clear()
        isMissing = false
        hasEnded = false
        told = null
        canInterrupt = null
    }

    private fun onPrompt(seq: Long, ts: Long, author: String?, read: Incoming<PilotMessage>?) {
        val place = prompts++
        if (told != null) told = true
        val prompt = (read as? Incoming.Known)?.message as? PilotMessage.Prompt
        if (prompt == null) {
            isMissing = true
            return
        }
        val isMine = myName != null && author == myName
        append(seq) { key ->
            val (text, rest) = store.excerpt("$key.text", prompt.text)
            if (place >= answered) {
                waiting.addLast(place to ChatRow.LostPrompt(prompt.id, text, rest, author, isMine))
            }
            ChatRow.Prompt(key, ts, text, rest, author, isMine)
        }
    }

    private fun onJack(seq: Long, ts: Long, msg: JsonObject, type: String?) {
        val parent = msg["parent_tool_use_id"]
        // What a helper does is hidden: the row of its tool stands for it.
        if (textOrNull(parent) != null) return
        if (parent != null && parent !is JsonNull) return note(seq, ts, ChatRow.Kind.Unknown)
        when (type) {
            "system" -> if (textOrNull(msg["subtype"]) == null) {
                note(seq, ts, ChatRow.Kind.Unknown)
            }
            // It repeats a prompt.
            "user" -> Unit
            "assistant" -> onAssistant(seq, ts, msg)
            "tool_result" -> onToolResult(seq, ts, msg)
            "result" -> onTurnResult(seq, ts, msg)
            else -> note(seq, ts, ChatRow.Kind.Unknown)
        }
    }

    private fun onAssistant(seq: Long, ts: Long, msg: JsonObject) {
        val content = (msg["message"] as? JsonObject)?.get("content") as? JsonArray
            ?: return note(seq, ts, ChatRow.Kind.Unknown)
        for (part in content) onPart(seq, ts, part)
    }

    private fun onPart(seq: Long, ts: Long, part: JsonElement) {
        val fields = part as? JsonObject
        when (textOrNull(fields?.get("type"))) {
            "text" -> {
                val text = textOrNull(fields?.get("text"))
                    ?: return note(seq, ts, ChatRow.Kind.Unknown)
                append(seq) { key ->
                    val (start, rest) = store.excerpt("$key.text", text)
                    ChatRow.JackText(key, ts, start, rest)
                }
            }
            "tool_use" -> {
                val id = textOrNull(fields?.get("id"))
                val name = textOrNull(fields?.get("name"))
                val input = fields?.get("input") as? JsonObject
                if (id == null || name == null || input == null) {
                    return note(seq, ts, ChatRow.Kind.Unknown)
                }
                tools[id] = list.size
                append(seq) { key ->
                    ChatRow.Tool(
                        key = key,
                        ts = ts,
                        verb = oneLine(name),
                        detail = toolDetail(name, input),
                        state = ChatRow.State.Running,
                        input = store.excerpt("$key.input", toolInput(input)),
                    )
                }
            }
            else -> note(seq, ts, ChatRow.Kind.Unknown)
        }
    }

    private fun onToolResult(seq: Long, ts: Long, msg: JsonObject) {
        val id = textOrNull(msg["tool_use_id"])
        val isError = booleanOrNull(msg["is_error"])
        // Without these two, nothing says which tool ended, or how.
        val at = if (isError == null) null else tools.remove(id)
        val tool = at?.let { list[it] } as? ChatRow.Tool
        if (at == null || tool == null) return note(seq, ts, ChatRow.Kind.Unknown)

        val output = textOrNull(msg["output"])
        val isCut = booleanOrNull(msg["output_truncated"])
        val bytes = numberOrNull(msg["output_bytes"])
        change(
            at,
            tool.copy(
                state = if (isError == true) ChatRow.State.Failed else ChatRow.State.Done,
                output = output?.let { store.excerpt("${tool.key}.output", it) },
                outputBytes = bytes.takeIf { isCut == true },
            ),
        )
        // The tool has ended all the same, but something of its result is not shown.
        if (output == null || isCut == null || (isCut && bytes == null)) {
            note(seq, ts, ChatRow.Kind.Unknown)
        }
    }

    private fun onTurnResult(seq: Long, ts: Long, msg: JsonObject) {
        // Jack calls this an error too, but somebody wanted it.
        if (textOrNull(msg["stop_reason"]) == "interrupted") {
            return note(seq, ts, ChatRow.Kind.Interrupted)
        }
        when (booleanOrNull(msg["is_error"])) {
            // Its text is the last one that Jack wrote.
            false -> Unit
            true -> append(seq) { key ->
                val text = textOrNull(msg["result"]).orEmpty()
                val (start, rest) = store.excerpt("$key.text", text)
                ChatRow.Note(key, ts, ChatRow.Kind.TurnFailed(start, rest))
            }
            null -> note(seq, ts, ChatRow.Kind.Unknown)
        }
    }

    private fun note(seq: Long, ts: Long?, kind: ChatRow.Kind) =
        append(seq) { ChatRow.Note(it, ts, kind) }

    private fun append(seq: Long, row: (key: String) -> ChatRow) {
        val counter = keys.getOrDefault(seq, 0)
        keys[seq] = counter + 1
        touched += list.size
        list += row("$seq.$counter")
    }

    private fun change(at: Int, row: ChatRow) {
        list[at] = row
        touched += at
    }
}

private fun booleanOrNull(json: JsonElement?): Boolean? =
    (json as? JsonPrimitive)?.takeIf { !it.isString }?.content?.toBooleanStrictOrNull()

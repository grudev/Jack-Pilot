package dev.jackpilot.core.wire

import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/** The answer to a permission request. Anything but these two is a wrong field, never an answer. */
enum class Decision(internal val wire: String) {
    Allow("allow"),
    Deny("deny"),
    ;

    internal companion object {
        fun read(json: JsonElement): Decision? {
            val text = textOrNull(json)
            return entries.firstOrNull { it.wire == text }
        }
    }
}

/** Phone to daemon, on a session connection. */
sealed interface ClientFrame : WireMessage {
    /**
     * Must come first. The daemon then sends the frames after [fromSeq], or without it every frame
     * it still holds.
     */
    data class Hello(val proto: Int, val client: String, val fromSeq: Long? = null) : ClientFrame {
        override fun toJson() = buildJsonObject {
            put("type", "hello")
            put("proto", proto)
            put("client", client)
            fromSeq?.let { put("from_seq", it) }
        }
    }

    /** A prompt. Sending the same [id] again is safe: it runs once. */
    data class Say(val id: String, val text: String) : ClientFrame {
        override fun toJson() = buildJsonObject {
            put("type", "say")
            put("id", id)
            put("text", text)
        }
    }

    /** Stop the current turn. */
    data class Interrupt(val id: String) : ClientFrame {
        override fun toJson() = buildJsonObject {
            put("type", "interrupt")
            put("id", id)
        }
    }

    /** The answer to a [PermissionRequest]. Sending it again is safe: a request takes one answer. */
    data class PermissionReply(
        val requestId: String,
        val decision: Decision,
        val id: String,
    ) : ClientFrame {
        override fun toJson() = buildJsonObject {
            put("type", "permission_reply")
            put("request_id", requestId)
            put("decision", decision.wire)
            put("id", id)
        }
    }

    /**
     * The answer to a [QuestionRequest].
     *
     * @property declined the person does not want to answer; [answers] is then empty
     * @property answers from the id of a [Question] to the labels chosen, or the person's own words
     */
    data class QuestionReply(
        val requestId: String,
        val declined: Boolean,
        val answers: Map<String, List<String>>,
        val id: String,
    ) : ClientFrame {
        override fun toJson() = buildJsonObject {
            put("type", "question_reply")
            put("request_id", requestId)
            put("declined", declined)
            put("answers", JsonObject(answers.mapValues { textArray(it.value) }))
            put("id", id)
        }
    }

    companion object {
        /** @throws WireException if a known type has a missing or wrong field */
        fun decode(text: String): Incoming<ClientFrame> =
            readTagged(parseObject(text), "type") { _, name ->
                when (name) {
                    "hello" -> Hello(proto(), text("client"), optionalNumber("from_seq"))
                    "say" -> Say(text("id"), text("text"))
                    "interrupt" -> Interrupt(text("id"))
                    "permission_reply" -> PermissionReply(
                        requestId = text("request_id"),
                        decision = read("decision", Decision::read),
                        id = text("id"),
                    )
                    "question_reply" -> QuestionReply(
                        requestId = text("request_id"),
                        declined = flag("declined"),
                        answers = read("answers", ::readAnswers),
                        id = text("id"),
                    )
                    else -> null
                }
            }

        private fun readAnswers(json: JsonElement): Map<String, List<String>>? =
            (json as? JsonObject)?.mapValues { listOrNull(it.value, ::textOrNull) ?: return null }
    }
}

/** Daemon to phone, on a session connection. */
sealed interface AgentFrame : WireMessage {
    /**
     * @property seq the newest number. Not a cursor.
     * @property oldestSeq the oldest frame still held. If it is past the phone's cursor + 1, history
     * was dropped.
     * @property pending the requests that are open at [seq], oldest first. Ignore the unknown ones.
     */
    data class Ready(
        val proto: Int,
        val session: String,
        val seq: Long,
        val oldestSeq: Long,
        val running: Boolean,
        val pending: List<Incoming<PendingRequest>> = emptyList(),
    ) : AgentFrame {
        override fun toJson() = buildJsonObject {
            put("type", "ready")
            put("proto", proto)
            put("session", session)
            put("seq", seq)
            put("oldest_seq", oldestSeq)
            put("running", running)
            if (pending.isNotEmpty()) {
                put("pending", buildJsonArray { pending.forEach { add(it.toJson()) } })
            }
        }
    }

    /**
     * @property author the device that sent a prompt; null for Jack's own output
     * @property msg one whole message from Jack, or one that [PilotMessage.fromMsg] reads
     */
    data class Frame(
        val seq: Long,
        val ts: Long,
        val author: String?,
        val msg: JsonElement,
    ) : AgentFrame {
        override fun toJson() = buildJsonObject {
            put("type", "frame")
            put("seq", seq)
            put("ts", ts)
            author?.let { put("author", it) }
            put("msg", msg)
        }
    }

    /** The request is closed, for every device. [by] is a device name or one of [ResolvedBy]. */
    data class PermissionResolved(
        val requestId: String,
        val decision: Decision,
        val by: String,
        val seq: Long,
    ) : AgentFrame {
        override fun toJson() = buildJsonObject {
            put("type", "permission_resolved")
            put("request_id", requestId)
            put("decision", decision.wire)
            put("by", by)
            put("seq", seq)
        }
    }

    /** The request is closed, for every device. [by] is a device name or one of [ResolvedBy]. */
    data class QuestionResolved(
        val requestId: String,
        val by: String,
        val declined: Boolean,
        val seq: Long,
    ) : AgentFrame {
        override fun toJson() = buildJsonObject {
            put("type", "question_resolved")
            put("request_id", requestId)
            put("by", by)
            put("declined", declined)
            put("seq", seq)
        }
    }

    /** The daemon did what the message with the id [ref] asks. */
    data class Accepted(val ref: String) : AgentFrame {
        override fun toJson() = buildJsonObject {
            put("type", "accepted")
            put("ref", ref)
        }
    }

    /** See [ErrorCode]. [ref] is the id of the message that failed, when there is one. */
    data class Error(val code: String, val ref: String?, val message: String) : AgentFrame {
        override fun toJson() = buildJsonObject {
            put("type", "error")
            put("code", code)
            ref?.let { put("ref", it) }
            put("message", message)
        }
    }

    companion object {
        /** @throws WireException if a known type has a missing or wrong field */
        fun decode(text: String): Incoming<AgentFrame> =
            readTagged(parseObject(text), "type") { _, name ->
                when (name) {
                    "ready" -> Ready(
                        proto = proto(),
                        session = text("session"),
                        seq = number("seq"),
                        oldestSeq = number("oldest_seq"),
                        running = flag("running"),
                        // An older daemon does not send it.
                        pending = if (has("pending")) {
                            list("pending", PendingRequest::readIncoming)
                        } else {
                            emptyList()
                        },
                    )
                    "frame" -> Frame(number("seq"), number("ts"), optionalText("author"), any("msg"))
                    "permission_resolved" -> PermissionResolved(
                        requestId = text("request_id"),
                        decision = read("decision", Decision::read),
                        by = text("by"),
                        seq = number("seq"),
                    )
                    "question_resolved" -> QuestionResolved(
                        requestId = text("request_id"),
                        by = text("by"),
                        declined = flag("declined"),
                        seq = number("seq"),
                    )
                    "accepted" -> Accepted(text("ref"))
                    "error" -> Error(text("code"), optionalText("ref"), text("message"))
                    else -> PendingRequest.read(this, name)
                }
            }
    }
}

/**
 * Jack waits for an answer to this, without limit. It comes as a frame of its own, and again in
 * `pending` of [AgentFrame.Ready] while it is open.
 */
sealed interface PendingRequest : AgentFrame {
    /** Names one request in the whole history of the session. */
    val requestId: String

    /** Advice for a countdown, and nothing more. When it is over, the request is still open. */
    val timeoutMs: Long
    val seq: Long

    companion object {
        internal fun read(fields: Fields, name: String): PendingRequest? = when (name) {
            "permission_request" -> PermissionRequest.read(fields)
            "question_request" -> QuestionRequest.read(fields)
            else -> null
        }

        internal fun readIncoming(json: JsonElement): Incoming<PendingRequest>? =
            (json as? JsonObject)?.let { raw ->
                readTagged(raw, "type") { _, name -> read(this, name) }
            }
    }
}

/**
 * Jack asks if it may use a tool.
 *
 * @property input what the tool gets, as Jack sent it. Its shape depends on the tool.
 * @property reason why Jack has to ask
 */
data class PermissionRequest(
    override val requestId: String,
    val tool: String,
    val input: JsonElement,
    val reason: String,
    override val timeoutMs: Long,
    override val seq: Long,
    val ts: Long,
) : PendingRequest {
    override fun toJson(): JsonObject = buildJsonObject {
        put("type", "permission_request")
        put("request_id", requestId)
        put("tool", tool)
        put("input", input)
        put("reason", reason)
        put("timeout_ms", timeoutMs)
        put("seq", seq)
        put("ts", ts)
    }

    companion object {
        internal fun read(fields: Fields) = with(fields) {
            PermissionRequest(
                requestId = text("request_id"),
                tool = text("tool"),
                input = any("input"),
                reason = text("reason"),
                timeoutMs = number("timeout_ms"),
                seq = number("seq"),
                ts = number("ts"),
            )
        }
    }
}

/** Jack asks the person one or more questions, answered together. */
data class QuestionRequest(
    override val requestId: String,
    override val timeoutMs: Long,
    override val seq: Long,
    val questions: List<Question>,
) : PendingRequest {
    override fun toJson(): JsonObject = buildJsonObject {
        put("type", "question_request")
        put("request_id", requestId)
        put("timeout_ms", timeoutMs)
        put("seq", seq)
        put("questions", buildJsonArray { questions.forEach { add(it.toJson()) } })
    }

    companion object {
        internal fun read(fields: Fields) = with(fields) {
            QuestionRequest(
                requestId = text("request_id"),
                timeoutMs = number("timeout_ms"),
                seq = number("seq"),
                questions = innerList("questions", Question::read),
            )
        }
    }
}

/**
 * @property id unique only inside its request
 * @property header a short label for the question
 * @property multiSelect more than one option can be chosen
 */
data class Question(
    val id: String,
    val header: String,
    val question: String,
    val multiSelect: Boolean,
    val options: List<QuestionOption>,
) : WireMessage {
    override fun toJson(): JsonObject = buildJsonObject {
        put("id", id)
        put("header", header)
        put("question", question)
        // Jack's own name, unlike the others.
        put("multiSelect", multiSelect)
        put("options", buildJsonArray { options.forEach { add(it.toJson()) } })
    }

    companion object {
        internal fun read(fields: Fields) = with(fields) {
            Question(
                id = text("id"),
                header = text("header"),
                question = text("question"),
                multiSelect = flag("multiSelect"),
                options = innerList("options", QuestionOption::read),
            )
        }
    }
}

/**
 * @property label this is what goes into the answers
 * @property preview a longer text to show for this option
 */
data class QuestionOption(
    val label: String,
    val description: String,
    val preview: String? = null,
) : WireMessage {
    override fun toJson(): JsonObject = buildJsonObject {
        put("label", label)
        put("description", description)
        preview?.let { put("preview", it) }
    }

    companion object {
        internal fun read(fields: Fields) = with(fields) {
            QuestionOption(text("label"), text("description"), optionalText("preview"))
        }
    }
}

internal fun textArray(texts: List<String>) = JsonArray(texts.map(::JsonPrimitive))

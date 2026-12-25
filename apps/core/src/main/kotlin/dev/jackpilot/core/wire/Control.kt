package dev.jackpilot.core.wire

import dev.jackpilot.core.formatIpAddress
import dev.jackpilot.core.parseIpAddress
import java.net.InetAddress
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonObjectBuilder
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/** The first message on a control connection. */
data class ControlHello(val proto: Int, val client: String) : WireMessage {
    override fun toJson(): JsonObject = buildJsonObject {
        put("type", "hello")
        put("proto", proto)
        put("client", client)
    }

    companion object {
        /** @throws WireException if this is anything but a hello */
        fun decode(text: String): ControlHello = with(Fields(parseObject(text))) {
            if (text("type") != "hello") throw WireException("not a hello")
            ControlHello(proto(), text("client"))
        }
    }
}

/** Phone to daemon, after the hello. The phone chooses the [id], and the reply has the same one. */
data class ControlRequest(val id: Long, val op: ControlOp) : WireMessage {
    override fun toJson(): JsonObject = buildJsonObject {
        put("id", id)
        op.write(this)
    }

    companion object {
        /** @throws WireException if a known type has a missing or wrong field */
        fun decode(text: String): Incoming<ControlRequest> =
            readTagged(parseObject(text), "op") { _, name ->
                ControlOp.read(this, name)?.let { ControlRequest(number("id"), it) }
            }
    }
}

sealed interface ControlOp {
    data object ListProjects : ControlOp

    data object ListSessions : ControlOp

    /** Without a name, the daemon picks a short id that says nothing about the work. */
    data class StartSession(val project: String, val name: String? = null) : ControlOp

    data class RenameSession(val session: String, val name: String) : ControlOp

    data class StopSession(val session: String) : ControlOp

    /** Start Jack again for a stopped session. A session that already runs is left as it is. */
    data class ResumeSession(val session: String) : ControlOp

    companion object {
        internal fun read(fields: Fields, name: String): ControlOp? = with(fields) {
            when (name) {
                "list_projects" -> ListProjects
                "list_sessions" -> ListSessions
                "start_session" -> StartSession(text("project"), optionalText("name"))
                "rename_session" -> RenameSession(text("session"), text("name"))
                "stop_session" -> StopSession(text("session"))
                "resume_session" -> ResumeSession(text("session"))
                else -> null
            }
        }
    }
}

private fun ControlOp.write(json: JsonObjectBuilder) = with(json) {
    when (val op = this@write) {
        ControlOp.ListProjects -> put("op", "list_projects")
        ControlOp.ListSessions -> put("op", "list_sessions")
        is ControlOp.StartSession -> {
            put("op", "start_session")
            put("project", op.project)
            op.name?.let { put("name", it) }
        }
        is ControlOp.RenameSession -> {
            put("op", "rename_session")
            put("session", op.session)
            put("name", op.name)
        }
        is ControlOp.StopSession -> {
            put("op", "stop_session")
            put("session", op.session)
        }
        is ControlOp.ResumeSession -> {
            put("op", "resume_session")
            put("session", op.session)
        }
    }
}

/**
 * Daemon to phone, on a control connection. Each kind names its type in a field of its own (`type`,
 * `result` or `event`), so an event can never be taken for a reply.
 */
sealed interface ControlMessage : WireMessage {
    companion object {
        /** @throws WireException if a known type has a missing or wrong field */
        fun decode(text: String): Incoming<ControlMessage> =
            readTagged(parseObject(text), "type", "result", "event") { tag, name ->
                when (tag) {
                    "type" -> ControlLink.read(this, name)
                    "result" -> ControlResult.read(this, name)?.let { ControlReply(number("id"), it) }
                    else -> ControlEvent.read(this, name)
                }
            }
    }
}

/** About the control connection itself, not about one request. */
sealed interface ControlLink : ControlMessage {
    /** The answer to the hello. */
    data class Ready(val proto: Int) : ControlLink {
        override fun toJson() = buildJsonObject {
            put("type", "ready")
            put("proto", proto)
        }
    }

    /** See [ErrorCode]. A request that failed gets a [ControlResult.Error]. */
    data class Error(val code: String, val message: String) : ControlLink {
        override fun toJson() = buildJsonObject {
            put("type", "error")
            put("code", code)
            put("message", message)
        }
    }

    companion object {
        internal fun read(fields: Fields, name: String): ControlLink? = with(fields) {
            when (name) {
                "ready" -> Ready(proto())
                "error" -> Error(text("code"), text("message"))
                else -> null
            }
        }
    }
}

/** Something the daemon tells the phone without being asked. */
sealed interface ControlEvent : ControlMessage {
    /**
     * All private addresses the daemon listens on now. They come when the connection opens and each
     * time the list changes. Ignore those that are not private: this type does not check it.
     */
    data class Addresses(val addresses: List<InetAddress>) : ControlEvent {
        override fun toJson() = buildJsonObject {
            put("event", "addresses")
            put(
                "addrs",
                buildJsonArray { addresses.forEach { add(JsonPrimitive(formatIpAddress(it))) } },
            )
        }
    }

    companion object {
        internal fun read(fields: Fields, name: String): ControlEvent? = when (name) {
            "addresses" -> Addresses(
                fields.list("addrs") { json -> textOrNull(json)?.let(::parseIpAddress) },
            )
            else -> null
        }
    }
}

/** The answer to the request with the same [id]. */
data class ControlReply(val id: Long, val result: ControlResult) : ControlMessage {
    override fun toJson(): JsonObject = buildJsonObject {
        put("id", id)
        result.write(this)
    }
}

sealed interface ControlResult {
    data class Projects(val projects: List<String>) : ControlResult

    data class Sessions(val sessions: List<SessionInfo>) : ControlResult

    data class Started(val session: SessionInfo) : ControlResult

    data class Resumed(val session: SessionInfo) : ControlResult

    data class Renamed(val session: SessionInfo) : ControlResult

    data object Stopped : ControlResult

    /** See [ErrorCode]. */
    data class Error(val code: String, val message: String) : ControlResult

    companion object {
        internal fun read(fields: Fields, name: String): ControlResult? = with(fields) {
            when (name) {
                "projects" -> Projects(texts("projects"))
                "sessions" -> Sessions(innerList("sessions", SessionInfo::read))
                "started" -> Started(inner("session", SessionInfo::read))
                "resumed" -> Resumed(inner("session", SessionInfo::read))
                "renamed" -> Renamed(inner("session", SessionInfo::read))
                "stopped" -> Stopped
                "error" -> Error(text("code"), text("message"))
                else -> null
            }
        }
    }
}

private fun ControlResult.write(json: JsonObjectBuilder) = with(json) {
    when (val result = this@write) {
        is ControlResult.Projects -> {
            put("result", "projects")
            put("projects", textArray(result.projects))
        }
        is ControlResult.Sessions -> {
            put("result", "sessions")
            put("sessions", buildJsonArray { result.sessions.forEach { add(it.toJson()) } })
        }
        is ControlResult.Started -> {
            put("result", "started")
            put("session", result.session.toJson())
        }
        is ControlResult.Resumed -> {
            put("result", "resumed")
            put("session", result.session.toJson())
        }
        is ControlResult.Renamed -> {
            put("result", "renamed")
            put("session", result.session.toJson())
        }
        ControlResult.Stopped -> put("result", "stopped")
        is ControlResult.Error -> {
            put("result", "error")
            put("code", result.code)
            put("message", result.message)
        }
    }
}

/**
 * @property name shown in the app and at the start of every notification, also on the lock screen
 * @property startedAt milliseconds since the Unix epoch
 * @property seq the number of the newest frame
 */
data class SessionInfo(
    val session: String,
    val name: String,
    val project: String,
    val startedAt: Long,
    val running: Boolean,
    val seq: Long,
) : WireMessage {
    override fun toJson(): JsonObject = buildJsonObject {
        put("session", session)
        put("name", name)
        put("project", project)
        put("started_at", startedAt)
        put("running", running)
        put("seq", seq)
    }

    companion object {
        internal fun read(fields: Fields) = with(fields) {
            SessionInfo(
                session = text("session"),
                name = text("name"),
                project = text("project"),
                startedAt = number("started_at"),
                running = flag("running"),
                seq = number("seq"),
            )
        }
    }
}

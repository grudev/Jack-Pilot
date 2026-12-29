package dev.jackpilot.core.wire

import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.formatIpAddress
import dev.jackpilot.core.parseIpAddress
import java.net.InetAddress
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonObjectBuilder
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * The first message on a control connection.
 *
 * @property lastEvent the largest id of a [ControlEvent.Attention] that the phone has. It gets what it missed
 * since then. Null: nothing that was there before it connected.
 */
data class ControlHello(
    val proto: Int,
    val client: String,
    val lastEvent: Long? = null,
) : WireMessage {
    override fun toJson(): JsonObject = buildJsonObject {
        put("type", "hello")
        put("proto", proto)
        put("client", client)
        lastEvent?.let { put("last_event", it) }
    }

    companion object {
        /** @throws WireException if this is anything but a hello */
        fun decode(text: String): ControlHello = with(Fields(parseObject(text))) {
            if (text("type") != "hello") throw WireException("not a hello")
            ControlHello(proto(), text("client"), optionalNumber("last_event"))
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

    data object ListDevices : ControlOp

    /**
     * Stop trusting a device, also this one. All its connections close; the sessions go on. Until there
     * are roles, any paired device may do this.
     */
    data class RevokeDevice(val fingerprint: Fingerprint) : ControlOp

    /**
     * Read the audit log, newest first, in pages. Any paired device may, and nothing changes it.
     *
     * @property before the `next` of the page before this one. Without it, the page begins with the
     * newest entry. A number that only the daemon understands.
     * @property limit the most entries in the page: 1 to 100, and 50 without it. A page can have fewer
     * and still not be the last.
     */
    data class ListAudit(val before: Long? = null, val limit: Long? = null) : ControlOp

    /**
     * This phone has shown a [ControlEvent.TestMessage] or a [ControlEvent.TestNotification]. It counts
     * once, and only from the device that got the test.
     *
     * @property test the `id` of the event, and not of a request
     */
    data class ConfirmTest(val test: String) : ControlOp

    /**
     * Where to push events for this phone. It takes the place of an earlier one. Only if [ControlLink.Ready] has
     * `push`, and only an endpoint on the server that is named there. All of it is secret: whoever knows the
     * endpoint can read and write the topic.
     *
     * @property endpoint the whole URL, as UnifiedPush gives it to the app
     * @property publicKey base64url, without padding, of an uncompressed P-256 point
     * @property authSecret 16 bytes, encoded like the key
     */
    data class RegisterPush(
        val endpoint: String,
        val publicKey: String,
        val authSecret: String,
    ) : ControlOp {
        // Nothing of it gets into logs.
        override fun toString(): String = "RegisterPush(..)"
    }

    /** Forget where to push for this phone. It is no error if there is nothing to forget. */
    data object UnregisterPush : ControlOp

    companion object {
        internal fun read(fields: Fields, name: String): ControlOp? = with(fields) {
            when (name) {
                "list_projects" -> ListProjects
                "list_sessions" -> ListSessions
                "start_session" -> StartSession(text("project"), optionalText("name"))
                "rename_session" -> RenameSession(text("session"), text("name"))
                "stop_session" -> StopSession(text("session"))
                "resume_session" -> ResumeSession(text("session"))
                "list_devices" -> ListDevices
                "revoke_device" -> RevokeDevice(fingerprint())
                "list_audit" -> ListAudit(optionalNumber("before"), optionalNumber("limit"))
                "confirm_test" -> ConfirmTest(text("test"))
                "register_push" ->
                    RegisterPush(text("endpoint"), text("public_key"), text("auth_secret"))
                "unregister_push" -> UnregisterPush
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
        ControlOp.ListDevices -> put("op", "list_devices")
        is ControlOp.RevokeDevice -> {
            put("op", "revoke_device")
            put("fingerprint", op.fingerprint.toString())
        }
        is ControlOp.ListAudit -> {
            put("op", "list_audit")
            op.before?.let { put("before", it) }
            op.limit?.let { put("limit", it) }
        }
        is ControlOp.ConfirmTest -> {
            put("op", "confirm_test")
            put("test", op.test)
        }
        is ControlOp.RegisterPush -> {
            put("op", "register_push")
            put("endpoint", op.endpoint)
            put("public_key", op.publicKey)
            put("auth_secret", op.authSecret)
        }
        ControlOp.UnregisterPush -> put("op", "unregister_push")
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
    /**
     * The answer to the hello.
     *
     * @property push null if the daemon has no push server. Then ask nobody for a push address.
     */
    data class Ready(val proto: Int, val push: PushInfo? = null) : ControlLink {
        override fun toJson() = buildJsonObject {
            put("type", "ready")
            put("proto", proto)
            push?.let { put("push", it.toJson()) }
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
                "ready" -> Ready(proto(), optionalInner("push", PushInfo::read))
                "error" -> Error(text("code"), text("message"))
                else -> null
            }
        }
    }
}

/**
 * The push server of the daemon, and whether this phone can be reached through it.
 *
 * @property server scheme, host and port, such as `https://ntfy.example.internal`. The usual port is left out
 * @property registered the daemon has an address of this phone on that server. If not, register, also if the
 * phone did before: the daemon forgets a subscription that the server does not know any more
 */
data class PushInfo(val server: String, val registered: Boolean) : WireMessage {
    override fun toJson(): JsonObject = buildJsonObject {
        put("server", server)
        put("registered", registered)
    }

    companion object {
        internal fun read(fields: Fields) = with(fields) {
            PushInfo(server = text("server"), registered = flag("registered"))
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

    /**
     * The person at the Mac tries out whether messages get to this phone. Show the [text], escaped, and
     * answer with [ControlOp.ConfirmTest]. It belongs to no session.
     *
     * @property id only for the confirmation
     */
    data class TestMessage(val id: String, val text: String) : ControlEvent {
        override fun toJson() = buildJsonObject {
            put("event", "test_message")
            put("id", id)
            put("text", text)
        }
    }

    /** The same for notifications: show it as one. */
    data class TestNotification(val id: String, val text: String) : ControlEvent {
        override fun toJson() = buildJsonObject {
            put("event", "test_notification")
            put("id", id)
            put("text", text)
        }
    }

    /**
     * A session wants to be looked at. It says nothing about the work but the [name], because it can be on a
     * lock screen. It comes again with the same [id] when it is [handled].
     *
     * @property id larger for a newer one, and never used again
     * @property session the id of the session
     * @property name the name that the session had then. Escape it before showing it
     * @property kind one of [AttentionKind]
     * @property ts milliseconds since the Unix epoch
     * @property seq the message of the session to open
     * @property handled the question was answered, or it is closed: take the notification away
     */
    data class Attention(
        val id: Long,
        val session: String,
        val name: String,
        val kind: String,
        val ts: Long,
        val seq: Long,
        val handled: Boolean,
    ) : ControlEvent {
        override fun toJson() = buildJsonObject {
            put("event", "attention")
            put("id", id)
            put("session", session)
            put("name", name)
            put("kind", kind)
            put("ts", ts)
            put("seq", seq)
            put("handled", handled)
        }
    }

    /**
     * Another device was paired. That says nothing about who wanted it: a program that runs on the Mac as the
     * same user can pair a key too, so never show it as approved. It can come again, also with each new
     * connection: to show it once, compare [fingerprint] and [ts].
     *
     * @property fingerprint names the device in [ControlOp.RevokeDevice]. Show its short form
     * @property name as the device sent it, so escape it before showing it
     * @property ts when it was paired, in milliseconds since the Unix epoch
     */
    data class DevicePaired(
        val fingerprint: Fingerprint,
        val name: String,
        val ts: Long,
    ) : ControlEvent {
        override fun toJson() = buildJsonObject {
            put("event", "device_paired")
            put("fingerprint", fingerprint.toString())
            put("name", name)
            put("ts", ts)
        }
    }

    companion object {
        internal fun read(fields: Fields, name: String): ControlEvent? = when (name) {
            "addresses" -> Addresses(
                fields.list("addrs") { json -> textOrNull(json)?.let(::parseIpAddress) },
            )
            "test_message" -> TestMessage(fields.text("id"), fields.text("text"))
            "test_notification" -> TestNotification(fields.text("id"), fields.text("text"))
            "attention" -> with(fields) {
                Attention(
                    id = number("id"),
                    session = text("session"),
                    name = text("name"),
                    kind = text("kind"),
                    ts = number("ts"),
                    seq = number("seq"),
                    handled = flag("handled"),
                )
            }
            "device_paired" -> with(fields) {
                DevicePaired(fingerprint(), text("name"), number("ts"))
            }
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

    /** The oldest pairing first. */
    data class Devices(val devices: List<DeviceInfo>) : ControlResult

    /** If this phone revoked itself, this is the last message, or only the connection closes. */
    data object Revoked : ControlResult

    /**
     * A page of the audit log, newest first.
     *
     * @property next what to send as `before` for the page after this one. Null at the end of the log.
     */
    data class Audit(val entries: List<AuditEntry>, val next: Long?) : ControlResult

    /** The daemon has taken the [ControlOp.ConfirmTest]. */
    data object Confirmed : ControlResult

    /** The subscription is saved, and the next new event goes there too. */
    data object PushRegistered : ControlResult

    /** The daemon has no subscription of this phone any more. */
    data object PushUnregistered : ControlResult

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
                "devices" -> Devices(innerList("devices", DeviceInfo::read))
                "revoked" -> Revoked
                "audit" -> Audit(innerList("entries", AuditEntry::read), optionalNumber("next"))
                "confirmed" -> Confirmed
                "push_registered" -> PushRegistered
                "push_unregistered" -> PushUnregistered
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
        is ControlResult.Devices -> {
            put("result", "devices")
            put("devices", buildJsonArray { result.devices.forEach { add(it.toJson()) } })
        }
        ControlResult.Revoked -> put("result", "revoked")
        is ControlResult.Audit -> {
            put("result", "audit")
            put("entries", buildJsonArray { result.entries.forEach { add(it.toJson()) } })
            result.next?.let { put("next", it) }
        }
        ControlResult.Confirmed -> put("result", "confirmed")
        ControlResult.PushRegistered -> put("result", "push_registered")
        ControlResult.PushUnregistered -> put("result", "push_unregistered")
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

/**
 * A paired device.
 *
 * @property fingerprint names the device in [ControlOp.RevokeDevice]. Show its short form.
 * @property name as the device sent it, so escape it before showing it
 * @property pairedAt milliseconds since the Unix epoch
 * @property lastSeen when it last connected, in milliseconds since the Unix epoch. Null if it never has
 * @property connected it has a connection now
 * @property thisDevice it is this phone
 */
data class DeviceInfo(
    val fingerprint: Fingerprint,
    val name: String,
    val pairedAt: Long,
    val lastSeen: Long?,
    val connected: Boolean,
    val thisDevice: Boolean,
) : WireMessage {
    override fun toJson(): JsonObject = buildJsonObject {
        put("fingerprint", fingerprint.toString())
        put("name", name)
        put("paired_at", pairedAt)
        lastSeen?.let { put("last_seen", it) }
        put("connected", connected)
        put("this_device", thisDevice)
    }

    companion object {
        internal fun read(fields: Fields) = with(fields) {
            DeviceInfo(
                fingerprint = fingerprint(),
                name = text("name"),
                pairedAt = number("paired_at"),
                lastSeen = optionalNumber("last_seen"),
                connected = flag("connected"),
                thisDevice = flag("this_device"),
            )
        }
    }
}

/**
 * One entry of the audit log. It says that something was about to happen, not that it worked. Which of
 * the optional fields it has depends on [action]. The daemon has made invisible and direction-changing
 * characters in its texts visible.
 *
 * @property id unique, and larger for a newer entry
 * @property ts milliseconds since the Unix epoch. 0 for `unreadable`
 * @property action the list is open: show one you don't know with its name
 * @property by the device that did it. Null means at the Mac itself, except for `unreadable`
 * @property device the device that was revoked
 * @property text the prompt, or a request of Jack's with its answer
 * @property last the short form of the key of the last device that is counted in [count]
 */
data class AuditEntry(
    val id: Long,
    val ts: Long,
    val action: String,
    val by: AuditDevice? = null,
    val session: AuditSession? = null,
    val device: AuditDevice? = null,
    val text: String? = null,
    val newName: String? = null,
    val reason: String? = null,
    val count: Long? = null,
    val last: String? = null,
) : WireMessage {
    override fun toJson(): JsonObject = buildJsonObject {
        put("id", id)
        put("ts", ts)
        put("action", action)
        by?.let { put("by", it.toJson()) }
        session?.let { put("session", it.toJson()) }
        device?.let { put("device", it.toJson()) }
        text?.let { put("text", it) }
        newName?.let { put("new_name", it) }
        reason?.let { put("reason", it) }
        count?.let { put("count", it) }
        last?.let { put("last", it) }
    }

    companion object {
        internal fun read(fields: Fields) = with(fields) {
            AuditEntry(
                id = number("id"),
                ts = number("ts"),
                action = text("action"),
                by = if (has("by")) inner("by", AuditDevice::read) else null,
                session = if (has("session")) inner("session", AuditSession::read) else null,
                device = if (has("device")) inner("device", AuditDevice::read) else null,
                text = optionalText("text"),
                newName = optionalText("new_name"),
                reason = optionalText("reason"),
                count = optionalNumber("count"),
                last = optionalText("last"),
            )
        }
    }
}

/** A device in an [AuditEntry]. It has no [name] if it was refused before it said one. */
data class AuditDevice(val name: String?, val fingerprint: Fingerprint) : WireMessage {
    override fun toJson(): JsonObject = buildJsonObject {
        name?.let { put("name", it) }
        put("fingerprint", fingerprint.toString())
    }

    companion object {
        internal fun read(fields: Fields) = with(fields) {
            AuditDevice(name = optionalText("name"), fingerprint = fingerprint())
        }
    }
}

/** A session in an [AuditEntry], with the name it had then. */
data class AuditSession(val id: String, val name: String) : WireMessage {
    override fun toJson(): JsonObject = buildJsonObject {
        put("id", id)
        put("name", name)
    }

    companion object {
        internal fun read(fields: Fields) = with(fields) {
            AuditSession(id = text("id"), name = text("name"))
        }
    }
}

private fun Fields.fingerprint(): Fingerprint =
    read("fingerprint") { json -> textOrNull(json)?.let(Fingerprint::parse) }

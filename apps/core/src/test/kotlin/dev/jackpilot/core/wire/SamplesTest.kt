package dev.jackpilot.core.wire

import dev.jackpilot.core.Base64Url
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.PROTO
import dev.jackpilot.core.PairingCode
import dev.jackpilot.core.formatIpAddress
import dev.jackpilot.core.parseIpAddress
import dev.jackpilot.core.wire.Incoming.Known
import dev.jackpilot.core.wire.Incoming.Unknown
import java.io.File
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put

private typealias Samples<T> = Map<String, Incoming<T>>

/**
 * Every file in `fixtures/` against the value it stands for, as in `crates/proto/tests/fixtures.rs`.
 * The values are written out here, because a file that lost an optional field would still survive a
 * plain round trip.
 */
class SamplesTest {
    // The folder that the daemon's tests read, not a copy.
    private val folder = File("../../fixtures")

    private fun read(file: String): String = folder.resolve(file).readText()

    private fun json(text: String): JsonObject = Json.parseToJsonElement(text).jsonObject

    private val futureType = unknown("""{"type": "from_the_future", "detail": "example"}""")

    private fun unknown(text: String, requestId: Long? = null) = Unknown(json(text), requestId)

    private val session = SessionInfo(
        session = "s-0001",
        name = "login-fix",
        project = "shop-api",
        startedAt = 1_700_000_000_000,
        running = true,
        seq = 42,
    )

    private val phoneKey = key(3)
    private val tabletKey = key(4)

    private fun key(byte: Byte): Fingerprint =
        checkNotNull(Fingerprint.parse(Base64Url.encode(ByteArray(32) { byte })))

    private val devices = listOf(
        DeviceInfo(
            fingerprint = phoneKey,
            name = "My Android",
            pairedAt = 1_700_000_000_000,
            lastSeen = 1_700_000_360_000,
            connected = true,
            thisDevice = true,
        ),
        DeviceInfo(
            fingerprint = tabletKey,
            name = "My tablet",
            pairedAt = 1_700_000_120_000,
            lastSeen = null,
            connected = false,
            thisDevice = false,
        ),
    )

    private val auditSession = AuditSession("s-0001", "login-fix")

    private val auditPhone = AuditDevice("My Android", phoneKey)

    /** One entry for each set of fields. */
    private val auditEntries = listOf(
        AuditEntry(
            id = 1800,
            ts = 1_700_000_500_000,
            action = "prompt",
            by = auditPhone,
            session = auditSession,
            text = "Fix the login test.\nThen run it.",
        ),
        AuditEntry(
            id = 1500,
            ts = 1_700_000_400_000,
            action = "renamed",
            by = auditPhone,
            session = auditSession,
            newName = "login",
        ),
        AuditEntry(
            id = 1200,
            ts = 1_700_000_300_000,
            action = "revoked",
            by = auditPhone,
            device = AuditDevice("My tablet", tabletKey),
        ),
        AuditEntry(
            id = 900,
            ts = 1_700_000_200_000,
            action = "pairing_refused",
            by = AuditDevice(null, key(9)),
            reason = "The code has expired.",
        ),
        AuditEntry(
            id = 600,
            ts = 1_700_000_100_000,
            action = "refused_keys_left_out",
            count = 12,
            last = "0909-0909-0909-0909",
        ),
        AuditEntry(
            id = 450,
            ts = 1_700_000_050_000,
            action = "from_the_future",
            by = auditPhone,
            session = auditSession,
        ),
        AuditEntry(id = 300, ts = 0, action = "unreadable"),
    )

    private val pairRequest = PairRequest(PROTO, "AgICAgICAgICAgICAgICAg", "My Android")

    private val pairReplies: Samples<PairReply> = mapOf(
        "pair_reply.confirming.json" to Known(PairReply.Confirming),
        "pair_reply.paired.json" to Known(PairReply.Paired("My Mac")),
        "pair_reply.refused.json" to Known(PairReply.Refused("The code has expired.")),
        "pair_reply.unknown.json" to futureType,
    )

    private val controlHellos = mapOf(
        "control_hello.hello.json" to ControlHello(PROTO, "My Android"),
        "control_hello.hello.last_event.json" to
            ControlHello(PROTO, "My Android", lastEvent = 1_700_000_000_041),
    )

    private val registerPush = ControlOp.RegisterPush(
        endpoint = "https://ntfy.example.internal/upAbCdEf123456?up=1",
        // The byte that begins an uncompressed point, and then one byte again and again. It is on no curve.
        publicKey = Base64Url.encode(byteArrayOf(4) + ByteArray(64) { 5 }),
        authSecret = Base64Url.encode(ByteArray(16) { 6 }),
    )

    private val controlRequests: Samples<ControlRequest> = mapOf(
        "control_request.list_projects.json" to request(1, ControlOp.ListProjects),
        "control_request.list_sessions.json" to request(2, ControlOp.ListSessions),
        "control_request.start_session.json" to
            request(3, ControlOp.StartSession("shop-api", "login-fix")),
        "control_request.start_session.no_name.json" to
            request(4, ControlOp.StartSession("shop-api", null)),
        "control_request.rename_session.json" to
            request(5, ControlOp.RenameSession("s-0001", "login-fix")),
        "control_request.stop_session.json" to request(6, ControlOp.StopSession("s-0001")),
        "control_request.resume_session.json" to request(7, ControlOp.ResumeSession("s-0001")),
        "control_request.list_devices.json" to request(10, ControlOp.ListDevices),
        "control_request.revoke_device.json" to request(11, ControlOp.RevokeDevice(tabletKey)),
        "control_request.list_audit.json" to
            request(13, ControlOp.ListAudit(before = 300, limit = 20)),
        "control_request.list_audit.newest.json" to request(14, ControlOp.ListAudit()),
        "control_request.confirm_test.json" to request(15, ControlOp.ConfirmTest("t-0001")),
        "control_request.register_push.json" to request(16, registerPush),
        "control_request.unregister_push.json" to request(17, ControlOp.UnregisterPush),
        "control_request.unknown.json" to
            unknown("""{"id": 8, "op": "from_the_future", "detail": "example"}""", requestId = 8),
    )

    private fun request(id: Long, op: ControlOp) = Known(ControlRequest(id, op))

    private val controlMessages: Samples<ControlMessage> = mapOf(
        "control_link.ready.json" to Known(ControlLink.Ready(PROTO)),
        "control_link.ready.push.json" to Known(
            ControlLink.Ready(PROTO, PushInfo("https://ntfy.example.internal", registered = true)),
        ),
        "control_link.error.json" to
            Known(ControlLink.Error(ErrorCode.PROTO_MISMATCH, "This daemon speaks version 1.")),
        "control_link.unknown.json" to futureType,
        "control_reply.projects.json" to
            reply(1, ControlResult.Projects(listOf("shop-api", "shop-web"))),
        "control_reply.sessions.json" to reply(2, ControlResult.Sessions(listOf(session))),
        "control_reply.started.json" to reply(3, ControlResult.Started(session)),
        "control_reply.renamed.json" to reply(5, ControlResult.Renamed(session)),
        "control_reply.stopped.json" to reply(6, ControlResult.Stopped),
        "control_reply.resumed.json" to reply(7, ControlResult.Resumed(session)),
        "control_reply.devices.json" to reply(10, ControlResult.Devices(devices)),
        "control_reply.revoked.json" to reply(11, ControlResult.Revoked),
        "control_reply.audit.json" to reply(14, ControlResult.Audit(auditEntries, next = 300)),
        "control_reply.audit.last.json" to reply(
            13,
            ControlResult.Audit(
                listOf(AuditEntry(id = 0, ts = 1_700_000_000_000, action = "log_created")),
                next = null,
            ),
        ),
        "control_reply.confirmed.json" to reply(15, ControlResult.Confirmed),
        "control_reply.push_registered.json" to reply(16, ControlResult.PushRegistered),
        "control_reply.push_unregistered.json" to reply(17, ControlResult.PushUnregistered),
        "control_reply.error.bad_endpoint.json" to reply(
            18,
            ControlResult.Error(
                ErrorCode.BAD_ENDPOINT,
                "The push endpoint is not on the configured ntfy server.",
            ),
        ),
        "control_reply.error.no_such_device.json" to
            reply(12, ControlResult.Error(ErrorCode.NO_SUCH_DEVICE, "There is no such device.")),
        "control_reply.error.json" to reply(
            8,
            ControlResult.Error(ErrorCode.UNKNOWN_OP, "This daemon does not know that request."),
        ),
        "control_reply.unknown.json" to
            unknown("""{"id": 9, "result": "from_the_future", "detail": "example"}""", requestId = 9),
        "control_event.addresses.json" to Known(
            ControlEvent.Addresses(
                listOf("192.0.2.10", "2001:db8::10").map { checkNotNull(parseIpAddress(it)) },
            ),
        ),
        "control_event.test_message.json" to
            Known(ControlEvent.TestMessage("t-0001", "Messages from your Mac arrive here.")),
        "control_event.test_notification.json" to
            Known(ControlEvent.TestNotification("t-0002", "Notifications from your Mac arrive here.")),
        "control_event.unknown.json" to
            unknown("""{"event": "from_the_future", "detail": "example"}"""),
        // This id is not a request's.
        "control_event.unknown.with_id.json" to
            unknown("""{"event": "from_the_future", "id": 5}""", requestId = null),
        "control_event.attention.json" to
            attention(1_700_000_000_041, AttentionKind.QUESTION, seq = 41, handled = false),
        "control_event.attention.handled.json" to
            attention(1_700_000_000_041, AttentionKind.QUESTION, seq = 41, handled = true),
        "control_event.attention.done.json" to
            attention(1_700_000_360_000, AttentionKind.DONE, seq = 58, handled = false),
        "control_event.attention.problem.json" to
            attention(1_700_000_720_000, AttentionKind.PROBLEM, seq = 73, handled = false),
        "control_event.device_paired.json" to
            Known(ControlEvent.DevicePaired(tabletKey, "My tablet", 1_700_000_120_000)),
    )

    /** The daemon takes the time as the id, unless that is not larger than the last one. */
    private fun attention(ts: Long, kind: String, seq: Long, handled: Boolean) =
        Known(ControlEvent.Attention(ts, "s-0001", "login-fix", kind, ts, seq, handled))

    private fun reply(id: Long, result: ControlResult) = Known(ControlReply(id, result))

    private val clientFrames: Samples<ClientFrame> = mapOf(
        "client_frame.hello.json" to Known(ClientFrame.Hello(PROTO, "My Android", fromSeq = 40)),
        "client_frame.hello.no_cursor.json" to
            Known(ClientFrame.Hello(PROTO, "My Android", fromSeq = null)),
        "client_frame.say.json" to Known(ClientFrame.Say("p-0001", "Fix the login test.")),
        "client_frame.interrupt.json" to Known(ClientFrame.Interrupt("i-0001")),
        "client_frame.permission_reply.json" to
            Known(ClientFrame.PermissionReply("r-0001", Decision.Allow, "a-0001")),
        "client_frame.permission_reply.deny.json" to
            Known(ClientFrame.PermissionReply("r-0001", Decision.Deny, "a-0001")),
        "client_frame.question_reply.json" to Known(
            ClientFrame.QuestionReply(
                requestId = "r-0002",
                declined = false,
                answers = mapOf("q0" to listOf("SQLite"), "q1" to listOf("Format", "Lint")),
                id = "a-0002",
            ),
        ),
        "client_frame.question_reply.declined.json" to Known(
            ClientFrame.QuestionReply("r-0002", declined = true, answers = emptyMap(), id = "a-0002"),
        ),
        "client_frame.unknown.json" to futureType,
    )

    private val permissionRequest = PermissionRequest(
        requestId = "r-0001",
        tool = "Bash",
        input = json("""{"command": "cargo test --workspace", "description": "Run all tests"}"""),
        reason = "Bash commands need approval.",
        timeoutMs = 120_000,
        seq = 41,
        ts = 1_700_000_000_041,
    )

    private val questionRequest = QuestionRequest(
        requestId = "r-0002",
        timeoutMs = 120_000,
        seq = 42,
        questions = listOf(
            Question(
                id = "q0",
                header = "Database",
                question = "Which database should the tests use?",
                multiSelect = false,
                options = listOf(
                    QuestionOption("SQLite", "No server needed", "DATABASE_URL=sqlite::memory:"),
                    QuestionOption("Postgres", "The same as in production", null),
                ),
            ),
            Question(
                id = "q1",
                header = "Checks",
                question = "Which checks should run first?",
                multiSelect = true,
                options = listOf(
                    QuestionOption("Format", "cargo fmt", null),
                    QuestionOption("Lint", "cargo clippy", null),
                ),
            ),
        ),
    )

    private val agentFrames: Samples<AgentFrame> = mapOf(
        "agent_frame.ready.json" to ready(),
        "agent_frame.ready.pending.json" to ready(Known(permissionRequest), Known(questionRequest)),
        "agent_frame.ready.unknown_pending.json" to ready(futureType),
        "agent_frame.permission_request.json" to Known(permissionRequest),
        "agent_frame.permission_resolved.json" to permissionResolved(Decision.Allow, "My Android"),
        "agent_frame.permission_resolved.by_mac.json" to
            permissionResolved(Decision.Allow, ResolvedBy.MAC),
        "agent_frame.permission_resolved.by_daemon.json" to
            permissionResolved(Decision.Deny, ResolvedBy.DAEMON),
        "agent_frame.question_request.json" to Known(questionRequest),
        "agent_frame.question_resolved.json" to questionResolved("My Android", declined = false),
        "agent_frame.question_resolved.by_daemon.json" to
            questionResolved(ResolvedBy.DAEMON, declined = true),
        "agent_frame.frame.json" to Known(
            AgentFrame.Frame(
                seq = 42,
                ts = 1_700_000_000_042,
                author = null,
                msg = json(
                    """{"type": "assistant", "message": {"role": "assistant", "content": [
                        {"type": "text", "text": "The login test passes now."}]}}""",
                ),
            ),
        ),
        "agent_frame.accepted.json" to Known(AgentFrame.Accepted("p-0001")),
        "agent_frame.error.json" to
            Known(AgentFrame.Error(ErrorCode.NOT_RUNNING, "p-0001", "The session is stopped.")),
        "agent_frame.error.not_pending.json" to Known(
            AgentFrame.Error(ErrorCode.NOT_PENDING, "a-0001", "This request was already answered."),
        ),
        "agent_frame.error.cannot_interrupt.json" to Known(
            AgentFrame.Error(ErrorCode.CANNOT_INTERRUPT, "i-0001", "Jack did not take this stop."),
        ),
        "agent_frame.error.no_ref.json" to
            Known(AgentFrame.Error(ErrorCode.PROTO_MISMATCH, null, "This daemon speaks version 1.")),
        "agent_frame.unknown.json" to futureType,
    )

    private fun ready(vararg pending: Incoming<PendingRequest>) = Known(
        AgentFrame.Ready(
            proto = PROTO,
            session = "s-0001",
            seq = 42,
            oldestSeq = 1,
            running = true,
            pending = pending.toList(),
        ),
    )

    private fun permissionResolved(decision: Decision, by: String) =
        Known(AgentFrame.PermissionResolved("r-0001", decision, by, seq = 43))

    private fun questionResolved(by: String, declined: Boolean) =
        Known(AgentFrame.QuestionResolved("r-0002", by, declined, seq = 44))

    /** What is in `msg` of the frame in each file. */
    private val pilotMessages: Samples<PilotMessage> = mapOf(
        "pilot_message.prompt.json" to Known(PilotMessage.Prompt("p-0001", "Fix the login test.")),
        "pilot_message.turn_lost.json" to Known(PilotMessage.TurnLost),
        "pilot_message.turn_started.json" to Known(PilotMessage.TurnStarted),
        "pilot_message.session_started.json" to
            Known(PilotMessage.SessionStarted(resumed = true, approvals = true)),
        "pilot_message.session_started.no_approvals.json" to
            Known(PilotMessage.SessionStarted(resumed = true, approvals = null)),
        "pilot_message.approvals_lost.json" to Known(PilotMessage.ApprovalsLost),
        "pilot_message.session_stopped.json" to Known(PilotMessage.SessionStopped(requested = true)),
        "pilot_message.line_dropped.json" to Known(
            PilotMessage.LineDropped(DropReason.TOO_LONG, bytes = 20_000_000, was = DroppedType.RESULT),
        ),
        "pilot_message.line_dropped.no_was.json" to
            Known(PilotMessage.LineDropped(DropReason.NOT_UTF8, bytes = 12, was = null)),
        "pilot_message.unknown.json" to
            unknown("""{"type": "pilot_from_the_future", "detail": "example"}"""),
    )

    /** The files that were checked, to find those that no value covers. */
    private val checked = mutableSetOf<String>()

    /** The file decodes to the value, and the value encodes to exactly the JSON in the file. */
    private fun <T> check(file: String, expected: T, decode: (String) -> T, encode: (T) -> JsonObject) {
        val text = read(file)
        val decoded = try {
            decode(text)
        } catch (e: WireException) {
            throw AssertionError("$file does not decode", e)
        }
        assertEquals(expected, decoded, "$file decodes to another value")
        assertEquals(json(text), encode(expected), "the value for $file encodes to other JSON")
        checked += file
    }

    private fun <T : WireMessage> checkAll(samples: Samples<T>, decode: (String) -> Incoming<T>) {
        for ((file, expected) in samples) check(file, expected, decode) { it.toJson() }
    }

    private fun checkPilotMessage(file: String, expected: Incoming<PilotMessage>) {
        val prompt = (expected as? Known)?.message is PilotMessage.Prompt
        val frame = AgentFrame.Frame(
            seq = 43,
            ts = 1_700_000_000_043,
            author = if (prompt) "My Android" else null,
            msg = expected.toJson(),
        )
        check(file, Known(frame), AgentFrame::decode) { it.toJson() }
        assertEquals(expected, PilotMessage.fromMsg(frame.msg), file)
    }

    /** The code is a URI and not JSON, so the file holds it next to what it contains. */
    private fun checkPairingCode(file: String) {
        val sample = json(read(file))
        val code = PairingCode.parse(checkNotNull(textOrNull(sample["uri"])) { "no uri in $file" })
        assertContentEquals(ByteArray(16) { 2 }, code.secret)
        assertEquals("0101-0101-0101-0101", code.fingerprint.short)
        val contents = buildJsonObject {
            put("uri", sample.getValue("uri"))
            put("fingerprint", code.fingerprint.toString())
            put("secret", Base64Url.encode(code.secret))
            put("addrs", textArray(code.addresses.map(::formatIpAddress)))
            put("port", code.port)
            put("pair_port", code.pairPort)
            put("name", code.name)
        }
        assertEquals(sample, contents, file)
        checked += file
    }

    @Test
    fun every_sample_has_a_kotlin_counterpart() {
        check("pair_request.json", pairRequest, PairRequest::decode) { it.toJson() }
        checkAll(pairReplies, PairReply::decode)
        controlHellos.forEach { (file, hello) ->
            check(file, hello, ControlHello::decode) { it.toJson() }
        }
        checkAll(controlRequests, ControlRequest::decode)
        checkAll(controlMessages, ControlMessage::decode)
        checkAll(clientFrames, ClientFrame::decode)
        checkAll(agentFrames, AgentFrame::decode)
        pilotMessages.forEach(::checkPilotMessage)
        checkPairingCode("pairing_code.json")

        val present = checkNotNull(folder.list()) { "no folder $folder" }.toSet() - "README.md"
        assertEquals(checked.toSortedSet(), present.toSortedSet(), "files with a value, then all files")
    }

    @Test
    fun device_messages_match_the_samples() {
        fun <T> Samples<T>.of(vararg names: String): Samples<T> = names.associateWith { getValue(it) }
        val requests =
            controlRequests.of("control_request.list_devices.json", "control_request.revoke_device.json")
        checkAll(requests, ControlRequest::decode)
        val replies = controlMessages.of(
            "control_reply.devices.json",
            "control_reply.revoked.json",
            "control_reply.error.no_such_device.json",
        )
        checkAll(replies, ControlMessage::decode)
        assertEquals("0404-0404-0404-0404", tabletKey.short)
    }

    @Test
    fun test_messages_match_the_samples() {
        fun <T> Samples<T>.of(vararg names: String): Samples<T> = names.associateWith { getValue(it) }
        checkAll(controlRequests.of("control_request.confirm_test.json"), ControlRequest::decode)
        val messages = controlMessages.of(
            "control_event.test_message.json",
            "control_event.test_notification.json",
            "control_reply.confirmed.json",
        )
        checkAll(messages, ControlMessage::decode)
    }

    @Test
    fun push_messages_match_the_samples() {
        fun <T> Samples<T>.of(vararg names: String): Samples<T> = names.associateWith { getValue(it) }
        val requests = controlRequests.of(
            "control_request.register_push.json",
            "control_request.unregister_push.json",
        )
        checkAll(requests, ControlRequest::decode)
        val messages = controlMessages.of(
            "control_link.ready.json",
            "control_link.ready.push.json",
            "control_reply.push_registered.json",
            "control_reply.push_unregistered.json",
            "control_reply.error.bad_endpoint.json",
        )
        checkAll(messages, ControlMessage::decode)
        // The endpoint and the keys are secret.
        val shown = requests.values.toString()
        for (secret in listOf("ntfy", "upAbCdEf", registerPush.publicKey, registerPush.authSecret)) {
            assertEquals(false, secret in shown, shown)
        }
    }

    @Test
    fun turn_started_matches_the_sample() {
        val file = "pilot_message.turn_started.json"
        assertEquals(Known(PilotMessage.TurnStarted), pilotMessages.getValue(file))
        checkPilotMessage(file, pilotMessages.getValue(file))
    }

    @Test
    fun attention_messages_match_the_samples() {
        val hello = "control_hello.hello.last_event.json"
        check(hello, controlHellos.getValue(hello), ControlHello::decode) { it.toJson() }
        val events = controlMessages.filterKeys { it.startsWith("control_event.attention.") }
        checkAll(events, ControlMessage::decode)
        val kinds = events.values.map { ((it as Known).message as ControlEvent.Attention).kind }
        val all = setOf(AttentionKind.DONE, AttentionKind.PROBLEM, AttentionKind.QUESTION)
        assertEquals(all, kinds.toSet())
    }

    @Test
    fun device_paired_matches_the_sample() {
        val file = "control_event.device_paired.json"
        checkAll(mapOf(file to controlMessages.getValue(file)), ControlMessage::decode)
        // Nothing that sounds as if somebody had approved it.
        assertEquals(setOf("event", "fingerprint", "name", "ts"), json(read(file)).keys)
        // The same device as in the list, which has the time as `paired_at`.
        val event = (controlMessages.getValue(file) as Known).message as ControlEvent.DevicePaired
        val tablet = devices.single { it.fingerprint == event.fingerprint }
        assertEquals(tablet.name to tablet.pairedAt, event.name to event.ts)
    }

    @Test
    fun audit_messages_match_the_samples() {
        fun <T> Samples<T>.of(vararg names: String): Samples<T> = names.associateWith { getValue(it) }
        val requests = controlRequests.of(
            "control_request.list_audit.json",
            "control_request.list_audit.newest.json",
        )
        checkAll(requests, ControlRequest::decode)
        val replies = controlMessages.of("control_reply.audit.json", "control_reply.audit.last.json")
        checkAll(replies, ControlMessage::decode)
    }

    /** The classes that a message of this type can have. The compiler lists them in the class file. */
    private fun variants(type: Class<*>): Set<Class<*>> =
        type.permittedSubclasses?.flatMap(::variants)?.toSet() ?: setOf(type)

    private inline fun <reified T : Any> assertAllSampled(samples: Iterable<Incoming<Any>>) {
        val known = samples.filterIsInstance<Known<Any>>().map { it.message.javaClass }
        assertEquals<Set<Class<*>>>(variants(T::class.java), known.toSet(), "types, then samples")
        assertEquals(true, samples.any { it is Unknown }, "no unknown type for ${T::class.java}")
    }

    @Test
    fun `every type has a sample`() {
        assertAllSampled<PairReply>(pairReplies.values)
        assertAllSampled<ControlMessage>(controlMessages.values)
        assertAllSampled<ClientFrame>(clientFrames.values)
        assertAllSampled<AgentFrame>(agentFrames.values)
        assertAllSampled<PilotMessage>(pilotMessages.values)

        fun <T, R : Any> Samples<T>.parts(part: (T) -> R?): List<Incoming<Any>> = values.mapNotNull {
            when (it) {
                is Known -> part(it.message)?.let(::Known)
                is Unknown -> it
            }
        }
        assertAllSampled<ControlOp>(controlRequests.parts { it.op })
        assertAllSampled<ControlResult>(controlMessages.parts { (it as? ControlReply)?.result })
        assertAllSampled<PendingRequest>(
            agentFrames.values.flatMap { ((it as? Known)?.message as? AgentFrame.Ready)?.pending.orEmpty() },
        )
    }

    @Test
    fun `a message from Jack is not the daemon's own`() {
        val frame = assertIs<Known<AgentFrame>>(AgentFrame.decode(read("agent_frame.frame.json")))
        assertNull(PilotMessage.fromMsg(assertIs<AgentFrame.Frame>(frame.message).msg))
        for (msg in listOf(JsonPrimitive("pilot_prompt"), json("{}"), json("""{"type": 7}"""))) {
            assertNull(PilotMessage.fromMsg(msg), "$msg")
        }
    }
}

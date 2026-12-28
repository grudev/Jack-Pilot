package dev.jackpilot.core.wire

import dev.jackpilot.core.Base64Url
import dev.jackpilot.core.PROTO
import dev.jackpilot.core.PairingCode
import dev.jackpilot.core.wire.Incoming.Known
import dev.jackpilot.core.wire.Incoming.Unknown
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.jsonObject

/** The rules in `fixtures/README.md` that no sample can show. */
class WireTest {
    private fun <T> assertRefused(text: String, decode: (String) -> T) {
        assertFailsWith<WireException>("accepted: $text") { decode(text) }
    }

    private fun <T> known(incoming: Incoming<T>): T = assertIs<Known<T>>(incoming).message

    @Test
    fun `only allow and deny are decisions`() {
        fun reply(decision: String) = ClientFrame.decode(
            """{"type":"permission_reply","request_id":"r1","decision":$decision,"id":"a1"}""",
        )
        fun resolved(decision: String) = AgentFrame.decode(
            """{"type":"permission_resolved","request_id":"r1","decision":$decision,"by":"@mac","seq":1}""",
        )
        for ((text, expected) in mapOf("\"allow\"" to Decision.Allow, "\"deny\"" to Decision.Deny)) {
            assertEquals(expected, assertIs<ClientFrame.PermissionReply>(known(reply(text))).decision)
            assertEquals(expected, assertIs<AgentFrame.PermissionResolved>(known(resolved(text))).decision)
        }
        // An error, and not Unknown: a receiver ignores those.
        val others = listOf(
            "\"always\"", "\"cancelled\"", "\"later\"", "\"Allow\"", "\"ALLOW\"", "\" allow\"", "\"\"",
            "allow", "null", "true", "1", "[\"allow\"]", "{\"allow\":null}",
        )
        for (text in others) {
            assertRefused(text, ::reply)
            assertRefused(text, ::resolved)
        }
        assertRefused("""{"type":"permission_reply","request_id":"r1","id":"a1"}""", ClientFrame::decode)
    }

    @Test
    fun `a known type with a missing or wrong field is an error`() {
        assertRefused("""{"type":"paired"}""", PairReply::decode)
        assertRefused("""{"type":"paired","daemon_name":null}""", PairReply::decode)
        assertRefused("""{"id":1,"op":"stop_session"}""", ControlRequest::decode)
        assertRefused("""{"op":"list_projects"}""", ControlRequest::decode)
        assertRefused("""{"type":"ready"}""", ControlMessage::decode)
        assertRefused("""{"type":"ready","proto":256}""", ControlMessage::decode)
        assertRefused("""{"result":"stopped"}""", ControlMessage::decode)
        assertRefused("""{"id":1,"result":"sessions","sessions":[{"session":"s1"}]}""", ControlMessage::decode)
        assertRefused("""{"id":1,"result":"projects","projects":["a",1]}""", ControlMessage::decode)
        // Too short, not base64url, the form for people, and none.
        for (key in listOf("\"AQEB\"", "\"${"*".repeat(43)}\"", "\"0404-0404-0404-0404\"", "null", "7")) {
            assertRefused("""{"id":1,"op":"revoke_device","fingerprint":$key}""", ControlRequest::decode)
            val device = """{"fingerprint":$key,"name":"a","paired_at":1,"connected":true,"this_device":true}"""
            assertRefused("""{"id":1,"result":"devices","devices":[$device]}""", ControlMessage::decode)
        }
        // Must not be looked up as a host name.
        assertRefused("""{"event":"addresses","addrs":["shop-api"]}""", ControlMessage::decode)
        assertRefused("""{"type":"say","id":"p1"}""", ClientFrame::decode)
        assertRefused("""{"type":"accepted","ref":7}""", AgentFrame::decode)
        assertRefused("""{"type":"frame","seq":1,"ts":1}""", AgentFrame::decode)
        assertRefused("""{"type":"goodbye","proto":1,"client":"My Android"}""", ControlHello::decode)
        val reply = """{"type":"question_reply","request_id":"r1","declined":false,"id":"a1""""
        assertRefused("$reply}", ClientFrame::decode)
        assertRefused("""$reply,"answers":{"q0":"Red"}}""", ClientFrame::decode)
        assertRefused(ready(pending = """[{"type":"permission_request","request_id":"r1"}]"""), AgentFrame::decode)
        assertRefused(ready(pending = "[7]"), AgentFrame::decode)
        assertRefused(ready(pending = "null"), AgentFrame::decode)
        val own = listOf(
            """{"type":"pilot_prompt","id":"p1"}""",
            """{"type":"pilot_session_started","approvals":true}""",
            """{"type":"pilot_session_started","resumed":true,"approvals":"true"}""",
            """{"type":"pilot_line_dropped","bytes":12}""",
            """{"type":"pilot_line_dropped","why":1,"bytes":12}""",
            """{"type":"pilot_line_dropped","why":"not_utf8","bytes":-1}""",
        )
        for (text in own) assertRefused(text) { PilotMessage.fromMsg(parseObject(it)) }
    }

    @Test
    fun `a dropped line can have a reason from the future`() {
        val msg = parseObject("""{"type":"pilot_line_dropped","why":"later","bytes":12,"was":"later"}""")
        assertEquals(Known(PilotMessage.LineDropped("later", 12, "later")), PilotMessage.fromMsg(msg))
    }

    @Test
    fun `an app from before approvals reads on`() {
        // As that app read them.
        fun before(message: PilotMessage) = readTagged(message.toJson(), "type") { _, name ->
            if (name == "pilot_session_started") flag("resumed") else null
        }
        assertEquals(Known(true), before(PilotMessage.SessionStarted(resumed = true, approvals = false)))
        assertIs<Unknown>(before(PilotMessage.ApprovalsLost))
    }

    @Test
    fun `a type that is not a string is an error`() {
        for (type in listOf("0", "1", "null", "true", "[\"hello\"]", "{\"hello\":null}")) {
            assertRefused("""{"type":$type}""", PairReply::decode)
            assertRefused("""{"type":$type,"proto":1,"client":"My Android"}""", ControlHello::decode)
            assertRefused("""{"op":$type,"id":1}""", ControlRequest::decode)
            assertRefused("""{"type":$type,"proto":1}""", ControlMessage::decode)
            assertRefused("""{"result":$type,"id":1,"projects":[]}""", ControlMessage::decode)
            assertRefused("""{"event":$type,"addrs":[]}""", ControlMessage::decode)
            assertRefused("""{"type":$type,"proto":1,"client":"My Android"}""", ClientFrame::decode)
            assertRefused("""{"type":$type,"seq":1,"ts":1,"msg":{}}""", AgentFrame::decode)
            val question = """{"type":$type,"request_id":"r1","timeout_ms":1,"seq":1,"questions":[]}"""
            assertRefused(ready(pending = "[$question]"), AgentFrame::decode)
        }
        // The first field that can name a control message has to.
        assertRefused("""{"type":0,"result":"stopped","id":1}""", ControlMessage::decode)
        assertRefused("""{"type":null,"result":"later","id":1}""", ControlMessage::decode)
        assertRefused("""{"result":5,"event":"addresses","addrs":[],"id":1}""", ControlMessage::decode)
        val link = ControlMessage.decode("""{"type":"ready","proto":1,"result":5}""")
        assertEquals(Known(ControlLink.Ready(1)), link)
    }

    private fun ready(seq: String = "1", running: String = "true", pending: String = "[]") =
        """{"type":"ready","proto":1,"session":"s1","seq":$seq,"oldest_seq":1,"running":$running,"pending":$pending}"""

    @Test
    fun `numbers stay exact and nothing is converted`() {
        for (number in listOf(0L, 1L shl 53, (1L shl 53) - 1, (1L shl 53) + 1)) {
            val frame = known(AgentFrame.decode(ready(seq = "$number")))
            assertEquals(number, assertIs<AgentFrame.Ready>(frame).seq)
            assertTrue("\"seq\":$number," in frame.encode(), frame.encode())
        }
        val others = listOf("\"1\"", "1.0", "1e3", "-1", "01", "+1", "0x1", "true", "null", "99999999999999999999")
        for (number in others) assertRefused(ready(seq = number), AgentFrame::decode)
        for (flag in listOf("\"true\"", "1", "null", "TRUE")) {
            assertRefused(ready(running = flag), AgentFrame::decode)
        }
    }

    @Test
    fun `text that is not a JSON object is an error`() {
        val wrong = listOf(
            "", "[]", "7", "null", "\"say\"", "{", "{}{}", "{type:\"confirming\"}", "{'type':'confirming'}",
            """{"type":"confirming",}""", """{"type":"confirming","later":word}""",
            """{"type":"confirming","later":[01]}""", """{"later":true}""", """{"type":7}""",
        )
        for (text in wrong) assertRefused(text, PairReply::decode)
    }

    @Test
    fun `deep nesting is an error and not a crash`() {
        fun nested(depth: Int) = """{"type":"confirming","later":${"[".repeat(depth)}${"]".repeat(depth)}}"""
        assertEquals(PairReply.Confirming, known(PairReply.decode(nested(200))))
        assertRefused(nested(300), PairReply::decode)
        assertRefused(nested(1_000_000), PairReply::decode)
    }

    @Test
    fun `unknown fields are ignored`() {
        assertEquals(
            Known(ControlRequest(4, ControlOp.StopSession("s1"))),
            ControlRequest.decode("""{"id":4,"op":"stop_session","session":"s1","later":{"a":[null]}}"""),
        )
        val reply = known(
            ClientFrame.decode(
                """{"type":"permission_reply","request_id":"r1","decision":"deny","id":"a1","by":"@mac"}""",
            ),
        )
        assertFalse("@mac" in reply.encode())
    }

    @Test
    fun `only an unknown op or result has a request id`() {
        assertEquals(4, assertIs<Unknown>(ControlRequest.decode("""{"id":4,"op":"later"}""")).requestId)
        assertEquals(5, assertIs<Unknown>(ControlMessage.decode("""{"id":5,"result":"later"}""")).requestId)
        assertNull(assertIs<Unknown>(ControlMessage.decode("""{"result":"later"}""")).requestId)
        for (text in listOf(
            """{"event":"later","id":5}""",
            """{"type":"later","id":5}""",
            """{"type":"later","result":"later","id":5}""",
        )) {
            assertNull(assertIs<Unknown>(ControlMessage.decode(text)).requestId, text)
        }
        assertNull(assertIs<Unknown>(ClientFrame.decode("""{"type":"later","op":"later","id":5}""")).requestId)
    }

    @Test
    fun `an unknown session message keeps its seq`() {
        assertEquals(44, assertIs<Unknown>(AgentFrame.decode("""{"type":"later","seq":44}""")).seq)
        assertNull(assertIs<Unknown>(AgentFrame.decode("""{"type":"later"}""")).seq)
        assertNull(assertIs<Unknown>(AgentFrame.decode("""{"type":"later","seq":"44"}""")).seq)
    }

    @Test
    fun `absent fields are left out and null is read as absent`() {
        val messages = listOf(
            ControlRequest(1, ControlOp.StartSession("shop-api")),
            ClientFrame.Hello(PROTO, "My Android"),
            AgentFrame.Frame(1, 1, author = null, msg = parseObject("{}")),
            AgentFrame.Error(ErrorCode.BUSY, ref = null, message = "Later."),
            AgentFrame.Ready(PROTO, "s1", 1, 1, running = true),
            QuestionOption("Red", "Like a rose"),
        )
        for (message in messages) assertFalse("null" in message.encode(), message.encode())
        assertFalse("pending" in messages[4].encode())

        val hello = """{"type":"hello","proto":1,"client":"My Android","from_seq":null}"""
        assertEquals(Known(ClientFrame.Hello(1, "My Android", null)), ClientFrame.decode(hello))
        // Jack's own content keeps its nulls.
        val frame = AgentFrame.decode("""{"type":"frame","seq":1,"ts":1,"msg":{"id":null}}""")
        val msg = assertIs<AgentFrame.Frame>(known(frame)).msg
        assertEquals(JsonNull, msg.jsonObject["id"])
    }

    @Test
    fun `any text survives`() {
        val say = ClientFrame.Say("p1", "\"quoted\" \\ \n\t\u0000 Работен 🚀 </script>")
        assertEquals(Known(say), ClientFrame.decode(say.encode()))
    }

    @Test
    fun `the pairing secret stays out of text and errors`() {
        val secret = Base64Url.encode(ByteArray(16) { 9 })
        val code = PairingCode.parse(
            "jackpilot://pair?v=1&f=${Base64Url.encode(ByteArray(32))}&s=$secret" +
                "&a=192.0.2.10&p=47600&q=47601&n=${Base64Url.encode("My Mac".toByteArray())}",
        )
        val request = PairRequest(code, "My Android")
        assertEquals(PairRequest(PROTO, secret, "My Android"), request)
        assertFalse(secret in request.toString())
        assertTrue("My Android" in request.toString())
        assertTrue(secret in request.encode())

        for (text in listOf("""{"secret":"$secret","proto":1}""", """{"secret":"$secret" oops""")) {
            val error = assertFailsWith<WireException> { PairRequest.decode(text) }
            assertFalse(secret in error.stackTraceToString())
        }
    }

    @Test
    fun `a session id is never escaped into a path`() {
        assertEquals("/session/s-0001", WirePath.session("s-0001"))
        assertEquals("/session/A_9", WirePath.session("A_9"))
        for (id in listOf("", "..", "a/b", "a%2Fb", "a?b", "a b", "é", "٤")) assertNull(WirePath.session(id), id)
    }
}

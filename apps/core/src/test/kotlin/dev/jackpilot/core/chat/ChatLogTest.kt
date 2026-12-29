package dev.jackpilot.core.chat

import dev.jackpilot.core.chat.ChatRow.Kind
import dev.jackpilot.core.chat.ChatRow.State
import dev.jackpilot.core.session.HistoryItem
import dev.jackpilot.core.wire.AgentFrame
import dev.jackpilot.core.wire.Incoming
import dev.jackpilot.core.wire.numberOrNull
import dev.jackpilot.core.wire.toJson
import java.io.File
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonObject

private class MemoryStore : TextStore {
    val texts = HashMap<String, String>()

    override fun put(key: String, text: String): Ref {
        texts[key] = text
        return Ref(key, text.length)
    }

    override fun read(ref: Ref, from: Int, count: Int): String =
        texts.getValue(ref.key).drop(from).take(count)
}

/** A session, one message after the other, with the numbers that the Mac gives them. */
private class Chat(myName: String? = "My Android") {
    val store = MemoryStore()
    val log = ChatLog(store, myName)
    var seq = 0L

    val rows get() = log.rows
    val inTurn get() = log.inTurn

    fun frame(msg: String, author: String? = null): List<ChatRow> = frame(json(msg), author)

    fun frame(msg: JsonObject, author: String? = null): List<ChatRow> {
        seq++
        val frame = AgentFrame.Frame(seq, 1_700_000_000_000 + seq, author, msg)
        return log.add(HistoryItem.Message(seq, frame))
    }

    fun started(resumed: Boolean = false) =
        frame("""{"type":"pilot_session_started","resumed":$resumed}""")

    fun stopped() = frame("""{"type":"pilot_session_stopped","requested":true}""")
    fun lost() = frame("""{"type":"pilot_turn_lost"}""")
    fun init() = frame("""{"type":"system","subtype":"init"}""")
    fun result() = frame("""{"type":"result","is_error":false,"result":"Done."}""")

    fun prompt(id: String, text: String = "Run the tests.", author: String? = "My Android") =
        frame("""{"type":"pilot_prompt","id":"$id","text":${JsonPrimitive(text)}}""", author)

    fun gap(missing: Long = 5): List<ChatRow> {
        val first = seq + 1
        seq += missing
        return log.add(HistoryItem.Gap(first, seq))
    }

    fun whole(text: String, rest: Ref?) = text + rest?.let { store.read(it, 0, it.length) }.orEmpty()
}

private fun json(text: String): JsonObject = Json.parseToJsonElement(text).jsonObject

private fun toolUse(id: String, name: String, input: String) =
    """{"type":"assistant","parent_tool_use_id":null,"message":{"content":[""" +
        """{"type":"tool_use","id":"$id","name":"$name","input":$input}]}}"""

private fun toolResult(id: String, isError: Boolean, output: String, cut: Long? = null) =
    """{"type":"tool_result","tool_use_id":"$id","is_error":$isError,""" +
        """"output":${JsonPrimitive(output)},"output_bytes":${cut ?: output.length},""" +
        """"output_truncated":${cut != null},"exit_code":null,"timed_out":null}"""

private fun ChatRow.kind() = assertIs<ChatRow.Note>(this).kind

private sealed interface Becomes {
    data class Row(val row: ChatRow) : Becomes
    data class Hidden(val why: String) : Becomes
}

class ChatLogTest {
    // The folder that the daemon's tests read, not a copy.
    private val folder = File("../../fixtures")

    private fun row(seq: Long, ts: Long?, kind: Kind) =
        Becomes.Row(ChatRow.Note("$seq.0", ts, kind))

    private val notHistory = Becomes.Hidden("about the connection, not a part of the history")

    private fun ts(seq: Long) = 1_700_000_000_000 + seq

    private fun closed(seq: Long, by: String, refused: Boolean) =
        row(seq, null, Kind.Asked(null, null, by, refused))

    private val samples: Map<String, Becomes> = mapOf(
        "agent_frame.accepted.json" to notHistory,
        "agent_frame.error.json" to notHistory,
        "agent_frame.error.cannot_interrupt.json" to notHistory,
        "agent_frame.error.no_ref.json" to notHistory,
        "agent_frame.error.not_pending.json" to notHistory,
        "agent_frame.ready.json" to notHistory,
        "agent_frame.ready.pending.json" to notHistory,
        "agent_frame.ready.unknown_pending.json" to notHistory,
        "agent_frame.unknown.json" to Becomes.Hidden("has no number, so it is not history"),
        "agent_frame.frame.json" to Becomes.Row(
            ChatRow.JackText("42.0", ts(42), "The login test passes now.", null),
        ),
        "agent_frame.permission_request.json" to row(41, ts(41), Kind.Asked(false, "Bash")),
        "agent_frame.permission_resolved.json" to closed(43, "My Android", false),
        "agent_frame.permission_resolved.by_mac.json" to closed(43, "@mac", false),
        "agent_frame.permission_resolved.by_daemon.json" to closed(43, "@daemon", true),
        "agent_frame.question_request.json" to
            row(42, null, Kind.Asked(true, "Which database should the tests use?")),
        "agent_frame.question_resolved.json" to closed(44, "My Android", false),
        "agent_frame.question_resolved.by_daemon.json" to closed(44, "@daemon", true),
        "pilot_message.prompt.json" to Becomes.Row(
            ChatRow.Prompt("43.0", ts(43), "Fix the login test.", null, "My Android", true),
        ),
        "pilot_message.session_started.json" to row(43, ts(43), Kind.Resumed),
        "pilot_message.session_started.no_approvals.json" to row(43, ts(43), Kind.Resumed),
        "pilot_message.approvals_lost.json" to row(43, ts(43), Kind.ApprovalsLost),
        "pilot_message.session_stopped.json" to row(43, ts(43), Kind.Stopped),
        "pilot_message.turn_lost.json" to Becomes.Row(
            // It comes alone here, without the 42 messages before it.
            ChatRow.TurnLost("43.0", ts(43), emptyList(), mayBeIncomplete = true),
        ),
        "pilot_message.turn_started.json" to Becomes.Hidden("what Jack does in it has rows"),
        "pilot_message.line_dropped.json" to
            row(43, ts(43), Kind.LineDropped("too_long", 20_000_000)),
        "pilot_message.line_dropped.no_was.json" to
            row(43, ts(43), Kind.LineDropped("not_utf8", 12)),
        "pilot_message.unknown.json" to row(43, ts(43), Kind.Unknown),
    )

    /** What `SessionClient` passes on as history. */
    private fun item(text: String): HistoryItem? =
        when (val incoming = AgentFrame.decode(text)) {
            is Incoming.Unknown -> incoming.seq?.let(HistoryItem::Unknown)
            is Incoming.Known -> when (val message = incoming.message) {
                is AgentFrame.Ready, is AgentFrame.Accepted, is AgentFrame.Error -> null
                else -> numberOrNull(message.toJson()["seq"])
                    ?.let { HistoryItem.Message(it, message) }
            }
        }

    @Test
    fun chat_every_sample_is_a_row_or_hidden_on_purpose() {
        val files = folder.list().orEmpty()
            .filter { it.startsWith("agent_frame.") || it.startsWith("pilot_message.") }
        assertEquals(files.toSet(), samples.keys)
        for ((file, becomes) in samples) {
            val log = ChatLog(MemoryStore(), "My Android")
            item(folder.resolve(file).readText())?.let(log::add)
            val expected = when (becomes) {
                is Becomes.Row -> listOf(becomes.row)
                is Becomes.Hidden -> emptyList()
            }
            assertEquals(expected, log.rows, file)
        }
    }

    @Test
    fun chat_a_lost_turn_names_every_prompt_that_waited() {
        fun lostIds(chat: Chat) =
            assertIs<ChatRow.TurnLost>(chat.lost().single()).prompts.map { it.id }

        val running = Chat()
        running.started()
        running.init()
        running.prompt("p-1")
        running.prompt("p-2")
        running.prompt("p-3", author = "My tablet")
        val row = assertIs<ChatRow.TurnLost>(running.lost().single())
        assertEquals(listOf("p-1", "p-2", "p-3"), row.prompts.map { it.id })
        assertEquals(listOf(true, true, false), row.prompts.map { it.isMine })
        assertEquals("My tablet", row.prompts.last().author)
        assertFalse(row.mayBeIncomplete)

        val none = Chat()
        none.started()
        none.init()
        none.prompt("p-1")
        none.result()
        assertEquals(emptyList(), lostIds(none))

        val resumed = Chat()
        resumed.started()
        resumed.init()
        resumed.prompt("p-1")
        resumed.lost()
        resumed.stopped()
        resumed.started(resumed = true)
        resumed.init()
        resumed.prompt("p-2")
        resumed.prompt("p-3")
        assertEquals(listOf("p-2", "p-3"), lostIds(resumed))

        // A `result` without an `init` is about work in the background: it answers no prompt.
        val background = Chat()
        background.started()
        background.init()
        background.prompt("p-1")
        background.prompt("p-2")
        background.result()
        background.result()
        background.prompt("p-3")
        assertEquals(listOf("p-2", "p-3"), lostIds(background))

        val long = "x".repeat(ROW_TEXT) + "the end"
        val large = Chat()
        large.started()
        large.prompt("p-1", long)
        val prompt = assertIs<ChatRow.TurnLost>(large.lost().single()).prompts.single()
        assertEquals(ROW_TEXT, prompt.text.length)
        assertEquals(long, large.whole(prompt.text, prompt.rest))

        val holed = Chat()
        holed.started()
        holed.gap()
        holed.prompt("p-1")
        assertTrue(assertIs<ChatRow.TurnLost>(holed.lost().single()).mayBeIncomplete)
    }

    @Test
    fun chat_tool_rows_end_well_or_badly() {
        val chat = Chat()
        val first = chat.frame(toolUse("t-1", "Read", """{"file_path":"tests/login.rs"}""")).single()
        chat.frame(toolUse("t-2", "Bash", """{"command":"cargo test\ncargo fmt"}"""))
        val read = assertIs<ChatRow.Tool>(first)
        assertEquals("Read" to "tests/login.rs", read.verb to read.detail)
        assertEquals(State.Running, read.state)
        assertEquals(Excerpt("file_path: tests/login.rs"), read.input)
        assertNull(read.output)

        val failed = chat.frame(toolResult("t-2", true, "not found")).single()
        val bash = assertIs<ChatRow.Tool>(failed)
        assertEquals(State.Failed, bash.state)
        assertEquals("cargo test…", bash.detail)
        assertEquals(Excerpt("command: cargo test\ncargo fmt"), bash.input)
        assertEquals(Excerpt("not found"), bash.output)

        val done = chat.frame(toolResult("t-1", false, "fn main() {}")).single()
        assertEquals(read.copy(state = State.Done, output = Excerpt("fn main() {}")), done)
        assertEquals(listOf(done, failed), chat.rows)

        // A second result, and one for a tool that is not here.
        assertEquals(Kind.Unknown, chat.frame(toolResult("t-1", true, "late")).single().kind())
        assertEquals(Kind.Unknown, chat.frame(toolResult("t-9", false, "lost")).single().kind())
        assertEquals(done, chat.rows.first())
    }

    @Test
    fun a_tool_is_named_by_one_safe_line() {
        fun tool(name: String, input: String) =
            assertIs<ChatRow.Tool>(Chat().frame(toolUse("t-1", name, input)).single())

        assertEquals("a.rs", tool("Write", """{"content":"x","file_path":"a.rs"}""").detail)
        assertEquals("a.rs", tool("Edit", """{"file_path":"a.rs"}""").detail)
        assertEquals("TODO", tool("Grep", """{"path":"src","pattern":"TODO"}""").detail)
        assertEquals("*.kt", tool("Glob", """{"pattern":"*.kt"}""").detail)
        assertEquals("Look", tool("Task", """{"prompt":"p","description":"Look"}""").detail)
        assertEquals("Look", tool("Agent", """{"description":"Look"}""").detail)
        val other = tool("Fetch", """{"n":1,"body":"${"b".repeat(201)}","url":"shop-api"}""")
        assertEquals("Fetch" to "shop-api", other.verb to other.detail)
        assertEquals("", tool("Read", """{"file_path":7}""").detail)

        val unseen = tool("Bash", """{"command":"a\u202eb\tc\u200b\udb40\udc41\r\nd"}""")
        assertEquals("a\\u{202e}b\\u{9}c\\u{200b}\\u{e0041}…", unseen.detail)
        assertEquals("x".repeat(200), tool("Bash", """{"command":"${"x".repeat(200)}"}""").detail)
        val cut = tool("Bash", """{"command":"${"x".repeat(201)}"}""").detail
        assertEquals("x".repeat(199) + "…", cut)
        // An escape and a pair of surrogates are never cut apart.
        val escape = tool("Bash", """{"command":"${"x".repeat(195)}\u202e"}""").detail
        assertEquals("x".repeat(195) + "…", escape)
        val pair = tool("Bash", """{"command":"${"x".repeat(198)}\ud83d\ude00"}""").detail
        assertEquals("x".repeat(198) + "\ud83d\ude00", pair)
        assertEquals("x\\u{202e}", tool("x\\u202e", "{}").verb)
    }

    @Test
    fun chat_a_jack_without_approvals_is_a_row() {
        fun started(more: String) =
            Chat().frame("""{"type":"pilot_session_started","resumed":false$more}""").map { it.kind() }

        assertEquals(listOf(Kind.Started, Kind.CannotAsk), started(""","approvals":false"""))
        assertEquals(listOf<Kind>(Kind.Started), started(""","approvals":true"""))
        // An older Mac doesn't say it, and then the app doesn't either.
        assertEquals(listOf<Kind>(Kind.Started), started(""))

        // After a resume it can be another Jack.
        val chat = Chat()
        chat.frame("""{"type":"pilot_session_started","resumed":false,"approvals":false}""")
        chat.stopped()
        chat.frame("""{"type":"pilot_session_started","resumed":true,"approvals":true}""")
        assertEquals(
            listOf(Kind.Started, Kind.CannotAsk, Kind.Stopped, Kind.Resumed),
            chat.rows.map { it.kind() },
        )
        assertEquals(chat.rows.size, chat.rows.map { it.key }.distinct().size)
    }

    @Test
    fun chat_lost_approvals_are_a_row() {
        val chat = Chat()
        chat.frame("""{"type":"pilot_session_started","resumed":false,"approvals":true}""")
        chat.prompt("p-1")
        chat.init()
        val row = chat.frame("""{"type":"pilot_approvals_lost"}""").single()
        assertEquals(Kind.ApprovalsLost, row.kind())
        // Jack goes on with its turn.
        assertTrue(chat.inTurn)
    }

    @Test
    fun chat_unknown_messages_are_quiet_rows() {
        val quiet = listOf(
            """{"type":"from_the_future","detail":"example"}""",
            """{"type":7}""",
            """{}""",
            """{"type":"system"}""",
            """{"type":"assistant"}""",
            """{"type":"assistant","message":{"content":"text"}}""",
            """{"type":"assistant","message":{"content":[{"type":"thinking"}]}}""",
            """{"type":"assistant","message":{"content":["text"]}}""",
        )
        for (msg in quiet) assertEquals(Kind.Unknown, Chat().frame(msg).single().kind(), msg)
        val chat = Chat()
        assertEquals(Kind.Unknown, chat.log.add(HistoryItem.Unknown(1)).single().kind())
        assertEquals(Kind.Unreadable, chat.log.add(HistoryItem.Unreadable(2)).single().kind())
        assertEquals(
            Kind.Unreadable,
            chat.run { seq = 2; frame("""{"type":"pilot_prompt"}""") }.single().kind(),
        )

        val hidden = listOf(
            """{"type":"system","subtype":"init"}""",
            """{"type":"system","subtype":"stop_gate"}""",
            """{"type":"user","message":{"content":"Run the tests."}}""",
            """{"type":"result","is_error":false,"result":"Done."}""",
            """{"type":"assistant","parent_tool_use_id":"t-1","message":{"content":[{"type":"text","text":"a"}]}}""",
            """{"type":"tool_result","parent_tool_use_id":"t-1","tool_use_id":"t-2"}""",
        )
        for (msg in hidden) assertEquals(emptyList(), Chat().frame(msg), msg)

        val error = Chat().frame("""{"type":"result","is_error":true,"result":"No model."}""")
        assertEquals(Kind.TurnFailed("No model.", null), error.single().kind())
    }

    @Test
    fun chat_an_interrupted_turn_is_no_error() {
        // As Jack ends a turn that somebody stopped.
        val stopped = """{"type":"result","subtype":"error","is_error":true,"result":"",""" +
            """"stop_reason":"interrupted"}"""
        val chat = Chat()
        chat.started()
        chat.prompt("p-1")
        chat.prompt("p-2")
        chat.init()
        assertEquals(Kind.Interrupted, chat.frame(stopped).single().kind())
        assertTrue(chat.rows.none { (it as? ChatRow.Note)?.kind is Kind.TurnFailed })
        // The turn is over, and the prompt behind it still gets its own.
        assertTrue(chat.inTurn)
        chat.init()
        chat.result()
        assertFalse(chat.inTurn)

        // Any other reason is still an error.
        val failed = chat.frame(stopped.replace("interrupted", "refusal"))
        assertEquals(Kind.TurnFailed("", null), failed.single().kind())
    }

    @Test
    fun `a result about work in the background ends no turn`() {
        val chat = Chat()
        chat.started()
        chat.prompt("p-1")
        chat.init()
        assertEquals(0, chat.log.turnsEnded)
        chat.result()
        assertEquals(1, chat.log.turnsEnded)
        chat.result()
        assertEquals(1, chat.log.turnsEnded)
        chat.prompt("p-2")
        chat.init()
        chat.lost()
        assertEquals(2, chat.log.turnsEnded)
    }

    @Test
    fun chat_jacks_own_turn_is_a_turn() {
        val began = """{"type":"pilot_turn_started"}"""
        val chat = Chat()
        chat.started()
        chat.prompt("p-1")
        chat.init()
        chat.result()
        assertFalse(chat.inTurn)
        assertEquals(emptyList(), chat.frame(began))
        assertTrue(chat.inTurn)
        assertEquals(1, chat.log.turnsEnded)
        chat.result()
        assertFalse(chat.inTurn)
        assertEquals(2, chat.log.turnsEnded)

        // A prompt that waits behind it is not answered by its result.
        chat.frame(began)
        chat.prompt("p-2")
        chat.result()
        assertTrue(chat.inTurn)
        chat.init()
        chat.result()
        assertFalse(chat.inTurn)
        assertEquals(4, chat.log.turnsEnded)

        // Nor is one lost with it that had its answer. A new Jack begins without a turn.
        chat.frame(began)
        val lost = assertIs<ChatRow.TurnLost>(chat.lost().single())
        assertEquals(emptyList(), lost.prompts)
        chat.stopped()
        assertFalse(chat.inTurn)
        chat.started(resumed = true)
        assertFalse(chat.inTurn)

        // The same where the Mac's word counts, because something is missing.
        chat.gap()
        chat.log.setInTurn(false)
        chat.frame(began)
        assertTrue(chat.inTurn)
        chat.result()
        assertFalse(chat.inTurn)
    }

    @Test
    fun `whether a turn can be interrupted is known only from the last start`() {
        val chat = Chat()
        fun starts(field: String) =
            chat.frame("""{"type":"pilot_session_started","resumed":true$field}""")
        val lost = """{"type":"pilot_approvals_lost"}"""
        assertNull(chat.log.canInterrupt)
        starts(""","approvals":true""")
        assertEquals(true, chat.log.canInterrupt)
        chat.frame(lost)
        assertEquals(false, chat.log.canInterrupt)
        starts(""","approvals":true""")
        assertEquals(true, chat.log.canInterrupt)
        starts("")
        assertNull(chat.log.canInterrupt)
        starts(""","approvals":false""")
        assertEquals(false, chat.log.canInterrupt)
        // What is missing may be another start, or the end of the line.
        starts(""","approvals":true""")
        chat.gap()
        assertNull(chat.log.canInterrupt)
        // A start that can't be read says nothing.
        starts(""","approvals":true""")
        starts(""","approvals":7""")
        assertNull(chat.log.canInterrupt)
    }

    @Test
    fun a_missing_or_wrong_field_is_never_an_exception() {
        val messages = listOf(
            """{"type":"system","subtype":"init","parent_tool_use_id":null}""",
            """{"type":"assistant","parent_tool_use_id":null,"message":{"content":[""" +
                """{"type":"text","text":"a"}]}}""",
            toolUse("t-1", "Read", """{"file_path":"a.rs"}"""),
            toolResult("t-0", false, "out", cut = 9000),
            """{"type":"result","is_error":true,"result":"No model."}""",
            """{"type":"pilot_prompt","id":"p-1","text":"a"}""",
            """{"type":"pilot_session_started","resumed":true}""",
            """{"type":"pilot_session_stopped","requested":true}""",
            """{"type":"pilot_line_dropped","why":"too_long","bytes":1,"was":"result"}""",
        )
        val others = listOf(null, JsonNull, JsonPrimitive(7), JsonPrimitive("x"), json("{}"))
        for (text in messages) {
            val msg = json(text)
            // Each field at the top, and each one inside the first part of the content.
            val part = (msg["message"] as? JsonObject)?.get("content")
                ?.let { it as JsonArray }?.first()?.jsonObject
            val variants = msg.keys.flatMap { key -> others.map { changed(msg, key, it) } } +
                part?.keys.orEmpty().flatMap { key ->
                    others.map { other ->
                        val content = JsonArray(
                            listOf(changed(part!!, key, other)),
                        )
                        changed(msg, "message", JsonObject(mapOf("content" to content)))
                    }
                }
            for (variant in variants) {
                val chat = Chat()
                chat.frame(toolUse("t-0", "Bash", "{}"))
                chat.frame(variant)
            }
        }

        // What says which tool ended, and how, must be right. The rest only adds a quiet row.
        val result = json(toolResult("t-1", false, "out", cut = 9000))
        for (key in listOf("tool_use_id", "is_error")) {
            val chat = Chat()
            chat.frame(toolUse("t-1", "Bash", "{}"))
            assertEquals(Kind.Unknown, chat.frame(changed(result, key, null)).single().kind(), key)
            assertEquals(State.Running, assertIs<ChatRow.Tool>(chat.rows.first()).state, key)
        }
        for (key in listOf("output", "output_truncated", "output_bytes")) {
            val chat = Chat()
            chat.frame(toolUse("t-1", "Bash", "{}"))
            val rows = chat.frame(changed(result, key, JsonPrimitive("x".takeIf { key != "output" })))
            assertEquals(State.Done, assertIs<ChatRow.Tool>(rows.first()).state, key)
            assertEquals(Kind.Unknown, rows.last().kind(), key)
        }
    }

    private fun changed(msg: JsonObject, key: String, value: JsonElement?) =
        JsonObject(if (value == null) msg - key else msg + (key to value))

    @Test
    fun chat_prompts_of_other_devices_have_their_name() {
        val chat = Chat()
        val mine = assertIs<ChatRow.Prompt>(chat.prompt("p-1").single())
        val other = assertIs<ChatRow.Prompt>(chat.prompt("p-2", author = "My tablet").single())
        assertEquals("My Android" to true, mine.author to mine.isMine)
        assertEquals("My tablet" to false, other.author to other.isMine)

        val unnamed = Chat(myName = null)
        for (author in listOf("My Android", null)) {
            val row = assertIs<ChatRow.Prompt>(unnamed.prompt("p-1", author = author).single())
            assertEquals(author to false, row.author to row.isMine)
        }
    }

    @Test
    fun chat_large_output_stays_out_of_the_row() {
        val chat = Chat()
        // The pair of surrogates lies across the limit.
        val output = "x".repeat(ROW_TEXT - 1) + "\ud83d\ude00" + "y".repeat(1 shl 20)
        chat.frame(toolUse("t-1", "Bash", """{"command":"${"c".repeat(5000)}"}"""))
        val row = chat.frame(toolResult("t-1", false, output, cut = 20_000_000)).single()
        val tool = assertIs<ChatRow.Tool>(row)
        val kept = assertNotNull(tool.output)
        assertEquals("x".repeat(ROW_TEXT - 1), kept.text)
        assertEquals(output, chat.whole(kept.text, kept.rest))
        assertEquals(20_000_000, tool.outputBytes)
        assertEquals(ROW_TEXT, tool.input.text.length)
        assertEquals("command: " + "c".repeat(5000), chat.whole(tool.input.text, tool.input.rest))

        val long = "z".repeat(ROW_TEXT + 1)
        val said = assertIs<ChatRow.JackText>(
            chat.frame("""{"type":"assistant","message":{"content":[{"type":"text","text":"$long"}]}}""")
                .single(),
        )
        assertEquals(ROW_TEXT to long, said.text.length to chat.whole(said.text, said.rest))
        val prompt = assertIs<ChatRow.Prompt>(chat.prompt("p-1", long).single())
        assertEquals(long, chat.whole(prompt.text, prompt.rest))
        val failed = chat.frame("""{"type":"result","is_error":true,"result":"$long"}""")
        val kind = assertIs<Kind.TurnFailed>(failed.single().kind())
        assertEquals(long, chat.whole(kind.text, kind.rest))
        assertEquals(5, chat.store.texts.size)
    }

    @Test
    fun chat_gaps_are_rows() {
        val chat = Chat()
        assertEquals(Kind.Gap(1, 5), chat.gap().single().kind())
        chat.prompt("p-1")
        assertEquals(Kind.Gap(7, 9), chat.gap(3).single().kind())

        val back = chat.log.add(HistoryItem.WentBack(lastSeen = 9, seq = 6)).single()
        assertEquals(Kind.WentBack(9), back.kind())
        // The numbers come once more, and the keys still differ.
        chat.seq = 6
        chat.prompt("p-2")
        chat.prompt("p-3")
        chat.seq = 8
        chat.prompt("p-4")
        assertEquals(7, chat.rows.size)
        assertEquals(chat.rows.size, chat.rows.map { it.key }.toSet().size)
    }

    @Test
    fun an_item_that_is_here_already_changes_nothing() {
        val chat = Chat()
        chat.started()
        chat.prompt("p-1")
        chat.seq = 0
        assertEquals(emptyList(), chat.started())
        assertEquals(emptyList(), chat.prompt("p-1"))
        assertEquals(2, chat.rows.size)
        chat.seq = 2
        val lost = assertIs<ChatRow.TurnLost>(chat.lost().single())
        assertEquals(listOf("p-1"), lost.prompts.map { it.id })
    }

    @Test
    fun a_request_is_one_row_that_closes() {
        val chat = Chat()
        val log = chat.log
        log.add(item(folder.resolve("agent_frame.permission_request.json").readText())!!)
        val changed = log.add(item(folder.resolve("agent_frame.permission_resolved.json").readText())!!)
        assertEquals(Kind.Asked(false, "Bash", "My Android"), changed.single().kind())
        assertEquals(changed, log.rows)
    }

    @Test
    fun chat_jack_does_not_work_after_a_stop_or_a_lost_turn() {
        for (end in listOf<Chat.() -> Unit>({ stopped() }, { lost() })) {
            val chat = Chat()
            chat.started()
            chat.init()
            assertFalse(chat.inTurn)
            chat.prompt("p-1")
            chat.prompt("p-2")
            assertTrue(chat.inTurn)
            chat.end()
            assertFalse(chat.inTurn)
            // Not before Jack runs again.
            chat.prompt("p-3")
            assertFalse(chat.inTurn)
            chat.started(resumed = true)
            assertFalse(chat.inTurn)
            chat.prompt("p-4")
            assertTrue(chat.inTurn)

            // A gap in the middle of a turn: the counts stay, the Mac knows better.
            for (word in listOf(null, true, false)) {
                val holed = Chat()
                holed.started()
                holed.init()
                holed.prompt("p-1")
                holed.gap()
                word?.let(holed.log::setInTurn)
                assertEquals(word ?: true, holed.inTurn)
                holed.end()
                assertFalse(holed.inTurn)
            }
        }

        val usual = Chat()
        usual.started()
        usual.init()
        usual.log.setInTurn(false)
        usual.prompt("p-1")
        assertTrue(usual.inTurn)
        usual.result()
        assertFalse(usual.inTurn)
        usual.prompt("p-2")
        usual.init()
        assertTrue(usual.inTurn)
        usual.result()
        assertFalse(usual.inTurn)

        // The history begins in the middle: only the Mac's word says that Jack works.
        val late = Chat()
        late.gap()
        late.log.setInTurn(true)
        assertTrue(late.inTurn)
        late.result()
        assertFalse(late.inTurn)
        late.init()
        assertTrue(late.inTurn)
        // A new start counts again.
        late.started()
        assertFalse(late.inTurn)

        // A dropped line can stand for the start or the end of a turn.
        val dropped = Chat()
        dropped.started()
        dropped.prompt("p-1")
        dropped.init()
        dropped.frame("""{"type":"pilot_line_dropped","why":"too_long","bytes":9,"was":"result"}""")
        assertFalse(dropped.inTurn)
        dropped.prompt("p-2")
        dropped.frame("""{"type":"pilot_line_dropped","why":"too_long","bytes":9,"was":"init"}""")
        dropped.result()
        assertFalse(dropped.inTurn)
    }

    @Test
    fun `a start is told from a resume, and a stop by itself from one that was asked for`() {
        val chat = Chat()
        assertEquals(Kind.Started, chat.started().single().kind())
        val ended = chat.frame("""{"type":"pilot_session_stopped","requested":false}""")
        assertEquals(Kind.StoppedByItself, ended.single().kind())
    }

    @Test
    fun `after a new start nothing is missing from a lost turn`() {
        val chat = Chat()
        chat.gap()
        chat.started()
        chat.prompt("p-1")
        assertFalse(assertIs<ChatRow.TurnLost>(chat.lost().single()).mayBeIncomplete)
    }

    @Test
    fun `a prompt that can't be read can be missing from a lost turn`() {
        val chat = Chat()
        chat.started()
        chat.frame("""{"type":"pilot_prompt","id":"p-1"}""")
        assertTrue(assertIs<ChatRow.TurnLost>(chat.lost().single()).mayBeIncomplete)
    }

    @Test
    fun `a late result of a tool from before a resume changes nothing`() {
        val chat = Chat()
        chat.started()
        chat.frame(toolUse("t-1", "Bash", """{"command":"ls"}"""))
        chat.started(resumed = true)
        chat.frame(toolResult("t-1", false, "late"))
        assertEquals(State.Running, chat.rows.filterIsInstance<ChatRow.Tool>().single().state)
    }

    @Test
    fun `a prompt that an ended turn covers already is not lost`() {
        val chat = Chat()
        chat.started()
        chat.init()
        chat.result()
        chat.prompt("p-1")
        assertEquals(emptyList(), assertIs<ChatRow.TurnLost>(chat.lost().single()).prompts)
    }
}

package dev.jackpilot.android.chat

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshots.Snapshot
import dev.jackpilot.android.R
import dev.jackpilot.android.approval.RequestNews
import dev.jackpilot.android.approval.seen
import dev.jackpilot.android.net.OnSay
import dev.jackpilot.android.service.Answer
import dev.jackpilot.android.ui.components.shown
import dev.jackpilot.core.chat.ChatLog
import dev.jackpilot.core.chat.ChatRow
import dev.jackpilot.core.chat.Excerpt
import dev.jackpilot.core.chat.ROW_TEXT
import dev.jackpilot.core.chat.Ref
import dev.jackpilot.core.chat.TextStore
import dev.jackpilot.core.session.HistoryItem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.OfflineReason
import dev.jackpilot.core.session.OpenRequests
import dev.jackpilot.core.session.Prompt
import dev.jackpilot.core.wire.AgentFrame
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.Decision
import dev.jackpilot.core.wire.Incoming
import dev.jackpilot.core.wire.PermissionRequest
import dev.jackpilot.core.wire.QuestionRequest
import dev.jackpilot.core.wire.ResolvedBy
import dev.jackpilot.core.wire.SessionInfo
import java.io.File
import java.nio.file.Files
import kotlin.test.Test
import kotlin.test.assertContains
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlinx.serialization.json.JsonObject

/** Stands in for [OpenSession]: says what a test sets, and notes what it is asked to do. */
private class StandIn : ChatSession {
    override var rows by mutableStateOf(emptyList<ChatRow>())
    override var inTurn by mutableStateOf(false)
    override var canInterrupt by mutableStateOf<Boolean?>(null)
    override var interrupt by mutableStateOf(Interrupt.None)
    override var link by mutableStateOf<LinkState>(LinkState.Live)
    override var isCaughtUp by mutableStateOf(true)
    override var waiting by mutableStateOf(emptyList<Prompt>())
    override var leftOver by mutableStateOf(emptyList<Prompt>())
    override var mayBeThere by mutableStateOf(emptySet<String>())
    override var sentAgain by mutableStateOf(emptySet<String>())
    override var problem by mutableStateOf<ChatProblem?>(null)
    override var needsResume by mutableStateOf(false)
    override var onProblem: ((ChatProblem) -> Unit)? = null
    override var onRequest: ((RequestNews) -> Unit)? = null

    val texts = HashMap<String, String>()
    val asked = mutableListOf<String>()
    val askedAgain = mutableListOf<ChatRow.LostPrompt>()
    var reads = 0
    private val answers = ArrayDeque<() -> Unit>()
    var takes = true

    override fun send(text: String): Boolean {
        if (takes) asked += "send ${text.length}"
        return takes
    }

    override fun sendLeftOver(id: String) {
        asked += "leftOver $id"
    }

    override fun withdraw(id: String) {
        asked += "withdraw $id"
    }

    override fun sendAgain(lost: ChatRow.LostPrompt) {
        askedAgain += lost
        sentAgain = sentAgain + lost.id
        waiting = waiting + Prompt("new-${askedAgain.size}", lost.text)
    }

    override fun sendNow() {
        asked += "sendNow"
    }

    override fun interrupt() {
        asked += "interrupt"
    }

    override fun read(ref: Ref, from: Int, count: Int, onRead: (String) -> Unit) {
        reads++
        val text = texts.getValue(ref.key)
        answers.addLast { onRead(text.substring(from, minOf(from + count, text.length))) }
    }

    override fun answer(request: PermissionRequest, decision: Decision) {
        asked += "$decision ${request.requestId}"
    }

    override fun answer(request: QuestionRequest, answers: Map<String, List<String>>) {
        asked += "answer ${request.requestId}"
    }

    override fun decline(request: QuestionRequest) {
        asked += "decline ${request.requestId}"
    }

    override fun close() {
        asked += "close"
    }

    fun answerReads() {
        while (answers.isNotEmpty()) answers.removeFirst()()
    }

    fun say(new: ChatProblem) {
        problem = new
        onProblem?.invoke(new)
    }
}

class ChatModelTest {
    private val requests = mutableListOf<Pair<ControlOp, (Answer) -> Unit>>()

    private fun model(session: StandIn) =
        ChatModel("s1") { op, onAnswer -> requests += op to onAnswer }.apply { attach(session) }

    /** As the screen sees a change, which Compose announces between two frames. */
    private fun ChatModel.seen(): List<ChatItem> {
        Snapshot.sendApplyNotifications()
        return items
    }

    private fun lost(id: String, text: String = id, isMine: Boolean = true, rest: Ref? = null) =
        ChatRow.LostPrompt(id, text, rest, if (isMine) "My Android" else "Laptop", isMine)

    private fun turnLost(vararg prompts: ChatRow.LostPrompt, key: String = "9.0") =
        ChatRow.TurnLost(key, 0, prompts.toList(), mayBeIncomplete = false)

    private fun note(key: String, kind: ChatRow.Kind) = ChatRow.Note(key, 0, kind)

    private fun jack(key: String, text: String = key) = ChatRow.JackText(key, 0, text, null)

    private fun tool(key: String, output: Excerpt? = null, input: Excerpt = Excerpt("in")) =
        ChatRow.Tool(
            key,
            0,
            "Read",
            "tests/login.rs",
            if (output == null) ChatRow.State.Running else ChatRow.State.Done,
            input,
            output,
        )

    @Test
    fun chat_lost_prompts_go_again_only_by_a_tap() {
        val first = lost("p1")
        val second = lost("p2")
        val other = lost("p3", isMine = false)
        val session = StandIn()
        session.rows = listOf(turnLost(first, second, other))
        val model = model(session)

        // The card itself, a rotation, which draws it anew, and a reconnect.
        repeat(2) {
            val card = model.seen().single() as ChatItem.Lost
            assertEquals(listOf("p1", "p2", "p3"), card.prompts.map { it.prompt.id })
            card.prompts.forEach { model.buttonFor(it.prompt) }
            model.itemsChanged()
        }
        session.link = LinkState.Connecting
        session.link = LinkState.Live
        model.seen()
        assertEquals(emptyList(), session.askedAgain)
        assertEquals(emptyList(), session.asked)

        assertEquals(LostButton.Send, model.buttonFor(first))
        assertEquals(LostButton.None, model.buttonFor(other))
        model.sendAgain(other)
        model.sendAgain(first)
        model.sendAgain(first)
        assertEquals(listOf(first), session.askedAgain)
        assertEquals(listOf("new-1"), session.waiting.map { it.id })
        assertEquals(LostButton.Sent, model.buttonFor(first))
        assertEquals(LostButton.Send, model.buttonFor(second))

        // A restart of the app: what was sent again is stored, and nothing goes by itself.
        val after = StandIn()
        after.rows = session.rows
        after.sentAgain = session.sentAgain
        val restarted = model(after)
        restarted.seen()
        assertEquals(LostButton.Sent, restarted.buttonFor(first))
        restarted.sendAgain(first)
        assertEquals(emptyList(), after.askedAgain)

        // One that is still on its way has no button of its own.
        after.leftOver = listOf(Prompt("p2", "p2"))
        assertEquals(LostButton.None, restarted.buttonFor(second))
        after.leftOver = emptyList()
        after.waiting = listOf(Prompt("p2", "p2"))
        assertEquals(LostButton.None, restarted.buttonFor(second))
    }

    @Test
    fun chat_a_long_lost_prompt_goes_again_word_for_word() {
        val whole = "Fix the login test.\n".repeat(1_000)
        assertEquals(20_000, whole.length)
        val session = StandIn()
        val log = ChatLog(
            object : TextStore {
                override fun put(key: String, text: String): Ref {
                    session.texts[key] = text
                    return Ref(key, text.length)
                }

                override fun read(ref: Ref, from: Int, count: Int) =
                    session.texts.getValue(ref.key).substring(from, from + count)
            },
            myName = "My Android",
        )
        val words = whole.replace("\n", "\\n")
        history(
            log,
            1,
            """{"type":"pilot_prompt","id":"p1","author":"My Android","text":"$words"}""",
        )
        history(log, 2, """{"type":"pilot_turn_lost"}""")
        session.rows = log.rows.toList()
        val model = model(session)

        val card = model.seen().last() as ChatItem.Lost
        assertTrue(card.prompts.single().preview.length <= PREVIEW + 1)
        model.sendAgain(card.prompts.single().prompt)

        val sent = session.askedAgain.single()
        val rest = sent.rest!!
        assertEquals(whole, sent.text + session.texts.getValue(rest.key))
    }

    private fun history(log: ChatLog, seq: Long, msg: String) {
        val frame = """{"type":"frame","seq":$seq,"ts":0,"author":"My Android","msg":$msg}"""
        val read = AgentFrame.decode(frame) as Incoming.Known
        log.add(HistoryItem.Message(seq, read.message))
    }

    @Test
    fun chat_the_text_for_a_lost_turn_says_part_may_be_done() {
        val strings = File("src/main/res/values/strings_chat.xml").readText()
        val text = Regex("""<string name="chat_turn_lost">(.*)</string>""")
            .find(strings)!!.groupValues[1]
        assertContains(text, "The answer won’t come.")
        assertContains(text, "Jack may already have done part of the work")
        assertContains(text, "before you send it again")
    }

    @Test
    fun chat_large_output_is_shown_in_pieces() {
        // Lines of many lengths, and pairs of surrogates that fall where a part ends.
        val line = "line 😀 of the output\n" + "x".repeat(9_001) + "😀".repeat(3_000) + "\n"
        val whole = line.repeat(16 * 1024 * 1024 / line.length + 1).substring(0, 16 * 1024 * 1024)
        val session = StandIn()
        val cut = 3_999
        session.texts["o"] = whole.substring(cut)
        val output = Excerpt(whole.substring(0, cut), Ref("o", whole.length - cut))
        session.rows = listOf(tool("1.0", output).copy(outputBytes = 40_000_000))
        val model = model(session)

        val row = model.seen().single() as ChatItem.Tool
        assertEquals(0, session.reads)
        assertNull(model.sheet)

        model.open(row.source)
        val sheet = model.sheet!!
        assertTrue(sheet.isLoading)
        session.answerReads()
        assertFalse(sheet.isLoading)

        val pieces = sheet.pieces.toList()
        val texts = pieces.filterIsInstance<SheetPiece.Text>().map { it.text }
        assertTrue(texts.all { it.length <= PIECE })
        assertEquals("in" + whole, texts.joinToString(""))
        assertContains(pieces, SheetPiece.Cut(40_000_000))
        assertContains(pieces, SheetPiece.Heading(R.string.chat_output))
    }

    @Test
    fun `a closed sheet reads no further`() {
        val session = StandIn()
        session.texts["o"] = "y".repeat(100_000)
        session.rows = listOf(tool("1.0", Excerpt("", Ref("o", 100_000))))
        val model = model(session)

        model.open((model.seen().single() as ChatItem.Tool).source)
        model.closeSheet()
        session.answerReads()

        assertEquals(1, session.reads)
    }

    /** As the screen does after a change, while the list rests. */
    private fun ChatModel.scrollsIfItFollows() {
        assertTrue(itemsChanged())
        reachedEnd()
    }

    private fun ChatModel.moveUp() {
        listAt(8, 0, atEnd = true, isMoving = true)
        listAt(2, 0, atEnd = false, isMoving = true)
        listAt(2, 0, atEnd = false, isMoving = false)
    }

    @Test
    fun chat_keeps_the_place_of_the_reader() {
        val session = StandIn()
        session.isCaughtUp = false
        val model = model(session)
        assertTrue(model.isLoading)
        model.reveal()
        assertFalse(model.isLoading)

        // At the end, new rows keep the reader there.
        session.rows = listOf(jack("1.0"), tool("2.0"))
        model.scrollsIfItFollows()
        session.rows += jack("3.0")
        model.scrollsIfItFollows()
        assertFalse(model.hasNew)

        // Further up, a row that gets longer is no news, and nothing moves.
        model.moveUp()
        assertFalse(model.follows)
        assertFalse(model.hasNew)
        session.rows = listOf(jack("1.0"), tool("2.0", Excerpt("out")), jack("3.0"))
        assertFalse(model.itemsChanged())
        assertFalse(model.hasNew)
        // Nor do rows above move anything.
        session.rows = listOf(jack("0.0")) + session.rows
        assertFalse(model.itemsChanged())
        assertFalse(model.hasNew)

        // New rows at the end don't move either, but there is a button.
        session.rows += jack("4.0")
        assertFalse(model.itemsChanged())
        assertTrue(model.hasNew)
        model.toEnd()
        assertFalse(model.hasNew)
        model.scrollsIfItFollows()

        // Back at the end by hand.
        model.moveUp()
        model.listAt(9, 0, atEnd = true, isMoving = true)
        model.listAt(9, 0, atEnd = true, isMoving = false)
        model.scrollsIfItFollows()

        // A row comes while a finger rests on the end of the list, which does not scroll then.
        model.listAt(5, 0, atEnd = true, isMoving = true)
        session.rows += jack("5.0")
        assertTrue(model.itemsChanged())
        model.listAt(5, 0, atEnd = false, isMoving = true)
        model.listAt(5, 0, atEnd = false, isMoving = false)
        // Still at the end for the model, so the list goes there now.
        model.scrollsIfItFollows()
        assertFalse(model.hasNew)

        // The same, but the reader moves up before letting go: there is the button.
        model.listAt(6, 0, atEnd = true, isMoving = true)
        session.rows += jack("6.0")
        assertTrue(model.itemsChanged())
        model.listAt(6, 0, atEnd = false, isMoving = true)
        model.listAt(4, 0, atEnd = false, isMoving = true)
        model.listAt(4, 0, atEnd = false, isMoving = false)
        assertFalse(model.itemsChanged())
        assertTrue(model.hasNew)

        // And the other way round: the reader is moving up when the row comes.
        model.toEnd()
        model.scrollsIfItFollows()
        model.moveUp()
        session.rows += jack("7.0")
        assertFalse(model.itemsChanged())
        assertTrue(model.hasNew)
        model.toEnd()

        // What the reader sends is shown to them.
        model.moveUp()
        model.write("go on")
        model.send()
        assertTrue(model.follows)

        // A chat that is opened anew starts at its end, hidden until the history is here.
        model.moveUp()
        val next = StandIn()
        next.isCaughtUp = false
        model.attach(next)
        assertTrue(model.follows)
        assertTrue(model.isLoading)
        next.isCaughtUp = true
        assertFalse(model.isLoading)
    }

    @Test
    fun chat_shows_that_jack_works() {
        val session = StandIn()
        session.rows = listOf(jack("1.0"))
        val model = model(session)
        assertFalse(ChatItem.Working in model.seen())

        session.inTurn = true
        session.waiting = listOf(Prompt("w", "next"))
        session.leftOver = listOf(Prompt("l", "older"))
        assertEquals(listOf("1.0", "working", "l.l", "w.w"), model.seen().map { it.key })

        session.inTurn = false
        assertFalse(ChatItem.Working in model.seen())
    }

    @Test
    fun chat_offers_a_resume_when_jack_does_not_run() {
        val session = StandIn()
        val model = model(session)
        assertFalse(model.showsResume)

        session.needsResume = true
        assertTrue(model.showsResume)
        assertEquals(0, requests.size)

        model.resume()
        model.resume()
        assertEquals(ControlOp.ResumeSession("s1"), requests.single().first)
        assertTrue(model.isResuming)

        requests[0].second(Answer.Result(ControlResult.Error("failed", "Jack did not start")))
        assertFalse(model.isResuming)
        assertEquals("Jack did not start", model.resumeProblem?.message)
        assertEquals(emptyList(), session.asked)

        model.resume()
        requests[1].second(Answer.NotSent)
        assertEquals(R.string.home_not_sent, model.resumeProblem?.why)

        model.resume()
        val resumed = SessionInfo("s1", "login-fix", "shop-api", 0, running = true, seq = 1)
        requests[2].second(Answer.Result(ControlResult.Resumed(resumed)))
        assertNull(model.resumeProblem)
        assertEquals(listOf("sendNow"), session.asked)
    }

    @Test
    fun chat_what_jack_asks_goes_to_the_sheet_until_the_chat_is_left() {
        val session = StandIn()
        session.rows = listOf(
            note("1.0", ChatRow.Kind.Started),
            note("1.1", ChatRow.Kind.CannotAsk),
            note("2.0", ChatRow.Kind.ApprovalsLost),
        )
        val model = model(session)
        assertEquals(
            listOf(R.string.chat_started, R.string.chat_cannot_ask, R.string.chat_approvals_lost),
            model.seen().map { (it as ChatItem.Note).text },
        )

        val request = PermissionRequest("r-1", "Bash", JsonObject(emptyMap()), "", 0, 3, 0)
        val open = RequestNews.Open(OpenRequests(listOf(request), answerable = true))
        checkNotNull(session.onRequest).invoke(open)
        assertEquals(request, model.approval.sheet?.request)
        // A new connection: nobody knows yet whether the request is still open.
        val next = StandIn()
        model.attach(next)
        assertNull(session.onRequest)
        assertFalse(model.approval.isAnswerable)
        checkNotNull(next.onRequest).invoke(open)
        assertTrue(model.approval.isAnswerable)

        model.close()
        assertNull(model.approval.sheet)
        assertNull(next.onRequest)
        assertEquals(listOf("close"), next.asked)
    }

    @Test
    fun chat_emoji_stay_whole_and_unseen_signs_do_not() {
        val warning = "\u26a0\ufe0f"
        val family = "👨\u200d👩\u200d👧"
        val whole = listOf(
            warning,
            family,
            "🇧🇬",
            "1\ufe0f\u20e3",
            "👍🏽",
            "👩🏽\u200d💻",
            "🏳\ufe0f\u200d🌈",
        )
        val unseen = mapOf(
            "a\u200db" to "a\\u{200d}b",
            "a\u200d😀" to "a\\u{200d}😀",
            "😀\u200d" to "😀\\u{200d}",
            "😀\u200d\u200d😀" to "😀\\u{200d}\\u{200d}😀",
            "1\u200d2" to "1\\u{200d}2",
            "⚠\ufe0f\ufe0f\ufe0f" to "⚠\\u{fe0f}\\u{fe0f}\\u{fe0f}",
            "x\ufe0f" to "x\\u{fe0f}",
            "\ufe0fx" to "\\u{fe0f}x",
            "$warning\u202e" to "$warning\\u{202e}",
            "\u200b😀" to "\\u{200b}😀",
        )
        val written = (whole + unseen.keys).joinToString(" | ")
        val expected = (whole + unseen.values).joinToString(" | ")

        val session = StandIn()
        session.rows = listOf(
            jack("1.0", written),
            ChatRow.Prompt("2.0", 0, written, null, "My Android", true),
            ChatRow.Prompt("3.0", 0, written, null, "Lap\u200dtop", false),
            turnLost(lost("p1", written)),
        )
        session.waiting = listOf(Prompt("w1", written))
        val items = model(session).seen()

        val said = items.filterIsInstance<ChatItem.Said>()
        assertEquals(List(3) { expected }, said.map { it.text })
        assertEquals("Lap\\u{200d}top", said.last().name)
        val card = items.filterIsInstance<ChatItem.Lost>().single()
        assertEquals(expected, card.prompts.single().preview)
        assertEquals(expected, items.filterIsInstance<ChatItem.Pending>().single().text)

        // Names stay strict: a device's name wherever it is shown, and the session's as the screen's title does.
        val name = "pc $warning"
        val strict = "pc \u26a0\\u{fe0f}"
        val theirs = ChatRow.LostPrompt("p2", "hi", null, name, false)
        session.rows = listOf(
            ChatRow.Prompt("5.0", 0, "hi", null, name, false),
            turnLost(theirs),
            note("6.0", ChatRow.Kind.Asked(isQuestion = false, subject = "ls", by = name)),
        )
        session.waiting = emptyList()
        val named = model(session).seen()
        assertEquals(strict, named.filterIsInstance<ChatItem.Said>().single().name)
        assertEquals(strict, named.filterIsInstance<ChatItem.Lost>().single().prompts.single().name)
        assertEquals(listOf("ls", strict), named.filterIsInstance<ChatItem.Note>().single().args)
        assertEquals(strict, shown(name))

        // The same, however the parts of a long text fall.
        for (cut in 0..written.length) {
            val pieces = StringBuilder()
            val cutter = Pieces(keepEmoji = true) { pieces.append(it) }
            cutter.add(written.substring(0, cut))
            cutter.add(written.substring(cut))
            cutter.end()
            assertEquals(expected, pieces.toString(), "cut at $cut")
        }

        // No piece ends inside an emoji.
        for (emoji in whole) {
            for (before in PIECE - emoji.length..PIECE) {
                val pieces = mutableListOf<String>()
                val cutter = Pieces(keepEmoji = true) { pieces += it }
                cutter.add("x".repeat(before) + emoji)
                cutter.end()
                assertEquals("x".repeat(before) + emoji, pieces.joinToString(""))
                assertTrue(pieces.any { emoji in it }, "$emoji after $before")
            }
        }

        // The sheet of a long text of Jack.
        val long = "x".repeat(ROW_TEXT) + written
        session.texts["j"] = long.substring(ROW_TEXT + 3)
        val rest = Ref("j", long.length - ROW_TEXT - 3)
        session.rows = listOf(ChatRow.JackText("4.0", 0, long.substring(0, ROW_TEXT + 3), rest))
        session.waiting = emptyList()
        val model = model(session)
        model.open((model.seen().single() as ChatItem.Said).more!!)
        session.answerReads()
        val shown = model.sheet!!.pieces.filterIsInstance<SheetPiece.Text>()
        assertEquals("x".repeat(ROW_TEXT) + expected, shown.joinToString("") { it.text })
    }

    @Test
    fun chat_everything_of_a_tool_shows_unseen_signs() {
        val folder = Files.createTempDirectory("texts").toFile()
        val log = ChatLog(FileTexts(folder))
        // As JSON writes them: a warning sign, a joined pair, and a selector at the end.
        val signs = """\u26a0\ufe0f \ud83d\udc68\u200d\ud83d\udc69 a\u200db\ufe0f"""
        val numbers = "⚠\\u{fe0f} 👨\\u{200d}👩 a\\u{200d}b\\u{fe0f}"
        fun said(seq: Long, id: String, name: String, field: String) {
            history(
                log,
                seq,
                """{"type":"assistant","message":{"content":[{"type":"tool_use","id":"$id",""" +
                    """"name":"$name","input":{"$field":"$signs"}}]}}""",
            )
            history(
                log,
                seq + 1,
                """{"type":"tool_result","tool_use_id":"$id","is_error":false,""" +
                    """"output":"$signs","output_truncated":false}""",
            )
        }
        said(1, "a", "Bash", "command")
        said(3, "b", "Read", "file_path")

        val session = StandIn()
        session.rows = log.rows.toList()
        val model = model(session)
        val tools = model.seen().filterIsInstance<ChatItem.Tool>()

        assertEquals(listOf(numbers, numbers), tools.map { it.detail })
        for ((tool, field) in tools.zip(listOf("command", "file_path"))) {
            model.open(tool.source)
            val sheet = model.sheet!!
            assertEquals(numbers, sheet.detail)
            val texts = sheet.pieces.filterIsInstance<SheetPiece.Text>().map { it.text }
            assertEquals(listOf("$field: $numbers", numbers), texts)
        }
        folder.deleteRecursively()
    }

    @Test
    fun chat_an_open_sheet_gets_the_output_when_its_tool_ends() {
        val session = StandIn()
        session.texts["i"] = "-rest of the input"
        session.rows = listOf(tool("1.0", input = Excerpt("in", Ref("i", 18))))
        val model = model(session)
        fun SheetPiece.word() = when (this) {
            is SheetPiece.Heading -> text
            is SheetPiece.Text -> text
            is SheetPiece.Note -> text
            is SheetPiece.Cut -> bytes
        }
        fun pieces() = model.sheet!!.pieces.map { it.word() }
        val input = listOf(R.string.chat_input, "in-rest of the input")

        model.open((model.seen().single() as ChatItem.Tool).source)
        session.answerReads()
        model.refreshSheet()
        assertEquals(input + R.string.chat_still_running, pieces())

        session.rows = listOf(tool("1.0", Excerpt("done"), Excerpt("in", Ref("i", 18))))
        model.seen()
        model.refreshSheet()
        assertEquals(input + listOf(R.string.chat_output, "done"), pieces())
        assertFalse(model.sheet!!.isLoading)

        // While the input is still being read.
        session.rows = listOf(tool("2.0", input = Excerpt("in", Ref("i", 18))))
        model.open((model.seen().single() as ChatItem.Tool).source)
        session.rows = listOf(tool("2.0", Excerpt("late"), Excerpt("in", Ref("i", 18))))
        model.seen()
        model.refreshSheet()
        session.answerReads()
        assertEquals(input + listOf(R.string.chat_output, "late"), pieces())

        // No result can come any more.
        session.rows = listOf(tool("3.0"))
        model.open((model.seen().single() as ChatItem.Tool).source)
        session.rows = listOf(tool("3.0"), note("4.0", ChatRow.Kind.Resumed))
        model.seen()
        model.refreshSheet()
        assertEquals(
            listOf(R.string.chat_input, "in", R.string.chat_without_result),
            pieces(),
        )
    }

    @Test
    fun chat_a_list_opens_at_its_end() {
        val session = StandIn()
        session.rows = listOf(jack("1.0"), jack("2.0"), jack("3.0"))
        val model = model(session)
        model.seen()
        assertEquals(2, model.startAt)

        model.listAt(item = 2, offset = 0, atEnd = true, isMoving = true)
        model.listAt(item = 0, offset = 0, atEnd = false, isMoving = true)
        assertEquals(0, model.startAt)
    }

    @Test
    fun `a tap on a notification leads to its message once the chat is here`() {
        val session = StandIn()
        session.isCaughtUp = false
        session.rows = listOf(jack("3.0"), jack("5.0"), jack("5.1"), jack("9.0"))
        val model = model(session)
        model.goTo(5)
        assertNull(model.takeGoal())
        assertEquals(5L, model.goal)
        session.isCaughtUp = true
        val at = checkNotNull(model.takeGoal())
        assertEquals("5.1", model.seen()[at].key)
        assertFalse(model.follows)
        // Only once: the reader goes on from there.
        assertNull(model.goal)
        assertNull(model.takeGoal())

        // A message without a row of its own, and one from before all that is here.
        model.goTo(7)
        assertEquals(at, model.takeGoal())
        model.goTo(1)
        assertEquals(0, model.takeGoal())
        // The last one is at the end, where the list follows what comes.
        model.goTo(9)
        assertNull(model.takeGoal())
        assertTrue(model.follows)
    }

    @Test
    fun `the chat that is left does not close the one that a tap has opened`() {
        val holder = ChatHolder()
        val old = holder.chat("s1")
        val new = holder.chat("s2")
        holder.leave(old)
        assertTrue(new === holder.chat("s2"))
        holder.leave(new)
        assertFalse(new === holder.chat("s2"))
    }

    @Test
    fun chat_nothing_is_said_to_go_later_while_the_chat_comes_in() {
        val session = StandIn()
        session.isCaughtUp = false
        session.link = LinkState.Connecting
        val model = model(session)
        assertFalse(model.saysGoesLater)

        model.reveal()
        assertTrue(model.saysGoesLater)
        session.link = LinkState.Live
        assertFalse(model.saysGoesLater)
    }

    @Test
    fun chat_an_old_resume_error_does_not_come_back() {
        val session = StandIn()
        val model = model(session)
        session.needsResume = true
        model.resume()
        requests[0].second(Answer.NotSent)

        model.forgetResumeProblem()
        assertEquals(R.string.home_not_sent, model.resumeProblem?.why)

        session.needsResume = false
        model.forgetResumeProblem()
        session.needsResume = true
        assertNull(model.resumeProblem)
    }

    @Test
    fun `a sheet says no output only for a tool that finished with none`() {
        val session = StandIn()
        val model = model(session)
        fun said(vararg rows: ChatRow): List<Int> {
            model.attach(session)
            session.rows = rows.toList()
            model.open(model.seen().filterIsInstance<ChatItem.Tool>().first().source)
            return model.sheet!!.pieces.filterIsInstance<SheetPiece.Note>().map { it.text }
        }

        assertEquals(listOf(R.string.chat_still_running), said(tool("1.0")))
        assertEquals(
            listOf(R.string.chat_without_result),
            said(tool("2.0"), note("3.0", ChatRow.Kind.Resumed)),
        )
        assertEquals(listOf(R.string.chat_no_output), said(tool("4.0", Excerpt(""))))
        assertEquals(emptyList(), said(tool("5.0", Excerpt("ok"))))
    }

    @Test
    fun `two refused prompts both stay, with the real session`() {
        ChatRig().use { rig ->
            rig.history.started()
            rig.history.onSay = OnSay.Refuse
            val phone = rig.Phone()
            val chat = phone.chat()
            val model = phone.onMain { ChatModel("s1") { _, _ -> }.apply { attach(chat) } }

            phone.onMain {
                model.write("first")
                model.send()
                model.write("second")
                model.send()
            }

            phone.until("both are back") { model.returned.size == 2 }
            val texts = phone.onMain { model.returned.map { it.text } }
            assertEquals(listOf<String?>("first", "second"), texts)
        }
    }

    @Test
    fun `a tool from before a resume is not shown as running, and one after it is`() {
        val session = StandIn()
        session.rows = listOf(tool("1.0"), jack("2.0"))
        val model = model(session)
        fun states() = model.seen().filterIsInstance<ChatItem.Tool>().map { it.state }
        assertEquals(listOf(ToolState.Running), states())

        val ends = listOf(
            ChatRow.Kind.Resumed,
            ChatRow.Kind.Started,
            ChatRow.Kind.Stopped,
            ChatRow.Kind.StoppedByItself,
        )
        for (end in ends) {
            session.rows = listOf(tool("1.0"), jack("2.0"), note("3.0", end), tool("4.0"))
            assertEquals(listOf(ToolState.NoResult, ToolState.Running), states(), "$end")
            model.attach(session)
        }
        session.rows = listOf(tool("1.0"), turnLost(key = "2.0"))
        assertEquals(listOf(ToolState.NoResult), states())
    }

    @Test
    fun `a sign that turns the text around is shown as its number`() {
        val session = StandIn()
        val prompt = ChatRow.Prompt("1.0", 0, "hi", null, "lap\u202Etop", isMine = false)
        session.rows = listOf(prompt, jack("2.0", "one\u202Etwo\r\nthree"))
        val model = model(session)

        val (theirs, answer) = model.seen().filterIsInstance<ChatItem.Said>()

        assertEquals("lap\\u{202e}top", theirs.name)
        assertEquals("one\\u{202e}two\nthree", answer.text)
    }

    @Test
    fun `what was not taken stays until it has been seen`() {
        val session = StandIn()
        val model = model(session)
        model.write("first")
        model.send()
        model.write("second")
        model.send()
        assertEquals("", model.field)

        session.say(ChatProblem.Refused(Prompt("1", "first"), "too busy"))
        session.say(ChatProblem.Refused(Prompt("2", "second"), "still busy"))

        assertEquals("first", model.field)
        assertEquals(listOf("first", "second"), model.returned.map { it.text })
        assertEquals(listOf(true, false), model.returned.map { it.isInField })
        model.putBack(model.returned[1])
        assertEquals("first", model.field)
        model.write("")
        model.putBack(model.returned[1])
        assertEquals("second", model.field)
        model.seen(model.returned[0])
        assertEquals(listOf("second"), model.returned.map { it.text })
    }

    @Test
    fun `a prompt that could not be saved comes back to the field`() {
        val session = StandIn()
        val model = model(session)
        model.write("keep me")
        model.send()

        session.say(ChatProblem.NotSaved("keep me"))

        assertEquals("keep me", model.field)
        assertEquals(R.string.chat_not_saved, model.returned.single().why)

        // One from an earlier opening is still on the list.
        model.write("")
        session.leftOver = listOf(Prompt("l", "older"))
        session.say(ChatProblem.NotSaved("older"))
        assertEquals("", model.field)
    }

    @Test
    fun `a text that can't be sent stays in the field`() {
        val session = StandIn()
        val model = model(session)

        model.write("z".repeat(LONGEST_PROMPT + 1))
        model.send()
        assertEquals(R.string.chat_too_long, model.fieldProblem)
        assertEquals(LONGEST_PROMPT + 1, model.field.length)

        session.takes = false
        model.write("hello")
        model.send()
        assertEquals(R.string.chat_not_sent, model.fieldProblem)
        assertEquals("hello", model.field)
        assertEquals(emptyList(), session.asked)
    }

    @Test
    fun `each problem has its words`() {
        val session = StandIn()
        val model = model(session)
        val words = mapOf(
            ChatProblem.NotWithdrawn("p") to R.string.chat_not_withdrawn,
            ChatProblem.MayStillRun("p") to R.string.chat_may_still_run,
            ChatProblem.NotSentAgain("p") to R.string.chat_not_sent_again,
        )
        for ((problem, word) in words) {
            session.say(problem)
            assertEquals(word, model.notice)
            model.closeNotice()
            assertNull(model.notice)
        }
        assertFalse(model.isRemoved)
        session.say(ChatProblem.NoSuchSession)
        assertTrue(model.isRemoved)
    }

    @Test
    fun `a chat whose connection was made anew is asked for again`() {
        val model = ChatModel("s1") { _, _ -> }
        assertTrue(model.needsSession(LinkState.Connecting))
        val session = StandIn()
        model.attach(session)
        assertFalse(model.needsSession(LinkState.Live))

        session.link = LinkState.Offline(OfflineReason.Off)
        assertTrue(model.needsSession(LinkState.Connecting))
        assertFalse(model.needsSession(LinkState.Offline(OfflineReason.Off)))
    }

    @Test
    fun chat_a_request_that_nobody_could_answer_was_denied_by_nobody() {
        fun closed(key: String, isQuestion: Boolean?, subject: String?, by: String) =
            note(key, ChatRow.Kind.Asked(isQuestion, subject, by, refused = true))
        val session = StandIn()
        session.rows = listOf(
            closed("1.0", false, "Bash", ResolvedBy.DAEMON),
            closed("2.0", true, "Which color?", ResolvedBy.DAEMON),
            closed("3.0", null, null, ResolvedBy.DAEMON),
            closed("4.0", false, "Bash", "Phone 1"),
        )
        val notes = model(session).seen().filterIsInstance<ChatItem.Note>()
        assertEquals(
            listOf(
                R.string.chat_nobody_answered to listOf<Any>("Bash"),
                R.string.chat_nobody_answered to listOf<Any>("Which color?"),
                R.string.chat_request_nobody to emptyList(),
                R.string.chat_tool_denied to listOf<Any>("Bash", "Phone 1"),
            ),
            notes.map { it.text to it.args },
        )
    }

    @Test
    fun chat_an_answer_at_the_mac_names_the_mac() {
        fun closed(key: String, isQuestion: Boolean?, subject: String?, refused: Boolean) =
            note(key, ChatRow.Kind.Asked(isQuestion, subject, ResolvedBy.MAC, refused))
        val session = StandIn()
        session.rows = listOf(
            closed("1.0", false, "Bash", refused = false),
            closed("2.0", false, "Bash", refused = true),
            closed("3.0", true, "Which color?", refused = false),
            closed("4.0", true, "Which color?", refused = true),
            closed("5.0", null, null, refused = false),
            closed("6.0", null, null, refused = true),
        )
        val notes = model(session).seen().filterIsInstance<ChatItem.Note>()
        assertEquals(
            listOf(
                R.string.chat_tool_allowed_at_mac to listOf<Any>("Bash"),
                R.string.chat_tool_denied_at_mac to listOf<Any>("Bash"),
                R.string.chat_question_answered_at_mac to listOf<Any>("Which color?"),
                R.string.chat_question_declined_at_mac to listOf<Any>("Which color?"),
                R.string.chat_request_answered_at_mac to emptyList(),
                R.string.chat_request_denied_at_mac to emptyList(),
            ),
            notes.map { it.text to it.args },
        )

        // The words of the approval sheet.
        fun texts(file: String) = Regex("name=\"(\\w+)\">([^<]+)<")
            .findAll(File("src/main/res/values/$file").readText())
            .associate { it.groupValues[1] to it.groupValues[2] }
        val words = "at your Mac"
        assertContains(texts("strings_approval.xml").getValue("approval_answered_at_mac"), words)
        val ours = texts("strings_chat.xml").filterKeys { it.endsWith("_at_mac") }
        assertEquals(6, ours.size)
        for ((name, text) in ours) assertTrue(text.endsWith(words), name)
    }

    @Test
    fun chat_a_notice_with_right_to_left_letters_keeps_its_order() {
        for (tool in listOf("\u05d0\u05d1 12 34", "\u0627\u0628\u062c (x)", "\u0590 12 34")) {
            val sentence = "\u201c$tool\u201d was answered at your Mac."
            assertNotEquals(sentence, seen(sentence), "this sample turns nothing")
            val words = cardWords(sentence)
            assertEquals(sentence, seen(words.drawn))
            // What is read aloud has no sign of ours, and the note says how it is shown.
            assertEquals(sentence, words.spoken)
            assertTrue(words.explainsOrder)
        }
        val plain = "\u201cBash\u201d was answered at your Mac."
        assertEquals(CardWords(plain, plain, explainsOrder = false), cardWords(plain))
    }
}

package dev.jackpilot.android.approval

import dev.jackpilot.android.R
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue
import kotlinx.serialization.json.JsonPrimitive

/** What the sheet writes of a request. */
class RequestTextTest {
    /** The texts between our own headings, put together again as Jack sent them. */
    private fun read(pieces: List<RequestPiece>): List<Pair<String, String>> {
        val fields = mutableListOf<Pair<String, String>>()
        val name = StringBuilder()
        for (piece in pieces) when (piece) {
            is RequestPiece.Heading -> fields += "#${piece.text}" to ""
            is RequestPiece.Name -> name.append(piece.name.spoken)
            is RequestPiece.Exact -> {
                if (name.isNotEmpty()) fields += name.toString() to ""
                name.clear()
                val (key, before) = fields.removeAt(fields.lastIndex)
                fields += key to before + piece.text.spoken
            }
            // An empty field has one of these in place of its text.
            is RequestPiece.Note -> {
                if (name.isNotEmpty()) fields += name.toString() to ""
                name.clear()
            }
            RequestPiece.End -> Unit
        }
        return fields
    }

    /** The fields as the Mac sends them: sorted by name. */
    @Test
    fun approval_an_edit_shows_the_old_text_before_the_new() {
        val edit = """{"file_path":"src/cart.rs","new_string":"b","old_string":"a","replace_all":false}"""
        assertEquals(
            listOf("file_path", "old_string", "new_string", "replace_all"),
            read(piecesOf(permission("r-1", edit, tool = "Edit"))).map { it.first }
                .filter { !it.startsWith("#") },
        )
    }

    @Test
    fun approval_every_field_is_shown_whole() {
        // Without line breaks, which end a piece here and there.
        val long = (1..40_000).joinToString(" ") { "word$it" }
        val request = permission(
            "r-1",
            """{"timeout":600,"**bold**":"_as it is_","command":${JsonPrimitive(long)},""" +
                """"from_the_future":{"a":[1,null,"x"]},"run_in_background":true}""",
        )
        val pieces = piecesOf(request)
        assertEquals(
            listOf(
                "#${R.string.approval_tool}" to "Bash",
                // The command first, and the others as they came.
                "command" to long,
                "timeout" to "600",
                "**bold**" to "_as it is_",
                "from_the_future" to """{"a":[1,null,"x"]}""",
                "run_in_background" to "true",
                "#${R.string.approval_reason}" to "Bash commands need approval.",
            ),
            read(pieces),
        )
        assertEquals(RequestPiece.End, pieces.last())
        assertEquals(1, pieces.count { it == RequestPiece.End })

        // In pieces that a phone can lay out one by one.
        val lines = (1..200).joinToString("\n") { "echo line $it" }
        val script = piecesOf(permission("r-2", """{"command":${JsonPrimitive(lines)}}"""))
        val texts = script.filterIsInstance<RequestPiece.Exact>().map { it.text }
        val drawn = texts.joinToString("\n") { it.text }
        for (line in 1..200) assertTrue("echo line $line" in drawn.replace("↵", "").lines(), "$line")
        for (text in texts + pieces.filterIsInstance<RequestPiece.Exact>().map { it.text }) {
            assertTrue(text.text.length < 1_100 && text.text.lines().size <= 20)
        }

        // Whatever the input is, it is there.
        assertEquals("[1,2]", read(piecesOf(permission("r-3", "[1,2]")))[1].second)
        assertTrue(RequestPiece.Note(R.string.approval_no_input) in piecesOf(permission("r-4", "{}")))
        val empty = piecesOf(permission("r-5", """{"content":"","":"x"}"""))
        assertTrue(RequestPiece.Note(R.string.approval_empty) in empty)
        assertEquals("x", read(empty).single { it.first == "\"\"" }.second)

        // The question is ours, and fixed.
        assertEquals(R.string.approval_run, questionFor("Bash"))
        for (tool in listOf("Write", "Edit")) {
            assertEquals(R.string.approval_change, questionFor(tool))
        }
        for (tool in listOf("WebFetch", "bash", "Run this")) {
            assertEquals(R.string.approval_allow, questionFor(tool))
        }
    }

    /** The parts of the drawn text that are signs of ours. */
    private fun signs(text: String) = marked(text).flatMap { piece ->
        piece.marks.map { piece.text.substring(it.first, it.last + 1) }
    }

    private fun drawn(text: String) = marked(text).joinToString("|") { it.text }

    @Test
    fun approval_unseen_characters_are_visible() {
        // The same six characters: ours is marked, and the typed one isn't.
        val typed = marked("rm \\u{202e}").single()
        val made = marked("rm \u202e").single()
        assertEquals(typed.text, made.text)
        assertTrue(typed.marks.isEmpty())
        assertEquals(listOf(3..10), made.marks)
        assertEquals(listOf("\\u{202e}"), signs("rm \u202e"))

        val unseen = listOf(
            "\u0000", "\u001b", "\r", "\u007f", "\u0085", "\u00ad", "\u200b", "\u200d", "\u2028",
            "\u2066", "\ufe0f", "\ufeff", "\udb40\udc41",
            // Half a pair, and what looks like a space.
            "\ud83d", "\u00a0", "\u2003", "\u3000", "\u2800",
        )
        for (sign in unseen) {
            val code = "\\u{${sign.codePointAt(0).toString(16)}}"
            assertEquals("a${code}b", drawn("a${sign}b"))
            assertEquals(listOf(code), signs("a${sign}b"))
        }
        assertEquals("ls \ud83d\ude00", drawn("ls \ud83d\ude00"))

        // Line breaks stay, each with a sign, so many of them in a row are no end.
        assertEquals("a↵\nb", drawn("a\nb"))
        assertEquals("a↵\n↵\n↵", drawn("a\n\n\n"))
        val hidden = marked("ls" + "\n".repeat(300) + "rm -rf build")
        assertEquals(300, hidden.sumOf { piece -> piece.text.count { it == '↵' } })
        assertTrue(hidden.all { it.text.lines().none(String::isEmpty) }, "an empty line is drawn")
        assertEquals("rm -rf build", hidden.last().text.lines().last())

        // Tabs and spaces that nobody would notice.
        assertEquals("a⇥b", drawn("a\tb"))
        assertEquals("a b", drawn("a b"))
        assertEquals("a···b", drawn("a   b"))
        assertEquals("a·↵\nb··", drawn("a \nb  "))
        assertEquals("if x:↵\n    y", drawn("if x:\n    y"))
        assertEquals("·".repeat(41) + "y", drawn(" ".repeat(41) + "y"))
        assertEquals(listOf("···"), signs("a   b"))
        assertTrue(signs("a·b⇥c↵").isEmpty(), "typed signs look like ours")
        // A screen reader gets the text itself.
        assertEquals("a \tb\nc", marked("a \tb\nc").single().spoken)

        // Anywhere in a request, and then the sheet says what the signs are.
        fun explains(input: String, tool: String = "Bash", reason: String = "") =
            RequestPiece.Note(R.string.approval_marks) in
                piecesOf(permission("r", input, tool, reason))
        assertFalse(explains("""{"command":"ls"}"""))
        assertTrue(explains("""{"command":"l\u200bs"}"""))
        assertTrue(explains("""{"comm\u200band":"ls"}"""))
        assertTrue(explains("{}", tool = "B\u200bash"))
        assertTrue(explains("{}", reason = "a\u202eb"))
        val asked = OpenRequest(questions("q", question("a", false, "Y\u200bes")))
        assertTrue(asked.explainsMarks)
        assertEquals(listOf("Y\u200bes"), asked.choices.single().apply { tap(0) }.answer)
    }
}

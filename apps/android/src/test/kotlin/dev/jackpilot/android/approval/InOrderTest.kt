package dev.jackpilot.android.approval

import dev.jackpilot.android.R
import java.text.Bidi
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotEquals
import kotlin.test.assertTrue
import kotlinx.serialization.json.JsonPrimitive

/**
 * What the eye meets from left to right on a line that begins at the left, by the rules of
 * Unicode that Android follows too. The override itself has no width.
 */
internal fun seen(line: String): String {
    if (line.isEmpty()) return line
    val bidi = Bidi(line, Bidi.DIRECTION_LEFT_TO_RIGHT)
    val levels = ByteArray(line.length) { bidi.getLevelAt(it).toByte() }
    // On an odd level a bracket is drawn as its mirror image.
    val signs = Array<Any>(line.length) { if (levels[it] % 2 == 0) line[it] else "<${line[it]}>" }
    Bidi.reorderVisually(levels, 0, signs, 0, signs.size)
    return signs.joinToString("").replace("\u202d", "")
}

/** Letters that are written from right to left, in what a person says yes to. */
class InOrderTest {
    /** Hebrew, Arabic, Arabic digits with a sign between them, and letters outside the first plane. */
    private val turning = listOf(
        "rm \u05d0\u05d1\u05d2 \u05d3\u05d4 /tmp",
        "\u05d0\u05d1 && rm -rf build",
        "cp \u0627\u0628\u062c.txt (\u062f\u0647) 12 34",
        "kill \u0663-\u0665",
        "cat \ud83a\udd00\ud83a\udd01 x",
    )

    private fun seenLines(text: String) = text.split("\n").joinToString("\n", transform = ::seen)

    private fun texts(pieces: List<RequestPiece>) = pieces.mapNotNull {
        when (it) {
            is RequestPiece.Exact -> it.text
            is RequestPiece.Name -> it.name
            else -> null
        }
    }

    @Test
    fun approval_right_to_left_letters_keep_their_order() {
        for (text in turning) {
            assertNotEquals(text, seen(text), "this sample turns nothing")
            assertEquals(text, seen(inOrder(text)))
            // Wherever a narrow screen breaks the line: what follows is on the same level.
            val whole = inOrder(text)
            val bidi = Bidi(whole, Bidi.DIRECTION_LEFT_TO_RIGHT)
            assertEquals(1, (1 until whole.length).map(bidi::getLevelAt).distinct().size, text)
        }

        // Each field of a request, on each of its lines, and the tool and the reason.
        val command = turning.joinToString("\n")
        val request = permission(
            "r-1",
            """{"command":${JsonPrimitive(command)},"\u05d0-1 b":{"\u05d1":[1,2]}}""",
            tool = turning[0],
            reason = turning[1],
        )
        val texts = texts(piecesOf(request))
        for (text in texts) assertEquals(text.text, seenLines(inOrder(text).text))
        // The tool, two names with their values, and the reason.
        assertEquals(6, texts.size)

        // What is compared and read out has no sign of ours that nobody sees.
        assertTrue(texts.none { "\u202d" in it.text || "\u202d" in it.spoken })
        assertEquals(command, texts.single { "kill" in it.text }.spoken)

        // The colour stays on the signs that it was on, also on the lines below.
        val marked = marked("a\t\u05d0\n\u05d1\u202e  c\n\u05d2 ").single()
        val ordered = inOrder(marked)
        assertEquals(
            marked.marks.map { marked.text.substring(it.first, it.last + 1) },
            ordered.marks.map { ordered.text.substring(it.first, it.last + 1) },
        )
        assertEquals(listOf("⇥", "↵", "\\u{202e}··", "↵", "·"), marked.marks.map {
            marked.text.substring(it.first, it.last + 1)
        })
        // What was typed to end the override is written as its number, so it ends nothing.
        val ending = marked("\u202c\u2069\u05d0\u05d1 1").single()
        assertEquals(ending.text, seen(inOrder(ending).text))

        // Nothing is added where nothing can turn.
        val plain = marked("ls -l\tcaf\u00e9\n").single()
        assertEquals(InOrder(plain.text, plain.marks), inOrder(plain))

        // Android's own question has no layout of ours, and the yes is still for what was asked.
        val rig = ApprovalRig()
        val asked = permission("r-2", """{"command":"rm \u05d0\u05d1 1"}""", tool = "\u05d2x")
        rig.line.open(asked)
        val question = rig.askForYes()
        assertEquals("rm \\u{5d0}\\u{5d1} 1", question.question.start)
        assertEquals("\\u{5d2}x", question.question.tool)
        question.step(YesStep.Succeeded)
        assertEquals(asked, rig.line.decisions.single().first)

        // An answer goes out as it came.
        val choice = Choice(question("a", false, turning[0])).apply { tap(0) }
        assertEquals(listOf(turning[0]), choice.answer)
    }

    @Test
    fun approval_an_unknown_right_to_left_character_keeps_its_place() {
        // No character yet, but its place is among those of Hebrew, so a line can turn at it.
        val unknown = 0x590
        assertEquals(Character.DIRECTIONALITY_UNDEFINED, Character.getDirectionality(unknown))
        val text = "kill \u0590 12 34"
        assertNotEquals(text, seen(text), "this sample turns nothing")
        assertEquals(text, seen(inOrder(text)))
        val marked = marked(text).single()
        assertEquals(text, seen(inOrder(marked).text))
        assertEquals("kill \\u{590} 12 34", inNumbers(text))
        val pieces = piecesOf(permission("r", """{"command":"$text"}"""))
        assertEquals(1, pieces.count { it == RequestPiece.Note(R.string.approval_order) })
    }

    @Test
    fun approval_the_note_on_the_order_only_where_it_is_needed() {
        val note = RequestPiece.Note(R.string.approval_order)
        fun notes(input: String, tool: String = "Bash", reason: String = "") =
            piecesOf(permission("r", input, tool, reason)).count { it == note }

        // Accents, other scripts, emoji, and signs that are written as their numbers turn nothing.
        for (text in listOf("ls", "caf\u00e9", "\u0436 \u4e2d\u6587 \ud83d\ude00", "a\u202eb\u200fc")) {
            assertFalse(text.replace("\u202e", "").replace("\u200f", "").canTurn, text)
            val input = """{"$text":"$text"}"""
            assertEquals(0, notes(input, tool = text, reason = text), text)
            assertFalse(Choice(question("a", true, text)).explainsOrder, text)
        }

        // Directly above the text that it is about, and once for all pieces of it.
        for (text in turning) {
            assertEquals(1, notes("""{"command":"$text","timeout":600}"""), text)
            assertTrue(Choice(question("a", true, "Yes", text)).explainsOrder, text)
        }
        val long = "echo \u05d0\n".repeat(200)
        val pieces = piecesOf(permission("r", """{"a":"b","command":${JsonPrimitive(long)}}"""))
        assertEquals(1, pieces.count { it == note })
        val at = pieces.indexOf(note)
        assertEquals("command", (pieces[at - 1] as RequestPiece.Name).name.text)
        assertTrue(pieces.subList(at + 1, at + 4).all { it is RequestPiece.Exact })

        val named = piecesOf(permission("r", """{"\u05d0":"b"}""", reason = ""))
        assertEquals(1, named.count { it == note })
        assertTrue(named[named.indexOf(note) + 1] is RequestPiece.Name)
        assertEquals(1, notes("{}", tool = "\u05d0"))
        assertEquals(1, notes("{}", reason = "\u05d0"))
        assertEquals(1, notes("[\"\u05d0\"]"))

        // In a question, wherever such a text is.
        val plain = question("a", false, "Yes")
        assertFalse(Choice(plain).explainsOrder)
        assertTrue(Choice(plain.copy(header = "\u05d0")).explainsOrder)
        assertTrue(Choice(plain.copy(question = "\u05d0")).explainsOrder)
        val option = plain.options.single()
        for (turned in listOf(option.copy(description = "\u05d0"), option.copy(preview = "\u05d0"))) {
            assertTrue(Choice(plain.copy(options = listOf(turned))).explainsOrder)
        }
    }
}

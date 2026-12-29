package dev.jackpilot.android.notify

import android.app.NotificationManager.IMPORTANCE_DEFAULT
import android.app.NotificationManager.IMPORTANCE_HIGH
import androidx.annotation.StringRes
import dev.jackpilot.android.R
import dev.jackpilot.android.approval.Word
import dev.jackpilot.android.ui.components.shown
import dev.jackpilot.core.wire.AttentionKind
import dev.jackpilot.core.wire.ControlEvent
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle

/** The most characters of a name in a notification. */
internal const val LONGEST_NAME = 60

/** The most characters of the text of a test. */
private const val LONGEST_TEST = 300

/** What a person can switch off or change in Android's settings, each on its own. */
internal enum class NoteChannel(
    val id: String,
    @StringRes val label: Int,
    val importance: Int,
    val hasSound: Boolean = true,
) {
    Done("done", R.string.channel_done, IMPORTANCE_DEFAULT, hasSound = false),
    Problem("problem", R.string.channel_problem, IMPORTANCE_DEFAULT),
    Question("question", R.string.channel_question, IMPORTANCE_HIGH),
    Unreachable("unreachable", R.string.channel_unreachable, IMPORTANCE_DEFAULT),
    Devices("devices", R.string.channel_devices, IMPORTANCE_DEFAULT),
}

/** What a tap opens. */
internal sealed interface Target {
    data object App : Target

    data object Devices : Target

    /** @property seq the message to go to */
    data class Session(val id: String, val name: String, val seq: Long) : Target
}

/** The only button of a notification, if it has one. */
internal sealed interface NoteButton {
    /** Of the question with the id [event]. There is none that approves. */
    data class Deny(val session: String, val event: Long) : NoteButton

    data object Devices : NoteButton
}

/**
 * One notification. It can be on a locked screen, so it is made only here, and about a session only
 * from an [ControlEvent.Attention], which has nothing about the work but the session's name.
 *
 * @property tag names it for Android. Another one with the same tag takes its place
 * @property publicTitle all that is shown where Android hides what is private
 * @property ts milliseconds since the Unix epoch
 */
@ConsistentCopyVisibility
internal data class Note private constructor(
    val tag: String,
    val channel: NoteChannel,
    val title: Word,
    val publicTitle: Word,
    val text: Word? = null,
    val ts: Long? = null,
    val target: Target = Target.App,
    val button: NoteButton? = null,
) {
    /**
     * Whether a tap takes it away. The chat that a tap opens takes away those of its session itself. If
     * each went by a tap, Android would do the same with a bundle of them: a tap on one of its lines
     * opens only the app, and all in it would be gone, open questions too.
     */
    val goesWithTap: Boolean get() = target !is Target.Session

    companion object {
        const val UNREACHABLE = "unreachable"
        private const val TEST = "test"

        /** With what [ofSession] begins the tags of one session. No id of a session has a slash. */
        fun tagsOf(session: String) = "$session/"

        fun tagOf(event: ControlEvent.Attention) = tagsOf(event.session) + event.id

        fun tagOf(event: ControlEvent.DevicePaired) = "device ${event.fingerprint} ${event.ts}"

        /** @param problem why a tap on Deny did not deny it */
        fun ofSession(event: ControlEvent.Attention, problem: DenialEnd? = null): Note {
            val name = nameOf(event.name)
            val (channel, named, public) = when (event.kind) {
                AttentionKind.DONE ->
                    Triple(NoteChannel.Done, R.string.notify_done, R.string.notify_done_public)
                AttentionKind.PROBLEM -> Triple(
                    NoteChannel.Problem,
                    R.string.notify_problem,
                    R.string.notify_problem_public,
                )
                AttentionKind.QUESTION -> Triple(
                    NoteChannel.Question,
                    R.string.notify_question,
                    R.string.notify_question_public,
                )
                // From a newer Mac. Nobody knows how much it matters.
                else ->
                    Triple(NoteChannel.Problem, R.string.notify_other, R.string.notify_other_public)
            }
            return Note(
                tagOf(event),
                channel,
                title = if (name.isBlank()) Word(public) else Word(named, name),
                publicTitle = Word(public),
                text = problem?.words?.let { Word(it) },
                ts = event.ts,
                target = Target.Session(event.session, event.name, event.seq),
                button = NoteButton.Deny(event.session, event.id)
                    .takeIf { event.kind == AttentionKind.QUESTION },
            )
        }

        /** It says nothing about the turn: nobody knows what became of it. */
        fun unreachable() = Note(
            UNREACHABLE,
            NoteChannel.Unreachable,
            Word(R.string.notify_unreachable),
            Word(R.string.notify_unreachable),
        )

        /**
         * The test at the end of the setup, with the Mac's own [text], which is about no work. On the
         * channel of the questions: those are what must arrive.
         */
        fun test(text: String) = Note(
            TEST,
            NoteChannel.Question,
            Word(R.string.notify_test),
            Word(R.string.notify_test),
            text = Word(R.string.notify_test_text, shown(text, LONGEST_TEST)),
        )

        fun ofDevice(event: ControlEvent.DevicePaired, zone: ZoneId = ZoneId.systemDefault()) = Note(
            tagOf(event),
            NoteChannel.Devices,
            Word(R.string.notify_device),
            Word(R.string.notify_device),
            text = deviceText(event, zone),
            ts = event.ts,
            target = Target.Devices,
            button = NoteButton.Devices,
        )

        /** Its name can be any, so its key is there too. Nobody knows who wanted the pairing. */
        fun deviceText(event: ControlEvent.DevicePaired, zone: ZoneId = ZoneId.systemDefault()) = Word(
            R.string.notify_device_text,
            nameOf(event.name),
            event.fingerprint.short,
            DateTimeFormatter.ofLocalizedDateTime(FormatStyle.MEDIUM, FormatStyle.SHORT)
                .format(Instant.ofEpochMilli(event.ts).atZone(zone)),
        )

        /** Safe to show. Signs that are written out make it longer, so it is cut after that. */
        private fun nameOf(name: String): String {
            val whole = shown(name, LONGEST_NAME)
            if (whole.codePointCount(0, whole.length) <= LONGEST_NAME) return whole
            return whole.substring(0, whole.offsetByCodePoints(0, LONGEST_NAME - 1)) + "…"
        }
    }
}

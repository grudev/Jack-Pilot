package dev.jackpilot.android.notify

import dev.jackpilot.android.R
import dev.jackpilot.android.approval.Word
import dev.jackpilot.android.service.Answer
import dev.jackpilot.android.service.FakePreferences
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.wire.ControlEvent
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.DeviceInfo
import dev.jackpilot.core.wire.SessionInfo
import java.io.File
import java.time.Duration
import java.util.concurrent.CopyOnWriteArrayList
import javax.xml.parsers.DocumentBuilderFactory

/** What Android would show, and everything that it was ever given. */
internal class FakeTray : Tray {
    private val there = LinkedHashMap<String, Note>()

    /** Each time that something was shown. */
    val told = CopyOnWriteArrayList<Note>()

    @Volatile
    var isAllowed = true

    val now: List<Note> @Synchronized get() = there.values.toList()

    @Synchronized
    override fun show(note: Note): Boolean {
        if (!isAllowed) return false
        there[note.tag] = note
        told += note
        return true
    }

    @Synchronized
    override fun takeAway(tag: String) {
        there -= tag
    }

    @Synchronized
    override fun takeAwayAll(prefix: String) {
        there.keys.removeAll { it.startsWith(prefix) }
    }
}

/** The texts as the app is built with them. */
internal object Texts {
    private val texts = File("src/main/res/values").listFiles().orEmpty()
        .filter { it.name.startsWith("strings") }
        .flatMap { file ->
            val list = DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(file)
                .getElementsByTagName("string")
            List(list.length) { list.item(it) }
        }
        .associate { it.attributes.getNamedItem("name").nodeValue to it.textContent }

    fun of(id: Int): String {
        val field = R.string::class.java.fields.single { it.getInt(null) == id }
        return texts.getValue(field.name)
    }

    fun of(word: Word): String = of(word.text).format(*word.args.toTypedArray())
}

internal val Note.words: String get() = Texts.of(title)
internal val Note.publicWords: String get() = Texts.of(publicTitle)

/** All that a notification has, as Android gets it, and as it reads on the screen. */
internal fun everythingIn(note: Note): String =
    listOfNotNull(note.toString(), note.words, note.publicWords, note.text?.let(Texts::of))
        .joinToString("\n")

internal fun attention(
    id: Long,
    kind: String,
    session: String = "s1",
    name: String = "login-fix",
    seq: Long = id,
    handled: Boolean = false,
    ts: Long = 1_000 + id,
) = ControlEvent.Attention(id, session, name, kind, ts, seq, handled)

internal val Mac = Fingerprint.ofKey("the Mac".toByteArray())

/** One phone without a network: the test says what the Mac says, and when time passes. */
internal class NotifyRig {
    val stored = FakePreferences()
    val tray = FakeTray()
    val asked = mutableListOf<ControlOp>()
    val active = mutableSetOf<String>()
    var isInFront = false
    var openChat: String? = null
    var turn: String? = null

    /** The answer to the question for the devices, or null for none. */
    var lastSeen: Long? = null

    class Wait(val delay: Duration, val task: () -> Unit)

    val waits = mutableListOf<Wait>()

    var notifier = started()
        private set

    private fun started() = Notifier(
        SavedEvents(stored),
        tray,
        object : Notifier.Host {
            override val isInFront get() = this@NotifyRig.isInFront
            override val openChat get() = this@NotifyRig.openChat
            override val turn get() = this@NotifyRig.turn
            override fun isActive(session: String) = session in active

            override fun request(op: ControlOp, onAnswer: (Answer) -> Unit) {
                asked += op
                if (op != ControlOp.ListDevices) return
                val phone = Fingerprint.ofKey("phone".toByteArray())
                val devices = listOfNotNull(
                    lastSeen?.let { DeviceInfo(phone, "My Android", 0, it, true, true) },
                )
                onAnswer(Answer.Result(ControlResult.Devices(devices)))
            }

            override fun after(delay: Duration, task: () -> Unit): Scheduler.Timer {
                val wait = Wait(delay, task)
                waits += wait
                return Scheduler.Timer { waits -= wait }
            }

            override fun main(task: () -> Unit) = task()
        },
    ).apply { belongTo(Mac) }

    /** Android ends the process and starts it again. Its notifications stay. */
    fun restart() {
        notifier.close()
        isInFront = false
        openChat = null
        turn = null
        notifier = started()
        notifier.leftFront()
    }

    fun tell(vararg events: ControlEvent) = events.forEach(notifier::onEvent)

    fun open(session: String?) {
        isInFront = true
        openChat = session
        session?.let(notifier::looksAt)
    }

    fun leave() {
        isInFront = false
        notifier.leftFront()
    }

    /** The next wait is over. */
    fun timePasses() = waits.removeAt(0).task()

    fun has(vararg sessions: String) = notifier.heard(
        Answer.Result(
            ControlResult.Sessions(sessions.map { SessionInfo(it, it, "shop-api", 1, true, 0) }),
        ),
    )
}

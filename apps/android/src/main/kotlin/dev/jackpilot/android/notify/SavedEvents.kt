package dev.jackpilot.android.notify

import android.content.Context
import android.content.SharedPreferences
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.wire.AttentionKind
import dev.jackpilot.core.wire.ControlEvent
import dev.jackpilot.core.wire.ControlMessage
import dev.jackpilot.core.wire.Incoming
import dev.jackpilot.core.wire.WireException

/**
 * What the phone has heard from its Mac, so that nothing is told twice, also after Android has ended
 * the process. Main thread only, but for [forHello].
 */
internal class SavedEvents(private val preferences: SharedPreferences) {
    private var mac: Fingerprint? = null
    private var last: Long? = null

    /**
     * When this phone was first connected, by the Mac's clock. What is older is from before the
     * pairing, or from before the app had notifications.
     */
    var since: Long? = null
        private set

    /**
     * The smallest id that was not older than [since]. Ids only grow, so nothing from this one on is
     * old, also if the Mac's clock is set back.
     */
    private var firstNew: Long? = null

    /**
     * What to name in the next hello. A phone that never had an event names 0 and gets all that the
     * Mac keeps, as it could have missed its first one. It can do that once it knows [since], to tell
     * what is old.
     */
    @Volatile
    var forHello: Long? = null
        private set

    /** The ids of the latest events, the newest last. */
    private val seen = LinkedHashSet<Long>()

    /** The questions that nobody has answered, as far as this phone knows. */
    private val open = LinkedHashMap<Long, ControlEvent.Attention>()

    /** Those in [open] that are to be told when the app is not in front any more. */
    private val held = LinkedHashSet<Long>()

    var muted = emptySet<String>()
        private set

    /** The pairings that were told, the newest last. */
    private val told = LinkedHashSet<String>()

    /** The pairings whose card nobody has closed yet, the oldest first. */
    var cards = emptyList<ControlEvent.DevicePaired>()
        private set

    /** Goes back to what was stored for this Mac. False if there was nothing, or of another one. */
    fun belongTo(mac: Fingerprint): Boolean {
        if (this.mac == mac) return true
        // Reading one by one throws if a value has another type.
        val saved = preferences.all
        forget()
        this.mac = mac
        val isSame = saved[MAC] == mac.toString()
        if (isSame) load(saved) else store()
        return isSame
    }

    private fun load(saved: Map<String, *>) {
        fun texts(key: String) = (saved[key] as? String)?.split('\n').orEmpty().filter { it.isNotEmpty() }
        fun ids(key: String) = texts(key).mapNotNull { it.toLongOrNull() }
        last = saved[LAST] as? Long
        since = saved[SINCE] as? Long
        firstNew = saved[FIRST_NEW] as? Long
        seen += ids(SEEN)
        eventsIn(texts(OPEN)).filterIsInstance<ControlEvent.Attention>()
            .forEach { open[it.id] = it }
        held += ids(HELD).filter { it in open }
        muted = texts(MUTED).toSet()
        told += texts(TOLD)
        cards = eventsIn(texts(CARDS)).filterIsInstance<ControlEvent.DevicePaired>()
        count()
    }

    private fun eventsIn(texts: List<String>) = texts.mapNotNull {
        try {
            (ControlMessage.decode(it) as? Incoming.Known)?.message
        } catch (_: WireException) {
            null
        }
    }

    fun clear() {
        forget()
        store()
    }

    private fun forget() {
        mac = null
        last = null
        since = null
        firstNew = null
        seen.clear()
        open.clear()
        held.clear()
        muted = emptySet()
        told.clear()
        cards = emptyList()
        count()
    }

    val owner: Fingerprint? get() = mac

    /** The first connection of all, by the Mac's clock. */
    fun begin(ts: Long) {
        if (since != null) return
        since = ts
        if (!store()) since = null
        count()
    }

    /**
     * Stores that [event] was here, before anything is made of it. Returns whether it is one to tell:
     * one that was not here before, is not handled, and is not from before [since].
     */
    fun receive(event: ControlEvent.Attention): Boolean {
        val isNew = event.id !in seen
        val isStored = !isNew && event.id <= (last ?: -1)
        if (isStored && !(event.handled && event.id in open)) return false
        val isNews = keep(event)
        val before = last
        last = maxOf(event.id, before ?: event.id)
        // What isn't on the disk doesn't count, so the Mac sends it again after a restart.
        if (store()) count() else last = before
        return isNews
    }

    /**
     * The same for one that came by push. It leaves [forHello] as it is: an event before this one can
     * be missing, and the connection still has to bring it.
     */
    fun hint(event: ControlEvent.Attention): Boolean {
        // Up to the last one, the connection has said all. A question that it left out is closed.
        val isKnown = event.id in seen || event.id <= (last ?: -1)
        if (isKnown || event.handled) return false
        return keep(event).also { store() }
    }

    /** Without storing it. Returns whether it is one to tell. */
    private fun keep(event: ControlEvent.Attention): Boolean {
        val isNew = event.id !in seen
        // The Mac counts one that was handled as new again.
        seen -= event.id
        seen += event.id
        val isOld = event.ts < (since ?: Long.MIN_VALUE) &&
            event.id < (firstNew ?: Long.MAX_VALUE)
        if (!isOld) firstNew = minOf(event.id, firstNew ?: event.id)
        if (event.handled) {
            open -= event.id
            held -= event.id
        } else if (isNew && event.kind == AttentionKind.QUESTION && !isOld) {
            open[event.id] = event
        }
        while (open.size > KEPT) open.remove(open.keys.first())
        held.retainAll(open.keys)
        // As the Mac does it: a question that is open stays, however old it is.
        var tooMany = seen.count { it !in open } - KEPT
        seen.removeAll { it !in open && tooMany-- > 0 }
        return isNew && !event.handled && !isOld
    }

    fun question(id: Long): ControlEvent.Attention? = open[id]

    fun questionsOf(session: String) = open.values.filter { it.session == session }

    /** The sessions in which Jack waits, and so a turn runs. */
    val asking: Set<String> get() = open.values.mapTo(HashSet()) { it.session }

    /** To be told once the app is not in front any more, if they are open then. */
    fun hold(ids: List<Long>) {
        if (held.addAll(ids.filter { it in open })) store()
    }

    /** Those that were held, the oldest first. They are not any more. */
    fun release(): List<ControlEvent.Attention> {
        if (held.isEmpty()) return emptyList()
        val all = held.mapNotNull { open[it] }
        held.clear()
        store()
        return all
    }

    /** Nobody can answer this question any more. */
    fun close(id: Long) {
        held -= id
        if (open.remove(id) != null) store()
    }

    fun mute(session: String, isMuted: Boolean) {
        muted = if (isMuted) muted + session else muted - session
        store()
    }

    /** @param sessions all that the Mac has */
    fun sessionsAre(sessions: Set<String>) {
        if (sessions.containsAll(muted)) return
        muted = muted.filterTo(LinkedHashSet()) { it in sessions }
        store()
    }

    /** False if it was told before. Its card stays until [closeCard]. */
    fun tell(event: ControlEvent.DevicePaired): Boolean {
        if (!told.add(keyOf(event))) return false
        while (told.size > KEPT) told.remove(told.first())
        cards = cards + event
        store()
        return true
    }

    fun closeCard(event: ControlEvent.DevicePaired) {
        cards = cards - event
        store()
    }

    private fun keyOf(event: ControlEvent.DevicePaired) = "${event.fingerprint} ${event.ts}"

    private fun count() {
        forHello = last ?: 0L.takeIf { since != null }
    }

    /** Whether it is on the disk. */
    private fun store(): Boolean {
        val editor = preferences.edit().clear()
        mac?.let { mac ->
            fun put(key: String, texts: Collection<Any>) {
                // In order, which a set of texts would not keep. No text here has a line break.
                if (texts.isNotEmpty()) editor.putString(key, texts.joinToString("\n"))
            }
            editor.putString(MAC, mac.toString())
            last?.let { editor.putLong(LAST, it) }
            since?.let { editor.putLong(SINCE, it) }
            firstNew?.let { editor.putLong(FIRST_NEW, it) }
            put(SEEN, seen)
            put(OPEN, open.values.map { it.encode() })
            put(HELD, held)
            put(MUTED, muted)
            put(TOLD, told)
            put(CARDS, cards.map { it.encode() })
        }
        return editor.commit()
    }

    companion object {
        private const val MAC = "mac"
        private const val LAST = "last"
        private const val SINCE = "since"
        private const val FIRST_NEW = "first-new"
        private const val SEEN = "seen"
        private const val OPEN = "open"
        private const val HELD = "held"
        private const val MUTED = "muted"
        private const val TOLD = "told"
        private const val CARDS = "cards"

        /** As many events as the Mac keeps. */
        const val KEPT = 100

        fun of(context: Context) =
            SavedEvents(context.getSharedPreferences("events", Context.MODE_PRIVATE))
    }
}

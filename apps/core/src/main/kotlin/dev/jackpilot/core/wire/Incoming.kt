package dev.jackpilot.core.wire

import kotlinx.serialization.json.JsonObject

/**
 * A message as it arrives. A newer daemon may send types that this build does not know, and that
 * must not break the connection. A known type with wrong fields is a [WireException] instead.
 */
sealed interface Incoming<out T> {
    data class Known<out T>(val message: T) : Incoming<T>

    /**
     * Ignore it, except for [requestId] and [seq].
     *
     * @property requestId the control request that failed with this. Only an unknown `op` or `result`
     * has one: an `id` in any other message means something else, and is not here.
     */
    data class Unknown(val raw: JsonObject, val requestId: Long? = null) : Incoming<Nothing> {
        /** On a session connection, count this number as received. */
        val seq: Long? get() = numberOrNull(raw["seq"])
    }
}

internal fun Incoming<WireMessage>.toJson(): JsonObject = when (this) {
    is Incoming.Known -> message.toJson()
    is Incoming.Unknown -> raw
}

/**
 * [read] gets the first of the fields [tags] that is there, and the name in it. It returns null for a
 * name it does not know.
 */
internal fun <T : Any> readTagged(
    raw: JsonObject,
    vararg tags: String,
    read: Fields.(tag: String, name: String) -> T?,
): Incoming<T> {
    val tag = tags.firstOrNull { it in raw } ?: throw WireException("no type")
    val name = textOrNull(raw[tag]) ?: throw WireException("the type is not a string")
    Fields(raw).read(tag, name)?.let { return Incoming.Known(it) }
    val answersRequest = tag == "op" || tag == "result"
    return Incoming.Unknown(raw, if (answersRequest) numberOrNull(raw["id"]) else null)
}

package dev.jackpilot.core.wire

import kotlinx.serialization.SerializationException
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/** Not JSON, or a known type with a missing or wrong field. Never contains any of the message. */
class WireException(problem: String) : Exception(problem)

/** A message, or a part of one, that can be written as JSON. */
interface WireMessage {
    fun toJson(): JsonObject

    /** The text to send. */
    fun encode(): String = toJson().toString()
}

/** Twice what the daemon reads from Jack, because it wraps those messages in its own. */
private const val MAX_DEPTH = 256

private val Literal = Regex("true|false|null|-?(0|[1-9][0-9]*)(\\.[0-9]+)?([eE][+-]?[0-9]+)?")
private val WholeNumber = Regex("0|[1-9][0-9]*")

internal fun parseObject(text: String): JsonObject {
    val json = try {
        Json.parseToJsonElement(text)
    } catch (_: SerializationException) {
        // Without the cause: its text quotes the message, which can hold a secret.
        throw WireException("not JSON")
    }
    checkTree(json, 1)
    return json as? JsonObject ?: throw WireException("not an object")
}

/** The library lets any word without quotes through, for example `{"a": b}`. */
private fun checkTree(json: JsonElement, depth: Int) {
    if (depth > MAX_DEPTH) throw WireException("nested too deeply")
    when (json) {
        is JsonObject -> json.values.forEach { checkTree(it, depth + 1) }
        is JsonArray -> json.forEach { checkTree(it, depth + 1) }
        is JsonPrimitive -> if (!json.isString && !Literal.matches(json.content)) {
            throw WireException("not JSON")
        }
    }
}

// Each of these is null for another kind of value. Nothing is converted: "42" is not a number.

internal fun textOrNull(json: JsonElement?): String? =
    (json as? JsonPrimitive)?.takeIf { it.isString }?.content

internal fun numberOrNull(json: JsonElement?): Long? = (json as? JsonPrimitive)
    ?.takeIf { !it.isString && WholeNumber.matches(it.content) }?.content?.toLongOrNull()

private fun flagOrNull(json: JsonElement?): Boolean? =
    (json as? JsonPrimitive)?.takeIf { !it.isString }?.content?.toBooleanStrictOrNull()

internal fun <T : Any> listOrNull(json: JsonElement?, read: (JsonElement) -> T?): List<T>? =
    (json as? JsonArray)?.map { read(it) ?: return null }

/** The fields of one object. A missing or wrong one is a [WireException]; others are ignored. */
internal class Fields(private val raw: JsonObject) {
    fun <T : Any> read(key: String, read: (JsonElement) -> T?): T =
        raw[key]?.let(read) ?: throw WireException("missing or wrong field: $key")

    /** Null if the field is absent. The daemon also reads `null` that way. */
    private fun <T : Any> readOptional(key: String, read: (JsonElement) -> T?): T? =
        if (raw[key] == null || raw[key] is JsonNull) null else read(key, read)

    fun has(key: String): Boolean = key in raw

    fun any(key: String): JsonElement = read(key) { it }

    fun text(key: String): String = read(key, ::textOrNull)

    fun optionalText(key: String): String? = readOptional(key, ::textOrNull)

    fun number(key: String): Long = read(key, ::numberOrNull)

    fun optionalNumber(key: String): Long? = readOptional(key, ::numberOrNull)

    /** A protocol version: one byte on the daemon's side. */
    fun proto(): Int = read("proto") { json -> numberOrNull(json)?.takeIf { it <= 255 }?.toInt() }

    fun flag(key: String): Boolean = read(key, ::flagOrNull)

    fun optionalFlag(key: String): Boolean? = readOptional(key, ::flagOrNull)

    fun <T : Any> list(key: String, read: (JsonElement) -> T?): List<T> =
        read(key) { listOrNull(it, read) }

    fun texts(key: String): List<String> = list(key, ::textOrNull)

    /** An object inside this one. */
    fun <T : Any> inner(key: String, read: Fields.() -> T): T = read(key) { objectOrNull(it, read) }

    /** Null if the field is absent. */
    fun <T : Any> optionalInner(key: String, read: Fields.() -> T): T? =
        readOptional(key) { objectOrNull(it, read) }

    fun <T : Any> innerList(key: String, read: Fields.() -> T): List<T> =
        list(key) { objectOrNull(it, read) }

    private fun <T : Any> objectOrNull(json: JsonElement, read: Fields.() -> T): T? =
        (json as? JsonObject)?.let { Fields(it).read() }
}

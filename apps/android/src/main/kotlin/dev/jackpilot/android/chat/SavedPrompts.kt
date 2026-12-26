package dev.jackpilot.android.chat

import android.content.Context
import android.content.SharedPreferences
import dev.jackpilot.core.session.Prompt
import kotlinx.serialization.SerializationException
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * What a chat must not forget, for each session: the prompts that the Mac has neither accepted nor
 * refused, and the lost ones that were sent again. After [clear], an instance from before writes
 * nothing more.
 */
internal class SavedPrompts(private val preferences: SharedPreferences) {
    data class Saved(
        val unsent: List<Prompt> = emptyList(),
        val sentAgain: List<String> = emptyList(),
    )

    private val since = synchronized(lock) { cleared }

    /** Nothing, if there is nothing or if it can't be read. */
    fun load(session: String): Saved {
        val text = preferences.all[session] as? String ?: return Saved()
        val raw = try {
            Json.parseToJsonElement(text) as? JsonObject ?: return Saved()
        } catch (_: SerializationException) {
            return Saved()
        }
        val unsent = (raw[UNSENT] as? JsonArray).orEmpty().mapNotNull {
            val fields = it as? JsonObject
            val id = textOf(fields?.get("id"))
            val words = textOf(fields?.get("text"))
            if (id == null || words == null) null else Prompt(id, words)
        }
        val again = (raw[SENT_AGAIN] as? JsonArray).orEmpty().mapNotNull { textOf(it) }
        return Saved(unsent, again)
    }

    /** Both in one write, which is on the disk when this returns true. Not for the main thread. */
    fun save(session: String, saved: Saved): Boolean = synchronized(lock) {
        if (since != cleared) return false
        val editor = preferences.edit()
        if (saved == Saved()) {
            editor.remove(session)
        } else {
            val json = buildJsonObject {
                put(
                    UNSENT,
                    buildJsonArray {
                        for (prompt in saved.unsent) {
                            add(buildJsonObject {
                                put("id", prompt.id)
                                put("text", prompt.text)
                            })
                        }
                    },
                )
                put(SENT_AGAIN, JsonArray(saved.sentAgain.map(::JsonPrimitive)))
            }
            editor.putString(session, json.toString())
        }
        editor.commit()
    }

    companion object {
        private const val UNSENT = "unsent"
        private const val SENT_AGAIN = "sent_again"

        private val lock = Any()
        private var cleared = 0

        /** The phone was removed, or has another Mac. */
        fun clear(preferences: SharedPreferences) = synchronized(lock) {
            cleared++
            preferences.edit().clear().apply()
        }

        fun preferences(context: Context): SharedPreferences =
            context.getSharedPreferences("prompts", Context.MODE_PRIVATE)
    }
}

/** The text, if this is a JSON string. */
internal fun textOf(json: JsonElement?): String? =
    (json as? JsonPrimitive)?.takeIf { it.isString }?.content

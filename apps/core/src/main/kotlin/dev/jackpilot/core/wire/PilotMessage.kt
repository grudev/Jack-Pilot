package dev.jackpilot.core.wire

import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/** The daemon's own messages in a session's history. They travel as `msg` in [AgentFrame.Frame]. */
sealed interface PilotMessage : WireMessage {
    /** A device sent this prompt. The frame's `author` says which one; [id] is from its `say`. */
    data class Prompt(val id: String, val text: String) : PilotMessage {
        override fun toJson() = buildJsonObject {
            put("type", "pilot_prompt")
            put("id", id)
            put("text", text)
        }
    }

    /** Jack ended in the middle of a turn, and the rest of that turn will never come. */
    data object TurnLost : PilotMessage {
        override fun toJson() = buildJsonObject { put("type", "pilot_turn_lost") }
    }

    /**
     * Jack has begun a turn by itself, without a prompt. It runs until the next `result`, or until Jack ends.
     * One in which Jack says and asks nothing is seen only by its `result`, and does not have this.
     */
    data object TurnStarted : PilotMessage {
        override fun toJson() = buildJsonObject { put("type", "pilot_turn_started") }
    }

    /**
     * Jack runs now. [resumed] is false only the first time.
     *
     * @property approvals whether this Jack asks the daemon for approvals and its turns can be
     * interrupted. The next one can be different. Null if that is not known: older daemons did not
     * say it.
     */
    data class SessionStarted(val resumed: Boolean, val approvals: Boolean? = null) : PilotMessage {
        override fun toJson() = buildJsonObject {
            put("type", "pilot_session_started")
            put("resumed", resumed)
            approvals?.let { put("approvals", it) }
        }
    }

    /** Jack goes on, but until the session is resumed, nothing can be approved or interrupted. */
    data object ApprovalsLost : PilotMessage {
        override fun toJson() = buildJsonObject { put("type", "pilot_approvals_lost") }
    }

    /** Jack no longer runs. [requested] is false when it ended by itself. */
    data class SessionStopped(val requested: Boolean) : PilotMessage {
        override fun toJson() = buildJsonObject {
            put("type", "pilot_session_stopped")
            put("requested", requested)
        }
    }

    /**
     * Jack wrote a line that cannot be passed on, and its text is gone. Show that something is
     * missing here.
     *
     * @property why one of [DropReason], or one that this build does not know
     * @property bytes the length of the line
     * @property was one of [DroppedType], or one that this build does not know. Null for a line that
     * does not begin or end a turn, and when the daemon could not tell.
     */
    data class LineDropped(val why: String, val bytes: Long, val was: String? = null) : PilotMessage {
        override fun toJson() = buildJsonObject {
            put("type", "pilot_line_dropped")
            put("why", why)
            put("bytes", bytes)
            was?.let { put("was", it) }
        }
    }

    companion object {
        /**
         * Reads `msg` of a frame. Null means that the message is Jack's own.
         *
         * @throws WireException if a known type has a missing or wrong field
         */
        fun fromMsg(msg: JsonElement): Incoming<PilotMessage>? {
            val raw = msg as? JsonObject ?: return null
            if (textOrNull(raw["type"])?.startsWith("pilot_") != true) return null
            return readTagged(raw, "type") { _, name ->
                when (name) {
                    "pilot_prompt" -> Prompt(text("id"), text("text"))
                    "pilot_turn_lost" -> TurnLost
                    "pilot_turn_started" -> TurnStarted
                    "pilot_session_started" ->
                        SessionStarted(flag("resumed"), optionalFlag("approvals"))
                    "pilot_approvals_lost" -> ApprovalsLost
                    "pilot_session_stopped" -> SessionStopped(flag("requested"))
                    "pilot_line_dropped" ->
                        LineDropped(text("why"), number("bytes"), optionalText("was"))
                    else -> null
                }
            }
        }
    }
}

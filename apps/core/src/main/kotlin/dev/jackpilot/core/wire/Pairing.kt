package dev.jackpilot.core.wire

import dev.jackpilot.core.Base64Url
import dev.jackpilot.core.PROTO
import dev.jackpilot.core.PairingCode
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * The only message the phone sends on the pairing port.
 *
 * @property secret base64url of the secret in the pairing code
 * @property deviceName must not start with `@`: see [ResolvedBy]
 */
data class PairRequest(val proto: Int, val secret: String, val deviceName: String) : WireMessage {
    constructor(code: PairingCode, deviceName: String) :
        this(PROTO, Base64Url.encode(code.secret), deviceName)

    // The secret stays out of logs.
    override fun toString(): String = "PairRequest($proto, $deviceName)"

    override fun toJson(): JsonObject = buildJsonObject {
        put("proto", proto)
        put("secret", secret)
        put("device_name", deviceName)
    }

    companion object {
        /** @throws WireException if this is not a pair request */
        fun decode(text: String): PairRequest = with(Fields(parseObject(text))) {
            PairRequest(proto(), text("secret"), text("device_name"))
        }
    }
}

/** Daemon to phone, on the pairing port. */
sealed interface PairReply : WireMessage {
    /** The code was right; a person now has to confirm on the Mac. */
    data object Confirming : PairReply {
        override fun toJson() = buildJsonObject { put("type", "confirming") }
    }

    data class Paired(val daemonName: String) : PairReply {
        override fun toJson() = buildJsonObject {
            put("type", "paired")
            put("daemon_name", daemonName)
        }
    }

    data class Refused(val reason: String) : PairReply {
        override fun toJson() = buildJsonObject {
            put("type", "refused")
            put("reason", reason)
        }
    }

    companion object {
        /** @throws WireException if a known type has a missing or wrong field */
        fun decode(text: String): Incoming<PairReply> =
            readTagged(parseObject(text), "type") { _, name ->
                when (name) {
                    "confirming" -> Confirming
                    "paired" -> Paired(text("daemon_name"))
                    "refused" -> Refused(text("reason"))
                    else -> null
                }
            }
    }
}

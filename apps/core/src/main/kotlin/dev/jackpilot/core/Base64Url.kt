package dev.jackpilot.core

import java.util.Base64

/** Base64url without padding, as strict as the daemon's. */
internal object Base64Url {
    fun encode(bytes: ByteArray): String =
        Base64.getUrlEncoder().withoutPadding().encodeToString(bytes)

    /** Null unless [text] is the one way to write its bytes. */
    fun decode(text: String): ByteArray? {
        val bytes = try {
            Base64.getUrlDecoder().decode(text)
        } catch (_: IllegalArgumentException) {
            return null
        }
        // Java also accepts padding and stray bits in the last character. The daemon does not.
        return bytes.takeIf { encode(it) == text }
    }
}

package dev.jackpilot.core

import java.security.MessageDigest

/** SHA-256 of a public key (its SPKI). This, not a name or an address, is what gets trusted. */
class Fingerprint private constructor(private val bytes: ByteArray) {
    /** The form people compare by eye: the first 8 bytes, in groups. */
    val short: String
        get() = bytes.take(8).chunked(2).joinToString("-") { (a, b) -> "%02X%02X".format(null, a, b) }

    /** Compares in constant time. */
    override fun equals(other: Any?): Boolean =
        other is Fingerprint && MessageDigest.isEqual(bytes, other.bytes)

    override fun hashCode(): Int = bytes.contentHashCode()

    /** The full form, which [parse] reads. */
    override fun toString(): String = Base64Url.encode(bytes)

    companion object {
        private const val SIZE = 32

        /** [spki] is what `PublicKey.getEncoded()` returns. */
        fun ofKey(spki: ByteArray): Fingerprint =
            Fingerprint(MessageDigest.getInstance("SHA-256").digest(spki))

        /** Null for anything that is not a full fingerprint. */
        fun parse(text: String): Fingerprint? =
            Base64Url.decode(text)?.takeIf { it.size == SIZE }?.let(::Fingerprint)
    }
}

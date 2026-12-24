package dev.jackpilot.core

import java.net.InetAddress
import java.nio.ByteBuffer
import java.nio.charset.CharacterCodingException

/** The pairing code: what the QR on the Mac shows, and what can be pasted instead. */
class PairingCode private constructor(
    val fingerprint: Fingerprint,
    val secret: ByteArray,
    val addresses: List<InetAddress>,
    val port: Int,
    val pairPort: Int,
    val name: String,
) {
    // The secret stays out of logs.
    override fun toString(): String = "PairingCode(${fingerprint.short}, $addresses)"

    companion object {
        private const val PREFIX = "jackpilot://pair?"
        private const val SECRET_SIZE = 16

        /**
         * Accepts and refuses the same codes as `PairingCode::parse` in `crates/proto`.
         *
         * @throws PairingCodeException if this is not a code that this version can use
         */
        fun parse(text: String): PairingCode {
            val uri = text.trim { it in RustWhitespace }
            if (!uri.startsWith(PREFIX)) throw PairingCodeException(PairingCodeProblem.NotACode)
            val fields = uri.removePrefix(PREFIX).split('&').filter { '=' in it }

            fun field(key: String): String =
                fields.firstOrNull { it.substringBefore('=') == key }?.substringAfter('=')
                    ?: damaged()

            if (field("v") != PROTO.toString()) {
                throw PairingCodeException(PairingCodeProblem.OtherVersion)
            }
            return PairingCode(
                fingerprint = Fingerprint.parse(field("f")) ?: damaged(),
                secret = Base64Url.decode(field("s"))?.takeIf { it.size == SECRET_SIZE }
                    ?: damaged(),
                addresses = field("a").split(',').map { parseIpAddress(it) ?: damaged() },
                port = parsePort(field("p")) ?: damaged(),
                pairPort = parsePort(field("q")) ?: damaged(),
                name = Base64Url.decode(field("n"))?.let(::parseUtf8) ?: damaged(),
            )
        }

        private fun damaged(): Nothing = throw PairingCodeException(PairingCodeProblem.Damaged)
    }
}

enum class PairingCodeProblem {
    NotACode,

    /** From a Mac that speaks another protocol version. */
    OtherVersion,

    Damaged,
}

/** Never contains the code, because the code has a secret in it. */
class PairingCodeException(val problem: PairingCodeProblem) :
    Exception("unusable pairing code: $problem")

/** What Rust's `trim` removes. Kotlin's set of characters is a little different. */
private val RustWhitespace: Set<Char> = buildSet {
    addAll('\u0009'..'\u000D')
    addAll('\u2000'..'\u200A')
    addAll("\u0020\u0085\u00A0\u1680\u2028\u2029\u202F\u205F\u3000".toList())
}

/** Like Rust's `u16`, which takes a plus sign and leading zeros. */
private fun parsePort(text: String): Int? {
    val digits = text.removePrefix("+")
    if (digits.isEmpty() || digits.any { it !in '0'..'9' }) return null
    return digits.toBigInteger().takeIf { it.bitLength() <= 16 }?.toInt()
}

private fun parseUtf8(bytes: ByteArray): String? = try {
    Charsets.UTF_8.newDecoder().decode(ByteBuffer.wrap(bytes)).toString()
} catch (_: CharacterCodingException) {
    null
}

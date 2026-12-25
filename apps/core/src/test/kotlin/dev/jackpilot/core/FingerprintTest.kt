package dev.jackpilot.core

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNotEquals
import kotlin.test.assertNull

class FingerprintTest {
    private val hash = byteArrayOf(
        0xC8.toByte(), 0x1E, 0x05, 0xF7.toByte(), 0x3A, 0x9D.toByte(), 0x6B, 0x42,
    ) + ByteArray(24) { it.toByte() }
    private val full = Base64Url.encode(hash)

    @Test
    fun `the short form is the first 8 bytes in groups`() {
        assertEquals("C81E-05F7-3A9D-6B42", Fingerprint.parse(full)?.short)
    }

    @Test
    fun `it is the SHA-256 of the key`() {
        // SHA-256 of "abc", from the standard's own example.
        val fingerprint = Fingerprint.ofKey("abc".toByteArray())
        assertEquals("BA78-16BF-8F01-CFEA", fingerprint.short)
        assertEquals("ungWv48Bz-pBQUDeXa4iI7ADYaOWF3qctBD_YfIAFa0", fingerprint.toString())
    }

    @Test
    fun `the full form can be read back`() {
        val fingerprint = Fingerprint.parse(full)
        assertEquals(full, fingerprint.toString())
        assertEquals(fingerprint, Fingerprint.parse(full))
    }

    @Test
    fun `every byte counts`() {
        for (i in hash.indices) {
            val other = hash.copyOf().also { it[i] = (it[i].toInt() xor 1).toByte() }
            assertNotEquals(Fingerprint.parse(full), Fingerprint.parse(Base64Url.encode(other)))
        }
    }

    @Test
    fun `anything else is refused`() {
        val wrong = listOf(
            "",
            "C81E-05F7-3A9D-6B42",
            full.dropLast(1),
            full + "A",
            "$full=",
            " $full",
            full.replaceRange(0, 1, "+"),
            // The same bytes, with stray bits in the last character.
            full.dropLast(1) + (full.last() + 1),
            Base64Url.encode(ByteArray(31)),
            Base64Url.encode(ByteArray(33)),
        )
        for (text in wrong) assertNull(Fingerprint.parse(text), "accepted: $text")
    }
}

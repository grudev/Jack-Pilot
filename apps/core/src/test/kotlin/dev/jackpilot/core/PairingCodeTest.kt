package dev.jackpilot.core

import java.io.File
import java.net.InetAddress
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertFalse

class PairingCodeTest {
    private val secret = Base64Url.encode(ByteArray(16) { 9 })
    private val fingerprint = Base64Url.encode(ByteArray(32) { 7 })
    private val name = "Работен Mac & co"
    private val uri = "jackpilot://pair?v=1&f=$fingerprint&s=$secret" +
        "&a=192.0.2.10,fd00::1&p=47600&q=47601&n=${Base64Url.encode(name.toByteArray())}"

    private fun problem(text: String): PairingCodeProblem =
        assertFailsWith<PairingCodeException>("accepted: $text") { PairingCode.parse(text) }.problem

    private fun assertDamaged(old: String, new: String) {
        val text = uri.replace(old, new)
        assertFalse(text == uri, "nothing to replace: $old")
        assertEquals(PairingCodeProblem.Damaged, problem(text), text)
    }

    @Test
    fun `reads every field`() {
        val code = PairingCode.parse(" $uri\n")
        assertEquals(fingerprint, code.fingerprint.toString())
        assertContentEquals(ByteArray(16) { 9 }, code.secret)
        assertEquals(
            listOf(address(192, 0, 2, 10), address(0xfd, *IntArray(14), 1)),
            code.addresses,
        )
        assertEquals(47600, code.port)
        assertEquals(47601, code.pairPort)
        assertEquals(name, code.name)
    }

    @Test
    fun `reads the sample shared with the daemon`() {
        val json = File("../../fixtures/pairing_code.json").readText()
        val sample = checkNotNull(Regex("\"uri\": \"([^\"]+)\"").find(json)).groupValues[1]
        val code = PairingCode.parse(sample)
        assertEquals(Base64Url.encode(ByteArray(32) { 1 }), code.fingerprint.toString())
        assertContentEquals(ByteArray(16) { 2 }, code.secret)
        assertEquals(listOf("192.0.2.10", "2001:db8:0:0:0:0:0:10"), code.addresses.map { it.hostAddress })
        assertEquals(47600, code.port)
        assertEquals(47601, code.pairPort)
        assertEquals("My Mac", code.name)
    }

    @Test
    fun `trims the same characters as Rust`() {
        for (space in "\u000B\u0085\u00A0\u2028\u3000") PairingCode.parse("$space$uri$space")
        for (other in "\u001C\u001F\u200B\uFEFF") {
            assertEquals(PairingCodeProblem.NotACode, problem("$other$uri"))
        }
    }

    @Test
    fun `refuses other text and other versions`() {
        assertEquals(PairingCodeProblem.NotACode, problem(""))
        assertEquals(PairingCodeProblem.NotACode, problem("https://example.com"))
        assertEquals(PairingCodeProblem.NotACode, problem(uri.replace("jackpilot", "JackPilot")))
        assertEquals(PairingCodeProblem.OtherVersion, problem(uri.replace("v=1", "v=2")))
        assertEquals(PairingCodeProblem.OtherVersion, problem(uri.replace("v=1", "v=01")))
    }

    @Test
    fun `refuses a code with a missing field`() {
        for (key in listOf("v", "f", "s", "a", "p", "q", "n")) {
            val text = uri.replace("?$key=", "?x=").replace("&$key=", "&x=")
            assertEquals(PairingCodeProblem.Damaged, problem(text), key)
        }
    }

    @Test
    fun `refuses damaged fields`() {
        assertDamaged(fingerprint, fingerprint.dropLast(1))
        assertDamaged(fingerprint, "$fingerprint=")
        assertDamaged(secret, Base64Url.encode(ByteArray(15)))
        assertDamaged(secret, Base64Url.encode(ByteArray(17)))
        for (port in listOf("", "+", "-1", "65536", "99999999999", " 47600", "0x10", "٤٧٦٠٠")) {
            assertDamaged("p=47600", "p=$port")
            assertDamaged("q=47601", "q=$port")
        }
        assertDamaged("&n=", "&n=*")
        // Not UTF-8.
        assertDamaged(uri.substringAfter("&n="), Base64Url.encode(byteArrayOf(-1)))
    }

    @Test
    fun `reads numbers as Rust does`() {
        assertEquals(47600, PairingCode.parse(uri.replace("p=47600", "p=+0047600")).port)
        assertEquals(0, PairingCode.parse(uri.replace("p=47600", "p=0")).port)
        assertEquals(65535, PairingCode.parse(uri.replace("p=47600", "p=65535")).port)
    }

    @Test
    fun `takes the first of a repeated field and ignores unknown ones`() {
        val code = PairingCode.parse("$uri&p=1&new=2&flag")
        assertEquals(47600, code.port)
    }

    @Test
    fun `only addresses are accepted, never host names`() {
        val wrong = listOf(
            "", "localhost", "mac.example", "192.0.2", "192.0.2.10.1", "092.0.2.10", "256.0.0.1",
            "192.0.2.10:1", "[fd00::1]", "fd00::1%en0", "fd00:::1", "fd00::1::2", ":", ":::", "fd00:",
            "1:2:3:4:5:6:7", "1:2:3:4:5:6:7:8:9", "1:2:3:4::5:6:7:8", "12345::", "::g",
            "192.0.2.10::", "::192.0.2", "1:2:3:4:5:6:7:192.0.2.10", "192.0.2.10,", ",fd00::1",
        )
        for (address in wrong) assertDamaged("a=192.0.2.10,fd00::1", "a=$address")
    }

    @Test
    fun `reads every way to write an IPv6 address`() {
        val addresses = mapOf(
            "::" to ByteArray(16),
            "::1" to ByteArray(16).also { it[15] = 1 },
            "FD00::" to ByteArray(16).also { it[0] = 0xfd.toByte() },
            "0:0:0:0:0:0:0:0001" to ByteArray(16).also { it[15] = 1 },
            "1:2:3:4:5:6:7::" to bytes(0, 1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 0, 7, 0, 0),
            "::ffff:192.0.2.10" to bytes(*IntArray(10), 0xff, 0xff, 192, 0, 2, 10),
            "1:2:3:4:5:6:192.0.2.10" to bytes(0, 1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 192, 0, 2, 10),
        )
        for ((text, expected) in addresses) {
            val code = PairingCode.parse(uri.replace("a=192.0.2.10,fd00::1", "a=$text"))
            assertContentEquals(expected, code.addresses.single().address, text)
        }
    }

    @Test
    fun `the secret stays out of text and errors`() {
        assertFalse(secret in PairingCode.parse(uri).toString())
        val error = assertFailsWith<PairingCodeException> { PairingCode.parse("$uri=".replace("p=", "x=")) }
        assertFalse(secret in error.toString())
    }

    private fun bytes(vararg values: Int) = ByteArray(values.size) { values[it].toByte() }

    private fun address(vararg values: Int) = InetAddress.getByAddress(bytes(*values))
}

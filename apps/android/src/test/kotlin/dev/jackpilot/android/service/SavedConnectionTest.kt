package dev.jackpilot.android.service

import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.PairingCode
import dev.jackpilot.core.session.AddressBook
import java.net.InetAddress
import java.time.Duration
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class SavedConnectionTest {
    private val preferences = FakePreferences()
    private val daemon = Fingerprint.ofKey(ByteArray(3))
    private val lan = InetAddress.getByAddress(byteArrayOf(192.toByte(), 168.toByte(), 7, 10))
    private val vpn = InetAddress.getByAddress(byteArrayOf(10, 77, 0, 1))
    private val saved = SavedConnection(
        daemon, AddressBook(listOf(lan), listOf(vpn, lan)), 47600, Duration.ofSeconds(120),
    )

    private fun code(addresses: String, port: Int = 47600) = PairingCode.parse(
        "jackpilot://pair?v=1&f=$daemon&s=AgICAgICAgICAgICAgICAg&a=$addresses&p=$port&q=47601&n=TWFj",
    )

    @Test
    fun `what was saved comes back`() {
        assertNull(SavedConnection.load(preferences))
        SavedConnection.save(preferences, saved)
        assertEquals(saved, SavedConnection.load(preferences))
    }

    @Test
    fun `anything that can't be read means not paired`() {
        val wrong = mapOf(
            "daemon" to listOf(null, "x", 7),
            "addresses" to listOf(null, "", "mac.local", "192.0.2.10", 7),
            "port" to listOf(null, 0, -1, 70_000, "47600", 47600L),
        )
        for ((key, values) in wrong) for (value in values) {
            SavedConnection.save(preferences, saved)
            preferences.values[key] = value
            assertNull(SavedConnection.load(preferences), "$key = $value")
        }
    }

    @Test
    fun `an interval that makes no sense is the usual one`() {
        val usual = saved.copy(pingInterval = DaemonClient.DEFAULT_PING_INTERVAL)
        for (value in listOf(null, 0L, -5L, Long.MAX_VALUE, "120")) {
            SavedConnection.save(preferences, saved)
            preferences.values["test_ping_seconds"] = value
            assertEquals(usual, SavedConnection.load(preferences), "$value")
        }
    }

    @Test
    fun `the secret of the code is not stored`() {
        val connection = assertNotNull(SavedConnection.of(code("192.168.7.10")))
        SavedConnection.save(preferences, connection)
        assertFalse(preferences.values.values.any { "AgICAg" in "$it" })
        assertEquals(setOf("daemon", "addresses", "port"), preferences.values.keys)
    }

    @Test
    fun `only a debug build takes the loopback address, and none a public one`() {
        val loopback = code("127.0.0.1")
        assertNull(SavedConnection.of(loopback, allowLoopback = false))
        val debug = assertNotNull(SavedConnection.of(loopback, allowLoopback = true))
        SavedConnection.save(preferences, debug)
        assertNull(SavedConnection.load(preferences, allowLoopback = false))
        assertEquals(debug, SavedConnection.load(preferences, allowLoopback = true))

        for (allowLoopback in listOf(false, true)) {
            assertNull(SavedConnection.of(code("192.0.2.10,2001:db8::10"), allowLoopback))
            val mixed = assertNotNull(SavedConnection.of(code("192.0.2.10,192.168.7.10"), allowLoopback))
            assertEquals(listOf(lan), mixed.addresses.all)
        }
        assertNull(SavedConnection.of(code("192.168.7.10", port = 0)))
    }

    @Test
    fun `a removal is remembered until the next pairing`() {
        SavedConnection.save(preferences, saved)
        assertFalse(SavedConnection.wasRemoved(preferences))
        SavedConnection.forget(preferences, removed = true)
        assertNull(SavedConnection.load(preferences))
        assertEquals(setOf("removed"), preferences.values.keys)
        assertTrue(SavedConnection.wasRemoved(preferences))

        SavedConnection.save(preferences, saved)
        assertFalse(SavedConnection.wasRemoved(preferences))
        SavedConnection.forget(preferences, removed = false)
        assertEquals(emptySet(), preferences.values.keys)
    }
}

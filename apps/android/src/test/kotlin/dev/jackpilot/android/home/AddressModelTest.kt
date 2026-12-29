package dev.jackpilot.android.home

import dev.jackpilot.android.R
import dev.jackpilot.core.parseIpAddress
import dev.jackpilot.core.session.TriedAddress
import java.net.InetAddress
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class AddressModelTest {
    private val tries = mutableListOf<Pair<InetAddress, (TriedAddress) -> Unit>>()
    private val model = AddressModel(allowLoopback = false) { address, onResult ->
        tries += address to onResult
    }

    private fun go(text: String) {
        model.type(text)
        model.go()
    }

    private fun answer(result: TriedAddress) = tries.last().second(result)

    @Test
    fun address_typed_by_hand_must_be_private() {
        model.open()
        val public = listOf(
            "192.0.2.10", "198.51.100.7", "2001:db8::10", "127.0.0.1", "::1", "0.0.0.0",
            // An IPv4 address in the clothes of IPv6, and one that needs the number of an interface.
            "::ffff:10.77.0.1", "fe80::1",
        )
        for (text in public) {
            go(text)
            assertEquals(R.string.address_not_private, model.problem, text)
        }
        // A name is never looked up.
        val none = listOf(
            "", "mac.local", "10.77.0", "10.77.0.1:7443", "[fd00::1]:7443", "https://10.77.0.1",
            "10.77.0.01", "10.77.0.1/24", "fd00::1%en0", "10.77.0.1 10.77.0.2",
        )
        for (text in none) {
            go(text)
            assertEquals(R.string.address_not_one, model.problem, text)
        }
        assertEquals(emptyList(), tries.map { it.first })
        assertFalse(model.isTrying)

        for (text in listOf("10.77.0.2", "192.168.7.20", "fd00::2", " 10.77.0.3\n")) {
            go(text)
            assertNull(model.problem, text)
            assertTrue(model.isTrying)
            assertEquals(parseIpAddress(text.trim()), tries.last().first)
            answer(TriedAddress.NoAnswer)
        }
        assertEquals(4, tries.size)
    }

    @Test
    fun `one try at a time, and its end is said`() {
        model.open()
        go("10.77.0.2")
        go("10.77.0.3")
        assertEquals(1, tries.size)
        assertEquals("10.77.0.2", model.text)

        answer(TriedAddress.NoAnswer)
        assertEquals(R.string.address_no_answer, model.problem)
        go("10.77.0.3")
        answer(TriedAddress.NotTried)
        assertEquals(R.string.address_not_tried, model.problem)

        // Another computer is said also to a person who has closed the sheet.
        go("10.77.0.3")
        model.dismiss()
        answer(TriedAddress.AnotherKey)
        assertTrue(model.isOpen)
        assertEquals(R.string.address_another_key, model.problem)

        for (connected in listOf(TriedAddress.Kept, TriedAddress.FoundElsewhere)) {
            model.open()
            go("10.77.0.4")
            answer(connected)
            assertFalse(model.isTrying)
            assertFalse(model.isOpen)
            assertEquals("", model.text)
        }
    }

    @Test
    fun `a late answer changes nothing once there is a connection`() {
        model.open()
        go("10.77.0.2")
        model.done()
        assertFalse(model.isTrying)
        answer(TriedAddress.AnotherKey)
        assertFalse(model.isOpen)
        assertNull(model.problem)
    }
}

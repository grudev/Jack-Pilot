package dev.jackpilot.core

import kotlin.test.Test
import kotlin.test.assertEquals

class IpAddressTest {
    @Test
    fun `writes addresses as Rust does`() {
        val texts = listOf(
            "192.0.2.10", "::", "::1", "fd00::", "2001:db8::10", "1:2:3:4:5:6:7:8",
            // The longest run of zeros, then the first one. A single zero is not shortened.
            "2001:db8:0:0:1::", "2001:db8::1:0:0:1", "2001:db8:0:1:1:1:1:1",
            "::ffff:192.0.2.10",
        )
        for (text in texts) assertEquals(text, formatIpAddress(checkNotNull(parseIpAddress(text))))
        assertEquals("2001:db8::a", formatIpAddress(checkNotNull(parseIpAddress("2001:0DB8:0::A"))))
    }
}

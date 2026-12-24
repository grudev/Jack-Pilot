package dev.jackpilot.core

import kotlin.test.Test
import kotlin.test.assertEquals

class ProtocolTest {
    // The daemon defines the same number in crates/proto; the two must change together.
    @Test
    fun protocolVersionMatchesTheDaemon() {
        assertEquals(1, PROTO)
    }
}

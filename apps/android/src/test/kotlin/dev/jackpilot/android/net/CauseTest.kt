package dev.jackpilot.android.net

import dev.jackpilot.core.parseIpAddress
import dev.jackpilot.core.session.LinkProblem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.OfflineReason
import java.time.Duration
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

/** Pretend networks, as [NetworkWatch] would report them. */
class CauseTest {
    private val lan = ip("192.168.7.10")
    private val inVpn = ip("10.77.0.1")
    private val mac = listOf(lan, inVpn)

    private val anywhere = listOf(route("0.0.0.0", 0), route("::", 0))
    private val mobile = PhoneNetwork(isVpn = false, anywhere + route("198.51.100.4", 30))
    private val home = PhoneNetwork(isVpn = false, anywhere + route("192.168.7.0", 24))
    private val vpn = PhoneNetwork(isVpn = true, listOf(route("10.77.0.0", 24)))

    private val silence = LinkState.Reconnecting(LinkProblem.Unreachable, Duration.ofSeconds(1))

    private fun ip(text: String) = checkNotNull(parseIpAddress(text))
    private fun route(to: String, prefix: Int) = Route(ip(to), prefix)
    private fun cause(state: LinkState, vararg networks: PhoneNetwork) =
        causeOf(state, networks.toList(), mac)

    @Test
    fun connection_vpn_needed_without_a_route_and_a_vpn() {
        assertEquals(Cause.VpnNeeded, cause(silence, mobile))
        // Also while the next try runs, and right after the connection has broken.
        assertEquals(Cause.VpnNeeded, cause(silence.copy(retryIn = null), mobile))
        assertEquals(Cause.VpnNeeded, cause(silence.copy(problem = LinkProblem.Lost), mobile))
        // A Wi-Fi somewhere else.
        val cafe = PhoneNetwork(isVpn = false, anywhere + route("203.0.113.0", 24))
        assertEquals(Cause.VpnNeeded, cause(silence, cafe, mobile))
        // The last bit counts: 192.168.7.10 is not in 192.168.7.8/31, but is in 192.168.7.8/29.
        fun near(prefix: Int) = PhoneNetwork(isVpn = false, listOf(route("192.168.7.8", prefix)))
        assertEquals(Cause.VpnNeeded, cause(silence, near(31)))
        assertEquals(Cause.MachineOffline, cause(silence, near(29)))

        // What isn't known decides nothing.
        val unknown = PhoneNetwork(isVpn = false, routes = null)
        assertEquals(Cause.NoAnswer, cause(silence, mobile, unknown))
        assertEquals(Cause.NoAnswer, causeOf(silence, null, mac))
        assertEquals(Cause.NoAnswer, causeOf(silence, listOf(mobile), emptyList()))
    }

    @Test
    fun connection_machine_offline_with_a_route_or_a_vpn() {
        assertEquals(Cause.MachineOffline, cause(silence, home))
        assertEquals(Cause.MachineOffline, cause(silence, mobile, vpn))
        assertEquals(Cause.MachineOffline, cause(silence, home, vpn))
        // A VPN counts whatever its routes are, and before Android has said them.
        assertEquals(Cause.MachineOffline, cause(silence, mobile, vpn.copy(routes = null)))
        // By IPv6 alone.
        val v6 = PhoneNetwork(isVpn = false, anywhere + route("fd00::", 64))
        assertEquals(Cause.MachineOffline, causeOf(silence, listOf(v6), listOf(ip("fd00::1"))))
        assertEquals(Cause.VpnNeeded, causeOf(silence, listOf(v6), listOf(ip("fd00:0:0:1::1"))))

        // It had answered a moment ago, so nobody can say that it is off.
        assertEquals(Cause.NoAnswer, cause(silence.copy(problem = LinkProblem.Lost), home))
    }

    @Test
    fun `no cause is named with a connection and while the first try runs`() {
        val firstInANewNetwork = LinkState.Reconnecting(problem = null, retryIn = null)
        for (state in listOf(LinkState.Live, LinkState.Connecting, firstInANewNetwork)) {
            assertNull(cause(state, mobile), "$state")
        }
    }

    @Test
    fun `what the Mac or a stranger said counts more than the networks`() {
        val expected = mapOf(
            LinkState.NotPaired to Cause.Removed,
            LinkState.WrongVersion to Cause.UpdateNeeded,
            LinkState.Offline(OfflineReason.NoNetwork) to Cause.NoNetwork,
            LinkState.Offline(OfflineReason.Off) to Cause.Off,
            silence.copy(problem = LinkProblem.WrongKey) to Cause.AnotherComputer,
            silence.copy(problem = LinkProblem.BadMessage) to Cause.BadMessage,
        )
        for ((state, cause) in expected) {
            for (network in listOf(mobile, home, vpn)) assertEquals(cause, cause(state, network))
        }
        assertEquals(Cause.NoNetwork, cause(silence))
    }
}

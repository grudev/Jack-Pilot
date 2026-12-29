package dev.jackpilot.android.net

import dev.jackpilot.core.session.LinkProblem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.OfflineReason
import java.net.InetAddress

/** Where a network leads: to every address that begins with the first [prefix] bits of [to]. */
data class Route(val to: InetAddress, val prefix: Int) {
    /** Never for a default route: it leads anywhere, so it says nothing about the Mac. */
    fun leadsTo(address: InetAddress): Boolean {
        val (mine, other) = to.address to address.address
        if (prefix == 0 || mine.size != other.size) return false
        return (0 until prefix).all { bit(mine, it) == bit(other, it) }
    }

    private fun bit(bytes: ByteArray, at: Int) = bytes[at / 8].toInt() shr (7 - at % 8) and 1
}

/**
 * A network that the phone has now.
 *
 * @property routes null while Android hasn't said
 */
data class PhoneNetwork(val isVpn: Boolean, val routes: List<Route>?)

/** Why there is no connection. */
enum class Cause {
    NoNetwork,

    /**
     * No VPN is on, and no network leads by itself to an address that is stored for the Mac. The Mac
     * can still be near, with a new address.
     */
    VpnNeeded,

    /** There is a way to the Mac, and nothing answered. */
    MachineOffline,

    /** Nothing answered, or the connection broke, and nobody knows more. */
    NoAnswer,

    /** What answered doesn't have the Mac's key. */
    AnotherComputer,

    /** The Mac answered with something that can't be right. */
    BadMessage,
    UpdateNeeded,
    Removed,

    /** Nothing is tried. */
    Off,
}

/**
 * Null with a connection, and while the first try runs: nobody knows then.
 *
 * @param networks null while Android hasn't said
 * @param addresses all that the Mac may have
 */
internal fun causeOf(
    state: LinkState,
    networks: List<PhoneNetwork>?,
    addresses: List<InetAddress>,
): Cause? = when (state) {
    LinkState.Live, LinkState.Connecting -> null
    LinkState.NotPaired -> Cause.Removed
    LinkState.WrongVersion -> Cause.UpdateNeeded
    is LinkState.Offline -> when (state.reason) {
        OfflineReason.Off -> Cause.Off
        OfflineReason.NoNetwork -> Cause.NoNetwork
        // About a session. The chat says it in its own way.
        OfflineReason.NoSuchSession -> null
    }
    is LinkState.Reconnecting -> when (state.problem) {
        // The first try in a new network.
        null -> null
        LinkProblem.WrongKey -> Cause.AnotherComputer
        LinkProblem.BadMessage -> Cause.BadMessage
        LinkProblem.Unreachable -> whyNoAnswer(networks, addresses)
        // Something had answered, so the Mac may well be there.
        LinkProblem.Lost ->
            whyNoAnswer(networks, addresses).takeIf { it != Cause.MachineOffline } ?: Cause.NoAnswer
    }
}

private fun whyNoAnswer(networks: List<PhoneNetwork>?, addresses: List<InetAddress>): Cause {
    if (networks == null) return Cause.NoAnswer
    fun leadsThere(network: PhoneNetwork) =
        network.routes.orEmpty().any { route -> addresses.any(route::leadsTo) }
    return when {
        networks.isEmpty() -> Cause.NoNetwork
        networks.any { it.isVpn || leadsThere(it) } -> Cause.MachineOffline
        addresses.isEmpty() || networks.any { it.routes == null } -> Cause.NoAnswer
        else -> Cause.VpnNeeded
    }
}

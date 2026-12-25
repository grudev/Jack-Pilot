package dev.jackpilot.core.session

import java.net.Inet4Address
import java.net.InetAddress

/**
 * Where the Mac may be. Store it as it is.
 *
 * @property pairing from the pairing code. They stay, in case the Mac's own list is ever wrong.
 * @property announced the last usable list from the Mac itself
 */
data class AddressBook(
    val pairing: List<InetAddress>,
    val announced: List<InetAddress> = emptyList(),
) {
    val all: List<InetAddress> get() = (announced + pairing).distinct()

    /**
     * With a new list from the Mac in place of the last one. Addresses that are not private are
     * left out, and if none is left, nothing changes.
     *
     * Only for a list that came over a connection whose key was checked.
     */
    fun learn(addresses: List<InetAddress>, allowLoopback: Boolean = false): AddressBook {
        val usable = addresses.filter { isPrivate(it, allowLoopback) }.distinct()
        return if (usable.isEmpty()) this else copy(announced = usable)
    }
}

/**
 * - IPv4: 10.0.0.0/8, 172.16.0.0/12 and 192.168.0.0/16 (RFC 1918), and 169.254.0.0/16 (link-local,
 *   for a cable without a router).
 * - IPv6: fc00::/7. Not fe80::/10: it needs the number of an interface, which the Mac can't know.
 * - Loopback only with [allowLoopback], for a debug build.
 *
 * Anything else is refused, also an IPv4 address written as IPv6.
 */
internal fun isPrivate(address: InetAddress, allowLoopback: Boolean): Boolean {
    if (address.isLoopbackAddress) return allowLoopback
    val bytes = address.address.map { it.toInt() and 0xff }
    val (first, second) = bytes
    if (address !is Inet4Address) return first and 0xfe == 0xfc
    return first == 10 ||
        (first == 172 && second in 16..31) ||
        (first == 192 && second == 168) ||
        (first == 169 && second == 254)
}

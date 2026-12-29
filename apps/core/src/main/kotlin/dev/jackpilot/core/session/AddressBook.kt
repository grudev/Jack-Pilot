package dev.jackpilot.core.session

import dev.jackpilot.core.PairingCode
import dev.jackpilot.core.formatIpAddress
import dev.jackpilot.core.parseIpAddress
import java.net.Inet4Address
import java.net.InetAddress

/**
 * Where the Mac may be. Store what [encode] returns.
 *
 * @property pairing from the pairing code. They stay, in case the Mac's own list is ever wrong.
 * @property announced the last usable list from the Mac itself
 * @property typed by a person, and the Mac has shown its key there. It stays until another one is.
 */
data class AddressBook(
    val pairing: List<InetAddress>,
    val announced: List<InetAddress> = emptyList(),
    val typed: InetAddress? = null,
) {
    val all: List<InetAddress> get() = (listOfNotNull(typed) + announced + pairing).distinct()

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

    /** The form that [decode] reads. */
    fun encode(): String = listOfNotNull(pairing, announced, typed?.let(::listOf))
        .joinToString(";") { it.joinToString(",", transform = ::formatIpAddress) }

    companion object {
        /**
         * From a pairing code, which can have any address in it: those that are not private are left
         * out. Null if none is left.
         */
        fun of(code: PairingCode, allowLoopback: Boolean = false): AddressBook? =
            usable(code.addresses, emptyList(), allowLoopback)

        /** Null if [text] is not from [encode], or if no private address is in it. */
        fun decode(text: String, allowLoopback: Boolean = false): AddressBook? {
            val lists = text.split(';').map { list ->
                if (list.isEmpty()) return@map emptyList()
                list.split(',').map { parseIpAddress(it) ?: return null }
            }
            if (lists.size > 3) return null
            val typed = lists.getOrNull(2)?.let { it.singleOrNull() ?: return null }
            val announced = lists.getOrElse(1) { emptyList() }
            return usable(lists[0], announced, allowLoopback, typed)
        }

        private fun usable(
            pairing: List<InetAddress>,
            announced: List<InetAddress>,
            allowLoopback: Boolean,
            typed: InetAddress? = null,
        ): AddressBook? {
            fun private(list: List<InetAddress>) =
                list.filter { isPrivate(it, allowLoopback) }.distinct()
            val kept = typed?.takeIf { isPrivate(it, allowLoopback) }
            return AddressBook(private(pairing), private(announced), kept)
                .takeIf { it.all.isNotEmpty() }
        }
    }
}

/**
 * - IPv4: 10.0.0.0/8, 172.16.0.0/12 and 192.168.0.0/16 (RFC 1918), 169.254.0.0/16 (link-local, for
 *   a cable without a router), and 100.64.0.0/10 (shared, RFC 6598), which some VPNs use.
 * - IPv6: fc00::/7. Not fe80::/10: it needs the number of an interface, which the Mac can't know.
 * - Loopback only with [allowLoopback], for a debug build.
 *
 * Anything else is refused, also an IPv4 address written as IPv6.
 */
fun isPrivate(address: InetAddress, allowLoopback: Boolean): Boolean {
    if (address.isLoopbackAddress) return allowLoopback
    val bytes = address.address.map { it.toInt() and 0xff }
    val (first, second) = bytes
    if (address !is Inet4Address) return first and 0xfe == 0xfc
    return first == 10 ||
        (first == 172 && second in 16..31) ||
        (first == 192 && second == 168) ||
        (first == 169 && second == 254) ||
        (first == 100 && second in 64..127)
}

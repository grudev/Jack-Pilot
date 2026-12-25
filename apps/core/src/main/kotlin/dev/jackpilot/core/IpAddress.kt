package dev.jackpilot.core

import java.net.Inet6Address
import java.net.InetAddress

/**
 * Reads an address in the forms the daemon reads. Java's own parser would look up anything else as
 * a host name, over the network. Null for anything that is not an address.
 */
internal fun parseIpAddress(text: String): InetAddress? =
    if (':' in text) parseIpv6(text) else parseIpv4(text)?.let(InetAddress::getByAddress)

private fun parseIpv4(text: String): ByteArray? {
    val parts = text.split('.')
    if (parts.size != 4) return null
    return ByteArray(4) { i ->
        val part = parts[i]
        val plain = part.length in 1..3 && part.all { it in '0'..'9' }
        // A leading zero means octal to some programs, so nobody can say which address it is.
        if (!plain || (part.length > 1 && part[0] == '0')) return null
        val number = part.toInt()
        if (number > 255) return null
        number.toByte()
    }
}

private fun parseIpv6(text: String): InetAddress? {
    val gap = text.indexOf("::")
    val bytes = if (gap < 0) {
        ipv6Groups(text, ipv4AtEnd = true)?.takeIf { it.size == 16 }
    } else {
        val head = ipv6Groups(text.substring(0, gap), ipv4AtEnd = false)
        val tail = ipv6Groups(text.substring(gap + 2), ipv4AtEnd = true)
        // The gap stands for at least one group.
        if (head == null || tail == null || head.size + tail.size > 14) {
            null
        } else {
            head + ByteArray(16 - head.size - tail.size) + tail
        }
    }
    // Not InetAddress.getByAddress, which turns ::ffff:192.0.2.10 into an IPv4 address.
    return bytes?.let { Inet6Address.getByAddress(null, it, -1) }
}

private fun ipv6Groups(text: String, ipv4AtEnd: Boolean): ByteArray? {
    if (text.isEmpty()) return ByteArray(0)
    val groups = text.split(':')
    var bytes = ByteArray(0)
    for ((i, group) in groups.withIndex()) {
        bytes += if (ipv4AtEnd && i == groups.lastIndex && '.' in group) {
            parseIpv4(group) ?: return null
        } else {
            val hex = group.length in 1..4 &&
                group.all { it in '0'..'9' || it in 'a'..'f' || it in 'A'..'F' }
            if (!hex) return null
            val number = group.toInt(16)
            byteArrayOf((number shr 8).toByte(), number.toByte())
        }
    }
    return bytes
}

/** The form the daemon writes. Java's own form of an IPv6 address has every zero in it. */
internal fun formatIpAddress(address: InetAddress): String {
    val bytes = address.address.map { it.toInt() and 0xff }
    if (bytes.size == 4) return bytes.joinToString(".")
    val groups = bytes.chunked(2) { (a, b) -> (a shl 8) or b }
    if (groups.take(5).all { it == 0 } && groups[5] == 0xffff) {
        return "::ffff:" + bytes.takeLast(4).joinToString(".")
    }
    fun hex(part: List<Int>) = part.joinToString(":") { it.toString(16) }
    // The longest run of zeros becomes "::", the first one if two are equal. A single zero stays.
    fun zerosFrom(start: Int) = groups.drop(start).takeWhile { it == 0 }.size
    val start = groups.indices.maxBy(::zerosFrom)
    val length = zerosFrom(start)
    if (length < 2) return hex(groups)
    return hex(groups.take(start)) + "::" + hex(groups.drop(start + length))
}

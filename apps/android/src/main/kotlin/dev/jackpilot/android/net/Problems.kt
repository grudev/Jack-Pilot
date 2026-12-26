package dev.jackpilot.android.net

import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.session.TransportProblem
import javax.net.ssl.SSLException

/**
 * What [error] means for the core.
 *
 * With TLS 1.3 the phone finishes the handshake before the Mac has looked at the phone's
 * certificate. So a refusal arrives later, as an alert in place of the first answer.
 *
 * @param proven the key that the other side has proved, see [ProvenKey]. Without one, a refusal is
 * worth nothing: anybody on the way can send an alert before that.
 * @param refusal the alert that means a refusal, see [ACCESS_DENIED]
 */
internal fun problemOf(
    error: Throwable,
    wasOpen: Boolean,
    proven: Fingerprint?,
    refusal: String = ACCESS_DENIED,
): TransportProblem {
    val errors = error.withCauses()
    return when {
        errors.any { it is WrongDaemonException } -> TransportProblem.WrongKey
        errors.any { it is MessageTooLargeException } -> TransportProblem.TooLarge
        proven != null && errors.any { it.isAlert(refusal) } -> TransportProblem.KeyRefused(proven)
        wasOpen -> TransportProblem.Broken
        else -> TransportProblem.Unreachable
    }
}

/** The key that a stranger has shown in place of the Mac's. Null if [error] is about something else. */
internal fun strangerIn(error: Throwable): Fingerprint? =
    error.withCauses().firstNotNullOfOrNull { (it as? WrongDaemonException)?.key }

/**
 * What the Mac sends to a key that it does not know, and to nothing else. After any other alert the
 * phone keeps its pairing: the Mac may only have a problem of its own, for example with its disk.
 */
internal const val ACCESS_DENIED = "access_denied"

/**
 * Java has no type for alerts, only text: `TLSV1_ALERT_ACCESS_DENIED` on Android,
 * `Received fatal alert: access_denied` elsewhere.
 */
private fun Throwable.isAlert(name: String): Boolean {
    val text = message.orEmpty()
    return this is SSLException && listOf("alert_", "received fatal alert: ")
        .any { text.contains(it + name, ignoreCase = true) }
}

/** Also the suppressed ones: after a failed write, OkHttp puts the alert there. */
private fun Throwable.withCauses(): Set<Throwable> {
    val found = LinkedHashSet<Throwable>()
    fun add(error: Throwable) {
        if (!found.add(error)) return
        error.cause?.let(::add)
        error.suppressed.forEach(::add)
    }
    add(this)
    return found
}

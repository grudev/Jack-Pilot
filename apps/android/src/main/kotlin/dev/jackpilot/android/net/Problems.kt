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
 */
internal fun problemOf(error: Throwable, wasOpen: Boolean, proven: Fingerprint?): TransportProblem {
    val errors = error.withCauses()
    return when {
        errors.any { it is WrongDaemonException } -> TransportProblem.WrongKey
        errors.any { it is MessageTooLargeException } -> TransportProblem.TooLarge
        proven != null && errors.any(::isRefusal) -> TransportProblem.KeyRefused(proven)
        wasOpen -> TransportProblem.Broken
        else -> TransportProblem.Unreachable
    }
}

/** The key that a stranger has shown in place of the Mac's. Null if [error] is about something else. */
internal fun strangerIn(error: Throwable): Fingerprint? =
    error.withCauses().firstNotNullOfOrNull { (it as? WrongDaemonException)?.key }

/**
 * The Mac sends `access_denied` to a key that it does not know. Java's own TLS server can only say
 * `certificate_unknown` for that. The other alerts about certificates are not here, because they
 * don't mean this: `certificate_required`, for example, says that no key was shown at all.
 *
 * Java has no type for alerts, only text: `TLSV1_ALERT_ACCESS_DENIED` on Android,
 * `Received fatal alert: access_denied` elsewhere.
 */
private val Refusal = Regex(
    "(alert_|received fatal alert: )(access_denied|certificate_unknown)",
    RegexOption.IGNORE_CASE,
)

private fun isRefusal(error: Throwable) =
    error is SSLException && Refusal.containsMatchIn(error.message.orEmpty())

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

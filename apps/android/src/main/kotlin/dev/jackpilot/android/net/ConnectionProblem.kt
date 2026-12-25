package dev.jackpilot.android.net

import java.net.ConnectException
import java.net.NoRouteToHostException
import java.net.SocketTimeoutException
import javax.net.ssl.SSLException

enum class ConnectionProblem {
    /** The server is not the Mac from the pairing code. Nothing was sent to it. */
    WrongDaemon,

    /** The Mac does not let this phone in. */
    Refused,

    Unreachable,

    /** Something else went wrong before the connection was ready. */
    Failed,

    /** The connection was ready, and then it broke. */
    Lost;

    internal companion object {
        /**
         * With TLS 1.3 the phone finishes the handshake before the Mac has looked at the phone's
         * certificate. So a refusal arrives later, as an alert in place of the first answer.
         */
        fun of(error: Throwable, wasOpen: Boolean): ConnectionProblem {
            val errors = error.withCauses()
            return when {
                errors.any { it is WrongDaemonException } -> WrongDaemon
                errors.any { it is SSLException && Refusal.containsMatchIn(it.message.orEmpty()) } ->
                    Refused
                wasOpen -> Lost
                errors.any { it.meansUnreachable() } -> Unreachable
                else -> Failed
            }
        }

        /**
         * Alerts from the other side about our certificate. Java has no type for them, only text:
         * `TLSV1_ALERT_ACCESS_DENIED` on Android, `Received fatal alert: access_denied` elsewhere.
         */
        private val Refusal = Regex(
            "(tlsv1_|alert_|received fatal alert: )" +
                "(access_denied|certificate_required|certificate_unknown|bad_certificate|unknown_ca)",
            RegexOption.IGNORE_CASE,
        )

        private fun Throwable.meansUnreachable() =
            this is ConnectException || this is NoRouteToHostException ||
                this is SocketTimeoutException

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
    }
}

package dev.jackpilot.android.net

import java.io.IOException
import java.net.SocketException
import javax.net.ssl.SSLException
import javax.net.ssl.SSLHandshakeException
import javax.net.ssl.SSLProtocolException
import kotlin.test.Test
import kotlin.test.assertEquals

class ConnectionProblemTest {
    private fun android(alert: String) = SSLProtocolException(
        "Read error: ssl=0x1: Failure in SSL library, usually a protocol error\n" +
            "error:10000419:SSL routines:OPENSSL_internal:$alert (external/boringssl/x.cc:1:0x1)",
    )

    @Test
    fun `alerts about our certificate mean refused`() {
        val alerts = listOf(
            "TLSV1_ALERT_ACCESS_DENIED",
            "TLSV1_CERTIFICATE_REQUIRED",
            "TLSV1_ALERT_CERTIFICATE_REQUIRED",
            "SSLV3_ALERT_CERTIFICATE_UNKNOWN",
        )
        for (alert in alerts) {
            assertEquals(
                ConnectionProblem.Refused,
                ConnectionProblem.of(android(alert), wasOpen = false),
                alert,
            )
        }
        val java = SSLHandshakeException("(access_denied) Received fatal alert: access_denied")
        assertEquals(ConnectionProblem.Refused, ConnectionProblem.of(java, wasOpen = false))
    }

    @Test
    fun `an alert behind a failed write still counts`() {
        val error = SocketException("Broken pipe")
        error.addSuppressed(IOException(android("TLSV1_ALERT_ACCESS_DENIED")))
        assertEquals(ConnectionProblem.Refused, ConnectionProblem.of(error, wasOpen = false))
    }

    @Test
    fun `other errors are not a refusal`() {
        val errors = listOf(
            android("TLSV1_ALERT_PROTOCOL_VERSION"),
            android("TLSV1_ALERT_DECRYPT_ERROR"),
            SSLException("access_denied"),
            SocketException("Connection reset"),
        )
        for (error in errors) {
            assertEquals(ConnectionProblem.Failed, ConnectionProblem.of(error, wasOpen = false))
            assertEquals(ConnectionProblem.Lost, ConnectionProblem.of(error, wasOpen = true))
        }
    }

    @Test
    fun `a wrong key is reported as such wherever it is`() {
        val error = SSLHandshakeException("x").apply { initCause(WrongDaemonException()) }
        assertEquals(ConnectionProblem.WrongDaemon, ConnectionProblem.of(error, wasOpen = false))
    }
}

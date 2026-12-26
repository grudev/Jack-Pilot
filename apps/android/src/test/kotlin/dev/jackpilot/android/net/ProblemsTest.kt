package dev.jackpilot.android.net

import dev.jackpilot.core.session.TransportProblem
import java.io.IOException
import java.net.SocketException
import javax.net.ssl.SSLException
import javax.net.ssl.SSLHandshakeException
import javax.net.ssl.SSLProtocolException
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import okhttp3.tls.HeldCertificate

class ProblemsTest {
    private val mac = HeldCertificate.Builder().build().certificate.keyFingerprint()

    private fun android(alert: String) = SSLProtocolException(
        "Read error: ssl=0x1: Failure in SSL library, usually a protocol error\n" +
            "error:10000419:SSL routines:OPENSSL_internal:$alert (external/boringssl/x.cc:1:0x1)",
    )

    private val refusals = listOf(
        android("TLSV1_ALERT_ACCESS_DENIED"),
        SSLHandshakeException("(access_denied) Received fatal alert: access_denied"),
        // OkHttp puts the alert behind a failed write.
        SocketException("Broken pipe").apply {
            addSuppressed(IOException(android("TLSV1_ALERT_ACCESS_DENIED")))
        },
    )

    @Test
    fun `an alert about our key means refused, also after the connection was open`() {
        for (error in refusals) for (wasOpen in listOf(false, true)) {
            val problem = problemOf(error, wasOpen, proven = mac)
            assertEquals<TransportProblem>(TransportProblem.KeyRefused(mac), problem, "$error")
        }
    }

    @Test
    fun `without a proved key it means nothing`() {
        for (error in refusals) {
            val problem = problemOf(error, wasOpen = false, proven = null)
            assertEquals<TransportProblem>(TransportProblem.Unreachable, problem, "$error")
        }
    }

    @Test
    fun `other errors are not a refusal`() {
        val errors = listOf(
            // The Mac has a problem of its own.
            android("SSLV3_ALERT_HANDSHAKE_FAILURE"),
            android("SSLV3_ALERT_CERTIFICATE_UNKNOWN"),
            SSLHandshakeException("(certificate_unknown) Received fatal alert: certificate_unknown"),
            // The phone has shown no key, or a broken one. That says nothing about the pairing.
            android("TLSV1_ALERT_CERTIFICATE_REQUIRED"),
            android("TLSV1_CERTIFICATE_REQUIRED"),
            android("SSLV3_ALERT_BAD_CERTIFICATE"),
            android("TLSV1_ALERT_PROTOCOL_VERSION"),
            android("TLSV1_ALERT_DECRYPT_ERROR"),
            SSLException("access_denied"),
            SocketException("Connection reset"),
        )
        for (error in errors) {
            val before = problemOf(error, wasOpen = false, proven = mac)
            assertEquals<TransportProblem>(TransportProblem.Unreachable, before, "$error")
            val after = problemOf(error, wasOpen = true, proven = mac)
            assertEquals<TransportProblem>(TransportProblem.Broken, after, "$error")
        }
    }

    @Test
    fun `a wrong key is reported as such wherever it is`() {
        val stranger = HeldCertificate.Builder().build().certificate.keyFingerprint()
        val error = SSLHandshakeException("x").apply { initCause(WrongDaemonException(stranger)) }
        assertEquals<TransportProblem>(
            TransportProblem.WrongKey,
            problemOf(error, wasOpen = false, proven = null),
        )
        assertEquals(stranger, strangerIn(error))
        assertNull(strangerIn(SSLHandshakeException("x")))
    }
}

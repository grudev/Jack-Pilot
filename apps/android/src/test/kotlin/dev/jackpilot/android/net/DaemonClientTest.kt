package dev.jackpilot.android.net

import dev.jackpilot.core.Fingerprint
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.time.Duration
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLEngine
import javax.net.ssl.SSLSocket
import javax.net.ssl.SSLSocketFactory
import javax.net.ssl.X509ExtendedTrustManager
import kotlin.concurrent.thread
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue
import mockwebserver3.MockResponse
import mockwebserver3.MockWebServer
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate

/** Real handshakes on the loopback interface, with Java's TLS in place of Android's. */
class DaemonClientTest {
    private val loopback = InetAddress.getByAddress(byteArrayOf(127, 0, 0, 1))
    private val mac = HeldCertificate.Builder().build()
    private val phone = HeldCertificate.Builder().build().toIdentity()
    private val server = MockWebServer()
    private val heard = Recorder()

    @AfterTest
    fun stop() = server.close()

    @Test
    fun `a message to the right Mac comes back`() {
        serve(allow = phone.fingerprint)
        val connection = connect(mac.certificate.keyFingerprint())
        assertEquals("open", heard.next())
        assertTrue(connection.send("hello"))
        assertEquals("message echo: hello", heard.next())
        connection.close()
        assertEquals("closed", heard.next())

        val request = server.takeRequest()
        assertEquals("/session/login-fix", request.url.encodedPath)
        val handshake = checkNotNull(request.handshake)
        assertEquals("TLSv1.3", handshake.tlsVersion.javaName)
        assertEquals(listOf(phone.certificate), handshake.peerCertificates)
        assertNull(request.headers["Cookie"])
    }

    @Test
    fun `nothing is sent to a server with another key`() {
        serve(allow = phone.fingerprint)
        val pinned = HeldCertificate.Builder().build().certificate.keyFingerprint()
        connect(pinned)
        assertEquals("WrongDaemon", heard.next())
        assertEquals(0, server.requestCount)
    }

    @Test
    fun `a Mac that does not know this phone refuses it`() {
        val stranger = HeldCertificate.Builder().build().toIdentity()
        serve(allow = phone.fingerprint)
        connect(mac.certificate.keyFingerprint(), stranger)
        assertEquals("Refused", heard.next())
        assertEquals(0, server.requestCount)
    }

    @Test
    fun `there is no fallback to TLS 1_2`() {
        serve(allow = phone.fingerprint, protocol = "TLSv1.2")
        connect(mac.certificate.keyFingerprint())
        assertEquals("Failed", heard.next())
        assertEquals(0, server.requestCount)
    }

    @Test
    fun `a redirect is not followed`() {
        serve(allow = phone.fingerprint, upgrade = false)
        connect(mac.certificate.keyFingerprint())
        assertEquals("Failed", heard.next())
        assertEquals(1, server.requestCount)
    }

    @Test
    fun `no server means unreachable`() {
        val free = ServerSocket(0, 1, loopback).use { it.localPort }
        connect(mac.certificate.keyFingerprint(), port = free)
        assertEquals("Unreachable", heard.next())
    }

    @Test
    fun `a server that hangs up without a reason is not called a refusal`() {
        ServerSocket(0, 1, loopback).use { silent ->
            thread { silent.accept().close() }
            connect(mac.certificate.keyFingerprint(), port = silent.localPort)
            assertEquals("Failed", heard.next())
        }
    }

    @Test
    fun `a connection that breaks later is lost`() {
        serve(allow = phone.fingerprint)
        val connection = connect(mac.certificate.keyFingerprint())
        assertEquals("open", heard.next())
        connection.cancel()
        assertEquals("Lost", heard.next())
    }

    @Test
    fun `the ping interval can be chosen`() {
        val daemon = mac.certificate.keyFingerprint()
        assertEquals(45_000, DaemonClient(phone).httpClient(daemon).pingIntervalMillis)
        val rare = DaemonClient(phone, Duration.ofSeconds(120))
        assertEquals(120_000, rare.httpClient(daemon).pingIntervalMillis)
    }

    private fun connect(
        daemon: Fingerprint,
        identity: PhoneIdentity = phone,
        port: Int = server.port,
    ) = DaemonClient(identity).connect(loopback, port, "/session/login-fix", daemon, heard)

    private fun serve(allow: Fingerprint, protocol: String = "TLSv1.3", upgrade: Boolean = true) {
        val keys = HandshakeCertificates.Builder().heldCertificate(mac).build().keyManager
        val tls = SSLContext.getInstance("TLS")
        tls.init(arrayOf(keys), arrayOf(AllowOne(allow)), null)
        server.useHttps(OnlyProtocol(protocol, tls.socketFactory))
        server.requireClientAuth()
        server.enqueue(
            if (upgrade) {
                MockResponse.Builder().webSocketUpgrade(Echo).build()
            } else {
                MockResponse.Builder().code(302).addHeader("Location", "/other").build()
            },
        )
        server.start(loopback, 0)
    }

    private fun HeldCertificate.toIdentity() = PhoneIdentity(keyPair.private, certificate)

    private object Echo : WebSocketListener() {
        override fun onMessage(webSocket: WebSocket, text: String) {
            webSocket.send("echo: $text")
        }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
            webSocket.close(code, reason)
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = Unit
    }

    private class Recorder : DaemonClient.Listener {
        private val events = LinkedBlockingQueue<String>()

        fun next(): String? = events.poll(10, TimeUnit.SECONDS)

        override fun onOpen() = events.put("open")
        override fun onMessage(text: String) = events.put("message $text")
        override fun onClosed() = events.put("closed")
        override fun onProblem(problem: ConnectionProblem, error: Throwable) =
            events.put(problem.name)
    }

    private class OnlyProtocol(
        private val protocol: String,
        private val real: SSLSocketFactory,
    ) : SSLSocketFactory() {
        // The only one that MockWebServer uses.
        override fun createSocket(s: Socket?, host: String?, port: Int, autoClose: Boolean): Socket =
            (real.createSocket(s, host, port, autoClose) as SSLSocket).apply {
                enabledProtocols = arrayOf(protocol)
            }

        override fun getDefaultCipherSuites(): Array<String> = real.defaultCipherSuites
        override fun getSupportedCipherSuites(): Array<String> = real.supportedCipherSuites
        override fun createSocket(h: String?, p: Int) = unused()
        override fun createSocket(h: String?, p: Int, l: InetAddress?, lp: Int) = unused()
        override fun createSocket(h: InetAddress?, p: Int) = unused()
        override fun createSocket(h: InetAddress?, p: Int, l: InetAddress?, lp: Int) = unused()

        private fun unused(): Socket = throw UnsupportedOperationException()
    }

    /** The Mac's side of the check: lets in one phone, by its key. */
    private class AllowOne(private val phone: Fingerprint) : X509ExtendedTrustManager() {
        private fun check(chain: Array<out X509Certificate>) {
            if (chain[0].keyFingerprint() == phone) return
            // Java's client sends its last handshake messages one by one, unlike Android's. If the
            // server hangs up in between, the client fails on a write and never reads the reason.
            Thread.sleep(200)
            throw CertificateException("unknown phone")
        }

        override fun checkClientTrusted(c: Array<out X509Certificate>, a: String) = check(c)
        override fun checkClientTrusted(c: Array<out X509Certificate>, a: String, s: Socket) =
            check(c)

        override fun checkClientTrusted(c: Array<out X509Certificate>, a: String, e: SSLEngine) =
            check(c)

        override fun checkServerTrusted(c: Array<out X509Certificate>, a: String) = refuse()
        override fun checkServerTrusted(c: Array<out X509Certificate>, a: String, s: Socket) =
            refuse()

        override fun checkServerTrusted(c: Array<out X509Certificate>, a: String, e: SSLEngine) =
            refuse()

        override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()

        private fun refuse(): Unit = throw CertificateException("not a client")
    }
}

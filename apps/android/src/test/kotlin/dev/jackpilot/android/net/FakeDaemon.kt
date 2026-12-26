package dev.jackpilot.android.net

import dev.jackpilot.core.Fingerprint
import java.net.InetAddress
import java.net.Socket
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CopyOnWriteArraySet
import java.util.concurrent.atomic.AtomicInteger
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLEngine
import javax.net.ssl.SSLSocket
import javax.net.ssl.SSLSocketFactory
import javax.net.ssl.X509ExtendedTrustManager
import mockwebserver3.Dispatcher
import mockwebserver3.MockResponse
import mockwebserver3.MockWebServer
import mockwebserver3.RecordedRequest
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate

val loopback: InetAddress = InetAddress.getByAddress(byteArrayOf(127, 0, 0, 1))

fun HeldCertificate.toIdentity() = PhoneIdentity(keyPair.private, certificate)

/**
 * What [FakeDaemon] sends in place of `access_denied`, which Java's TLS server can't send. Only a test
 * may take it for a refusal.
 */
const val JAVAS_REFUSAL = "certificate_unknown"

/**
 * A server with the daemon's TLS rules on the loopback interface, with Java's TLS: only the phones
 * in [paired] come in, by their key. What they get then is up to [answer].
 */
class FakeDaemon(
    mac: HeldCertificate,
    vararg phones: Fingerprint,
    protocol: String = "TLSv1.3",
    private val answer: (RecordedRequest) -> MockResponse,
) : AutoCloseable {
    val paired = CopyOnWriteArraySet(phones.toList())

    /** How many phones have shown a key. */
    val knocks = AtomicInteger()

    val server = MockWebServer()
    private val connections = ConcurrentLinkedQueue<Socket>()
    val port get() = server.port

    init {
        val keys = HandshakeCertificates.Builder().heldCertificate(mac).build().keyManager
        val tls = SSLContext.getInstance("TLS")
        tls.init(arrayOf(keys), arrayOf(OnlyPaired()), null)
        server.useHttps(OnlyProtocol(protocol, tls.socketFactory, connections::add))
        server.requireClientAuth()
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest) = answer(request)
        }
        server.start(loopback, 0)
    }

    /** As when the network is gone: without a goodbye in TLS or in the WebSocket. */
    fun breakAll() {
        while (true) (connections.poll() ?: return).close()
    }

    override fun close() = server.close()

    private inner class OnlyPaired : X509ExtendedTrustManager() {
        private fun check(chain: Array<out X509Certificate>) {
            knocks.incrementAndGet()
            if (chain[0].keyFingerprint() in paired) return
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

private class OnlyProtocol(
    private val protocol: String,
    private val real: SSLSocketFactory,
    private val onConnection: (Socket) -> Unit,
) : SSLSocketFactory() {
    // The only one that MockWebServer uses.
    override fun createSocket(s: Socket, host: String?, port: Int, autoClose: Boolean): Socket {
        onConnection(s)
        return (real.createSocket(s, host, port, autoClose) as SSLSocket).apply {
            enabledProtocols = arrayOf(protocol)
        }
    }

    override fun getDefaultCipherSuites(): Array<String> = real.defaultCipherSuites
    override fun getSupportedCipherSuites(): Array<String> = real.supportedCipherSuites
    override fun createSocket(h: String?, p: Int) = unused()
    override fun createSocket(h: String?, p: Int, l: InetAddress?, lp: Int) = unused()
    override fun createSocket(h: InetAddress?, p: Int) = unused()
    override fun createSocket(h: InetAddress?, p: Int, l: InetAddress?, lp: Int) = unused()

    private fun unused(): Socket = throw UnsupportedOperationException()
}

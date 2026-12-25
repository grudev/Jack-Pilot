package dev.jackpilot.android.net

import dev.jackpilot.core.Fingerprint
import java.net.InetAddress
import java.net.Proxy
import java.time.Duration
import java.util.concurrent.TimeUnit
import javax.net.ssl.HostnameVerifier
import javax.net.ssl.SSLContext
import okhttp3.ConnectionPool
import okhttp3.ConnectionSpec
import okhttp3.CookieJar
import okhttp3.HttpUrl
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.TlsVersion
import okhttp3.WebSocket
import okhttp3.WebSocketListener

/**
 * Opens WebSockets to a Mac over mutual TLS 1.3, where each side knows the other by its key.
 *
 * The [pingInterval] decides how soon a dead connection is noticed: after two of them at most,
 * while the phone is awake. Its clock stands still during sleep.
 */
class DaemonClient(
    private val identity: PhoneIdentity,
    private val pingInterval: Duration = DEFAULT_PING_INTERVAL,
) {
    /** Called on a background thread. After [onClosed] or [onProblem] nothing more comes. */
    interface Listener {
        fun onOpen()
        fun onMessage(text: String)
        fun onClosed()
        fun onProblem(problem: ConnectionProblem, error: Throwable)
    }

    /** Returns at once. [listener] hears how it went. */
    fun connect(
        address: InetAddress,
        port: Int,
        path: String,
        daemon: Fingerprint,
        listener: Listener,
    ): Connection {
        val url = HttpUrl.Builder()
            .scheme("https")
            // Never a name, so nothing is looked up, and TLS sends no server name in the clear.
            .host(checkNotNull(address.hostAddress))
            .port(port)
            .encodedPath(path)
            .build()
        val socket = httpClient(daemon)
            .newWebSocket(Request.Builder().url(url).build(), Events(listener))
        return Connection(socket)
    }

    class Connection internal constructor(private val socket: WebSocket) {
        /** False if the connection is closed or closing, or if too much is waiting to be sent. */
        fun send(text: String): Boolean = socket.send(text)

        fun close() {
            socket.close(NORMAL_CLOSE, null)
        }

        /** Drops the connection without a goodbye. The listener hears a problem. */
        fun cancel() = socket.cancel()
    }

    /**
     * A new client and TLS context for each connection. So there is no pooled connection and no TLS
     * session to resume that was checked against another key.
     */
    internal fun httpClient(daemon: Fingerprint): OkHttpClient {
        val trust = PinnedTrustManager(daemon)
        val tls = SSLContext.getInstance("TLSv1.3")
        tls.init(arrayOf(PhoneKeyManager(identity)), arrayOf(trust), null)
        val tls13 = ConnectionSpec.Builder(ConnectionSpec.RESTRICTED_TLS)
            .tlsVersions(TlsVersion.TLS_1_3)
            .build()
        return OkHttpClient.Builder()
            .sslSocketFactory(tls.socketFactory, trust)
            // Checks the key again in place of the host name, which says nothing here.
            .hostnameVerifier(sameKey(daemon))
            .connectionSpecs(listOf(tls13))
            .connectionPool(ConnectionPool(0, 1, TimeUnit.SECONDS))
            .retryOnConnectionFailure(false)
            .followRedirects(false)
            .followSslRedirects(false)
            .proxy(Proxy.NO_PROXY)
            .cookieJar(CookieJar.NO_COOKIES)
            .cache(null)
            // Finds a dead connection that never said goodbye.
            .pingInterval(pingInterval)
            .build()
    }

    private fun sameKey(daemon: Fingerprint) = HostnameVerifier { _, session ->
        session.peerCertificates.firstOrNull()?.let { Fingerprint.ofKey(it.publicKey.encoded) } ==
            daemon
    }

    private class Events(private val listener: Listener) : WebSocketListener() {
        @Volatile
        private var open = false

        override fun onOpen(webSocket: WebSocket, response: Response) {
            open = true
            listener.onOpen()
        }

        override fun onMessage(webSocket: WebSocket, text: String) = listener.onMessage(text)

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
            // Without an answer the connection would stay half open.
            webSocket.close(NORMAL_CLOSE, null)
        }

        override fun onClosed(webSocket: WebSocket, code: Int, reason: String) =
            listener.onClosed()

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) =
            listener.onProblem(ConnectionProblem.of(t, wasOpen = open), t)
    }

    companion object {
        val DEFAULT_PING_INTERVAL: Duration = Duration.ofSeconds(45)
        private const val NORMAL_CLOSE = 1000
    }
}

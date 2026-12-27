package dev.jackpilot.android.net

import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.session.Transport
import dev.jackpilot.core.session.TransportProblem
import java.net.InetAddress
import java.net.Proxy
import java.time.Duration
import java.util.concurrent.TimeUnit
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
 * @param pingInterval decides how soon a dead connection is noticed: after two of them at most,
 * while the phone is awake. Its clock stands still during sleep.
 * @param onError hears what is behind each [TransportProblem], on any thread. The messages can
 * contain addresses.
 * @param onPing hears each ping of the Mac and each reply to ours, with the path of the connection, on
 * the thread that reads it. The phone is awake then.
 * @param refusal only the tests change it, because Java's TLS server can't send the real one
 */
class DaemonClient(
    private val identity: PhoneIdentity,
    private val pingInterval: Duration = DEFAULT_PING_INTERVAL,
    private val refusal: String = ACCESS_DENIED,
    private val onPing: (path: String) -> Unit = {},
    private val onError: (TransportProblem, Throwable) -> Unit = { _, _ -> },
) : Transport {
    override fun open(
        address: InetAddress,
        port: Int,
        path: String,
        daemon: Fingerprint,
        listener: Transport.Listener,
    ): Transport.Connection {
        val url = HttpUrl.Builder()
            .scheme("https")
            // Never a name, so nothing is looked up, and TLS sends no server name in the clear.
            .host(checkNotNull(address.hostAddress))
            .port(port)
            .encodedPath(path)
            .build()
        val proven = ProvenKey(daemon)
        val socket = httpClient(daemon, proven) { onPing(path) }
            .newWebSocket(Request.Builder().url(url).build(), Events(proven, listener))
        return Connection(socket)
    }

    private class Connection(private val socket: WebSocket) : Transport.Connection {
        /** Also false if too much is waiting to be sent. */
        override fun send(text: String): Boolean = socket.send(text)

        override fun close() {
            socket.close(NORMAL_CLOSE, null)
        }

        override fun cancel() = socket.cancel()
    }

    /**
     * A new client and TLS context for each connection. So there is no pooled connection and no TLS
     * session to resume that was checked against another key.
     */
    internal fun httpClient(
        daemon: Fingerprint,
        proven: ProvenKey,
        onPing: () -> Unit = {},
    ): OkHttpClient {
        val trust = PinnedTrustManager(daemon)
        val tls = SSLContext.getInstance("TLSv1.3")
        tls.init(arrayOf(PhoneKeyManager(identity)), arrayOf(trust), null)
        val tls13 = ConnectionSpec.Builder(ConnectionSpec.RESTRICTED_TLS)
            .tlsVersions(TlsVersion.TLS_1_3)
            .build()
        return OkHttpClient.Builder()
            .sslSocketFactory(tls.socketFactory, trust)
            .hostnameVerifier(proven)
            .addInterceptor(MessageLimit(onPing))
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

    /** Synchronized, because OkHttp can report a failed write while another thread still reads. */
    private inner class Events(
        private val proven: ProvenKey,
        private val listener: Transport.Listener,
    ) : WebSocketListener() {
        private var isOpen = false
        private var isOver = false

        @Synchronized
        override fun onOpen(webSocket: WebSocket, response: Response) {
            if (isOver) return
            isOpen = true
            listener.onOpen(checkNotNull(proven.key))
        }

        @Synchronized
        override fun onMessage(webSocket: WebSocket, text: String) {
            if (!isOver) listener.onMessage(text)
        }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
            // Without an answer the connection would stay half open.
            webSocket.close(NORMAL_CLOSE, null)
        }

        @Synchronized
        override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
            if (isOver) return
            isOver = true
            listener.onClosed()
        }

        @Synchronized
        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
            if (isOver) return
            isOver = true
            val problem = problemOf(t, isOpen, proven.key, refusal)
            onError(problem, t)
            listener.onProblem(problem)
        }
    }

    companion object {
        /** The one place for it: a stored connection has one of its own only if a test set it. */
        val DEFAULT_PING_INTERVAL: Duration = Duration.ofSeconds(45)
        private const val NORMAL_CLOSE = 1000
    }
}

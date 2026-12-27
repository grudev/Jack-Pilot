package dev.jackpilot.android.net

import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.session.Transport
import dev.jackpilot.core.session.TransportProblem
import java.net.ServerSocket
import java.time.Duration
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue
import mockwebserver3.MockResponse
import mockwebserver3.SocketHandler
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.tls.HeldCertificate
import okio.BufferedSink
import okio.ByteString.Companion.encodeUtf8
import okio.Socket
import okio.buffer

/** Real handshakes on the loopback interface, with Java's TLS in place of Android's. */
class DaemonClientTest {
    private val mac = HeldCertificate.Builder().build()
    private val macKey = mac.certificate.keyFingerprint()
    private val phone = HeldCertificate.Builder().build().toIdentity()
    private val heard = Recorder()
    private val servers = mutableListOf<AutoCloseable>()

    @AfterTest
    fun stop() = servers.forEach { it.close() }

    @Test
    fun `a message to the right Mac comes back`() {
        val daemon = serve()
        val connection = open(daemon.port)
        assertEquals("open $macKey", heard.next())
        assertTrue(connection.send("hello"))
        assertEquals("message echo: hello", heard.next())
        connection.close()
        assertEquals("closed", heard.next())

        val request = daemon.server.takeRequest()
        assertEquals("/session/login-fix", request.url.encodedPath)
        val handshake = checkNotNull(request.handshake)
        assertEquals("TLSv1.3", handshake.tlsVersion.javaName)
        assertEquals(listOf(phone.certificate), handshake.peerCertificates)
        assertNull(request.headers["Cookie"])
        assertNull(request.headers["Sec-WebSocket-Extensions"])
    }

    @Test
    fun `pings and the replies to ours are heard, and messages are not taken for one`() {
        val pings = LinkedBlockingQueue<String>()
        val port = serveFrames {
            frame(TEXT, 2).writeUtf8("he")
            frame(PING or FINAL, 2).writeUtf8("hi")
            frame(MORE or FINAL, 3).writeUtf8("llo")
            frame(TEXT or FINAL, 3).writeUtf8("bye")
        }
        DaemonClient(phone, onPing = pings::add)
            .open(loopback, port, "/session/login-fix", macKey, heard)
        assertEquals("open $macKey", heard.next())
        assertEquals("message hello", heard.next())
        assertEquals("message bye", heard.next())
        assertEquals(listOf("/session/login-fix"), pings.toList())

        pings.clear()
        DaemonClient(phone, Duration.ofMillis(50), onPing = pings::add)
            .open(loopback, serve().port, "/control", macKey, heard)
        repeat(3) { assertEquals("/control", pings.poll(10, TimeUnit.SECONDS)) }
    }

    @Test
    fun `nothing is sent to a server with another key`() {
        val daemon = serve()
        open(daemon.port, HeldCertificate.Builder().build().certificate.keyFingerprint())
        assertEquals("WrongKey", heard.next())
        assertEquals(0, daemon.server.requestCount)
    }

    @Test
    fun `a Mac that does not know this phone refuses it`() {
        val daemon = serve()
        daemon.paired.clear()
        open(daemon.port)
        assertEquals("KeyRefused(daemon=$macKey)", heard.next())
        assertEquals(0, daemon.server.requestCount)
    }

    @Test
    fun `a refusal from somebody who has proved no key says nothing`() {
        ServerSocket(0, 1, loopback).use { stranger ->
            thread {
                stranger.accept().use {
                    it.getInputStream().read(ByteArray(4096))
                    // A fatal alert, access_denied. Nothing is encrypted yet.
                    it.getOutputStream().write(byteArrayOf(21, 3, 3, 0, 2, 2, 49))
                    it.getInputStream().read()
                }
            }
            val seen = LinkedBlockingQueue<String>()
            open(stranger.localPort) { seen += it.stackTraceToString() }
            assertEquals("Unreachable", heard.next())
            assertTrue("access_denied" in seen.remove(), "the alert was not read")
        }
    }

    @Test
    fun `a copy of the Mac's certificate is no proof of its key`() {
        val thief = HeldCertificate.Builder().build()
        val daemon = serve(HeldCertificate(thief.keyPair, mac.certificate))
        val proven = ProvenKey(macKey)
        val client = DaemonClient(phone).httpClient(macKey, proven)
        val request = Request.Builder().url("https://127.0.0.1:${daemon.port}/control").build()
        val error = runCatching { client.newCall(request).execute() }.exceptionOrNull()
        assertTrue("CertificateVerify" in checkNotNull(error).message.orEmpty(), "$error")
        assertNull(proven.key)

        open(daemon.port)
        assertEquals("Unreachable", heard.next())
        assertEquals(0, daemon.server.requestCount)
    }

    @Test
    fun `there is no fallback to TLS 1_2`() {
        val daemon = serve(protocol = "TLSv1.2")
        open(daemon.port)
        assertEquals("Unreachable", heard.next())
        assertEquals(0, daemon.server.requestCount)
    }

    @Test
    fun `a redirect is not followed`() {
        val daemon = serve {
            MockResponse.Builder().code(302).addHeader("Location", "/other").build()
        }
        open(daemon.port)
        assertEquals("Unreachable", heard.next())
        assertEquals(1, daemon.server.requestCount)
    }

    @Test
    fun `no server means unreachable`() {
        val free = ServerSocket(0, 1, loopback).use { it.localPort }
        open(free)
        assertEquals("Unreachable", heard.next())
    }

    @Test
    fun `a server that hangs up without a reason is not called a refusal`() {
        ServerSocket(0, 1, loopback).use { silent ->
            thread { silent.accept().close() }
            open(silent.localPort)
            assertEquals("Unreachable", heard.next())
        }
    }

    @Test
    fun `a connection that breaks later is broken, and nothing comes after that`() {
        val connection = open(serve().port)
        assertEquals("open $macKey", heard.next())
        connection.cancel()
        assertEquals("Broken", heard.next())
        assertFalse(connection.send("hello"))
        connection.close()
        assertNull(heard.next(millis = 300))
    }

    @Test
    fun `the ping interval can be chosen`() {
        fun DaemonClient.interval() = httpClient(macKey, ProvenKey(macKey)).pingIntervalMillis
        assertEquals(45_000, DaemonClient(phone).interval())
        assertEquals(120_000, DaemonClient(phone, Duration.ofSeconds(120)).interval())
    }

    @Test
    fun connection_refuses_a_message_over_the_limit() {
        val limit = 16 shl 20
        // Only the header, so a client that waits for the message waits forever.
        val port = serveFrames {
            frame(TEXT or FINAL, 5).writeUtf8("hello")
            frame(TEXT or FINAL, limit + 1L)
        }
        open(port)
        assertEquals("open $macKey", heard.next())
        assertEquals("message hello", heard.next())
        assertEquals("TooLarge", heard.next())

        // In parts, with a ping between them, which is not a part.
        val inParts = serveFrames {
            frame(TEXT, limit / 2L).write(ByteArray(limit / 2))
            frame(PING or FINAL, 0)
            frame(MORE, limit / 2L).write(ByteArray(limit / 2))
            frame(MORE or FINAL, 1)
        }
        open(inParts)
        assertEquals("open $macKey", heard.next())
        assertEquals("TooLarge", heard.next())

        for (length in listOf(Long.MAX_VALUE, -1)) {
            open(serveFrames { frame(TEXT or FINAL, length) })
            assertEquals("open $macKey", heard.next())
            assertEquals("TooLarge", heard.next())
        }
    }

    @Test
    fun `messages up to the limit arrive whole`() {
        val limit = 16 shl 20
        val text = "ü".repeat(limit / 2)
        val port = serveFrames {
            frame(TEXT or FINAL, limit.toLong()).writeUtf8(text)
            // The count begins anew.
            frame(TEXT, 300).writeUtf8("a".repeat(300))
            frame(PING or FINAL, 2).writeUtf8("hi")
            frame(MORE or FINAL, 70_000).writeUtf8("b".repeat(70_000))
            frame(TEXT or FINAL, limit.toLong()).writeUtf8(text)
        }
        open(port)
        assertEquals("open $macKey", heard.next())
        assertTrue(heard.next() == "message $text")
        assertEquals("message " + "a".repeat(300) + "b".repeat(70_000), heard.next())
        assertTrue(heard.next() == "message $text")
    }

    @Test
    fun `compression that nobody asked for is refused`() {
        open(serveFrames("permessage-deflate") { frame(TEXT or FINAL, 5).writeUtf8("hello") })
        assertEquals("Unreachable", heard.next())
    }

    private fun open(
        port: Int,
        daemon: Fingerprint = macKey,
        onError: (Throwable) -> Unit = {},
    ): Transport.Connection = DaemonClient(phone, refusal = JAVAS_REFUSAL) { _, e -> onError(e) }
        .open(loopback, port, "/session/login-fix", daemon, heard)

    private fun serve(
        mac: HeldCertificate = this.mac,
        protocol: String = "TLSv1.3",
        answer: () -> MockResponse = { MockResponse.Builder().webSocketUpgrade(Echo).build() },
    ) = FakeDaemon(mac, phone.fingerprint, protocol = protocol) { answer() }.also { servers += it }

    /** Writes frames by hand, because OkHttp's own server refuses to send what is tested here. */
    private fun serveFrames(extension: String? = null, write: BufferedSink.() -> Unit): Int {
        val daemon = FakeDaemon(mac, phone.fingerprint) { request ->
            val key = request.headers["Sec-WebSocket-Key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
            MockResponse.Builder()
                .code(101)
                .setHeader("Upgrade", "websocket")
                .setHeader("Connection", "Upgrade")
                .setHeader("Sec-WebSocket-Accept", key.encodeUtf8().sha1().base64())
                .apply { extension?.let { setHeader("Sec-WebSocket-Extensions", it) } }
                .socketHandler(
                    object : SocketHandler {
                        // The client may hang up in the middle, and that is what is tested.
                        override fun handle(socket: Socket) {
                            runCatching { socket.sink.buffer().apply(write).flush() }
                            runCatching { socket.source.buffer().readByteArray() }
                        }
                    },
                )
                .build()
        }
        servers += daemon
        return daemon.port
    }

    private fun BufferedSink.frame(first: Int, length: Long): BufferedSink {
        writeByte(first)
        when (length) {
            in 0..125 -> writeByte(length.toInt())
            in 126..0xffff -> writeByte(126).writeShort(length.toInt())
            else -> writeByte(127).writeLong(length)
        }
        return this
    }

    private object Echo : WebSocketListener() {
        override fun onMessage(webSocket: WebSocket, text: String) {
            webSocket.send("echo: $text")
        }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
            webSocket.close(code, reason)
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = Unit
    }

    private class Recorder : Transport.Listener {
        private val events = LinkedBlockingQueue<String>()

        fun next(millis: Long = 10_000): String? = events.poll(millis, TimeUnit.MILLISECONDS)

        override fun onOpen(daemon: Fingerprint) = events.put("open $daemon")
        override fun onMessage(text: String) = events.put("message $text")
        override fun onClosed() = events.put("closed")
        override fun onProblem(problem: TransportProblem) = events.put("$problem")
    }

    private companion object {
        const val FINAL = 0x80
        const val MORE = 0
        const val TEXT = 1
        const val PING = 9
    }
}

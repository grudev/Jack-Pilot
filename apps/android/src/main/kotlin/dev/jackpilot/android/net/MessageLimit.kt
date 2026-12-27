package dev.jackpilot.android.net

import java.io.IOException
import java.net.ProtocolException
import okhttp3.Interceptor
import okhttp3.Response
import okio.Buffer
import okio.Socket
import okio.Source
import okio.Timeout
import okio.buffer

/** What the Mac may send in one message, counted before it is decoded: see `fixtures/README.md`. */
internal const val MAX_MESSAGE = 16L shl 20

internal class MessageTooLargeException : IOException("the message is over the limit")

/**
 * Ends a connection whose server announces a message over [MAX_MESSAGE]. OkHttp has no limit of its
 * own, and would collect all of it.
 *
 * The length is in front of the data, so nothing of a frame that is too much is passed on. That
 * leaves a message within the limit: up to 16 MiB, and its text next to it while it is decoded.
 *
 * @param onPing hears each ping from the server and each reply to one of ours, on the thread that
 * reads. OkHttp keeps them to itself.
 */
internal class MessageLimit(private val onPing: () -> Unit = {}) : Interceptor {
    override fun intercept(chain: Interceptor.Chain): Response {
        val response = chain.proceed(chain.request().newBuilder().removeHeader(EXTENSIONS).build())
        // Without one it is no WebSocket, and OkHttp ends it.
        val socket = response.socket ?: return response
        if (response.header(EXTENSIONS) != null) {
            socket.cancel()
            throw ProtocolException("the server uses an extension that nobody asked for")
        }
        return response.newBuilder().socket(LimitedSocket(socket, onPing)).build()
    }

    private companion object {
        /** OkHttp offers compression by itself. A small message could then become one of any size. */
        const val EXTENSIONS = "Sec-WebSocket-Extensions"
    }
}

private class LimitedSocket(private val real: Socket, onPing: () -> Unit) : Socket {
    override val source: Source = LimitedSource(real.source, onPing)
    override val sink get() = real.sink
    override fun cancel() = real.cancel()
}

/** Passes WebSocket frames (RFC 6455, 5.2) on as they are, and reads only their lengths. */
private class LimitedSource(source: Source, private val onPing: () -> Unit) : Source {
    private val source = source.buffer()

    /** What is left of the current frame, with its header. */
    private var frameLeft = 0L

    /** A message can come in any number of frames. */
    private var messageSize = 0L

    override fun read(sink: Buffer, byteCount: Long): Long {
        if (frameLeft == 0L) {
            // At the end there is no frame, and the read below says so.
            frameLeft = if (source.request(2)) nextFrame() else Long.MAX_VALUE
        }
        val count = source.read(sink, minOf(byteCount, frameLeft))
        if (count > 0) frameLeft -= count
        return count
    }

    /** The size of the frame that begins here. */
    private fun nextFrame(): Long {
        val header = source.peek()
        val first = header.readByte().toInt()
        val (headerSize, length) = when (val short = header.readByte().toInt() and 0x7f) {
            126 -> 4L to (header.readShort().toLong() and 0xffff)
            127 -> 10L to header.readLong()
            else -> 2L to short.toLong()
        }
        // A ping can come between two parts of a message, and OkHttp limits it itself.
        val isControl = first and 0x08 != 0
        val sizeBefore = if (isControl) 0 else messageSize
        if (length !in 0..MAX_MESSAGE - sizeBefore) throw MessageTooLargeException()
        if (!isControl) {
            val isFinal = first and 0x80 != 0
            messageSize = if (isFinal) 0 else sizeBefore + length
        }
        if (first and 0x0f in PING..PONG) onPing()
        return headerSize + length
    }

    override fun timeout(): Timeout = source.timeout()
    override fun close() = source.close()

    private companion object {
        const val PING = 0x9
        const val PONG = 0xA
    }
}

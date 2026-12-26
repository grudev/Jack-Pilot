package dev.jackpilot.android.chat

import dev.jackpilot.core.chat.Ref
import dev.jackpilot.core.chat.TextStore
import java.io.File
import java.io.IOException
import java.io.RandomAccessFile
import java.nio.ByteBuffer

/**
 * One file for each text, two bytes for each character, so that a part of it can be read without the
 * rest, and half a pair of surrogates stays what it was.
 */
internal class FileTexts(private val folder: File) : TextStore {
    // A full disk must not end the app: what can't be read back is just short.
    override fun put(key: String, text: String): Ref {
        try {
            folder.mkdirs()
            val bytes = ByteBuffer.allocate(text.length * 2)
            bytes.asCharBuffer().put(text)
            File(folder, key).writeBytes(bytes.array())
        } catch (_: IOException) {
        }
        return Ref(key, text.length)
    }

    override fun read(ref: Ref, from: Int, count: Int): String = try {
        RandomAccessFile(File(folder, ref.key), "r").use { file ->
            val length = minOf(count.toLong(), file.length() / 2 - from).coerceAtLeast(0).toInt()
            val bytes = ByteArray(length * 2)
            file.seek(from * 2L)
            file.readFully(bytes)
            ByteBuffer.wrap(bytes).asCharBuffer().toString()
        }
    } catch (_: IOException) {
        ""
    }

    fun delete() {
        folder.deleteRecursively()
    }
}

package dev.jackpilot.android.connect

import android.content.ContentValues
import android.content.Context
import android.os.Environment
import android.provider.MediaStore
import java.io.IOException
import java.time.LocalDateTime
import java.time.format.DateTimeFormatter

/** Puts a copy into the phone's Downloads, which needs no permission. Returns its name. */
fun saveToDownloads(context: Context, content: ByteArray): String {
    val time = LocalDateTime.now().format(DateTimeFormatter.ofPattern("yyyyMMdd-HHmmss"))
    val name = "jack-pilot-connection-$time.txt"
    val values = ContentValues().apply {
        put(MediaStore.MediaColumns.DISPLAY_NAME, name)
        put(MediaStore.MediaColumns.MIME_TYPE, "text/plain")
        put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS)
    }
    val resolver = context.contentResolver
    val file = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
        ?: throw IOException("no place in Downloads")
    val out = resolver.openOutputStream(file) ?: throw IOException("cannot write to Downloads")
    out.use { it.write(content) }
    return name
}

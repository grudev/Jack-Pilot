package dev.jackpilot.android.pairing

import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import java.nio.ByteBuffer

/** Finds a QR code in the pictures of a camera, whichever way up it is. For one thread. */
internal class QrReader {
    private val reader = QRCodeReader()
    private val hints = mapOf(DecodeHintType.TRY_HARDER to true)
    private var bytes = ByteArray(0)

    /**
     * @param brightness the first plane of a `YUV_420_888` picture: one byte for each pixel
     * @param rowStride how far apart the rows are, which can be more than [width]. The last row may
     * end without the padding.
     * @return the text of the code, or null if there is none that can be read
     */
    fun read(brightness: ByteBuffer, width: Int, height: Int, rowStride: Int): String? {
        if (bytes.size != rowStride * height) bytes = ByteArray(rowStride * height)
        brightness.get(bytes, 0, minOf(bytes.size, brightness.remaining()))
        val picture = PlanarYUVLuminanceSource(
            bytes, rowStride, height, 0, 0, width, height, /* reverseHorizontal = */ false,
        )
        return try {
            reader.decode(BinaryBitmap(HybridBinarizer(picture)), hints).text
        } catch (_: ReaderException) {
            null
        }
    }
}

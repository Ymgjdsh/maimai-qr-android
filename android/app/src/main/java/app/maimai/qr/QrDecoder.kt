package app.maimai.qr

import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.RGBLuminanceSource
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import com.google.zxing.qrcode.QRCodeWriter

object QrDecoder {
    const val FIXTURE = "SGWCMAID_OFFLINE_FIXTURE_ONLY"
    const val MAX_BYTES = 8 * 1024 * 1024

    fun decode(pixels: IntArray, width: Int, height: Int): String {
        val luminance = RGBLuminanceSource(width, height, pixels)
        for (source in listOf(luminance, luminance.invert())) {
            val result = runCatching {
                QRCodeReader().decode(BinaryBitmap(HybridBinarizer(source)),
                    mapOf(DecodeHintType.TRY_HARDER to true)).text
            }.getOrNull()
            if (result != null) return result
        }
        error("QR not detected")
    }

    fun isGamePayload(text: String) =
        text.length in 9..4096 && text.startsWith("SGWCMAID") &&
            text.none { it.isISOControl() }

    fun samplePixels(size: Int): IntArray {
        val matrix = QRCodeWriter().encode(FIXTURE, BarcodeFormat.QR_CODE, size, size)
        return IntArray(size * size) { position ->
            if (matrix[position % size, position / size]) 0xff000000.toInt() else -1
        }
    }
}

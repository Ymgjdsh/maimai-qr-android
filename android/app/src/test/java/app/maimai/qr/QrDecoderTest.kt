package app.maimai.qr

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class QrDecoderTest {
    @Test fun readsOfflineGameQrInBothPolarities() {
        val size = 384
        val pixels = QrDecoder.samplePixels(size)
        val inverted = pixels.map { it xor 0x00ffffff }.toIntArray()
        assertEquals(QrDecoder.FIXTURE, QrDecoder.decode(pixels, size, size))
        assertEquals(QrDecoder.FIXTURE, QrDecoder.decode(inverted, size, size))
        assertTrue(QrDecoder.isGamePayload(QrDecoder.FIXTURE))
    }

    @Test fun onlyExpectedGamePayloadBecomesCopyable() {
        assertFalse(QrDecoder.isGamePayload("https://example.invalid"))
        assertFalse(QrDecoder.isGamePayload("SGWCMAID\n"))
        assertFalse(QrDecoder.isGamePayload("SGWCMAID"))
    }
}

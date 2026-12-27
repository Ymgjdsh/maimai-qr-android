package app.maimai.qr

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Rect
import android.graphics.RectF
import android.view.View
import kotlin.math.min
import kotlin.math.roundToInt

/** The supplied bronze pass art, with its example fields removed and the live image layered on top. */
internal class DxPassCard(context: Context) : View(context) {
    private val art by lazy {
        BitmapFactory.decodeResource(resources, R.drawable.dxpass_bronze_art)
    }
    private val artPaint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG)
    private val qrPaint = Paint()
    private val nativeArt = Rect(0, 0, CARD_WIDTH, CARD_HEIGHT)
    private val card = RectF()
    private val qrArea = RectF()
    private var image: Bitmap? = null

    init { visibility = GONE }

    fun show(bitmap: Bitmap?, valid: Boolean, sample: Boolean) {
        image = bitmap
        contentDescription = when {
            sample -> "DXPASS 与本地二维码"
            valid -> "DXPASS 舞萌登录二维码"
            else -> "DXPASS 候选原图"
        }
        visibility = if (bitmap == null) GONE else VISIBLE
        invalidate()
    }

    fun clear() = show(null, false, false)

    override fun onMeasure(widthMeasureSpec: Int, heightMeasureSpec: Int) {
        val maxWidth = MeasureSpec.getSize(widthMeasureSpec)
        val desiredWidth = min(maxWidth, (244 * resources.displayMetrics.density).roundToInt())
        val measuredWidth = resolveSize(desiredWidth, widthMeasureSpec)
        val desiredHeight = (measuredWidth * CARD_ASPECT).roundToInt()
        setMeasuredDimension(measuredWidth, resolveSize(desiredHeight, heightMeasureSpec))
    }

    override fun onDraw(canvas: Canvas) {
        val picture = image ?: return
        val scale = min(width / CARD_WIDTH.toFloat(), height / CARD_HEIGHT.toFloat())
        val left = (width - CARD_WIDTH * scale) / 2f
        val top = (height - CARD_HEIGHT * scale) / 2f
        card.set(left, top, left + CARD_WIDTH * scale, top + CARD_HEIGHT * scale)
        canvas.drawBitmap(art, nativeArt, card, artPaint)

        // Keep a white quiet margin, preserve proportions, and never cover any QR pixels.
        val x = left + 182 * scale
        val y = top + 414 * scale
        val fit = 96 * scale / maxOf(picture.width, picture.height)
        val halfWidth = (picture.width * fit) / 2f
        val halfHeight = (picture.height * fit) / 2f
        qrArea.set(x - halfWidth, y - halfHeight, x + halfWidth, y + halfHeight)
        canvas.drawBitmap(picture, null, qrArea, qrPaint)
    }

    private companion object {
        const val CARD_WIDTH = 235
        const val CARD_HEIGHT = 497
        const val CARD_ASPECT = CARD_HEIGHT.toFloat() / CARD_WIDTH
    }
}

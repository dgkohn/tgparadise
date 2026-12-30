package com.example.tgparadise.presentation

import android.app.Activity
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.RectF
import android.graphics.Typeface
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioTrack
import android.os.Build
import android.os.Bundle
import android.os.Process
import android.os.SystemClock
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import android.view.HapticFeedbackConstants
import android.view.InputDevice
import android.view.MotionEvent
import android.view.View
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.WindowManager
import android.widget.FrameLayout
import com.capybara.android.EmulatorBridge
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min

class MainActivity : Activity() {
    private lateinit var screen: EmulatorView
    private var audio: BuzzerAudio? = null
    private val fbScratch = IntArray(LCD_PIXELS)
    private val audioScratch = ShortArray(AUDIO_SCRATCH_SAMPLES)
    private var initialized = false
    private var rotaryRemainder = 0f
    private var emulationThread: Thread? = null
    private var lastEmulationNanos = 0L

    @Volatile
    private var running = false

    // Steps the core off the UI thread; the native side serializes all JNI calls with one mutex,
    // so input and saveNow() from other threads are safe.
    private fun startEmulation() {
        if (emulationThread != null) return
        running = true
        emulationThread = Thread({
            Process.setThreadPriority(Process.THREAD_PRIORITY_MORE_FAVORABLE)
            while (running) {
                val frameStart = SystemClock.elapsedRealtimeNanos()
                val deltaMs = (frameStart - lastEmulationNanos) / 1_000_000L
                if (deltaMs > 0L) {
                    lastEmulationNanos += deltaMs * 1_000_000L
                    EmulatorBridge.stepFrame(deltaMs)
                    if (EmulatorBridge.copyFramebuffer(fbScratch)) {
                        screen.submitFrame(fbScratch)
                    }
                    val audioCount = EmulatorBridge.drainAudio(audioScratch)
                    audio?.write(audioScratch, audioCount)
                }
                val sleepMs =
                    (FRAME_INTERVAL_NANOS - (SystemClock.elapsedRealtimeNanos() - frameStart)) / 1_000_000L
                if (sleepMs > 0L) {
                    try {
                        Thread.sleep(sleepMs)
                    } catch (_: InterruptedException) {
                        break
                    }
                }
            }
        }, "emulator").also { it.start() }
    }

    private fun stopEmulation() {
        running = false
        emulationThread?.let {
            it.interrupt()
            it.join()
        }
        emulationThread = null
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        val firmware = assets.open("Tamagotchi_Planets.bin").use { it.readBytes() }
        val key = assets.open("Tamagotchi_Planets.key")
            .bufferedReader(Charsets.UTF_8).use { it.readText().trim() }
        EmulatorBridge.init(firmware, key, filesDir.absolutePath)
        lastEmulationNanos = SystemClock.elapsedRealtimeNanos()
        audio = BuzzerAudio.create(this)
        initialized = true

        screen = EmulatorView(this)
        if (EmulatorBridge.copyFramebuffer(fbScratch)) {
            screen.submitFrame(fbScratch)
        }
        setContentView(screen)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        window.setDecorFitsSystemWindows(false)
        window.insetsController?.apply {
            hide(WindowInsets.Type.statusBars() or WindowInsets.Type.navigationBars())
            systemBarsBehavior = WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        }
        screen.requestFocus()
    }

    override fun onResume() {
        super.onResume()
        if (initialized) {
            screen.requestFocus()
            startEmulation()
        }
    }

    override fun onPause() {
        try {
            if (initialized) {
                stopEmulation()
                audio?.pause()
                screen.releaseInputs()
                rotaryRemainder = 0f
                EmulatorBridge.saveNow()
            }
        } finally {
            super.onPause()
        }
    }

    override fun onDestroy() {
        audio?.release()
        audio = null
        super.onDestroy()
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean {
        if (initialized && event.action == MotionEvent.ACTION_SCROLL &&
            event.isFromSource(InputDevice.SOURCE_ROTARY_ENCODER)
        ) {
            rotaryRemainder += event.getAxisValue(MotionEvent.AXIS_SCROLL)
            while (abs(rotaryRemainder) >= 1f) {
                val step = if (rotaryRemainder > 0f) 1 else -1
                EmulatorBridge.turnDial(step)
                rotaryRemainder -= step
            }
            return true
        }
        return super.onGenericMotionEvent(event)
    }

    private companion object {
        const val FRAME_INTERVAL_NANOS = 16_666_667L
        const val LCD_PIXELS = 128 * 128
        const val AUDIO_SCRATCH_SAMPLES = 24_000
    }
}

private class EmulatorView(context: Context) : FrameLayout(context) {
    private val backgroundSource: Bitmap? = runCatching {
        context.assets.open("neon_background.png").use(BitmapFactory::decodeStream)
    }.getOrNull()
    private var faceplateBitmap: Bitmap? = null
    private val bgPaint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG)
    private val pressedPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = Color.argb(90, 0, 0, 0)
    }
    private val labelPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        color = Color.rgb(20, 26, 70)
        typeface = Typeface.DEFAULT_BOLD
        textAlign = Paint.Align.CENTER
        setShadowLayer(1.5f, 0f, 1f, Color.argb(120, 255, 255, 255))
    }
    private val vibrator: Vibrator? = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
        context.getSystemService(VibratorManager::class.java)?.defaultVibrator
    } else {
        @Suppress("DEPRECATION")
        context.getSystemService(Vibrator::class.java)
    }
    private val clickEffect = VibrationEffect.createPredefined(VibrationEffect.EFFECT_CLICK)
    private val bgBounds = RectF()
    private val lcdBounds = RectF()
    private val buttonX = FloatArray(3)
    private val buttonY = FloatArray(3)
    private val buttonRadius = FloatArray(3)
    private val minHitRadius = 28f * resources.displayMetrics.density
    private val heldButtons = mutableMapOf<Int, Int>()
    private val buttonCounts = IntArray(4)
    private val lcdPointers = mutableMapOf<Int, LcdPointer>()
    private val dragStep = 24f * resources.displayMetrics.density
    private val longPressSlop = 8f * resources.displayMetrics.density
    private var safeLeft = 0
    private var safeTop = 0
    private var safeRight = 0
    private var safeBottom = 0

    private class LcdPointer(
        val startX: Float,
        val startY: Float,
        var lastDragY: Float,
        var longPressRunnable: Runnable? = null,
        var dialPressed: Boolean = false,
    )

    // Separate child view so LCD frame updates only redraw the small 234x234 LCD
    // region without redrawing the 480x480 faceplate or shadowed button labels.
    private val lcdView = LcdView(context)

    init {
        setWillNotDraw(false)
        isFocusable = true
        isFocusableInTouchMode = true
        addView(lcdView, LayoutParams(0, 0))
    }

    fun submitFrame(pixels: IntArray) {
        lcdView.submitFrame(pixels)
    }

    override fun onApplyWindowInsets(insets: WindowInsets): WindowInsets {
        val cutout = insets.getInsets(WindowInsets.Type.displayCutout())
        safeLeft = cutout.left
        safeTop = cutout.top
        safeRight = cutout.right
        safeBottom = cutout.bottom
        updateLayoutBounds()
        return insets
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        updateLayoutBounds()
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        super.onLayout(changed, left, top, right, bottom)
        val l = lcdBounds.left.toInt()
        val t = lcdBounds.top.toInt()
        val r = lcdBounds.right.toInt()
        val b = lcdBounds.bottom.toInt()
        if (r > l && b > t) {
            lcdView.measure(
                MeasureSpec.makeMeasureSpec(r - l, MeasureSpec.EXACTLY),
                MeasureSpec.makeMeasureSpec(b - t, MeasureSpec.EXACTLY),
            )
            lcdView.layout(l, t, r, b)
        }
    }

    private fun updateLayoutBounds() {
        val availableWidth = (width - safeLeft - safeRight).coerceAtLeast(0).toFloat()
        val availableHeight = (height - safeTop - safeBottom).coerceAtLeast(0).toFloat()
        val bgSide = min(availableWidth, availableHeight)
        val bgLeft = safeLeft + (availableWidth - bgSide) / 2f
        val bgTop = safeTop + (availableHeight - bgSide) / 2f
        bgBounds.set(bgLeft, bgTop, bgLeft + bgSide, bgTop + bgSide)

        val lcdSide = bgSide * LCD_SIDE_NORM
        val lcdCenterX = bgLeft + bgSide * LCD_CENTER_X_NORM
        val lcdCenterY = bgTop + bgSide * LCD_CENTER_Y_NORM
        lcdBounds.set(
            lcdCenterX - lcdSide / 2f,
            lcdCenterY - lcdSide / 2f,
            lcdCenterX + lcdSide / 2f,
            lcdCenterY + lcdSide / 2f,
        )
        val l = lcdBounds.left.toInt()
        val t = lcdBounds.top.toInt()
        val r = lcdBounds.right.toInt()
        val b = lcdBounds.bottom.toInt()
        if (r > l && b > t) {
            lcdView.measure(
                MeasureSpec.makeMeasureSpec(r - l, MeasureSpec.EXACTLY),
                MeasureSpec.makeMeasureSpec(b - t, MeasureSpec.EXACTLY),
            )
            lcdView.layout(l, t, r, b)
        }

        for (i in 0 until 3) {
            buttonX[i] = bgLeft + bgSide * BUTTON_X_NORM[i]
            buttonY[i] = bgTop + bgSide * BUTTON_Y_NORM[i]
            buttonRadius[i] = bgSide * BUTTON_R_NORM[i]
        }
        labelPaint.textSize = (bgSide * 0.058f).coerceAtLeast(12f)
        rebuildFaceplate()
        invalidate()
    }

    private fun rebuildFaceplate() {
        faceplateBitmap?.recycle()
        faceplateBitmap = null
        if (width <= 0 || height <= 0) return
        val composed = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
        val c = Canvas(composed)
        c.drawColor(Color.BLACK)
        backgroundSource?.let { c.drawBitmap(it, null, bgBounds, bgPaint) }
        val baselineOffset = -(labelPaint.ascent() + labelPaint.descent()) / 2f
        for (index in BUTTON_LABELS.indices) {
            c.drawText(BUTTON_LABELS[index], buttonX[index], buttonY[index] + baselineOffset, labelPaint)
        }
        faceplateBitmap = composed
    }

    override fun onDraw(canvas: Canvas) {
        val fp = faceplateBitmap
        if (fp != null) {
            canvas.drawBitmap(fp, 0f, 0f, null)
        } else {
            canvas.drawColor(Color.BLACK)
        }
        for (index in 0 until 3) {
            if (buttonCounts[index] > 0) {
                canvas.drawCircle(buttonX[index], buttonY[index], buttonRadius[index], pressedPaint)
            }
        }
    }

    private fun findButton(x: Float, y: Float): Int {
        var bestButton = -1
        var bestDistSq = Float.MAX_VALUE
        for (i in 0 until 3) {
            val dx = x - buttonX[i]
            val dy = y - buttonY[i]
            val distSq = dx * dx + dy * dy
            val hitRadius = max(buttonRadius[i] * 2.0f, minHitRadius)
            if (distSq <= hitRadius * hitRadius && distSq < bestDistSq) {
                bestDistSq = distSq
                bestButton = i
            }
        }
        return bestButton
    }

    private fun vibrateClick() {
        val v = vibrator
        if (v != null && v.hasVibrator()) {
            v.vibrate(clickEffect)
        } else {
            performHapticFeedback(HapticFeedbackConstants.VIRTUAL_KEY)
        }
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN, MotionEvent.ACTION_POINTER_DOWN -> {
                val index = event.actionIndex
                val id = event.getPointerId(index)
                val x = event.getX(index)
                val y = event.getY(index)
                val button = findButton(x, y)
                if (button >= 0) {
                    heldButtons[id] = button
                    if (buttonCounts[button]++ == 0) {
                        vibrateClick()
                        EmulatorBridge.setButton(button, true)
                        invalidate()
                    }
                } else if (lcdBounds.contains(x, y)) {
                    val pointer = LcdPointer(startX = x, startY = y, lastDragY = y)
                    val runnable = Runnable {
                        val active = lcdPointers[id] ?: return@Runnable
                        if (active !== pointer) return@Runnable
                        active.longPressRunnable = null
                        active.dialPressed = true
                        heldButtons[id] = BUTTON_DIAL
                        if (buttonCounts[BUTTON_DIAL]++ == 0) {
                            vibrateClick()
                            EmulatorBridge.setButton(BUTTON_DIAL, true)
                        }
                    }
                    pointer.longPressRunnable = runnable
                    lcdPointers[id] = pointer
                    postDelayed(runnable, DIAL_LONG_PRESS_MS)
                }
            }
            MotionEvent.ACTION_MOVE -> {
                for (index in 0 until event.pointerCount) {
                    val id = event.getPointerId(index)
                    val pointer = lcdPointers[id] ?: continue
                    if (pointer.dialPressed) continue
                    val x = event.getX(index)
                    val y = event.getY(index)
                    if (!lcdBounds.contains(x, y)) {
                        cancelLcdPointer(id)
                        continue
                    }
                    val pending = pointer.longPressRunnable
                    if (pending != null &&
                        (abs(x - pointer.startX) > longPressSlop || abs(y - pointer.startY) > longPressSlop)
                    ) {
                        removeCallbacks(pending)
                        pointer.longPressRunnable = null
                    }
                    var previous = pointer.lastDragY
                    while (abs(y - previous) >= dragStep) {
                        val step = if (y > previous) 1 else -1
                        EmulatorBridge.turnDial(step)
                        previous += step * dragStep
                    }
                    pointer.lastDragY = previous
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_POINTER_UP -> {
                releasePointer(event.getPointerId(event.actionIndex))
            }
            MotionEvent.ACTION_CANCEL -> releaseInputs()
        }
        return true
    }

    private fun cancelLcdPointer(id: Int) {
        val pointer = lcdPointers.remove(id)
        pointer?.longPressRunnable?.let { removeCallbacks(it) }
        val button = heldButtons.remove(id) ?: return
        if (--buttonCounts[button] == 0) {
            EmulatorBridge.setButton(button, false)
            if (button < 3) invalidate()
        }
    }

    private fun releasePointer(id: Int) {
        cancelLcdPointer(id)
    }

    fun releaseInputs() {
        for (pointer in lcdPointers.values) {
            pointer.longPressRunnable?.let { removeCallbacks(it) }
        }
        lcdPointers.clear()
        var changed = false
        for (button in buttonCounts.indices) {
            if (buttonCounts[button] > 0) {
                EmulatorBridge.setButton(button, false)
                if (button < 3) changed = true
            }
            buttonCounts[button] = 0
        }
        heldButtons.clear()
        if (changed) invalidate()
    }

    private class LcdView(context: Context) : View(context) {
        private val bitmap = Bitmap.createBitmap(LCD_WIDTH, LCD_HEIGHT, Bitmap.Config.ARGB_8888)
        private val bitmapPaint = Paint().apply { isFilterBitmap = false }
        private val dstRect = RectF()
        private val frameLock = Any()
        private val pending = IntArray(LCD_WIDTH * LCD_HEIGHT)
        private var pendingDirty = false

        fun submitFrame(pixels: IntArray) {
            synchronized(frameLock) {
                System.arraycopy(pixels, 0, pending, 0, pixels.size)
                pendingDirty = true
            }
            postInvalidateOnAnimation()
        }

        override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
            super.onSizeChanged(w, h, oldw, oldh)
            dstRect.set(0f, 0f, w.toFloat(), h.toFloat())
        }

        override fun onDraw(canvas: Canvas) {
            synchronized(frameLock) {
                if (pendingDirty) {
                    bitmap.setPixels(pending, 0, LCD_WIDTH, 0, 0, LCD_WIDTH, LCD_HEIGHT)
                    pendingDirty = false
                }
            }
            canvas.drawBitmap(bitmap, null, dstRect, bitmapPaint)
        }
    }

    private companion object {
        const val LCD_WIDTH = 128
        const val LCD_HEIGHT = 128
        const val BUTTON_DIAL = 3
        const val DIAL_LONG_PRESS_MS = 200L

        // Normalized coordinates measured from assets/neon_background.png (512x512).
        const val LCD_CENTER_X_NORM = 0.4990f
        const val LCD_CENTER_Y_NORM = 0.4404f
        const val LCD_SIDE_NORM = 0.4844f

        val BUTTON_LABELS = arrayOf("A", "B", "C")
        val BUTTON_X_NORM = floatArrayOf(0.2565f, 0.4941f, 0.7324f)
        val BUTTON_Y_NORM = floatArrayOf(0.8711f, 0.9160f, 0.8721f)
        val BUTTON_R_NORM = floatArrayOf(0.0493f, 0.0508f, 0.0522f)
    }
}

private class BuzzerAudio private constructor(private val track: AudioTrack) {
    private val leadIn = ShortArray(SAMPLE_RATE / 25) // 40 ms initial cushion

    fun write(samples: ShortArray, count: Int) {
        if (count <= 0) return
        if (track.playState != AudioTrack.PLAYSTATE_PLAYING) {
            track.write(leadIn, 0, leadIn.size, AudioTrack.WRITE_NON_BLOCKING)
            track.play()
        }
        track.write(samples, 0, count, AudioTrack.WRITE_NON_BLOCKING)
    }

    fun pause() {
        if (track.playState == AudioTrack.PLAYSTATE_PLAYING) {
            track.pause()
            track.flush()
        }
    }

    fun release() {
        track.release()
    }

    companion object {
        private const val SAMPLE_RATE = 48_000

        fun create(context: Context): BuzzerAudio? = runCatching {
            val minBytes = AudioTrack.getMinBufferSize(
                SAMPLE_RATE,
                AudioFormat.CHANNEL_OUT_MONO,
                AudioFormat.ENCODING_PCM_16BIT,
            )
            if (minBytes <= 0) return null
            val bufferBytes = max(minBytes, SAMPLE_RATE * 2 / 10) // >= 100 ms low-latency buffer
            val builder = AudioTrack.Builder()
                .setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_GAME)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                        .build(),
                )
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(SAMPLE_RATE)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                        .build(),
                )
                .setBufferSizeInBytes(bufferBytes)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                builder.setContext(context)
            }
            val track = builder.build()
            if (track.state != AudioTrack.STATE_INITIALIZED) {
                track.release()
                return null
            }
            BuzzerAudio(track)
        }.getOrNull()
    }
}

package org.tortotech.torto

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.ColorFilter
import android.graphics.Paint
import android.graphics.PixelFormat
import android.graphics.Rect
import android.graphics.drawable.Drawable
import android.os.Build
import android.os.ParcelFileDescriptor.AutoCloseInputStream
import android.os.SystemClock
import android.view.MotionEvent
import android.view.ViewConfiguration
import android.view.accessibility.AccessibilityNodeInfo
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.tortotech.torto.core.Annotation
import kotlin.math.abs
import kotlin.math.roundToInt

@RunWith(AndroidJUnit4::class)
class ThoughtClusterOverlayTest {
    @Test fun immersiveOverlayKeepsItsSafeAreaAndRevealsTheNativeViewWhileDragging() =
        verifyThoughtOverlay(releaseMotionOnly = false)

    @Test fun releasingEitherSideOfTheMidpointReboundsOrSlidesOut() =
        verifyThoughtOverlay(releaseMotionOnly = true)

    private fun verifyThoughtOverlay(releaseMotionOnly: Boolean) {
        assumeTrue(Build.VERSION.SDK_INT >= Build.VERSION_CODES.S)
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val automation = instrumentation.uiAutomation
        val monitor = instrumentation.addMonitor(MainActivity::class.java.name, null, false)
        val open = mutableStateOf(false)
        val progress = mutableFloatStateOf(0f)
        val quote = "A longer quotation wraps across the reading card. ".repeat(12).trim()
        val density = instrumentation.targetContext.resources.displayMetrics.density
        var activity: MainActivity? = null

        fun await(message: String, ready: () -> Boolean) {
            val deadline = SystemClock.uptimeMillis() + 7000
            while (!ready()) {
                assertTrue(message, SystemClock.uptimeMillis() < deadline)
                SystemClock.sleep(25)
            }
        }
        fun node(label: String): AccessibilityNodeInfo? {
            automation.clearCache()
            fun find(node: AccessibilityNodeInfo?): AccessibilityNodeInfo? {
                if (node == null) return null
                if (node.isVisibleToUser && (node.contentDescription?.toString() == label ||
                            node.text?.toString() == label)) return node

                for (index in 0 until node.childCount) find(node.getChild(index))?.let { return it }
                return null
            }
            return find(automation.rootInActiveWindow)
        }
        fun bounds(label: String): Rect? = node(label)?.let { Rect().also(it::getBoundsInScreen) }
        fun button(label: String): AccessibilityNodeInfo {
            var target = node(label)
            while (target != null && !target.isClickable) target = target.parent
            return checkNotNull(target) { "Missing clickable control for $label" }
        }
        fun click(label: String) {
            assertTrue("the $label control is clickable", button(label).performAction(AccessibilityNodeInfo.ACTION_CLICK))
        }
        fun sample(verticalPercent: Int = 70): Pair<Int, Int> {
            val screen: Bitmap = checkNotNull(automation.takeScreenshot())
            try {
                val y = screen.height * verticalPercent / 100
                val tones = (screen.width / 2 until screen.width * 4 / 5).map { x ->
                    Color.red(screen.getPixel(x, y))
                }
                return Color.red(screen.getPixel(screen.width / 30, y)) to
                    (tones.maxOrNull()!! - tones.minOrNull()!!)
            } finally {
                screen.recycle()
            }
        }
        try {
            val target = instrumentation.targetContext.packageName
            AutoCloseInputStream(automation.executeShellCommand(
                "am start -W -f 0x10008000 -n $target/org.tortotech.torto.MainActivity",
            )).use { it.readBytes() }
            val screen = checkNotNull(monitor.waitForActivityWithTimeout(8000) as? MainActivity)
            activity = screen
            instrumentation.runOnMainSync {
                screen.setContent {
                    TortoTheme(ScreenState(appTheme = "light", language = "en")) {
                        val reader = remember {
                            ReaderView(screen).apply { background = ContrastStripes((16f * density).roundToInt()) }
                        }
                        Box(Modifier.fillMaxSize()) {
                            AndroidView(factory = { reader }, modifier = Modifier.fillMaxSize())
                            ThoughtClusterOverlay(
                                thoughts = if (open.value) {
                                    listOf(Annotation("test", quote, "A thought", "", "", "", 0u))
                                } else emptyList(),
                                safe = readerSafePadding(),
                                dragProgress = progress,
                                reader = reader,
                                onEdit = {},
                                onDelete = {},
                                onClose = { open.value = false },
                            )
                        }
                    }
                }
            }
            await("the unblurred reader is drawn") {
                val (white, contrast) = sample()
                white > 220 && contrast > 190
            }
            val unblurred = sample()
            instrumentation.runOnMainSync {
                open.value = true
            }
            if (!releaseMotionOnly) await("opening draws a partially faded scrim before the fully shown overlay") {
                sample().first in 145..235
            }
            await("the thought overlay is drawn") { bounds("Drag down to close thoughts") != null }
            instrumentation.runOnMainSync {
                WindowCompat.getInsetsController(screen.window, screen.window.decorView)
                    .hide(WindowInsetsCompat.Type.systemBars())
            }
            val barTypes = WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
            await("immersive bars are hidden and the thought sheet is visible") {
                val rootInsets = ViewCompat.getRootWindowInsets(screen.window.decorView)
                rootInsets != null && !rootInsets.isVisible(WindowInsetsCompat.Type.statusBars()) &&
                    bounds("Drag down to close thoughts") != null && bounds("Close thoughts") != null
            }
            val safe = checkNotNull(ViewCompat.getRootWindowInsets(screen.window.decorView))
                .getInsetsIgnoringVisibility(barTypes)
            val handle = checkNotNull(bounds("Drag down to close thoughts"))
            val close = checkNotNull(bounds("Close thoughts"))
            assertTrue("the handle clears the stable top inset", handle.top >= safe.top)
            assertTrue("the close button clears the stable bottom inset",
                close.bottom <= screen.window.decorView.height - safe.bottom)

            fun drag(distancePx: Float, inspectMidpoint: () -> Unit = {}, inspect: () -> Unit) {
                val start = SystemClock.uptimeMillis()
                val x = handle.exactCenterX()
                val y = handle.exactCenterY()
                fun send(action: Int, at: Float) {
                    MotionEvent.obtain(start, SystemClock.uptimeMillis(), action, x, at, 0).also {
                        instrumentation.sendPointerSync(it)
                        it.recycle()
                    }
                }
                send(MotionEvent.ACTION_DOWN, y)
                try {
                    repeat(8) { step ->
                        SystemClock.sleep(24)
                        send(MotionEvent.ACTION_MOVE, y + distancePx * (step + 1) / 8f)
                        if (step == 3) inspectMidpoint()
                    }
                    inspect()
                } finally {
                    send(MotionEvent.ACTION_UP, y + distancePx)
                }
            }
            val windowBottom = screen.window.decorView.height
            val safeBottom = windowBottom - safe.bottom
            if (releaseMotionOnly) {
                val middle = windowBottom * 0.5f
                val cardSpacingPx = (12f * density).roundToInt()
                val slop = ViewConfiguration.get(screen).scaledTouchSlop
                val initialQuoteTop = handle.bottom + cardSpacingPx
                fun quoteTop(): Int? = bounds("Drag down to close thoughts")?.bottom?.plus(cardSpacingPx)
                drag(middle - initialQuoteTop + slop - 6f * density) {
                    await("the quote card sits just above the window midpoint") {
                        open.value && (quoteTop()?.toFloat() ?: 0f) in (middle - 14f * density)..<middle
                    }
                }
                await("a release above the midpoint rebounds without dismissing") {
                    open.value && progress.floatValue == 0f
                }
                instrumentation.runOnMainSync { open.value = false }
                await("the first overlay finishes closing") { bounds("Drag down to close thoughts") == null }
                instrumentation.runOnMainSync { open.value = true }
                await("the reopened overlay is fully shown") {
                    bounds("Drag down to close thoughts") == handle && sample().first in 100..145
                }
                var releasePosition = 0f
                drag(middle - initialQuoteTop + slop + 6f * density) {
                    await("the quote card crosses the window midpoint before half of its travel") {
                        releasePosition = progress.floatValue
                        open.value && releasePosition < 0.5f &&
                            (quoteTop()?.toFloat() ?: 0f) in middle..(middle + 14f * density)
                    }
                }
                await("after release the overlay slides further down before closing") {
                    open.value && progress.floatValue in (releasePosition + 0.05f)..0.97f
                }
                await("the slide finishes and closes the overlay") {
                    !open.value && progress.floatValue == 0f
                }
                return
            }

            await("the long quotation has an expand button") { bounds("Expand quotation") != null }
            val collapsedQuote = checkNotNull(bounds(quote))
            val expand = checkNotNull(bounds("Expand quotation"))
            val expandGap = expand.exactCenterX() - collapsedQuote.right
            assertTrue("the compact expand button clears the text without reserving a full icon column",
                expandGap in (10f * density)..(17f * density))
            for (label in listOf("Edit thought", "Delete thought")) {
                val action = Rect().also(button(label)::getBoundsInScreen)
                assertTrue("$label has a 48dp touch target, got $action",
                    action.width() >= (47f * density).roundToInt() &&
                            action.height() >= (47f * density).roundToInt())
            }
            val editIcon = checkNotNull(bounds("Edit thought"))
            val deleteIcon = checkNotNull(bounds("Delete thought"))
            val iconSize = (24f * density).roundToInt()
            for (icon in listOf(editIcon, deleteIcon)) {
                assertTrue("the edit and delete icons are 24dp",
                    abs(icon.width() - iconSize) <= 1 && abs(icon.height() - iconSize) <= 1)
            }
            assertTrue("the 24dp icons are centered in adjacent 48dp touch targets",
                abs(deleteIcon.exactCenterX() - editIcon.exactCenterX() - 48f * density) <= 1f)
            click("Expand quotation")
            await("the quotation expands in place") {
                val expandedQuote = bounds(quote) ?: return@await false
                val collapse = bounds("Collapse quotation") ?: return@await false
                expandedQuote.height() > collapsedQuote.height() &&
                    collapse.exactCenterX() - expandedQuote.right >= 10f * density
            }
            click("Collapse quotation")
            await("collapsing restores the short quotation") {
                bounds("Expand quotation") != null && bounds(quote)?.height() == collapsedQuote.height()
            }

            await("the scrim and native blur are rendered") {
                val (white, contrast) = sample()
                white in 100..145 && contrast < 80
            }
            val resting = sample()
            drag(48f * density) {
                assertTrue(progress.floatValue > 0f)
                await("the grey handle follows the short drag") {
                    (bounds("Drag down to close thoughts")?.top ?: 0) > handle.top + 12f * density
                }
            }
            await("a short drag settles back with the overlay still open") { open.value && progress.floatValue == 0f }
            drag(windowBottom - handle.exactCenterY() - 2f, inspectMidpoint = {
                await("at halfway the reader has its normal contrast under the still visible scrim") {
                    val fraction = progress.floatValue
                    val (white, contrast) = sample(verticalPercent = 30)
                    val expectedWhite = resting.first + (unblurred.first - resting.first) * fraction
                    val expectedContrast = unblurred.second * white.toFloat() / unblurred.first
                    fraction in 0.5f..0.65f && abs(white - expectedWhite) <= 12 &&
                        abs(contrast - expectedContrast) <= 12
                }
            }) {
                await("the handle reaches the bottom of the safe area while still held") {
                    val bottom = bounds("Drag down to close thoughts")?.bottom ?: 0
                    open.value && bottom in (safeBottom - (12f * density).roundToInt())..safeBottom
                }
                await("the scrim and blur are both gone at the end of the drag") {
                    val (white, contrast) = sample()
                    progress.floatValue >= 0.97f &&
                        abs(white - unblurred.first) <= 8 && abs(contrast - unblurred.second) <= 12
                }
            }
            await("a longer pull dismisses the overlay") { !open.value }
            val restored = sample()
            await("the reader restores its contrast: baseline=$unblurred firstAfterDismiss=$restored") {
                val (white, contrast) = sample()
                abs(white - unblurred.first) <= 5 && abs(contrast - unblurred.second) <= 5
            }
            assertFalse(open.value)
            await("the first dismissal finishes") {
                progress.floatValue == 0f && bounds("Drag down to close thoughts") == null
            }
            instrumentation.runOnMainSync { open.value = true }
            await("the reopened overlay is fully visible") { sample().first in 100..145 }
            click("Close thoughts")
            await("closing fades the scrim before removing the overlay") { sample().first in 145..235 }
            await("the close button dismisses the overlay") {
                !open.value && abs(sample().first - unblurred.first) <= 5
            }
        } finally {
            instrumentation.runOnMainSync { activity?.finish() }
            instrumentation.removeMonitor(monitor)
        }
    }

    private class ContrastStripes(private val stripeWidth: Int) : Drawable() {
        private val paint = Paint()
        override fun draw(canvas: Canvas) {
            canvas.drawColor(Color.WHITE)
            paint.color = Color.BLACK
            var x = bounds.left + bounds.width() / 3
            while (x < bounds.right) {
                canvas.drawRect(x.toFloat(), bounds.top.toFloat(),
                    (x + stripeWidth).coerceAtMost(bounds.right).toFloat(), bounds.bottom.toFloat(), paint)
                x += 2 * stripeWidth
            }
        }
        override fun setAlpha(alpha: Int) { paint.alpha = alpha }
        override fun setColorFilter(colorFilter: ColorFilter?) { paint.colorFilter = colorFilter }
        @Suppress("DEPRECATION")
        override fun getOpacity(): Int = PixelFormat.OPAQUE
    }
}

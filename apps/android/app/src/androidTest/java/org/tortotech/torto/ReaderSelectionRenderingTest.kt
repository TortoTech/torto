package org.tortotech.torto

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import kotlin.math.roundToInt
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Test
import org.junit.runner.RunWith
import org.tortotech.torto.core.PageInfo
import org.tortotech.torto.core.Rect
import org.tortotech.torto.core.SelectedText
import org.tortotech.torto.core.UnderlayFill

@RunWith(AndroidJUnit4::class)
class ReaderSelectionRenderingTest {
    @Test
    fun splitListKeepsOneBackdropWhileOnlyTheActiveInkStaysDark() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        instrumentation.runOnMainSync {
            val view = ReaderView(instrumentation.targetContext)
            fun px(dp: Int) = (dp * view.resources.displayMetrics.density).roundToInt()
            view.layout(0, 0, px(120), px(110))
            val ink = Bitmap.createBitmap(view.width, view.height, Bitmap.Config.ARGB_8888)
            val rendered = Bitmap.createBitmap(view.width, view.height, Bitmap.Config.ARGB_8888)
            try {
                for (y in listOf(30, 70)) ink.setPixel(px(50), px(y), Color.BLACK)
                val card = UnderlayFill(10f, 10f, 100f, 90f, 7f, 0xfff2f2f2u)
                val info = PageInfo(section = 0u, sectionCount = 1u, page = 0u, pageCount = 1u, progress = 0.0,
                    regions = emptyList(), marks = emptyList(), thoughtMarks = emptyList(),
                    focusBounds = listOf(Rect(20f, 20f, 80f, 20f)), focusFadeColor = 0x8cffffffu,
                    focusHighlight = false, isScroll = true, scrollDistance = 0.0, scrollContext = 1uL,
                    rasterTop = 0f, rasterHeight = 110f, previousFocus = null, nextFocus = null,
                    controls = emptyList(), activeTocId = null, activeTocPath = emptyList(), focusIndex = 0u,
                    focusCount = 2u, canGoBack = false, focusChatKey = null, focusChatBadges = emptyList(),
                    transparentBackground = true, underlayFills = emptyList(), listBackdrop = card)
                view.present(ReaderFrame(ink, info), null)
                view.draw(Canvas(rendered))
                fun pixel(x: Int, y: Int) = rendered.getPixel(px(x), px(y))
                assertEquals(Color.WHITE, pixel(5, 30))
                assertEquals(card.color.toInt(), pixel(40, 30))
                assertEquals(card.color.toInt(), pixel(40, 70))
                assertEquals(Color.BLACK, pixel(50, 30))
                org.junit.Assert.assertTrue(Color.red(pixel(50, 70)) in 130..136)
                view.present(ReaderFrame(ink, info.copy(listBackdrop = null)), null)
                view.draw(Canvas(rendered))
                assertEquals(Color.WHITE, pixel(40, 30))
            } finally {
                ink.recycle()
                rendered.recycle()
            }
        }
    }

    @Test
    fun adjacentSelectionLinesApplyTheSameColorInTheOverlap() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        instrumentation.runOnMainSync {
            val view = ReaderView(instrumentation.targetContext)
            val density = view.resources.displayMetrics.density
            fun px(dp: Int) = (dp * density).roundToInt()
            view.layout(0, 0, px(120), px(110))
            val paper = Bitmap.createBitmap(view.width, view.height, Bitmap.Config.ARGB_8888)
            val rendered = Bitmap.createBitmap(view.width, view.height, Bitmap.Config.ARGB_8888)
            try {
                paper.eraseColor(Color.WHITE)
                val frame = ReaderFrame(paper, PageInfo(
                    section = 0u, sectionCount = 1u, page = 0u, pageCount = 1u, progress = 0.0,
                    regions = emptyList(), marks = emptyList(), thoughtMarks = emptyList(), focusBounds = emptyList(),
                    focusFadeColor = 0u, focusHighlight = false, isScroll = false,
                    scrollDistance = 0.0, scrollContext = 0uL, rasterTop = 0f, rasterHeight = 110f,
                    previousFocus = null, nextFocus = null, controls = emptyList(),
                    activeTocId = null, activeTocPath = emptyList(), focusIndex = 0u,
                    focusCount = 0u, canGoBack = false, focusChatKey = "", focusChatBadges = emptyList(),
                    transparentBackground = false,
                    underlayFills = emptyList(),
                ))
                val selection = SelectedText(
                    "A wrapped paragraph",
                    listOf(Rect(30f, 20f, 65f, 30f), Rect(10f, 48f, 55f, 30f)),
                    highlighted = false,
                )
                fun pixel(x: Int, y: Int) = rendered.getPixel(px(x), px(y))
                view.present(frame, selection)
                view.draw(Canvas(rendered))
                val selected = pixel(45, 35)
                assertNotEquals(Color.WHITE, selected)
                assertEquals(selected, pixel(45, 49))
                assertEquals(selected, pixel(45, 62))
                assertEquals(Color.WHITE, pixel(16, 35))
                assertEquals(Color.WHITE, pixel(85, 62))

                view.present(frame, null)
                view.draw(Canvas(rendered))
                assertEquals(Color.WHITE, pixel(45, 49))
            } finally {
                rendered.recycle()
                paper.recycle()
            }
        }
    }
}

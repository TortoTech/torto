package org.tortotech.torto

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.view.MotionEvent
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.tortotech.torto.core.PageInfo
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicBoolean

@RunWith(AndroidJUnit4::class)
class ReaderPagingTest {
    @Test fun classicDragPreviewsCancelsCommitsAndStopsDrawing()=verifyPaging(false)
    @Test fun focusUnitDragUsesPreparedPagesAndOldAppSlide()=verifyPaging(true)
    @Test fun classicBookEndReleasesNavigationAndAllowsGoingBack()=verifyBookBoundary(false)
    @Test fun focusBookEndReleasesNavigationAndAllowsGoingBack()=verifyBookBoundary(true)
    @Test fun verticalDragDrawsBeforeTheWorkerAndIgnoresAnOlderPosition() {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        instrumentation.runOnMainSync {
            val view = ReaderView(instrumentation.targetContext)
            val density = view.resources.displayMetrics.density
            val size = Math.round(96 * density)
            view.layout(0, 0, size, size)
            val tiles = listOf(Color.RED, Color.BLUE, Color.GREEN).mapIndexed { index, color ->
                val bitmap = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
                bitmap.eraseColor(color)
                ReaderTile(index.toULong(), bitmap)
            }
            val rendered = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
            try {
                val info = PageInfo(
                    section = 0u, sectionCount = 1u, page = 0u, pageCount = 1u, progress = 0.0,
                    regions = emptyList(), marks = emptyList(), thoughtMarks = emptyList(), focusBounds = emptyList(),
                    focusFadeColor = 0u, focusHighlight = false, isScroll = true, vertical = true,
                    scrollDistance = 0.0, scrollContext = 7uL, rasterTop = -96f, rasterHeight = 288f,
                    previousFocus = null, nextFocus = null, controls = emptyList(),
                    activeTocId = null, activeTocPath = emptyList(), focusIndex = 0u, focusCount = 0u,
                    canGoBack = false, focusChatKey = "", focusChatBadges = emptyList(),
                    transparentBackground = false, underlayFills = emptyList(),
                )
                val requests = mutableListOf<Double>()
                view.onViewportScroll = { context, target, _ ->
                    assertEquals(info.scrollContext, context)
                    requests.add(target)
                }
                fun present(distance: Double) {
                    val page = info.copy(scrollDistance = distance, rasterTop = -96f - distance.toFloat())
                    view.present(ReaderFrame(tiles.first().bitmap, page, 1uL, tiles), null)
                }
                fun sample(): Int {
                    view.draw(Canvas(rendered))
                    return rendered.getPixel(size / 2, size * 2 / 3)
                }
                val start = android.os.SystemClock.uptimeMillis()
                fun send(action: Int, elapsed: Long, y: Float) {
                    val event = MotionEvent.obtain(start, start + elapsed, action, size * 0.5f, y * density, 0)
                    try { view.onTouchEvent(event) } finally { event.recycle() }
                }
                present(0.0)
                assertEquals(Color.BLUE, sample())
                send(MotionEvent.ACTION_DOWN, 0, 90f)
                send(MotionEvent.ACTION_MOVE, 30, 24f)
                assertEquals(Color.GREEN, sample())
                val first = requests.single()
                send(MotionEvent.ACTION_MOVE, 45, 70f)
                send(MotionEvent.ACTION_MOVE, 50, 73f)
                send(MotionEvent.ACTION_CANCEL, 55, 73f)
                val last = requests.last()
                assertTrue(last < first)
                assertEquals(Color.BLUE, sample())
                present(first)
                assertEquals(Color.BLUE, sample())
                present(last)
                assertEquals(Color.BLUE, sample())
            } finally {
                rendered.recycle()
                tiles.forEach { it.bitmap.recycle() }
            }
        }
    }

    private fun verifyBookBoundary(focus:Boolean){
        val instrumentation=InstrumentationRegistry.getInstrumentation()
        val monitor=instrumentation.addMonitor(MainActivity::class.java.name,null,false)
        var activity:MainActivity?=null
        val bitmaps=mutableListOf<Bitmap>()
        try {
            android.os.ParcelFileDescriptor.AutoCloseInputStream(instrumentation.uiAutomation.executeShellCommand("am start -W -f 0x10008000 -n org.tortotech.torto.debug/org.tortotech.torto.MainActivity")).use {it.readBytes()}
            activity=monitor.waitForActivityWithTimeout(5000) as? MainActivity;assertNotNull(activity)
            lateinit var view:ReaderView
            instrumentation.runOnMainSync {view=ReaderView(activity!!);activity!!.setContentView(view)}
            instrumentation.waitForIdleSync();android.os.SystemClock.sleep(200)
            val calls=AtomicInteger();val taps=AtomicInteger();val moving=AtomicBoolean()
            var settled=CountDownLatch(1)
            instrumentation.runOnMainSync {
                val info=PageInfo(section=0u,sectionCount=2u,page=0u,pageCount=1u,progress=0.0,
                    regions=emptyList(),marks=emptyList(),thoughtMarks=emptyList(),focusBounds=emptyList(),focusFadeColor=0x8CFFFFFFu,focusHighlight=false,
                    isScroll=focus,scrollDistance=0.0,scrollContext=1uL,rasterTop=0f,rasterHeight=view.height/view.resources.displayMetrics.density,
                    previousFocus=null,nextFocus=null,controls=emptyList(),activeTocId=null,activeTocPath=emptyList(),focusIndex=0u,focusCount=if(focus)1u else 0u,canGoBack=false,focusChatKey="",focusChatBadges=emptyList(),transparentBackground=false,underlayFills=emptyList())
                fun frame(color:Int,section:UInt)=ReaderFrame(Bitmap.createBitmap(view.width,view.height,Bitmap.Config.ARGB_8888).apply {eraseColor(color);bitmaps.add(this)},info.copy(section=section,scrollContext=section.toULong()+1uL,progress=section.toDouble()),section.toULong()+1uL)
                val previous=frame(Color.RED,0u);val last=frame(Color.BLUE,1u)
                view.present(last,null,previous,null)
                var completion=0L
                view.onMotion={moving.set(it);if(!it)settled.countDown()};view.onTap={_,_->taps.incrementAndGet()}
                val navigate:(Boolean)->Unit={forward->
                    calls.incrementAndGet()
                    view.present(last,null,previous,null,completion)
                    assertTrue("An unrelated UI update must not acknowledge an unfinished turn",moving.get())
                    // A real boundary reuses the existing bitmap and page metadata.
                    view.postDelayed({
                        completion++
                        if(forward)view.present(last,null,previous,null,completion)
                        else view.present(previous,null,null,last,completion)
                    },40)
                }
                if(focus)view.onUnitTurn=navigate else view.onTurn=navigate
            }
            fun swipe(forward:Boolean){instrumentation.runOnMainSync {
                val start=android.os.SystemClock.uptimeMillis();val from=view.width*if(forward).8f else .2f;val to=view.width*if(forward).3f else .7f
                for((action,x,time)in listOf(Triple(MotionEvent.ACTION_DOWN,from,start),Triple(MotionEvent.ACTION_MOVE,to,start+100),Triple(MotionEvent.ACTION_UP,to,start+300)))MotionEvent.obtain(start,time,action,x,view.height*.5f,0).also {view.onTouchEvent(it);it.recycle()}
            }}
            repeat(2){index->
                settled=CountDownLatch(1);swipe(true)
                assertTrue("A no-op turn at book end must release the interaction lock",settled.await(2,TimeUnit.SECONDS))
                assertEquals(index+1,calls.get())
            }
            settled=CountDownLatch(1);swipe(false)
            assertTrue("The preceding page remains reachable after repeated end swipes",settled.await(2,TimeUnit.SECONDS));assertEquals(3,calls.get())
            instrumentation.runOnMainSync {
                val image=Bitmap.createBitmap(view.width,view.height,Bitmap.Config.ARGB_8888)
                try{view.draw(Canvas(image));assertEquals(Color.RED,image.getPixel(view.width/2,view.height/2))}finally{image.recycle()}
                val start=android.os.SystemClock.uptimeMillis()
                for(action in listOf(MotionEvent.ACTION_DOWN,MotionEvent.ACTION_UP))MotionEvent.obtain(start,start+40,action,view.width*.5f,view.height*.5f,0).also {view.onTouchEvent(it);it.recycle()}
            }
            assertEquals("Tapping remains responsive after book-end recovery",1,taps.get())
        }finally {
            instrumentation.runOnMainSync {activity?.finish()};instrumentation.removeMonitor(monitor);bitmaps.forEach {it.recycle()}
        }
    }
    private fun verifyPaging(focus:Boolean){
        val instrumentation=InstrumentationRegistry.getInstrumentation()
        val monitor=instrumentation.addMonitor(MainActivity::class.java.name,null,false)
        var activity:MainActivity?=null
        val bitmaps=mutableListOf<Bitmap>()
        try {
            android.os.ParcelFileDescriptor.AutoCloseInputStream(instrumentation.uiAutomation.executeShellCommand("am start -W -f 0x10008000 -n org.tortotech.torto.debug/org.tortotech.torto.MainActivity")).use {it.readBytes()}
            activity=monitor.waitForActivityWithTimeout(5000) as? MainActivity
            assertNotNull(activity)
            lateinit var view:ReaderView
            instrumentation.runOnMainSync {view=ReaderView(activity!!);activity!!.setContentView(view)}
            instrumentation.waitForIdleSync();android.os.SystemClock.sleep(300)
            val turns=AtomicInteger();val draws=AtomicInteger()
            lateinit var first:ReaderFrame;lateinit var second:ReaderFrame
            var settled=CountDownLatch(1)
            instrumentation.runOnMainSync {
                val info=PageInfo(section=0u,sectionCount=1u,page=0u,pageCount=3u,progress=0.0,
                    regions=emptyList(),marks=emptyList(),thoughtMarks=emptyList(),focusBounds=if(focus)listOf(org.tortotech.torto.core.Rect(0f,0f,view.width/view.resources.displayMetrics.density,view.height/view.resources.displayMetrics.density))else emptyList(),focusFadeColor=0x8CFFFFFFu,
                    focusHighlight=false,isScroll=focus,scrollDistance=0.0,scrollContext=1uL,rasterTop=0f,
                    rasterHeight=view.height/view.resources.displayMetrics.density,previousFocus=null,nextFocus=null,
                    controls=emptyList(),activeTocId=null,activeTocPath=emptyList(),focusIndex=0u,focusCount=if(focus)1u else 0u,canGoBack=false,focusChatKey="",focusChatBadges=emptyList(),transparentBackground=false,underlayFills=emptyList())
                fun frame(color:Int,index:UInt)=ReaderFrame(Bitmap.createBitmap(view.width,view.height,Bitmap.Config.ARGB_8888).apply {eraseColor(color);bitmaps.add(this)},info.copy(page=index,scrollContext=index.toULong()+1uL),index.toULong()+1uL)
                first=frame(Color.RED,0u);second=frame(Color.BLUE,1u)
                view.present(first,null,null,second)
                view.onMotion={if(!it)settled.countDown()}
                val navigate:(Boolean)->Unit={assertTrue(it);turns.incrementAndGet();view.present(second,null,first,null)}
                if(focus){view.onUnitTurn=navigate;view.onTurn={fail("Horizontal focus gestures must navigate units")}}else view.onTurn=navigate
                val start=android.os.SystemClock.uptimeMillis()
                fun event(action:Int,x:Float,time:Long){MotionEvent.obtain(start,time,action,x,view.height*.5f,0).also {view.onTouchEvent(it);it.recycle()}}
                event(MotionEvent.ACTION_DOWN,view.width*.8f,start)
                event(MotionEvent.ACTION_MOVE,view.width*.4f,start+80)
                assertEquals("Dragging alone never changes the source page",0,turns.get())
                val image=Bitmap.createBitmap(view.width,view.height,Bitmap.Config.ARGB_8888)
                try {
                    view.draw(Canvas(image))
                    assertEquals("Current page follows the finger",Color.RED,image.getPixel(2,view.height/2))
                    assertEquals("The prepared next page is visible during dragging",Color.BLUE,image.getPixel(view.width-3,view.height/2))
                }finally{image.recycle()}
                event(MotionEvent.ACTION_CANCEL,view.width*.4f,start+200)
            }
            assertTrue("Cancelled slide returns to the current page",settled.await(2,TimeUnit.SECONDS));assertEquals(0,turns.get())
            settled=CountDownLatch(1)
            instrumentation.runOnMainSync {
                val start=android.os.SystemClock.uptimeMillis()
                fun event(action:Int,x:Float,time:Long){MotionEvent.obtain(start,time,action,x,view.height*.5f,0).also {view.onTouchEvent(it);it.recycle()}}
                event(MotionEvent.ACTION_DOWN,view.width*.8f,start)
                event(MotionEvent.ACTION_MOVE,view.width*.4f,start+100)
                event(MotionEvent.ACTION_UP,view.width*.4f,start+400)
            }
            assertTrue("Committed slide reaches a stable endpoint",settled.await(2,TimeUnit.SECONDS));assertEquals(1,turns.get())
            settled=CountDownLatch(1)
            instrumentation.runOnMainSync {
                val navigate:(Boolean)->Unit={assertFalse(it);turns.incrementAndGet();view.present(first,null,null,second)}
                if(focus)view.onUnitTurn=navigate else view.onTurn=navigate
                val start=android.os.SystemClock.uptimeMillis()
                fun event(action:Int,x:Float,time:Long){MotionEvent.obtain(start,time,action,x,view.height*.5f,0).also {view.onTouchEvent(it);it.recycle()}}
                event(MotionEvent.ACTION_DOWN,view.width*.2f,start)
                event(MotionEvent.ACTION_MOVE,view.width*.6f,start+80)
                assertEquals(1,turns.get())
                val image=Bitmap.createBitmap(view.width,view.height,Bitmap.Config.ARGB_8888)
                try {view.draw(Canvas(image));assertEquals(Color.RED,image.getPixel(2,view.height/2));assertEquals(Color.BLUE,image.getPixel(view.width-3,view.height/2))}finally{image.recycle()}
                event(MotionEvent.ACTION_UP,view.width*.6f,start+400)
            }
            assertTrue("Previous units slide in from the opposite side",settled.await(2,TimeUnit.SECONDS));assertEquals(2,turns.get())
            android.os.SystemClock.sleep(250)
            instrumentation.runOnMainSync {view.viewTreeObserver.addOnDrawListener {draws.incrementAndGet()}}
            instrumentation.waitForIdleSync();draws.set(0);android.os.SystemClock.sleep(250)
            assertEquals("Settled paging has no redraw loop",0,draws.get())
        }finally {
            instrumentation.runOnMainSync {activity?.finish()};instrumentation.removeMonitor(monitor)
            bitmaps.forEach {it.recycle()}
        }
    }
}

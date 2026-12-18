package org.tortotech.torto

import android.os.Bundle
import android.graphics.Bitmap
import android.view.accessibility.AccessibilityNodeInfo
import androidx.activity.compose.setContent
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.Surface
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.lifecycle.ViewModelProvider
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.runBlocking
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.tortotech.torto.core.Provider
import java.io.File
import java.net.InetAddress
import java.net.ServerSocket
import java.util.concurrent.CopyOnWriteArrayList
import org.json.JSONObject
import org.tortotech.torto.core.isLayoutDecisionModel

@RunWith(AndroidJUnit4::class)
class AiSettingsAutosaveTest {
    private val instrumentation get()=InstrumentationRegistry.getInstrumentation()
    private fun await(message:String,condition:()->Boolean){
        val deadline=android.os.SystemClock.uptimeMillis()+6000
        while(!condition()){assertTrue(message,android.os.SystemClock.uptimeMillis()<deadline);android.os.SystemClock.sleep(25)}
    }
    private fun node(predicate:(AccessibilityNodeInfo)->Boolean):AccessibilityNodeInfo?{
        if(android.os.Build.VERSION.SDK_INT>=33)instrumentation.uiAutomation.clearCache()
        val queue=java.util.ArrayDeque<AccessibilityNodeInfo>()
        instrumentation.uiAutomation.rootInActiveWindow?.let(queue::add)
        while(queue.isNotEmpty()){
            val current=queue.removeFirst()
            if(current.isVisibleToUser&&predicate(current))return current
            for(index in 0 until current.childCount)current.getChild(index)?.let(queue::add)
        }
        return null
    }
    private fun label(value:String)=node {it.text?.toString()==value||it.contentDescription?.toString()==value}
    private fun click(item:AccessibilityNodeInfo?){
        var target=item;while(target!=null&&!target.isClickable)target=target.parent
        assertNotNull(target);assertTrue(target!!.performAction(AccessibilityNodeInfo.ACTION_CLICK))
    }
    private fun clickLabel(value:String){
        await("$value is actionable") {
            var target = label(value)
            while (target != null && !target.isClickable) target = target.parent
            target?.isEnabled == true && target.performAction(AccessibilityNodeInfo.ACTION_CLICK)
        }
    }
    private fun screenshot(name:String){
        instrumentation.waitForIdleSync()
        android.os.SystemClock.sleep(120)
        instrumentation.uiAutomation.takeScreenshot()?.let {bitmap->
            File(instrumentation.targetContext.cacheDir,name).outputStream().use {bitmap.compress(Bitmap.CompressFormat.PNG,100,it)}
            bitmap.recycle()
        }
    }
    // The alias has no built-in hint. Only the actual systemone probe can identify it.
    private class ProtocolFixture : AutoCloseable {
        private val server = ServerSocket(0, 4, InetAddress.getByName("127.0.0.1"))
        val url = "http://127.0.0.1:${server.localPort}/v1"
        val requests = CopyOnWriteArrayList<String>()
        val release = java.util.concurrent.CountDownLatch(1)
        val late = java.util.concurrent.CountDownLatch(1)
        private val worker = kotlin.concurrent.thread(isDaemon = true) {
            while (!server.isClosed) {
                val client = try { server.accept() } catch (e: java.net.SocketException) {
                    if (server.isClosed) break else throw e
                }
                client.use {
                    it.soTimeout = 5000
                    val input = it.getInputStream().bufferedReader(Charsets.US_ASCII)
                    val headers = generateSequence { input.readLine() }.takeWhile(String::isNotEmpty).toList()
                    check(headers.first().startsWith("POST /typesafe/v1/systemone "))
                    val length = headers.first { h -> h.startsWith("content-length:", true) }
                        .substringAfter(':').trim().toInt()
                    val body = CharArray(length) { input.read().toChar() }
                    val model = JSONObject(String(body)).getString("model")
                    requests.add(model)
                    val retry = model == "model-c" && requests.count { it == model } > 1
                    if (retry) release.await(4, java.util.concurrent.TimeUnit.SECONDS)
                    if (model == "model-d") late.await(4, java.util.concurrent.TimeUnit.SECONDS)
                    val decision = model == "model-b" || model == "model-d" || retry
                    val status = when {
                        decision -> "200 OK"
                        model == "model-c" -> "503 Service Unavailable"
                        else -> "404 Not Found"
                    }
                    val response = if (decision) """{"answers":{"probe":{"type":"noul","noul":0.99}}}""" else "{}"
                    it.getOutputStream().write(
                        "HTTP/1.1 $status\r\nContent-Length: ${response.length}\r\nConnection: close\r\n\r\n$response".toByteArray()
                    )
                }
            }
        }
        override fun close() {
            release.countDown()
            late.countDown()
            server.close()
            worker.join(1000)
        }
    }

    @Test fun rolesStageEditsAndSaveOnlyTheirFieldsOnReturn():Unit=runBlocking {
        val core=NativeRuntime.core(instrumentation.targetContext)
        val original=core.aiOptions()
        val monitor=instrumentation.addMonitor(MainActivity::class.java.name,null,false)
        var activity:MainActivity?=null;var model:ReaderModel?=null;var previous:ScreenState?=null;var providerId:String?=null
        val fixture = ProtocolFixture()
        val section=mutableStateOf("layout");val show=mutableStateOf(true)
        try {
            core.saveProvider(Provider("","custom","Autosave fixture",fixture.url,listOf("model-a","model-b","model-c","model-d"),false),null,false)
            val provider=core.providers().single {it.name=="Autosave fixture"};providerId=provider.id
            core.saveAiOptions(original.copy(layoutEnabled=false,layoutProvider=provider.id,layoutModel="model-a",layoutReasoning="none",translationProvider=provider.id,translationModel="model-a",chatProvider=provider.id,chatModel="model-a",chatReasoning="none",targetLanguage="system",showOriginal=false,translateToc=false,expertTranslation=false))
            android.os.ParcelFileDescriptor.AutoCloseInputStream(instrumentation.uiAutomation.executeShellCommand("am start -W -f 0x10008000 -n org.tortotech.torto.debug/org.tortotech.torto.MainActivity")).use {it.readBytes()}
            activity=monitor.waitForActivityWithTimeout(5000) as? MainActivity;assertNotNull(activity)
            instrumentation.runOnMainSync {model=ViewModelProvider(activity!!)[ReaderModel::class.java]}
            await("model loads"){model!!.state.value.loaded&&!model!!.state.value.busy}
            previous=model!!.state.value
            instrumentation.runOnMainSync {model!!.interfaceSettings("light","en");model!!.loadServices()}
            await("English interface and provider models load"){model!!.state.value.language=="en"&&!model!!.state.value.busy&&model!!.state.value.providers.any {it.id==provider.id&&"model-b" in it.models}}
            instrumentation.runOnMainSync {activity!!.setContent {
                val state by model!!.state.collectAsState()
                TortoTheme(state){ChoicePageHost {Surface(Modifier.fillMaxSize()){if(show.value)AiRoleSettings(state,model!!,section.value)}}}
            }}
            await("layout controls render"){label("Layout classification model")!=null}
            await("opening the classification settings probes the first model") { "model-a" in fixture.requests }
            screenshot("settings-layout-grouped.png")
            assertNull("Layout changes have no save button",label("Save"))
            assertNull(label("Manage providers and models"))
            click(node {it.isClickable&&it.isCheckable})
            clickLabel("Reasoning effort");clickLabel("Low")
            clickLabel("Layout classification model")
            await("model selection is a searchable page"){node {it.paneTitle?.toString()=="Layout classification model"}!=null&&node {it.isEditable}!=null}
            assertNull("The parent cannot be focused while choosing",label("AI layout"))
            assertEquals("Opening a child page does not commit its parent","model-a",core.aiOptions().layoutModel)
            assertTrue(node {it.isEditable}!!.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT,Bundle().apply {putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE,"model-b")}))
            fun option(name: String) = if (model!!.state.value.providers.size > 1) "$name · Autosave fixture" else name
            val modelB = option("model-b")
            await("models filter by the search query") { node { !it.isEditable && it.text?.toString() == modelB } != null }
            screenshot("settings-model-choice-page.png")
            val result=node {it.text?.toString()==modelB&&!it.isEditable}
            assertNotNull("The matching option is distinct from the search input",result)
            click(result)
            await("selecting an alias sends a new protocol probe") { "model-b" in fixture.requests }
            await("decision alias is detected") { isLayoutDecisionModel(fixture.url, "model-b") }
            await("decision model hides its reasoning control") { label("Layout classification model") != null && label("Reasoning effort") == null }
            assertEquals(listOf("model-a", "model-b"), fixture.requests.toList())
            assertFalse("Editing does not apply layout before returning",core.aiOptions().layoutEnabled)
            assertEquals("none",core.aiOptions().layoutReasoning)
            assertEquals("model-a",core.aiOptions().layoutModel)
            instrumentation.runOnMainSync {section.value="translation"}
            await("returning commits layout and opens translation"){label("Translation model")!=null&&model!!.state.value.aiOptions!!.let {it.layoutEnabled&&it.layoutModel=="model-b"&&it.layoutReasoning=="low"}&&!model!!.state.value.busy}
            screenshot("settings-translation-grouped.png")
            assertNull("Translation changes have no save button",label("Save"))
            assertNull(label("Manage providers and models"))
            clickLabel("Target language");clickLabel("Custom")
            await("custom language field appears after the choice dialog closes"){label("Custom language")!=null&&node {it.className?.toString()=="android.widget.EditText"}!=null}
            assertEquals("An incomplete custom language never replaces the saved target","system",core.aiOptions().targetLanguage)
            val input=node {it.className?.toString()=="android.widget.EditText"}!!
            assertTrue(input.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT,Bundle().apply {putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE,"Deutsch")}))
            android.os.SystemClock.sleep(350)
            assertEquals("Typing remains a draft until returning","system",core.aiOptions().targetLanguage)
            instrumentation.runOnMainSync {model!!.updateAiOptions {it.copy(showOriginal=true,expertTranslation=true)}}
            await("independent edits finish"){!model!!.state.value.busy&&model!!.state.value.aiOptions!!.expertTranslation}
            val latestInput=node {it.className?.toString()=="android.widget.EditText"}!!
            assertTrue(latestInput.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT,Bundle().apply {putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE,"Français")}))
            // Return before another composition; the final keystroke must survive.
            instrumentation.runOnMainSync {show.value=false}
            await("returning saves the final language"){model!!.state.value.aiOptions!!.targetLanguage=="Français"&&!model!!.state.value.busy}
            instrumentation.runOnMainSync {section.value="assistant";show.value=true}
            await("assistant settings render"){label("Chat model")!=null}
            screenshot("settings-assistant-grouped.png")
            assertNull("Assistant has no save button",label("Save"));assertNull(label("Manage providers and models"))
            assertNull(label("Tool call steps"));assertNull(label("History turns"))
            clickLabel("Chat model");clickLabel(modelB)
            clickLabel("Reasoning effort");clickLabel("Low")
            assertEquals("Assistant changes remain staged","model-a",core.aiOptions().chatModel)
            instrumentation.runOnMainSync {show.value=false}
            await("returning saves assistant settings"){model!!.state.value.aiOptions!!.chatModel=="model-b"&&model!!.state.value.aiOptions!!.chatReasoning=="low"&&!model!!.state.value.busy}
            val saved=core.aiOptions()
            assertEquals("Français",saved.targetLanguage);assertEquals("model-b",saved.layoutModel);assertEquals("low",saved.layoutReasoning)
            assertTrue("A return must not overwrite newer untouched fields",saved.showOriginal)
            assertTrue(saved.expertTranslation)
            instrumentation.runOnMainSync { section.value = "layout"; show.value = true }
            await("the confirmed type is visible on return") { label("Decision model") != null }
            clickLabel("Layout classification model")
            clickLabel(option("model-c"))
            await("a transient failure is visible") { label("Model type unconfirmed") != null }
            clickLabel("Retry detection")
            await("retry starts a new request") {
                fixture.requests.count { it == "model-c" } == 2 && label("Checking model type…") != null
            }
            instrumentation.runOnMainSync { show.value = false }
            await("the draft saves before the response arrives") {
                model!!.state.value.aiOptions?.layoutModel == "model-c" && !model!!.state.value.busy
            }
            assertEquals(LayoutProtocol.Checking, model!!.layoutProbe.value?.protocol)
            fixture.release.countDown()
            await("the probe finishes after leaving the page") {
                model!!.layoutProbe.value?.protocol == LayoutProtocol.Decision &&
                    isLayoutDecisionModel(fixture.url, "model-c")
            }
            instrumentation.runOnMainSync { show.value = true }
            clickLabel("Layout classification model")
            clickLabel(option("model-d"))
            await("the slow model starts checking") { "model-d" in fixture.requests }
            clickLabel("Layout classification model")
            // The generation selector can also show model-a on the parent page.
            await("the classification picker owns the screen") {
                node { it.paneTitle?.toString() == "Layout classification model" } != null &&
                    node { it.isEditable } != null
            }
            clickLabel(option("model-a"))
            await("the cached chat model replaces the pending selection") {
                label("Chat model, vision required") != null
            }
            fixture.late.countDown()
            await("the old request finished in the native layer") { isLayoutDecisionModel(fixture.url, "model-d") }
            instrumentation.waitForIdleSync()
            assertNotNull(label("Reasoning effort"))
            assertEquals("model-a", model!!.layoutProbe.value?.selection?.model)
            assertEquals(1, fixture.requests.count { it == "model-a" })
            instrumentation.runOnMainSync { show.value = false }
            await("the final selection saves") {
                model!!.state.value.aiOptions?.layoutModel == "model-a" && !model!!.state.value.busy
            }
            assertNull(model!!.state.value.error)
        }finally {
            fixture.close()
            instrumentation.runOnMainSync {show.value=false}
            await("role contents dispose"){label("Layout classification model")==null&&label("Translation model")==null&&label("Chat model")==null}
            if(model!=null){
                instrumentation.runOnMainSync {model!!.saveAiOptions(original);previous?.let {model!!.interfaceSettings(it.appTheme,it.language)}}
                await("original settings restore"){!model!!.state.value.busy&&model!!.state.value.aiOptions==original&&(previous==null||model!!.state.value.appTheme==previous!!.appTheme&&model!!.state.value.language==previous!!.language)}
            }else core.saveAiOptions(original)
            providerId?.let {core.deleteProvider(it)}
            activity?.let {instrumentation.runOnMainSync {it.finish()}}
            instrumentation.removeMonitor(monitor)
        }
    }
}

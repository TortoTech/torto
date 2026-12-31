package org.tortotech.torto

import android.app.Application
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.util.LruCache
import android.net.Uri
import android.provider.OpenableColumns
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import java.io.File
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import org.tortotech.torto.core.*
import org.tortotech.torto.core.Annotation

internal const val DefaultReadingFontSize = 20f
internal val readingSizeStops by lazy { readingFontSizes() }
internal fun readingFontSize(value:Float) = readingSizeStops[readingFontSizeIndex(value)]

data class ReaderInteraction(val kind:String,val text:String,val target:String,val frame:ReaderFrame?=null,val markup:String="",val marker:String="",val indicator:Rect?=null,val revision:ULong=0u)
data class ReaderTile(val id: ULong, val bitmap: Bitmap)
data class ReaderFrame(
    val bitmap: Bitmap, val info: PageInfo, val rasterId: ULong = 0uL,
    val tiles: List<ReaderTile> = emptyList(),
)
data class DocumentFrame(val id:String,val index:UInt,val total:UInt,val frame:ReaderFrame,val controls:List<ReadingControl>,val firstTextBaseline:Float?=null,val contentHeight:Float=0f)
data class ReadingCompletion(val statistics:BookStatistics,val finishedBooks:UInt)
data class ShelfPreferences(
    val filter: ShelfFilter = ShelfFilter.ALL,
    val groupId: String? = null,
)

data class ScreenState(
    val books: List<BookSummary> = emptyList(), val loaded: Boolean = false, val active: BookSummary? = null,
    val bookGroups: List<BookGroup> = emptyList(), val bookGroupAssignments: Map<String, String> = emptyMap(),
    val toReadIds: Set<String> = emptySet(), val finishedIds: Set<String> = emptySet(),
    val shelfPreferences: ShelfPreferences = ShelfPreferences(),
    val bookLanguages:List<String> = emptyList(),
    val cloudResume:CloudResumeOffer?=null,
    val frame: ReaderFrame? = null, val openingBook:Boolean=false, val readerContentLoading:Boolean=false, val turnCompletion:Long=0, val toc: List<TocItem> = emptyList(),
    val previousPage:ReaderFrame?=null,val nextPage:ReaderFrame?=null,
    val completionPage:Boolean=false,val completion:ReadingCompletion?=null,val completionLoading:Boolean=false,val completionError:String?=null,
    val hits: List<SearchHit> = emptyList(), val selected: SelectedText? = null,
    val folderProgress: FolderProgress? = null,
    val importProblem: ImportProblem? = null,
    val busy: Boolean = false, val error: String? = null, val notice: String? = null,
    val services: ServiceSettings? = null,
    val cloud:CloudOptions?=null,val cloudPresets:List<CloudPreset> = emptyList(),val cloudStatus:CloudStatus=CloudStatus(),
    val statsPeriod:StatisticsPeriod?=null,val statsKind:String="week",val statsOffset:Int=0,val statsLoading:Boolean=false,val bookStatistics:BookStatistics?=null,val statsBookId:String?=null,
    val appVersion:String="",val acceptBetaUpdates:Boolean=false,val checkingUpdate:Boolean=false,val appUpdate:AppUpdate?=null,val updateChecked:Boolean=false,val downloadingUpdate:Boolean=false,val updateProgress:UInt=0u,val updateError:String?=null,val downloadedUpdate:String?=null,val diagnosticFile:String?=null,
    val monoTypeface:android.graphics.Typeface=android.graphics.Typeface.MONOSPACE,
    val reading:ReadingOptions?=null,val fontFamilies:FontFamilies?=null,val fontCatalog:ReaderFontCatalog?=null,val downloadingFontFamily:String?=null,val downloadingFontProgress:Int=0,val activeBookIsCjk:Boolean=true,val aiOptions:AiOptions?=null,
    val fontsDownloading:Boolean=false,val fontsReady:Boolean=false,val fontsError:String?=null,val fontApplyAvailable:Boolean=false,
    val fontNoticeUntil:Long=0,
    val providers:List<Provider> = emptyList(),val providerKinds:List<ProviderKind> = emptyList(),
    val modelChoices:Map<String,List<String>> = emptyMap(),val modelFetchError:String?=null,val fetchingModels:Boolean=false,
    val settingsRevision:Long=0, val aiStage:String="",val aiCompleted:UInt=0u,val aiTotal:UInt=0u,val aiError:String?=null,val aiErrorEvent:ULong=0u,val aiNoticeUntil:Long=0,val aiErrorKind:String="",
    val annotations: List<Annotation> = emptyList(), val annotationPreviewId:String?=null, val statistics: ReadingStatistics? = null,
    val messages: List<ChatMessage> = emptyList(), val chatWorking: Boolean = false,
    val chatStreamId:String="",val chatSources:Map<String,List<ChatSource>> = emptyMap(),val chatLoadingSources:Set<String> = emptySet(),val chatSourceErrors:Set<String> = emptySet(),
    val chatDraft:String="",val draftImages:List<ChatAttachment> = emptyList(),val sendingImages:List<ChatAttachment> = emptyList(),
    val chatContent: String = "", val chatReasoning: String = "", val chatActivity: String = "", val chatQuestion: String = "",
    val focusChatKey: String? = null, val focusChatMessages: List<ChatMessage> = emptyList(),
    val focusChatDraft: String = "", val focusChatDrafts: Map<String, String> = emptyMap(),
    val focusChatWorking: Boolean = false, val focusChatWorkingKey: String? = null,
    val focusChatQuestion: String = "", val focusChatContent: String = "",
    val focusChatReasoning: String = "", val focusChatActivity: String = "",
    val changes: List<ChatChange> = emptyList(), val translated: Boolean = false,
    val selectionMode: String = "free",
    val wordSelectionAvailable:Boolean=true,
    val interaction:ReaderInteraction?=null,val focus:Boolean=true,val focusAvailable:Boolean=false,val markdown:Boolean=false,val gestureOnboardingPending:Boolean=false,val chromeVisible:Boolean=true,val readerMoving:Boolean=false,val quietUpdate:Boolean=false,
    val processing:Boolean=false,val enhancing:Boolean=false,val autoLayout:Boolean=false,
    val appTheme: String = "system", val language: String = "system",
    val fontSize: Float = DefaultReadingFontSize, val unified: Boolean = false, val dark: Boolean = false,
    val readingBrightness:Float=-1f,
)
object NativePixels {
    init { System.loadLibrary("torto_android") }
    @JvmStatic external fun copyPage(id: Long, bitmap: Bitmap): Boolean
}
internal data class LayoutSelection(val provider: String, val baseUrl: String, val model: String) {
    fun appliesTo(options: AiOptions) =
        options.layoutEnabled && options.layoutProvider == provider && options.layoutModel == model
}
internal enum class LayoutProtocol { Checking, Decision, Chat, Unconfirmed }
internal data class LayoutProbe(val selection: LayoutSelection, val protocol: LayoutProtocol)

class ReaderModel(application: Application) : AndroidViewModel(application) {
    private val core = NativeRuntime.core(application)
    private val mutable = MutableStateFlow(ScreenState())
    val state = mutable.asStateFlow()
    private val operations = Mutex()
    private var completionJob:Job?=null
    private var annotationPreviewGeneration=0L
    private var searchGeneration=0L
    private var statsGeneration=0L
    private var statsPeriodJob:Job?=null
    private var statsPeriodRequest:Pair<String,Int>?=null
    private var updateGeneration=0L
    private var updateCheckStarted=false
    private var updateRequest:ChatRequest?=null
    private var updateCheckJob:Job?=null
    private var reader: MobileReader? = null
    private var readerBook: String? = null
    // A book that cannot focus (for example a native PDF) must not replace the preference.
    private var preferredMode = PageTurnMode.FOCUS
    private val preferredFocus get() = preferredMode == PageTurnMode.FOCUS
    @Volatile private var previewOnboardingRequested=false
    private var classicSelection="free"
    private var focusedSelection="paragraph"
    private fun selectionFor(focus:Boolean,words:Boolean=state.value.wordSelectionAvailable)=
        effectiveReadingSelection(if(focus)focusedSelection else classicSelection,focus,words)
    private var documentGeneration=0L
    private var documentId:String?=null
    @Volatile private var generation = 0L
    private var viewport: Viewport? = null
    private var resizeJob: Job? = null
    private var fontFamiliesJob:Job?=null
    private var turnPreviewJob:Job?=null
    private var turnPreviewGeneration=0L
    private var chatRequest: ChatRequest? = null
    private var chatJob: Job? = null
    private var focusChatRequest: ChatRequest? = null
    private var focusChatJob: Job? = null
    private var documentMoving=false
    private var documentSelected=false
    private var aiUiEpoch=0uL
    private var aiVersion=0uL
    private var aiDemandJob:Job?=null
    private var aiUiBlocked=false
    private var manualLayout=false
    private data class ViewportScroll(val context: ULong, val target: Double, val velocity: Float)
    private var viewportPending: ViewportScroll? = null
    private var scrollPending=0f
    private var scrollJob:Job?=null
    private var refineJob: Job? = null
    private var selectionPending:FloatArray?=null
    private var selectionJob:Job?=null
    private var selectionHandle=false
    private val missingCovers = LruCache<String, Boolean>(256)
    private val covers = object : LruCache<String, Bitmap>(8 * 1024 * 1024) { override fun sizeOf(key: String, value: Bitmap) = value.allocationByteCount }
    suspend fun feedbackSession(environment:FeedbackEnvironment, shelfOnly:Boolean = false):MobileFeedback = operations.withLock {
        withContext(NonCancellable){core.openFeedback(if (shelfOnly) null else reader,environment)}
    }
    fun cachedCover(id: String): Bitmap? = covers.get(id)
    suspend fun cover(id: String): Bitmap? {
        covers.get(id)?.let { return it }
        if (missingCovers.get(id) == true) return null
        return try {
            val bytes = core.cover(id) ?: return null.also { missingCovers.put(id,true) }
            withContext(Dispatchers.Default) { BitmapFactory.decodeByteArray(bytes,0,bytes.size)?.also { covers.put(id,it) } }
        } catch (e: CancellationException) { throw e } catch (_: Exception) { missingCovers.put(id,true); null }
    }
    init {
        var observedFonts=ReadingFonts.state.value.revision
        viewModelScope.launch {ReadingFonts.state.collect {fonts->
            mutable.update {it.copy(fontsDownloading=fonts.running,fontsReady=fonts.ready,fontsError=fonts.error)}
            if(fonts.revision>observedFonts) {
                observedFonts=fonts.revision
                if(fonts.downloaded>0u&&fonts.ready)try {
                    val active=reader
                    val families=core.fontFamilies()
                    val catalog=runCatching {core.readerFontCatalog()}.getOrNull()
                    mutable.update {
                        val inReader=active!=null&&reader===active&&readerBook==it.active?.id
                        it.copy(
                            fontFamilies=families,
                            fontCatalog=catalog ?: it.fontCatalog,
                            fontApplyAvailable=inReader,
                            notice=if(inReader)"默认字体下载完成" else it.notice,
                            fontNoticeUntil=if(inReader)android.os.SystemClock.uptimeMillis()+5000 else it.fontNoticeUntil,
                        )
                    }
                }catch(e:CancellationException){throw e}catch(_:Exception){DiagnosticLog.record(getApplication(),"fonts.refresh_failed")}
            }
        }}
        viewModelScope.launch { CloudRuntime.state.collect { status ->
            if (status.coverRevision != state.value.cloudStatus.coverRevision) missingCovers.evictAll()
            mutable.update { it.copy(cloudStatus = status) }
        } }
        viewModelScope.launch { CloudRuntime.state.map { it.revision }.distinctUntilChanged().drop(1).collectLatest {
            delay(250)
            runCatching { core.books() }.onSuccess { books ->
                val groups = runCatching { core.bookGroups() }.getOrNull()
                missingCovers.evictAll()
                mutable.update {
                    (if (groups == null) it else it.withShelfSnapshot(groups)).copy(books = books)
                }
                checkCloudResume()
            }
        } }
        viewModelScope.launch(Dispatchers.IO) {
            state.first { it.loaded }
            val preferences = application.getSharedPreferences("shelf", 0)
            state.map { it.shelfPreferences }.distinctUntilChanged().collect { shelf ->
                preferences.edit().putString("filter", shelf.filter.name).putString("group", shelf.groupId).apply()
            }
        }
        runOperation {
        val preferences=withContext(Dispatchers.IO) { application.getSharedPreferences("reading",0).let {
            val savedSize=it.getFloat("size",DefaultReadingFontSize);val size=readingFontSize(savedSize)
            if(savedSize!=size)check(it.edit().putFloat("size",size).commit())
            Triple(size,it.getBoolean("unified",false),it.getBoolean("dark",false))
        } }
        val system=withContext(Dispatchers.IO) { application.getSharedPreferences("interface",0).let { it.getString("theme","system")!! to it.getString("language","system")!! } }
        mutable.update { it.copy(appTheme=system.first,language=system.second) }
        val brightness=withContext(Dispatchers.IO){application.getSharedPreferences("reading",0).getFloat("brightness",-1f)}
        mutable.update {it.copy(readingBrightness=if(brightness.isFinite()&&brightness>=0f)brightness.coerceIn(.01f,1f)else -1f)}
        val automatic=withContext(Dispatchers.IO){application.getSharedPreferences("reading",0).let {Triple(it.getBoolean("autoLayout",false), when {
            it.getBoolean("focus",true) -> PageTurnMode.FOCUS
            it.getBoolean("vertical",false) -> PageTurnMode.VERTICAL
            else -> PageTurnMode.HORIZONTAL
        }, !it.getBoolean("gestureOnboardingShown",false))}}
        preferredMode=automatic.second
        mutable.update {it.copy(autoLayout=automatic.first,focus=preferredFocus,gestureOnboardingPending=automatic.third)}
        val (version, acceptBetaUpdates) = withContext(Dispatchers.IO) {
            val preferences = application.getSharedPreferences("interface", 0)
            preferences.edit().remove("updateSource").apply()
            application.packageManager.getPackageInfo(application.packageName, 0).versionName.orEmpty() to
                preferences.getBoolean("acceptBetaUpdates", false)
        }
        val cloud=core.cloudOptions();mutable.update {it.copy(cloud=cloud,appVersion=version,acceptBetaUpdates=acceptBetaUpdates)}
        val reading=core.readingOptions();var ai=core.aiOptions()
        withContext(Dispatchers.IO){application.getSharedPreferences("reading",0).let {
            classicSelection=readingSelectionPreference(it.getString("selectionClassic",it.getString("selection",null)),false)
            focusedSelection=readingSelectionPreference(it.getString("selectionFocus",null),true)
        }}
        val migrated=withContext(Dispatchers.IO){application.getSharedPreferences("reading",0).getBoolean("aiSettingsMigrated",false)}
        if(!migrated){ai=core.saveAiOptions(ai.copy(layoutEnabled=automatic.first&&ai.layoutEnabled));withContext(Dispatchers.IO){application.getSharedPreferences("reading",0).edit().putBoolean("aiSettingsMigrated",true).commit()}}
        updateMonospace(reading.monospaceFont)
        mutable.update {it.copy(reading=reading,aiOptions=ai,autoLayout=ai.layoutEnabled,translated=reading.translated,selectionMode=selectionFor(it.focus))}
        val shelf = withContext(Dispatchers.IO) {
            application.getSharedPreferences("shelf", 0).let { saved ->
                ShelfPreferences(
                    filter = ShelfFilter.entries.firstOrNull { it.name == saved.getString("filter", null) } ?: ShelfFilter.ALL,
                    groupId = saved.getString("group", null),
                )
            }
        }
        val books = core.books()
        val services = runCatching { core.serviceSettings() }.getOrNull()
        val groups = runCatching { core.bookGroups() }.getOrNull()
        mutable.update { previous ->
            val updated = groups?.let { previous.withShelfSnapshot(it) } ?: previous
            updated.copy(
                books = books, services = services, loaded = true, fontSize = preferences.first,
                unified = preferences.second, dark = preferences.third, shelfPreferences = shelf,
            )
        }
        if (previewOnboardingRequested) {
            previewOnboardingRequested = false
            preferredMode = PageTurnMode.FOCUS
            mutable.update { it.copy(gestureOnboardingPending = true, focus = true) }
            if (state.value.active == null && books.isNotEmpty()) {
                withContext(Dispatchers.Main) { open(books.first()) }
            }
        }
    } }

    private fun runOperation(quietUpdate:Boolean=false,block: suspend () -> Unit) {
        viewModelScope.launch {
            operations.withLock {
                mutable.update { it.copy(busy = true, quietUpdate=quietUpdate,error = null) }
                try { withContext(NonCancellable) { block() } }
                catch (e: CancellationException) { throw e }
                catch (e: Exception) {
                    if(e.message.orEmpty().contains("database is locked",ignoreCase=true))DiagnosticLog.record(getApplication(),"database_locked navigation=$quietUpdate")
                    mutable.update { it.copy(error = e.message ?: "操作失败") }
                }
                finally { mutable.update { it.copy(busy = false,quietUpdate=false) } }
            }
        }
    }
    fun clearError() { mutable.update { it.copy(error = null) } }
    fun dismissGestureOnboarding() {
        if (!state.value.gestureOnboardingPending) return
        mutable.update { it.copy(gestureOnboardingPending = false) }
        viewModelScope.launch(Dispatchers.IO) {
            getApplication<Application>().getSharedPreferences("reading", 0).edit().putBoolean("gestureOnboardingShown", true).apply()
        }
    }
    fun requestGestureOnboardingPreview() {
        preferredMode = PageTurnMode.FOCUS
        mutable.update { it.copy(gestureOnboardingPending = true) }
        val current = state.value
        if (!current.loaded) {
            previewOnboardingRequested = true
            return
        }
        if (current.active == null && current.books.isNotEmpty()) {
            open(current.books.first())
        } else if (current.active != null && !current.focus && current.focusAvailable) {
            focus(true)
        }
    }
    fun setReadingBrightness(value:Float,persist:Boolean=true){
        if(!value.isFinite())return
        mutable.update {it.copy(readingBrightness=if(value<0f)-1f else value.coerceIn(.01f,1f))}
        if(!persist)return
        viewModelScope.launch {operations.withLock {withContext(Dispatchers.IO){
            getApplication<Application>().getSharedPreferences("reading",0).edit().putFloat("brightness",state.value.readingBrightness).apply()
        }}}
    }
    fun clearNotice(expected:String?=null,fontUntil:Long?=null,resumeRevision:String?=null) {mutable.update {
        if(expected!=null&&it.notice!=expected||fontUntil!=null&&it.fontNoticeUntil!=fontUntil||resumeRevision!=null&&it.cloudResume?.revisionKey!=resumeRevision)it else it.copy(notice=null)
    }}
    private suspend fun reloadSettings(){
        val providers=core.providers();val kinds=core.providerKinds();val ai=core.aiOptions();val reading=core.readingOptions().copy(translated=state.value.translated);val services=core.serviceSettings();val cloud=core.cloudOptions();val presets=core.cloudPresets()
        mutable.update {
            val clearResume = !cloud.enabled || it.cloud?.account != cloud.account
            it.copy(providers=providers,providerKinds=kinds,cloud=cloud,cloudPresets=presets,aiOptions=ai,reading=reading,autoLayout=ai.layoutEnabled,services=services,
                cloudResume=if(clearResume)null else it.cloudResume,
                notice=if(clearResume&&it.notice=="发现其他设备进度")null else it.notice)
        }
    }
    fun loadServices() = runOperation {reloadSettings()}
    fun loadFonts(force:Boolean=false) {
        if(!force&&state.value.fontCatalog!=null||fontFamiliesJob?.isActive==true)return
        // Font discovery is read-only metadata, not a user operation. Keep the
        // existing page interactive and share the result across settings visits.
        // Download completion refreshes this cache in the ReadingFonts collector.
        fontFamiliesJob=viewModelScope.launch {
            operations.withLock {withContext(NonCancellable){
                try {
                    val fonts=core.fontFamilies()
                    val catalog=core.readerFontCatalog()
                    val langs=runCatching {reader?.bookLanguages().orEmpty()}.getOrDefault(emptyList())
                    val isCjk=langs.isEmpty()||langs.any {val l=it.lowercase();l.startsWith("zh")||l.startsWith("ja")||l.startsWith("ko")}
                    mutable.update {it.copy(fontFamilies=fonts,fontCatalog=catalog,activeBookIsCjk=isCjk)}
                }catch(e:CancellationException){throw e}
                catch(_:Exception){DiagnosticLog.record(getApplication(),"fonts.discovery_failed")}
            }}
        }
    }
    fun selectFont(family:String,downloaded:Boolean,apply:(ReadingOptions)->ReadingOptions){
        if(state.value.downloadingFontFamily!=null)return
        if(downloaded){
            state.value.reading?.let {saveReadingOptions(apply(it))}
            return
        }
        viewModelScope.launch {
            mutable.update {it.copy(downloadingFontFamily=family,downloadingFontProgress=0)}
            try {
                core.downloadFontFamily(family,object:FontDownloadProgress{
                    override fun onProgress(percent:UByte){
                        mutable.update {it.copy(downloadingFontProgress=percent.toInt())}
                    }
                })
                val catalog=core.readerFontCatalog()
                mutable.update {it.copy(fontCatalog=catalog,downloadingFontFamily=null,downloadingFontProgress=0)}
                state.value.reading?.let {saveReadingOptions(apply(it))}
            }catch(e:CancellationException){
                mutable.update {it.copy(downloadingFontFamily=null,downloadingFontProgress=0)}
                throw e
            }catch(e:Exception){
                mutable.update {it.copy(downloadingFontFamily=null,downloadingFontProgress=0,notice=e.message ?: localized("字体下载失败", "Font download failed"))}
            }
        }
    }
    fun importCustomFont(uri:Uri){
        viewModelScope.launch {
            val ctx=getApplication<Application>()
            val result=withContext(Dispatchers.IO){
                runCatching {
                    val name=ctx.contentResolver.query(uri,arrayOf(android.provider.OpenableColumns.DISPLAY_NAME),null,null,null)?.use {c->
                        if(c.moveToFirst())c.getString(0)else null
                    } ?: "custom-font.ttf"
                    val temp=File(ctx.cacheDir,"import-${System.currentTimeMillis()}-$name")
                    ctx.contentResolver.openInputStream(uri)?.use {input->temp.outputStream().use {input.copyTo(it)}}
                        ?: error("Cannot read file")
                    try { core.importCustomFont(temp.absolutePath) } finally { temp.delete() }
                }
            }
            result.onSuccess {imported->
                val catalog=runCatching {core.readerFontCatalog()}.getOrNull()
                mutable.update {it.copy(fontCatalog=catalog ?: it.fontCatalog,notice=localized("已导入字体：{n}", "Imported font · {n}", imported.label))}
            }.onFailure {e->
                mutable.update {it.copy(notice=e.message ?: localized("导入字体失败", "Failed to import font"))}
            }
        }
    }
    private suspend fun updateMonospace(family:String){
        val file=core.monospaceFile(family)
        val face=withContext(Dispatchers.IO){runCatching {file?.let {android.graphics.Typeface.Builder(File(it.path)).setTtcIndex(it.index.toInt()).build()}}.getOrNull() ?: android.graphics.Typeface.MONOSPACE}
        mutable.update {it.copy(monoTypeface=face)}
    }
    fun saveReadingOptions(options:ReadingOptions){cancelAi();val token=generation;runOperation{
        core.saveReadingOptions(options)
        if(state.value.reading?.monospaceFont!=options.monospaceFont)updateMonospace(options.monospaceFont)
        if(token==generation){mutable.update {it.copy(reading=options)};reader?.let {publish(it.applyReadingOptions(options),token)}}

    }}
    fun saveProvider(provider:Provider,key:String,clearKey:Boolean,done:()->Unit={}) {cancelAi();runOperation {core.saveProvider(provider,key.takeIf {it.isNotBlank()},clearKey);reloadSettings();reader?.let {publish(it.reloadAiOptions())};mutable.update {it.copy(settingsRevision=it.settingsRevision+1)};done()}}
    fun deleteProvider(id:String){cancelAi();runOperation {core.deleteProvider(id);reloadSettings();reader?.let {publish(it.reloadAiOptions())};mutable.update {it.copy(settingsRevision=it.settingsRevision+1)}}}
    private val probe = MutableStateFlow<LayoutProbe?>(null)
    internal val layoutProbe = probe.asStateFlow()
    private var probeJob: Job? = null

    // Selection and the initial composition may request the same probe. Own it
    // here so returning from the role sheet doesn't cancel an in-flight lookup.
    internal fun probeLayoutModel(selection: LayoutSelection, retry: Boolean = false) {
        if (!retry && probe.value?.selection == selection) return
        probeJob?.cancel()
        val pending = LayoutProbe(selection, LayoutProtocol.Checking)
        probe.value = pending
        val applied = state.value.aiOptions?.takeIf { retry && selection.appliesTo(it) }
        val token = generation
        val session = reader
        probeJob = viewModelScope.launch {
            val result = try {
                core.probeLayoutModel(selection.provider, selection.model)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                "unconfirmed"
            }
            if (probe.value !== pending) return@launch
            val protocol = when {
                result == "decision" -> LayoutProtocol.Decision
                result == "chat" -> LayoutProtocol.Chat
                isLayoutDecisionModel(selection.baseUrl, selection.model) -> LayoutProtocol.Decision
                else -> LayoutProtocol.Unconfirmed
            }
            probe.value = LayoutProbe(selection, protocol)
            // Retrying a previously saved model may not change any draft field.
            if (applied != null && session != null && protocol != LayoutProtocol.Unconfirmed) {
                reloadAfterProbe(session, token, applied)
            }
        }
    }

    private fun reloadAfterProbe(session: MobileReader, token: Long, saved: AiOptions) {
        fun current() = token == generation && reader === session && state.value.aiOptions === saved
        if (current()) runOperation(quietUpdate = true) {
            if (current()) publish(session.reloadAiOptions(), token)
        }
    }

    fun loadCachedModels(providerId:String,cacheKey:String){
        if(providerId.isBlank()||state.value.modelChoices.containsKey(cacheKey))return
        viewModelScope.launch {
            val cached=runCatching {core.cachedModels(providerId)}.getOrDefault(emptyList())
            if(cached.isNotEmpty()){
                mutable.update {it.copy(modelChoices=it.modelChoices+(cacheKey to cached))}
            }
        }
    }
    fun fetchModels(provider:Provider,key:String,clearKey:Boolean=false) {
        if(state.value.fetchingModels)return
        viewModelScope.launch {
            val cacheKey=provider.kind+":"+provider.baseUrl
            mutable.update {it.copy(fetchingModels=true,modelFetchError=null)}
            try {
                val models=core.fetchModels(provider,if(clearKey)"" else key.takeIf {it.isNotBlank()})
                mutable.update {it.copy(modelChoices=it.modelChoices+(cacheKey to models))}
            } catch(e:CancellationException) {
                throw e
            } catch(e:Exception) {
                mutable.update {it.copy(modelFetchError=e.message)}
            } finally {
                mutable.update {it.copy(fetchingModels=false)}
            }
        }
    }
    private suspend fun persistAiOptions(options:AiOptions,token:Long){
        val saved=core.saveAiOptions(options);mutable.update {it.copy(aiOptions=saved,autoLayout=saved.layoutEnabled,aiError=null)}
        val session = reader ?: return
        if (token != generation) return
        val pending = probe.value
        val job = probeJob
        if (pending?.protocol == LayoutProtocol.Checking && pending.selection.appliesTo(saved) &&
            job != null
        ) {
            // Never wait for the network inside the serialized reader operations.
            viewModelScope.launch {
                job.join()
                reloadAfterProbe(session, token, saved)
            }
        } else {
            publish(session.reloadAiOptions(), token)
        }
    }
    fun saveAiOptions(options:AiOptions){cancelAi();val token=generation;runOperation {persistAiOptions(options,token)}}
    /** Merge edits when the serialized operation runs, so rapid changes never
     * overwrite another setting using an older composable snapshot. */
    fun updateAiOptions(change:(AiOptions)->AiOptions){val token=generation;runOperation(quietUpdate=true){
        val current=state.value.aiOptions ?: core.aiOptions()
        val next=change(current)
        if(next==current)return@runOperation
        cancelAi()
        persistAiOptions(next,token)
    }}
    fun saveAi(url: String, key: String, layout: String, translation: String, chat: String, language: String) = runOperation {
        core.saveAiSettings(url.trim(),key.takeIf { it.isNotBlank() },layout.trim(),translation.trim(),chat.trim(),language)
        val settings=core.serviceSettings();mutable.update { it.copy(services=settings,notice="AI 设置已保存") }
    }
    fun saveSync(url: String, user: String, password: String) {
        val options = state.value.cloud ?: return
        saveCloud(options.copy(enabled = true, provider = "custom", url = url.trim(), username = user.trim()), password)
    }
    fun saveCloud(options:CloudOptions,password:String,clearPassword:Boolean=false,done:()->Unit={}){
        CloudRuntime.cancel()
        runOperation {val saved=core.saveCloudOptions(options,if(clearPassword)"" else password.takeIf {it.isNotBlank()});val services=core.serviceSettings();mutable.update {it.copy(cloud=saved,services=services)};withContext(Dispatchers.IO){CloudRuntime.schedule(getApplication());if(CloudRuntime.foreground)CloudRuntime.foreground(getApplication(),true)};done()}
    }
    fun synchronize() {
        viewModelScope.launch {
            try {
                val result = CloudRuntime.perform(getApplication(), CloudSyncTrigger.MANUAL)
                if (result?.summary != null && result.error == null && result.retryAfterMs == null) {
                    mutable.update { it.copy(notice = "同步完成") }
                }
            } catch (error: Exception) {
                if (error is CancellationException) throw error
                mutable.update { it.copy(error = error.message) }
            }
        }
    }
    fun applicationForeground(value:Boolean){
        CloudRuntime.foreground(getApplication(),value)
        DiagnosticLog.record(getApplication(),if(value)"app.foreground" else "app.background")
        if(!value){reader?.stopAi();mutable.update {it.copy(processing=false,enhancing=false)}}
        if(!value)viewModelScope.launch {operations.withLock {withContext(NonCancellable){reader?.readingActivity(false,false)}};CloudRuntime.exit(getApplication())}
    }
    fun loadStatisticsPeriod(kind:String,offset:Int){
        val request=kind to offset
        if(statsPeriodJob?.isActive==true&&statsPeriodRequest==request)return
        statsPeriodRequest=request
        statsPeriodJob?.cancel()
        val token=++statsGeneration;mutable.update {it.copy(statsKind=kind,statsOffset=offset,statsLoading=true)}
        statsPeriodJob=viewModelScope.launch {try{val value=core.statisticsPeriod(kind,offset);if(token==statsGeneration)mutable.update {it.copy(statsPeriod=value)}}
            catch(e:Exception){if(e !is CancellationException&&token==statsGeneration)mutable.update {it.copy(error=e.message)}}
            finally{if(token==statsGeneration)mutable.update {it.copy(statsLoading=false)}}}
    }
    fun selectStatisticsBook(id:String){mutable.update {it.copy(statsBookId=id,bookStatistics=null)}}
    fun loadBookStatistics(id:String){
        statsPeriodJob?.cancel()
        val token=++statsGeneration;mutable.update {it.copy(bookStatistics=null,statsLoading=true)}
        viewModelScope.launch {try{val detail=core.bookStatistics(id);if(token==statsGeneration)mutable.update {it.copy(bookStatistics=detail)}}
            catch(e:Exception){if(token==statsGeneration)mutable.update {it.copy(error=e.message)}}
            finally{if(token==statsGeneration)mutable.update {it.copy(statsLoading=false)}}}
    }
    fun setAcceptBetaUpdates(enabled: Boolean) {
        if (BuildConfig.FDROID) return
        if (enabled == state.value.acceptBetaUpdates) return
        getApplication<Application>().getSharedPreferences("interface", 0)
            .edit().putBoolean("acceptBetaUpdates", enabled).apply()
        ++updateGeneration
        updateCheckJob?.cancel()
        updateRequest?.cancel()
        mutable.update {
            it.copy(acceptBetaUpdates = enabled, checkingUpdate = false, updateChecked = false,
                appUpdate = null, downloadedUpdate = null, downloadingUpdate = false,
                updateProgress = 0u, updateError = null)
        }
        checkUpdates()
    }

    fun checkUpdatesIfNeeded(){if(!updateCheckStarted)checkUpdates()}
    fun checkUpdates(){
        if (BuildConfig.FDROID) return
        if(!state.value.loaded||state.value.appVersion.isBlank()||state.value.checkingUpdate||state.value.downloadingUpdate||state.value.downloadedUpdate!=null)return
        updateCheckStarted=true
        val token=++updateGeneration;val snapshot=state.value;mutable.update {it.copy(checkingUpdate=true,updateChecked=false,updateError=null,appUpdate=null,downloadedUpdate=null)}
        updateCheckJob = viewModelScope.launch {try{val update=UpdateChecks.load(core,snapshot.appVersion,android.os.Build.SUPPORTED_ABIS.first(),"automatic",snapshot.acceptBetaUpdates);if(token==updateGeneration)mutable.update {it.copy(appUpdate=update,updateChecked=true)}}
            catch(e:CancellationException){throw e}
            catch(e:Exception){if(token==updateGeneration)mutable.update {it.copy(updateError=e.message)}}
            finally{if(token==updateGeneration)mutable.update {it.copy(checkingUpdate=false)}}}
    }
    fun downloadUpdate(){
        if (BuildConfig.FDROID) return
        val snapshot=state.value
        if(snapshot.downloadingUpdate||snapshot.downloadedUpdate!=null)return
        val update=snapshot.appUpdate ?: return;val token=updateGeneration;val request=ChatRequest();updateRequest=request
        request.observeAi(object:AiProgressListener {override fun update(stage:String,completed:UInt,total:UInt){if(token==updateGeneration)mutable.update {it.copy(updateProgress=completed)}}})
        mutable.update {it.copy(downloadingUpdate=true,updateError=null,updateProgress=0u)}
        viewModelScope.launch {try{val path=withContext(NonCancellable){core.downloadUpdate(update.token,android.os.Build.SUPPORTED_ABIS.first(),request)};if(token==updateGeneration)mutable.update {it.copy(downloadedUpdate=path)}}
            catch(e:Exception){if(token==updateGeneration)mutable.update {it.copy(updateError=e.message)}}
            finally{request.close();if(updateRequest===request)updateRequest=null;if(token==updateGeneration)mutable.update {it.copy(downloadingUpdate=false)}}}
    }
    fun cancelUpdate(){updateRequest?.cancel()}
    fun prepareInstall(context:android.content.Context){
        if (BuildConfig.FDROID) return
        val path=state.value.downloadedUpdate ?: return
        viewModelScope.launch {try{withContext(Dispatchers.IO){verifyDownloadedApk(context,path)};installDownloadedApk(context,path)}catch(e:Exception){mutable.update {it.copy(downloadedUpdate=null,updateError=e.message)}}}
    }
    fun exportDiagnostics(context:android.content.Context){viewModelScope.launch {
        try{val info=withContext(Dispatchers.IO){deviceDiagnostics(context)};val path=core.exportDiagnostics(info);mutable.update {it.copy(diagnosticFile=path)};shareDiagnostics(context,path)}catch(e:Exception){mutable.update {it.copy(error=e.message)}}
    }}
    fun downloadFonts() {ReadingFonts.start(getApplication(),automatic=false)}
    fun applyDownloadedFonts() {
        if(!state.value.fontApplyAvailable||state.value.active==null)return
        val target=reader ?: return
        val token=generation
        clearNotice("默认字体下载完成")
        cancelAi()
        runOperation(quietUpdate=true) {
            if(token!=generation||reader!==target)return@runOperation
            state.value.reading?.let {publish(target.applyReadingOptions(it),token)}
            if(token==generation&&reader===target)mutable.update {it.copy(fontApplyAvailable=false)}
        }
    }
    fun translate(enabled:Boolean){
        cancelAi()
        val token=generation
        runOperation(quietUpdate=true) {
            val options=core.readingOptions().copy(translated=enabled)
            if(token==generation){
                reader?.setTranslationEnabled(enabled)
                mutable.update {it.copy(reading=options,translated=enabled,aiError=null)}
                reader?.selectionMode(if(enabled)"paragraph" else state.value.selectionMode)
            }
        }
    }
    fun setAiLayoutEnabled(enabled: Boolean) {
        val session = reader ?: return
        runOperation(quietUpdate = true) {
            if (reader !== session) return@runOperation
            cancelAi()
            manualLayout = false
            val options = session.setAiLayoutEnabled(enabled)
            mutable.update { it.copy(aiOptions = options, autoLayout = options.layoutEnabled,
                aiError = null, processing = false, enhancing = false) }
        }
    }

    fun checkLayoutCache(empty: String, confirm: (ULong) -> Unit) {
        val session = reader ?: return
        runOperation(quietUpdate = true) {
            if (reader !== session) return@runOperation
            val version = session.layoutCacheGeneration()
            if (version == null) mutable.update { it.copy(notice = empty) } else confirm(version)
        }
    }

    fun deleteLayoutCache(version: ULong, success: String) {
        val session = reader ?: return
        runOperation(quietUpdate = true) {
            if (reader !== session) return@runOperation
            cancelAi()
            manualLayout = false
            publish(session.deleteLayoutCache(version))
            mutable.update { it.copy(processing = false, enhancing = false, aiError = null, notice = success) }
        }
    }

    fun recognize(){cancelAi();manualLayout=true;reader?.retryAi();mutable.update {it.copy(aiError=null)};processVisible()}
    fun cancelAi(){
        aiUiEpoch++;aiDemandJob?.cancel();aiDemandJob=null
        reader?.suspendAi()
    }
    fun retryAi(){cancelAi();reader?.retryAi();mutable.update {it.copy(aiError=null)};if(!state.value.autoLayout&&!state.value.translated)manualLayout=true;processVisible()}
    /** Publish demand only; Rust owns batching, dependency order, prefetch and model lifetimes. */
    fun processVisible(blocked:Boolean=false){
        aiUiBlocked=blocked
        val snapshot=state.value;val session=reader ?: return
        if(snapshot.active==null||snapshot.frame==null)return
        if(snapshot.readerMoving && snapshot.frame.info.vertical) return
        val token=generation;val epoch=aiUiEpoch
        val activity=ReaderAiActivity(CloudRuntime.foreground,
            blocked||snapshot.busy||snapshot.readerMoving||snapshot.chatWorking||snapshot.selected!=null||documentMoving||documentSelected||snapshot.interaction?.kind?.let {it !in listOf("note","reference")}==true,manualLayout,epoch)
        aiDemandJob?.cancel()
        aiDemandJob=viewModelScope.launch {
            operations.withLock {withContext(NonCancellable){
                if(token!=generation||epoch!=aiUiEpoch||reader!==session)return@withContext
                try {session.updateAiDemand(activity,object:ReaderAiListener {
                    override fun update(update:ReaderAiUpdate){
                        val consumed=java.util.concurrent.atomic.AtomicBoolean()
                        if(token!=generation||update.uiEpoch!=aiUiEpoch||!viewModelScope.isActive){update.page?.close();return}
                        val delivery=viewModelScope.launch {
                            operations.withLock {
                                if(token!=generation||update.uiEpoch!=aiUiEpoch||reader!==session||update.version<=aiVersion)return@withLock
                                aiVersion=update.version
                                val freshError=update.error!=null&&(update.errorSerial!=state.value.aiErrorEvent||state.value.aiError==null)
                                mutable.update {it.copy(aiNoticeUntil=if(freshError)android.os.SystemClock.uptimeMillis()+2000 else it.aiNoticeUntil,processing=update.processing,enhancing=update.enhancing,aiError=update.error,aiErrorEvent=update.errorSerial,aiErrorKind=update.errorKind,notice=update.notice ?: it.notice)}
                                val popup=state.value.interaction
                                if(!documentMoving&&!documentSelected&&popup?.kind in listOf("note","reference") && popup!=null && popup.revision!=update.documentRevision){
                                    mutable.update {current->if(current.interaction===popup)current.copy(interaction=popup.copy(revision=update.documentRevision))else current}
                                }
                                val page=update.page
                                if(page!=null&&!aiUiBlocked&&!state.value.readerMoving&&state.value.selected==null&&state.value.interaction==null){
                                    consumed.set(true)
                                    try {
                                        publish(page,token)
                                        manualLayout=false
                                    }catch(e:CancellationException){throw e}catch(e:Exception){mutable.update {it.copy(error=e.message)}}
                                }
                                update.toc?.let {toc->mutable.update {it.copy(toc=toc)}}
                            }
                        }
                        delivery.invokeOnCompletion {if(!consumed.get())update.page?.close()}
                    }
                })}catch(e:CancellationException){throw e}catch(e:Exception){if(token==generation)mutable.update {it.copy(aiError=e.message,aiErrorKind=if(it.translated)"translation"else"layout",aiNoticeUntil=android.os.SystemClock.uptimeMillis()+2000)}}
            }}
        }
    }
    fun trimMemory() { clearTurnPreviews();runOperation { reader?.trimMemory() } }
    private fun clearTurnPreviews(){
        turnPreviewGeneration++;turnPreviewJob?.cancel();turnPreviewJob=null
        mutable.update {it.copy(previousPage=null,nextPage=null)}
    }
    // Caller runs on the I/O dispatcher; provider metadata is never queried by painting.
    private fun documentName(uri:Uri,fallback:String):String = getApplication<Application>().contentResolver.query(uri,arrayOf(OpenableColumns.DISPLAY_NAME),null,null,null)?.use {cursor->if(cursor.moveToFirst())cursor.getString(0) else null}?.takeIf {it.isNotBlank()} ?: fallback
    fun importBook(uri: Uri) = importBooks(listOf(uri))
    private val stopImport = java.util.concurrent.atomic.AtomicBoolean()
    fun cancelFolderImport() {
        stopImport.set(true)
        mutable.update { it.copy(folderProgress = it.folderProgress?.copy(stopping = true)) }
    }

    fun dismissImportProblem() = mutable.update { it.copy(importProblem = null) }

    fun importFolder(tree: Uri, groups: List<String>, destination: ImportDestination? = null) = runOperation {
        if (groups.isEmpty()) return@runOperation
        val app = getApplication<Application>()
        stopImport.set(false)
        mutable.update { it.copy(folderProgress = FolderProgress()) }
        try {
            val scan = withContext(Dispatchers.IO) {
                app.getSharedPreferences("shelf", 0).edit().putStringSet("importFormats", groups.toSet()).apply()
                try {
                    app.contentResolver.scanBooks(tree, groups, stopImport::get)
                } catch (e: CancellationException) { throw e }
                catch (e: Exception) {
                    val failure = ImportFailure("", e.message.orEmpty().take(512), "scan")
                    FolderScan(emptyList(), if (stopImport.get()) emptyList() else listOf(failure))
                }
            }
            importDocuments(scan.books.size, scan.failures, scan.books, destination) { index ->
                val book = scan.books[index]
                Triple(android.provider.DocumentsContract.buildDocumentUriUsingTree(tree, book.id), book.name, book.directory)
            }
        } finally {
            mutable.update { it.copy(folderProgress = null) }
        }
    }

    private fun localized(chinese: String, english: String, vararg args: String): String {
        val locales = getApplication<Application>().resources.configuration.locales.toLanguageTags()
        return org.tortotech.torto.core.interfaceCatalog(state.value.language, locales.split(','))
            .localized(chinese, english, *args)
    }

    fun importBooks(uris: List<Uri>) = runOperation {
        if (uris.isNotEmpty()) importDocuments(uris.size, null) { Triple(uris[it], null, false) }
    }

    private fun importBatchFailure(e: Exception): ImportFailure {
        val detail = (e as? CoreException.Operation)?.detail ?: e.message.orEmpty()
        return ImportFailure("", detail.take(512), "batch")
    }

    private suspend fun importDocuments(
        count: Int, scanFailures: List<ImportFailure>?, documents: List<BookDocument>? = null,
        destination: ImportDestination? = null, document: (Int) -> Triple<Uri, String?, Boolean>,
    ) {
        val app = getApplication<Application>()
        val folder = scanFailures != null
        var addedCount = 0
        var skippedCount = 0
        val failures = scanFailures.orEmpty().toMutableList()
        val batch = try {
            if (folder && count > 0) core.beginFolderImport() else null
        } catch (e: CancellationException) { throw e }
        catch (e: Exception) {
            failures.add(importBatchFailure(e))
            val problem = ImportProblem(localized("导入失败", "Import failed"), failures, true)
            mutable.update { it.copy(importProblem = problem) }
            return
        }
        var staged = 0
        var groupFailed = false
        var refreshFailed = false
        var latestBooks: List<BookSummary>? = null
        for (index in 0 until count) {
            if (folder && stopImport.get()) break
            var label = documents?.get(index)?.relativeName ?: "#${index + 1}"
            if (folder) mutable.update { it.copy(folderProgress = FolderProgress(index, count, label)) }
            val imported = try {
                withContext(Dispatchers.IO) {
                    val (uri, displayName, directory) = document(index)
                    val name = displayName ?: documentName(uri, "book.epub")
                    if (!folder) label = name
                    val safe = name.substringAfterLast('/').substringAfterLast('\\').ifBlank { "book.epub" }
                    require(safe != "." && safe != "..")
                    val dir = File(app.cacheDir, "imports/" + java.util.UUID.randomUUID())
                    check(dir.mkdirs())
                    val file = File(dir, safe)
                    try {
                        app.contentResolver.stageBook(uri, file, directory, documents?.get(index)?.parentId) { folder && stopImport.get() }
                        file
                    } catch (e: Exception) { dir.deleteRecursively(); throw e }
                }
            } catch (e: CancellationException) { throw e }
            catch (e: Exception) {
                if (folder && stopImport.get()) break
                failures.add(ImportFailure(label, e.message.orEmpty().take(512), "read", index + 1))
                continue
            }
            try {
                if (batch != null) {
                    if (stopImport.get()) break
                    if (batch.stageBook(imported.absolutePath)) staged++ else skippedCount++
                } else {
                    val outcome = core.importBookOutcome(imported.absolutePath)
                    latestBooks = outcome.books
                    if (outcome.added) addedCount++ else skippedCount++
                }
            } catch (e: CancellationException) { throw e }
            catch (e: Exception) {
                val detail = (e as? CoreException.Operation)?.detail ?: e.message.orEmpty()
                failures.add(ImportFailure(label, detail.take(512), "import", index + 1))
            } finally {
                withContext(Dispatchers.IO) { imported.parentFile?.deleteRecursively() }
            }
        }
        val unreadable = scanFailures?.size ?: 0
        var failed = failures.size - unreadable
        if (batch != null) {
            mutable.update { it.copy(folderProgress = it.folderProgress?.copy(saving = true)) }
            try {
                val result = batch.finish(destination)
                addedCount = result.addedIds.size
                skippedCount += staged - addedCount
                groupFailed = result.groupFailed
            } catch (e: CancellationException) { throw e }
            catch (e: Exception) {
                failures.add(importBatchFailure(e))
                failed += staged
            } finally { batch.close() }
            if (addedCount > 0) {
                CloudRuntime.libraryChanged()
                try {
                    val books = core.books()
                    latestBooks = books
                    val shelf = core.bookGroups()
                    mutable.update { it.withShelfSnapshot(shelf).copy(books = books) }
                } catch (e: CancellationException) { throw e }
                catch (e: Exception) {
                    latestBooks?.let { books -> mutable.update { it.copy(books = books) } }
                    failures.add(importBatchFailure(e))
                    refreshFailed = true
                }
            }
        } else {
            latestBooks?.let { books ->
                mutable.update { it.copy(books = books) }
                if (addedCount > 0) CloudRuntime.libraryChanged()
            }
        }
        if (!folder && failures.isEmpty()) return
        val catalog = org.tortotech.torto.core.interfaceCatalog(
            state.value.language, app.resources.configuration.locales.toLanguageTags().split(',')
        )
        val summary = buildList {
            if (refreshFailed) add(catalog.localized("书架刷新失败", "Shelf refresh failed"))
            if (folder && stopImport.get()) add(catalog.localized("已取消导入", "Import cancelled"))
            else if (count == 0 && failures.isEmpty()) add(catalog.localized("未找到符合所选格式的书籍", "No books match the selected formats"))
            if (addedCount > 0) {
                if (destination != null && !groupFailed && failures.isEmpty()) {
                    add(catalog.localized("已导入 {n} 本至「{n}」", "Imported {n} books into “{n}”", addedCount.toString(), destination.label(catalog)))
                } else add(catalog.localized("已导入 {n} 本", "Imported {n} books", addedCount.toString()))
                if (groupFailed) add(catalog.localized("书籍已导入书架，但未能加入分组。", "Could not add the imported books to the group. They are still in your library."))
            }
            if (skippedCount > 0) add(catalog.localized("重复 {n} 本", "Skipped {n} duplicates", skippedCount.toString()))
            if (failed > 0) add(catalog.localized("失败 {n} 本", "{n} failed", failed.toString()))
            if (unreadable > 0) add(catalog.localized("{n} 项无法访问", "{n} inaccessible entries", unreadable.toString()))
        }.joinToString(if (catalog.active.startsWith("zh")) "，" else ", ")
        if (failures.isEmpty()) mutable.update { it.copy(notice = summary) }
        else mutable.update { it.copy(importProblem = ImportProblem(summary, failures, folder)) }
    }

    private suspend fun checkCloudResume(){
        val session=reader ?: return;val token=generation
        operations.withLock {
            if(token!=generation||reader!==session)return@withLock
            runCatching {session.cloudResumeOffer()}.getOrNull()?.let {offer->
                if(token==generation&&reader===session) mutable.update {
                    it.copy(cloudResume=offer,notice=if(it.cloudResume?.revisionKey==offer.revisionKey)it.notice else "发现其他设备进度")
                }
            }
        }
    }
    fun resumeCloudProgress(revisionKey:String?=null){
        val offer=state.value.cloudResume ?: return;val token=generation
        if(revisionKey!=null&&offer.revisionKey!=revisionKey)return
        val session=reader ?: return
        runOperation(quietUpdate=true){
            if(token!=generation||reader!==session)return@runOperation
            try { session.resumeCloudProgress(offer.token)?.let {publish(it,token)} }
            finally { if(token==generation)clearCloudResumeNotice(offer.revisionKey) }
        }
    }
    fun dismissCloudResume(revisionKey:String){
        val offer=state.value.cloudResume ?: return
        if(offer.revisionKey!=revisionKey)return
        val session=reader ?: return;val token=generation
        runOperation(quietUpdate=true){
            if(token!=generation||reader!==session)return@runOperation
            try { session.dismissCloudResumeOffer(offer.token) }
            finally { if(token==generation)clearCloudResumeNotice(revisionKey) }
        }
    }
    private fun clearCloudResumeNotice(revisionKey:String){
        mutable.update {
            if(it.cloudResume?.revisionKey!=revisionKey)it
            else it.copy(cloudResume=null,notice=if(it.notice=="发现其他设备进度")null else it.notice)
        }
    }
    fun open(book: BookSummary) {
        completionJob?.cancel();completionJob=null
        clearTurnPreviews()
        cancelChat();cancelAi();aiVersion=0uL;manualLayout=false;scrollJob?.cancel();scrollJob=null;scrollPending=0f;viewportPending=null;selectionPending=null;selectionHandle=false
        generation++
        mutable.update {
            val clearReaderNotice=it.notice=="默认字体下载完成"||it.notice=="发现其他设备进度"
            it.copy(active = book, cloudResume=null, notice=if(clearReaderNotice)null else it.notice, fontNoticeUntil=if(it.notice=="默认字体下载完成")0 else it.fontNoticeUntil, bookLanguages=emptyList(), frame = null, openingBook=true, readerContentLoading=false, error=null, fontApplyAvailable=false, focusAvailable=false, focus=preferredFocus, completionPage=false,completion=null,completionLoading=false,completionError=null,annotationPreviewId=null, interaction=null,chromeVisible=false,processing=false, hits = emptyList(), selected = null, messages=emptyList(),chatSources=emptyMap(),chatLoadingSources=emptySet(),chatSourceErrors=emptySet(),changes=emptyList(),annotations=emptyList(),translated=false,reading=it.reading?.copy(translated=false),aiError=null,chatWorking=false,chatQuestion="",chatContent="",chatReasoning="",chatActivity="",chatStreamId="",chatDraft="",draftImages=emptyList(),sendingImages=emptyList())
        }
        viewport = null
    }
    fun measure(width: Int, height: Int, density: Float) {
        if (width <= 0 || height <= 0) return
        val next = Viewport((width / density).toUInt(), (height / density).toUInt(), density.coerceIn(1f, 4f))
        if (next == viewport) return
        viewport = next
        resizeJob?.cancel()
        val token = generation
        resizeJob = viewModelScope.launch {
            delay(100)
            operations.withLock {
                if (token != generation) return@withLock
                mutable.update { it.copy(busy = true) }
                try {
                    // Keep native operations serialized even when resizing is
                    // superseded: cancelling a coroutine cannot stop blocking Rust.
                    withContext(NonCancellable) {
                        val book = state.value.active ?: return@withContext
                        val current = reader
                        if (current == null || readerBook != book.id) {
                            current?.shutdown(); current?.close(); reader = null; readerBook = null
                            val fontRevision=ReadingFonts.state.value.revision
                            val opened = core.openBook(book.id, next)
                            if (token != generation) { opened.shutdown(); opened.close(); return@withContext }
                            reader = opened; readerBook = book.id
                            val focusAvailable=opened.focusModeAvailable()
                            val markdown = opened.isMarkdown()
                            val mode = if (!focusAvailable && preferredFocus) PageTurnMode.VERTICAL else preferredMode
                            val focus = mode == PageTurnMode.FOCUS
                            opened.pageTurnMode(mode).close()
                            if(token!=generation){opened.shutdown();opened.close();if(reader===opened){reader=null;readerBook=null};return@withContext}
                            val downloadedDuringOpen=ReadingFonts.state.value.let {it.revision!=fontRevision&&it.downloaded>0u}
                            mutable.update {it.copy(markdown=markdown,focusAvailable=focusAvailable,focus=focus,fontApplyAvailable=downloadedDuringOpen)}
                            val bookTranslated = opened.translationEnabled()
                            val toc = opened.toc()
                            val languages=opened.bookLanguages()
                            val words=withContext(Dispatchers.Default){bookSupportsWordSelection(languages)}
                            val selection=selectionFor(focus,words)
                            opened.selectionMode(if(bookTranslated)"paragraph"else selection)
                            if(token!=generation)return@withContext
                            mutable.update { it.copy(toc = toc,bookLanguages=languages,wordSelectionAvailable=words,selectionMode=selection,translated=bookTranslated,reading=it.reading?.copy(translated=bookTranslated)) }
                            publish(opened.configure(state.value.fontSize,state.value.unified,state.value.dark), token,next)
                            prepareReferences(opened,token)
                            viewModelScope.launch {checkCloudResume()}
                        } else publish(current.resize(next), token,next)
                    }
                } catch (e: Exception) { if(token==generation)mutable.update { it.copy(error = e.message) } }
                finally { mutable.update { it.copy(busy = false,openingBook=if(token==generation&&(it.frame!=null||it.error!=null))false else it.openingBook) } }
            }
        }
    }
    private suspend fun nativeFrame(page:MobilePage):ReaderFrame = withContext(Dispatchers.Default) {
        page.use {
            val rasterId=page.rasterId()
            val old = state.value.frame
            val info = page.info()
            if (old?.rasterId == rasterId) return@use old.copy(info = info)
            fun upload(source: MobilePage) =
                Bitmap.createBitmap(source.width().toInt(), source.height().toInt(), Bitmap.Config.ARGB_8888).also {
                    check(NativePixels.copyPage(source.id().toLong(), it)) { "页面绘制失败" }
                    it.prepareToDraw()
                }
            val sources = if (info.vertical) page.rasterTiles() else emptyList()
            val tiles = try {
                sources.map { tile ->
                    val id = tile.rasterId()
                    old?.tiles?.firstOrNull { it.id == id } ?: ReaderTile(id, upload(tile))
                }
            } finally {
                sources.forEach { it.close() }
            }
            ReaderFrame(tiles.firstOrNull()?.bitmap ?: upload(page), info, rasterId, tiles)
        }
    }
    private suspend fun publish(page: MobilePage, token: Long = generation,expectedViewport:Viewport?=null) {
        val frame=nativeFrame(page)
        // Insets or orientation may finish changing while native rendering is in flight.
        // Keep opening feedback until the queued resize supplies the matching frame.
        if(token==generation&&(expectedViewport==null||expectedViewport==viewport)){
            val old=state.value.frame
            val sameUnit=old?.info?.isScroll==true&&frame.info.isScroll&&old.info.scrollContext==frame.info.scrollContext
            if(!sameUnit)clearTurnPreviews()
            mutable.update {it.copy(frame=frame,selected=null)}
            if(!sameUnit&&!frame.info.vertical)prepareTurnPreviews(frame,token)
        }
    }
    private fun prepareTurnPreviews(frame:ReaderFrame,token:Long){
        val session=reader ?: return
        // Two viewport bitmaps, at most 24 MiB; never retain whole chapters.
        val size=viewport ?: return
        val bytes=(size.width.toDouble()*size.scale).toLong()*(size.height.toDouble()*size.scale).toLong()*4
        if(bytes>12*1024*1024)return
        val request=turnPreviewGeneration
        turnPreviewJob=viewModelScope.launch {
            delay(80)
            fun current():Boolean {
                val visible=state.value.frame
                return token==generation&&request==turnPreviewGeneration&&reader===session&&
                    (visible===frame||frame.info.isScroll&&visible?.info?.isScroll==true&&visible.info.scrollContext==frame.info.scrollContext)
            }
            for(forward in listOf(true,false)){
                state.map {!it.readerMoving}.first {it}
                if(!current())return@launch
                operations.withLock {
                    if(!current()||state.value.readerMoving)return@withLock
                    withContext(NonCancellable){
                        val prepared=runCatching {session.previewTurn(forward)?.let {nativeFrame(it)}}.getOrNull()
                        if(current())mutable.update {if(forward)it.copy(nextPage=prepared)else it.copy(previousPage=prepared)}
                    }
                }
            }
        }
    }
    fun documentInteraction(moving:Boolean?=null,selected:Boolean?=null){
        val nextMoving=moving ?: documentMoving
        val nextSelected=selected ?: documentSelected
        if(nextMoving==documentMoving&&nextSelected==documentSelected)return
        documentMoving=nextMoving;documentSelected=nextSelected
        if(nextMoving||nextSelected)reader?.suspendAi()
        processVisible(aiUiBlocked)
    }
    fun dismissInteraction(){
        documentMoving=false;documentSelected=false
        // Media references own a native document as soon as the marker is
        // tapped, even if the first preview page has not finished loading.
        val id=documentId ?: state.value.interaction?.takeIf {it.kind=="reference"}?.target
        documentId=null;documentGeneration++
        val token=generation;mutable.update {it.copy(interaction=null)}
        if(id!=null)viewModelScope.launch {operations.withLock {if(token==generation)withContext(NonCancellable){reader?.closeDocument(id)}}}
    }
    private fun prepareReferences(session:MobileReader,token:Long){viewModelScope.launch {
        runCatching {if(session.prepareMediaReferences()){
            state.first {token!=generation||it.frame!=null&&!it.openingBook&&!it.readerMoving&&it.interaction==null}
            operations.withLock {withContext(NonCancellable){if(token==generation&&reader===session)publish(session.refreshMediaReferences(),token)}}
        }}
    }}
    fun toggleReadingControl(control:ReadingControl)=readerOperation(quietUpdate=true) {it.toggleReadingControl(control)}
    fun sentenceGesture(split:Boolean,source:String){
        if(!state.value.focus||state.value.busy||state.value.chatWorking)return
        val control=state.value.frame?.info?.controls?.find {it.kind=="sentences"&&it.source==source} ?: return
        if(control.active!=split)toggleReadingControl(control)
    }
    fun focusHighlightGesture(add:Boolean){
        val current=state.value
        if(!current.focus||current.busy||current.chatWorking)return
        if (current.frame?.info?.focusBounds.isNullOrEmpty()) return
        val token=generation
        runOperation(quietUpdate=true) {
            if(token!=generation)return@runOperation
            reader?.let { r ->
                val notes = r.setFocusHighlight(add) ?: return@let
                if (token == generation) mutable.update { it.copy(annotations = notes) }
                publish(r.page(),token)
            }
        }
    }
    fun focusNoteGesture(
        add:Boolean,
        openComposer:()->Unit,
        confirmDelete:(List<String>)->Unit={},
    ){
        val current=state.value
        if(!current.focus||current.busy||current.chatWorking)return
        if(current.frame?.info?.focusBounds.isNullOrEmpty())return
        val token=generation
        runOperation(quietUpdate=true) {
            if(token!=generation)return@runOperation
            reader?.let { r ->
                if(add){
                    val sel=r.selectFocusUnit() ?: return@let
                    if(token==generation){
                        mutable.update {it.copy(selected=sel,chromeVisible=false)}
                        openComposer()
                    }
                } else {
                    val ids=r.focusThoughtIds()
                    if(token==generation&&ids.isNotEmpty()){
                        confirmDelete(ids)
                    }
                }
            }
        }
    }
    fun deleteAnnotations(ids:List<String>,done:()->Unit={}){
        if(ids.isEmpty())return
        annotationOperation(done) { it.deleteAnnotations(ids) }
    }
    suspend fun documentPage(interaction:ReaderInteraction,index:UInt,width:UInt,height:UInt,scale:Float,foreground:UInt,background:UInt,firstLineIndent:Float=0f):DocumentFrame? {
        val token=generation;val documentToken=documentGeneration
        return operations.withLock {withContext(NonCancellable){
            if(token!=generation||state.value.interaction!==interaction)return@withContext null
            val session=reader ?: return@withContext null
            val viewport=Viewport(width,height.coerceIn(80u,1200u),scale.coerceIn(1f,4f))
            val result=if(interaction.kind=="note")session.notePage(interaction.markup.ifBlank {interaction.text},documentToken.toULong(),interaction.target,interaction.marker,firstLineIndent,index,viewport,foreground,background)
                else session.referencePage(interaction.target,index,viewport,foreground,background)
            val frame=nativeFrame(result.page)
            if(token!=generation||state.value.interaction!==interaction){session.closeDocument(result.id);return@withContext null}
            documentId=result.id
            DocumentFrame(result.id,result.index,result.total,frame,result.controls,result.firstTextBaseline,result.contentHeight)
        }}
    }
    suspend fun documentSelect(document:DocumentFrame,x:Float,y:Float,ex:Float,ey:Float,handle:Boolean?):SelectedText? {
        val token=generation;val documentToken=documentGeneration
        return operations.withLock {withContext(NonCancellable){
            if(token!=generation||documentToken!=documentGeneration||documentId!=document.id)return@withContext null
            val result=reader?.documentSelect(document.id,document.index,x,y,ex,ey,handle)
            if(token==generation&&documentToken==documentGeneration)result else null
        }}
    }
    suspend fun toggleDocumentControl(document:DocumentFrame,control:ReadingControl):Boolean {
        val token=generation;val documentToken=documentGeneration
        return operations.withLock {withContext(NonCancellable){
            if(token!=generation||documentToken!=documentGeneration||documentId!=document.id)return@withContext false
            val session=reader ?: return@withContext false
            publish(session.toggleDocumentControl(document.id,control),token)
            token==generation&&documentToken==documentGeneration
        }}
    }
    fun documentTap(document:DocumentFrame,x:Float,y:Float){
        val token=generation
        runOperation {if(token==generation)reader?.let {session->
            val action=session.documentActivate(document.id,document.index,x,y)
            when(action.kind){
                "link"->{dismissInteraction();publish(session.followLink(action.target),token)}
                "external","reference"->{documentGeneration++;documentId=null;mutable.update {it.copy(interaction=ReaderInteraction(action.kind,action.text,action.target,markup=action.markup))}}
            }
        }}
    }

    fun focus(enabled:Boolean) = pageTurnMode(if(enabled) PageTurnMode.FOCUS else PageTurnMode.HORIZONTAL)

    fun pageTurnMode(mode: PageTurnMode) {
        val enabled = mode == PageTurnMode.FOCUS
        if (state.value.active != null && enabled && !state.value.focusAvailable) return
        val token = generation
        suspend fun save() {
            withContext(Dispatchers.IO) {
                check(getApplication<Application>().getSharedPreferences("reading",0).edit()
                    .putBoolean("focus",enabled).putBoolean("vertical",mode == PageTurnMode.VERTICAL).commit())
            }
            preferredMode = mode
        }
        if (state.value.active == null) {
            runOperation {
                save()
                if (state.value.active == null) mutable.update { it.copy(focus=enabled,selectionMode=selectionFor(enabled,true)) }
            }
            return
        }
        scrollPending = 0f
        viewportPending = null
        readerOperation { session ->
            val page = session.pageTurnMode(mode)
            val selection = selectionFor(enabled)
            session.selectionMode(if(state.value.translated) "paragraph" else selection)
            save()
            if (token == generation) mutable.update { it.copy(focus=enabled,selectionMode=selection) }
            page
        }
    }
    fun followLink(target:String)=readerOperation(hideControls=true) {it.followLink(target)}
    fun returnLocation()=readerOperation(hideControls=true) {it.goBack()}
    fun tap(x:Float,y:Float){
        if(state.value.chatWorking)return
                if(state.value.busy)return
        if(state.value.selected!=null){clearSelection();return}
        val token=generation
        runOperation { if(token==generation)reader?.let {session->
            val result=session.activate(x,y)
            val frame=result.media?.let {nativeFrame(it)}
            if(token!=generation)return@let
            when(result.kind){
                "focus"->if(frame!=null)mutable.update {it.copy(frame=frame,selected=null)}
                "page"->{hideChrome();if(frame!=null)mutable.update {it.copy(frame=frame,selected=null)}}
                "none"->{val width=viewport?.width?.toFloat() ?: 360f
                    if(state.value.frame?.info?.vertical!=true&&!(state.value.focus&&(state.value.frame?.info?.focusCount ?:0u)>0u)&&(x<width*.2f||x>width*.8f)){hideChrome();publish(session.turn(x>width*.8f),token)}
                    else toggleChrome()
                }
                else->{
                    if(result.kind=="annotation"&&state.value.annotationPreviewId!=null)return@let
                    if(result.kind!="external")hideChrome()
                    documentGeneration++;documentId=null
                    val notes=if(result.kind=="annotation")session.annotations() else state.value.annotations
                    if(token==generation)mutable.update {it.copy(annotations=notes,interaction=ReaderInteraction(result.kind,result.text,result.target,frame,result.markup,result.marker,result.indicator))}
                }
            }
        } }
    }
    fun toggleChrome(){mutable.update {if(it.annotationPreviewId!=null)it else it.copy(chromeVisible=!it.chromeVisible)}}
    fun hideChrome(){mutable.update {if(it.chromeVisible)it.copy(chromeVisible=false)else it}}
    private fun readerOperation(hideControls:Boolean=false,quietUpdate:Boolean=false,completeTurn:Boolean=false,block: suspend (MobileReader) -> MobilePage) {
        if(hideControls)hideChrome()
        cancelAi()
        val token=generation
        runOperation(quietUpdate) { if(token==generation) reader?.let {
            try {it.readingActivity(true,true);publish(block(it),token)}
            finally {
                // A book boundary can return the exact same bitmap and metadata.
                // StateFlow must still deliver the completed turn to the view.
                if(completeTurn&&token==generation)mutable.update {state->state.copy(turnCompletion=state.turnCompletion+1)}
            }
        } }
    }
    fun readerContentLoading(active:Boolean){mutable.update {it.copy(readerContentLoading=active&&it.active!=null)}}
    private var settlingScroll: Job? = null
    fun readerMotion(active: Boolean) {
        settlingScroll?.cancel()
        if (active) cancelAi()
        val pending = scrollJob
        if (!active && state.value.frame?.info?.vertical == true && pending?.isActive == true) {
            // Keep AI and other idle observers paused until the final position is published.
            settlingScroll = viewModelScope.launch {
                pending.join()
                mutable.update { it.copy(readerMoving = false) }
            }
        } else {
            mutable.update { it.copy(readerMoving = active) }
        }
    }
    fun turn(forward:Boolean){
        if(state.value.focusChatKey!=null)closeFocusChat()
        if(state.value.completionPage){if(!forward)closeCompletionPage();return}
        if(state.value.focus)readerOperation(hideControls=true,quietUpdate=true,completeTurn=true){it.turn(forward)}
        else turnBook(forward,false)
    }
    fun turnUnit(forward:Boolean){
        if(state.value.focusChatKey!=null)closeFocusChat()
        if(state.value.completionPage){if(!forward)closeCompletionPage();return}
        turnBook(forward,true)
    }
    private fun turnBook(forward:Boolean,wholeUnit:Boolean){
        val token=generation
        readerOperation(hideControls=true,quietUpdate=true,completeTurn=true){session->
            val result=session.turnWithResult(forward,wholeUnit)
            if(result.reachedEnd&&token==generation){
                mutable.update {it.copy(completionPage=true,completionError=null,annotationPreviewId=null,selected=null,interaction=null)}
                loadCompletion()
            }
            result.page
        }
    }
    fun closeCompletionPage(){mutable.update {it.copy(completionPage=false,chromeVisible=false)}}
    fun loadCompletion()=fetchCompletion(false)
    fun markCompletionFinished()=fetchCompletion(true)
    private fun fetchCompletion(markFinished:Boolean){
        val book=state.value.active ?: return
        val session=reader ?: return
        if(completionJob?.isActive==true)return
        val token=generation
        mutable.update {it.copy(completionLoading=true,completionError=null)}
        completionJob=viewModelScope.launch {
            operations.withLock {withContext(NonCancellable){
                if(token!=generation||reader!==session)return@withContext
                try {
                    session.readingActivity(false,false)
                    if(markFinished)session.markFinished()
                    val detail=core.bookStatistics(book.id)
                    val count=core.statisticsPeriod("all",0).finished
                    if(token==generation)mutable.update {it.copy(completion=ReadingCompletion(detail,count))}
                }catch(e:Exception){if(token==generation)mutable.update {it.copy(completionError=e.message)}}
                finally {if(token==generation)mutable.update {it.copy(completionLoading=false)}}
            }}
        }
    }
    fun scrollTo(context: ULong, target: Double, velocity: Float) {
        val info = state.value.frame?.info ?: return
        if (state.value.chatWorking || !info.vertical || info.scrollContext != context) return
        viewportPending = ViewportScroll(context, target, velocity)
        scroll(0f)
    }
    fun scroll(delta:Float){
        if(state.value.chatWorking)return
        val info = state.value.frame?.info ?: return
        if (!info.isScroll) return
        if (!state.value.readerMoving) cancelAi()
        refineJob?.cancel()
        scrollPending += delta
        if(scrollJob?.isActive==true)return
        val token=generation
        scrollJob=viewModelScope.launch {
            var published: ReaderFrame? = null
            while ((scrollPending != 0f || viewportPending != null) && token == generation) {
                // A fling supersedes intermediate positions. Selection edge drags are relative.
                val request = viewportPending
                viewportPending = null
                val context = request?.context ?: state.value.frame?.info?.scrollContext
                val amount = if (request == null) scrollPending.also { scrollPending = 0f } else 0f
                operations.withLock {withContext(NonCancellable){reader?.let {session->
                    try {
                        if(token!=generation || state.value.frame?.info?.scrollContext != context) return@let
                        val page = if (request != null) {
                            session.scrollTo(request.context, request.target, request.velocity) ?: return@let
                        } else session.scrollBy(amount)
                        val frame = nativeFrame(page)
                        published = frame
                        val selected=if(state.value.selected != null) session.selection() else null
                        if(token==generation){
                            val movedAway=state.value.focusChatKey!=null&&frame.info.focusChatKey!=state.value.focusChatKey
                            if(movedAway)focusChatRequest?.cancel()
                            mutable.update {
                                if(movedAway) it.copy(frame=frame,selected=selected,focusChatKey=null,focusChatMessages=emptyList(),focusChatDraft="",focusChatWorking=false,focusChatQuestion="",focusChatContent="",focusChatReasoning="",focusChatActivity="")
                                else it.copy(frame=frame,selected=selected)
                            }
                        }
                    }
                    catch(e:Exception){
                        if(e.message.orEmpty().contains("database is locked",ignoreCase=true))DiagnosticLog.record(getApplication(),"database_locked operation=scroll")
                        if(token==generation)mutable.update {it.copy(error=e.message)}
                    }
                }}}
            }
            // A fling can end at the last submitted target without a zero-speed event.
            // Request exactly one sharp frame, even when the finger stays still.
            val last = published ?: return@launch
            if (token == generation && last === state.value.frame && last.info.scrollPreview) {
                refineJob = viewModelScope.launch {
                    delay(100)
                    if (token == generation && state.value.frame === last) {
                        scrollTo(last.info.scrollContext, last.info.scrollDistance, 0f)
                    }
                }
            }
        }
    }
    fun navigateToc(id: String) = readerOperation(hideControls=true) { it.navigateToc(id) }
    fun navigate(href: String) = readerOperation(hideControls=true) { it.navigate(href) }
    fun configure(size: Float, unified: Boolean, dark: Boolean) {
        cancelAi()
        val fontSize=readingFontSize(size)
        val token=generation
        runOperation {
            if(token!=generation) return@runOperation
            reader?.let { publish(it.configure(fontSize,unified,dark),token) }
            withContext(Dispatchers.IO) { check(getApplication<Application>().getSharedPreferences("reading",0).edit().putFloat("size",fontSize).putBoolean("unified",unified).putBoolean("dark",dark).commit()) }
            mutable.update { it.copy(fontSize=fontSize,unified=unified,dark=dark) }
        }
    }
    fun search(query: String) {
        val token=generation;val request=++searchGeneration
        mutable.update {it.copy(hits=emptyList())}
        runOperation {if(token==generation&&request==searchGeneration){
            val hits=reader?.search(query).orEmpty()
            if(token==generation&&request==searchGeneration)mutable.update {it.copy(hits=hits)}
        }}
    }
    fun jump(hit: SearchHit) = readerOperation(hideControls=true) { it.goToSource(hit.source) }
    fun beginHandle(start:Boolean){selectionHandle=true;val token=generation;runOperation {if(token==generation)reader?.beginSelectionHandle(start)}}
    fun dragHandle(x:Float,y:Float){selectionHandle=true;select(x,y,x,y)}
    fun select(x: Float, y: Float, endX: Float, endY: Float) {
        hideChrome()
        cancelAi();selectionPending=floatArrayOf(x,y,endX,endY,if(selectionHandle)1f else 0f)
        if(selectionJob?.isActive==true)return
        val token=generation
        selectionJob=viewModelScope.launch {
            while(token==generation){val points=selectionPending ?: break;selectionPending=null
                operations.withLock {withContext(NonCancellable){reader?.let {session->
                    val selected=if(points[4]==1f)session.extendSelection(points[2],points[3]) else session.select(points[0],points[1],points[2],points[3])
                    if(token==generation)mutable.update {it.copy(selected=selected)}
                }}}
            }
        }
    }
    fun endHandle(){selectionHandle=false}
    fun selectionMode(mode: String) {
        if(state.value.translated||mode !in listOf("free","word","sentence","paragraph")||mode=="word"&&!state.value.wordSelectionAvailable)return
        val token=generation
        runOperation { if(token==generation) { reader?.selectionMode(mode);if(token==generation){
            val focus=state.value.focus
            if(focus)focusedSelection=mode else classicSelection=mode
            withContext(Dispatchers.IO){getApplication<Application>().getSharedPreferences("reading",0).edit().putString(if(focus)"selectionFocus"else"selectionClassic",mode).apply()}
            mutable.update { it.copy(selectionMode=mode) }
        } } }
    }
    fun clearSelection() {
        selectionPending=null;selectionHandle=false
        val token=generation
        mutable.update { it.copy(selected = null) }
        runOperation { if(token==generation)reader?.clearSelection() }
    }
    fun back() {
        completionJob?.cancel();completionJob=null
        clearTurnPreviews()
        cancelChat();cancelFocusChat();cancelAi();aiVersion=0uL;manualLayout=false;scrollJob?.cancel();scrollJob=null;scrollPending=0f;viewportPending=null;selectionPending=null;selectionHandle=false
        generation++
        resizeJob?.cancel(); viewport = null
        mutable.update {
            val clearReaderNotice=it.notice=="默认字体下载完成"||it.notice=="发现其他设备进度"
            it.copy(active = null, markdown=false, focus=preferredFocus, focusAvailable=false, cloudResume=null, bookLanguages=emptyList(),messages=emptyList(),chatSources=emptyMap(),chatLoadingSources=emptySet(),chatSourceErrors=emptySet(), frame = null, openingBook=false, readerContentLoading=false, fontApplyAvailable=false, notice=if(clearReaderNotice)null else it.notice, fontNoticeUntil=if(it.notice=="默认字体下载完成")0 else it.fontNoticeUntil, completionPage=false,completion=null,completionLoading=false,completionError=null,annotationPreviewId=null, interaction=null,chromeVisible=true,processing=false, selected = null, toc = emptyList(),chatWorking=false,chatQuestion="",chatContent="",chatReasoning="",chatActivity="",chatStreamId="",chatDraft="",draftImages=emptyList(),sendingImages=emptyList(),focusChatKey=null,focusChatMessages=emptyList(),focusChatDraft="",focusChatWorking=false,focusChatQuestion="",focusChatContent="",focusChatReasoning="",focusChatActivity="")
        }
        runOperation {
            reader?.shutdown()
            reader?.close()
            reader = null
            readerBook = null
            val books = core.books()
            val shelf = runCatching { core.bookGroups() }.getOrNull()
            mutable.update { (if (shelf == null) it else it.withShelfSnapshot(shelf)).copy(books = books) }
        }
    }
    fun interfaceSettings(theme: String, language: String) = runOperation {
        withContext(Dispatchers.IO) { check(getApplication<Application>().getSharedPreferences("interface",0).edit().putString("theme",theme).putString("language",language).commit()) }
        mutable.update { it.copy(appTheme=theme,language=language) }
    }
    fun setShelfPreferences(preferences: ShelfPreferences) {
        mutable.update { it.copy(shelfPreferences = preferences) }
    }

    fun removeBooks(ids: List<String>, completed: (Set<String>) -> Unit = {}) = runOperation {
        val removed = mutableSetOf<String>()
        val failures = mutableListOf<Exception>()
        for (id in ids) {
            try {
                core.removeBook(id)
                covers.remove(id)
                missingCovers.remove(id)
                removed.add(id)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                failures.add(e)
            }
        }
        val books = core.books()
        mutable.update { it.copy(books = books) }
        if (removed.isNotEmpty()) CloudRuntime.libraryChanged()
        completed(removed)
        if (failures.isNotEmpty()) {
            val message = localized("已移除 {n} / {n} 本书", "Removed {n} of {n} books", removed.size.toString(), ids.size.toString())
            throw IllegalStateException("$message\n${failures.first().message}", failures.first())
        }
    }

    private fun ScreenState.withShelfSnapshot(snapshot: BookGroupsSnapshot) = copy(
        bookGroups = snapshot.groups,
        bookGroupAssignments = snapshot.assignments,
        toReadIds = snapshot.toReadIds.toSet(),
        finishedIds = snapshot.finishedIds.toSet(),
    )

    private fun updateShelf(completed: () -> Unit = {}, action: suspend () -> BookGroupsSnapshot) =
        runOperation {
            val snapshot = action()
            mutable.update { it.withShelfSnapshot(snapshot) }
            CloudRuntime.libraryChanged()
            completed()
        }

    fun createImportGroup(name: String, select: (String) -> Unit) = runOperation {
        val result = core.createImportGroup(name)
        mutable.update { it.withShelfSnapshot(result.shelf) }
        select(result.id)
        CloudRuntime.libraryChanged()
    }

    fun createBookGroup(name: String) = updateShelf { core.createBookGroup(name) }
    fun renameBookGroup(id: String, name: String) = updateShelf { core.renameBookGroup(id, name) }
    fun deleteBookGroup(id: String) = updateShelf { core.deleteBookGroup(id) }
    fun setBooksGroup(ids: List<String>, groupId: String?, completed: () -> Unit = {}) =
        updateShelf(completed) { core.setBooksGroup(ids, groupId) }
    fun setShelfToRead(ids: List<String>, enabled: Boolean, completed: () -> Unit = {}) =
        updateShelf(completed) { core.setShelfToRead(ids, enabled) }
    fun setShelfFinished(ids: List<String>, finished: Boolean, completed: () -> Unit = {}) =
        updateShelf(completed) { core.setShelfFinished(ids, finished) }

    fun loadStatistics() = runOperation(quietUpdate=true) { val statistics=core.statistics(); mutable.update { it.copy(statistics=statistics) } }
    fun loadAnnotations() {
        val token=generation
        runOperation { if(token==generation) { val notes=reader?.annotations().orEmpty(); if(token==generation) mutable.update { it.copy(annotations=notes,annotationPreviewId=it.annotationPreviewId?.takeIf {id->notes.any {n->n.id==id}}) } } }
    }
    private fun annotationOperation(saved:()->Unit={},action: suspend (MobileReader) -> List<Annotation>) {
        val token=generation
        runOperation { if(token==generation) reader?.let { r -> val notes=action(r);publish(r.page(),token);if(token==generation){mutable.update { it.copy(annotations=notes) };saved()} } }
    }
    fun toggleSelectionHighlight() {
        val remove=state.value.selected?.highlighted ?: return
        annotationOperation {it.toggleSelectionHighlight(remove)}
    }
    fun saveAnnotation(note: String?,saved:()->Unit={}) = annotationOperation(saved) { it.saveAnnotation(note?.trim()?.takeIf(String::isNotEmpty)) }
    fun editAnnotation(id: String,note: String?,saved:()->Unit={}) = annotationOperation(saved) { it.editAnnotation(id,note?.trim()?.takeIf(String::isNotEmpty)) }
    fun deleteAnnotation(id: String) = annotationOperation { it.deleteAnnotation(id) }
    fun jumpAnnotation(note:Annotation,ready:()->Unit={}) {
        cancelAi()
        val token=generation;val request=++annotationPreviewGeneration
        runOperation(quietUpdate=true) {
            if(token==generation&&request==annotationPreviewGeneration)reader?.let {session->
                publish(session.goToSource(note.source),token)
                if(token==generation&&request==annotationPreviewGeneration){
                    mutable.update {it.copy(annotationPreviewId=note.id,chromeVisible=false,selected=null,interaction=null)}
                    ready()
                }
            }
        }
    }
    fun stepAnnotation(forward:Boolean){
        val notes=state.value.annotations;val index=notes.indexOfFirst {it.id==state.value.annotationPreviewId}
        if(index>=0)notes.getOrNull(index+if(forward)1 else -1)?.let {jumpAnnotation(it)}
    }
    fun exitAnnotationPreview(){
        annotationPreviewGeneration++
        mutable.update {it.copy(annotationPreviewId=null,chromeVisible=false)}
    }
    suspend fun readingActivity(eligible: Boolean, activity: Boolean = false) {
        val token=generation
        operations.withLock { if(token==generation) withContext(NonCancellable) { reader?.readingActivity(eligible,activity) } }
    }
    fun loadChat() {
        cancelAi()
        val token=generation
        runOperation { if(token==generation) { val messages=reader?.chatHistory().orEmpty(); if(token==generation)mutable.update { it.copy(messages=messages) } } }
    }
    fun loadChatSources(message:ChatMessage){
        val current=state.value
        if(message.id in current.chatSources||message.id in current.chatLoadingSources||message.citations.isEmpty())return
        val token=generation
        mutable.update {it.copy(chatLoadingSources=it.chatLoadingSources+message.id,chatSourceErrors=it.chatSourceErrors-message.id)}
        viewModelScope.launch {operations.withLock {
            if(token!=generation)return@withLock
            try {
                val sources=reader?.chatSources(message.citations).orEmpty()
                if(token==generation&&state.value.messages.any {it.id==message.id})mutable.update {it.copy(chatSources=it.chatSources+(message.id to sources))}
            }catch(e:CancellationException){throw e}
            catch(_:Exception){if(token==generation)mutable.update {it.copy(chatSourceErrors=it.chatSourceErrors+message.id)}}
            finally {if(token==generation)mutable.update {it.copy(chatLoadingSources=it.chatLoadingSources-message.id)}}
        }}
    }
    fun deleteChatTurn(id:String){
        if(state.value.chatWorking)return
        val token=generation
        runOperation {if(token==generation){
            val latest=state.value.messages.lastOrNull()?.id==id
            val messages=reader?.deleteChatTurn(id).orEmpty()
            if(token==generation)mutable.update {it.copy(messages=messages,changes=if(latest)emptyList()else it.changes,chatSources=it.chatSources.filterKeys {key->messages.any {m->m.id==key}},chatSourceErrors=it.chatSourceErrors-id)}
        }}
    }
    fun editChatDraft(text:String){mutable.update {it.copy(chatDraft=text)}}
    fun attachImages(uris:List<Uri>){
        val token=generation
        runOperation {
            check(state.value.draftImages.size+uris.size<=8){"一条消息最多附带 8 张图片"}
            val session=reader ?: return@runOperation
            for(uri in uris){
                if(token!=generation)return@runOperation
                val (temp,label)=withContext(Dispatchers.IO){
                    val resolver=getApplication<Application>().contentResolver
                    val file=File.createTempFile("chat-image-",".bin",getApplication<Application>().cacheDir)
                    try {
                        resolver.openInputStream(uri).use {input->checkNotNull(input){"无法打开图片"};file.outputStream().use {output->
                            val buffer=ByteArray(65536);var total=0L
                            while(true){val count=input.read(buffer);if(count<0)break;total+=count;check(total<=20*1024*1024){"图片文件超过 20 MB"};output.write(buffer,0,count)}
                        }}
                        file to documentName(uri,"Image")
                    }catch(e:Exception){file.delete();throw e}
                }
                try {
                    val attachment=session.addChatImage(temp.absolutePath,label)
                    if(token==generation)mutable.update {it.copy(draftImages=(it.draftImages+attachment).distinctBy {a->a.id})}
                }finally{withContext(Dispatchers.IO){temp.delete()}}
            }
        }
    }
    fun attachBookImages(source:String){
        val token=generation
        runOperation {
            val session=reader ?: return@runOperation
            val attached=session.addChatBookImages(source)
            check(state.value.draftImages.size+attached.size<=8){"一条消息最多附带 8 张图片"}
            if(token==generation)mutable.update {it.copy(draftImages=(it.draftImages+attached).distinctBy {a->a.id})}
        }
    }
    fun removeChatImage(id:String){val token=generation;runOperation {if(token==generation){reader?.removeChatImage(id);mutable.update {it.copy(draftImages=it.draftImages.filterNot {a->a.id==id})}}}}
    fun previewChatImage(id:String){val token=generation;runOperation {if(token==generation)reader?.let {session->val frame=nativeFrame(session.chatImage(id));if(token==generation)mutable.update {it.copy(interaction=ReaderInteraction("image","","",frame))}}}}
    fun followChatCitation(target:String)=readerOperation(hideControls=true) {it.followChatCitation(target)}
    fun sendChat(question: String) {
        val images=emptyList<ChatAttachment>()
        if(state.value.chatWorking || (question.isBlank()&&images.isEmpty())) return
        cancelAi()
        val token=generation
        val request=ChatRequest();chatRequest=request
        mutable.update { it.copy(chatWorking=true,chatStreamId=request.id(),chatQuestion=question,chatContent="",chatReasoning="",chatActivity="",chatDraft="",draftImages=emptyList(),sendingImages=images) }
        chatJob=viewModelScope.launch {
            operations.withLock {
                try { withContext(NonCancellable) {
                    if(token!=generation) return@withContext
                    val reply=reader?.chatWithImages(question,images,request,object: ChatListener {
                        override fun update(content: String,reasoning: String,activity: String) {
                            if(token==generation) mutable.update { it.copy(chatContent=content,chatReasoning=reasoning,chatActivity=activity) }
                        }
                    }) ?: return@withContext
                    if(token==generation)mutable.update { it.copy(messages=reply.messages,changes=reply.changes) }
                } } catch(e: Exception) {
                    if(token==generation)mutable.update {it.copy(chatDraft=it.chatDraft.ifBlank {question},draftImages=images,error=if(e.message.orEmpty().contains("已停止"))it.error else e.message)}
                } finally { request.close();if(chatRequest===request)chatRequest=null;if(token==generation)mutable.update { it.copy(chatWorking=false,chatQuestion="",chatContent="",chatActivity="",chatReasoning="",sendingImages=emptyList()) } }
            }
        }
    }
    fun cancelChat() { chatRequest?.cancel() }
    fun resolveChanges(accept: Boolean) {
        val token=generation
        readerOperation { session -> session.resolveChatChanges(accept).also { if(token==generation)mutable.update { it.copy(changes=emptyList()) } } }
    }
    fun clearChat() {
        val token=generation
        runOperation { if(token==generation) { reader?.clearChat();if(token==generation)mutable.update { it.copy(messages=emptyList(),changes=emptyList(),draftImages=emptyList(),sendingImages=emptyList(),chatSources=emptyMap(),chatLoadingSources=emptySet(),chatSourceErrors=emptySet()) } } }
    }
    fun toggleFocusChat() {
        if (state.value.focusChatKey != null) {
            closeFocusChat()
        } else {
            openFocusChat()
        }
    }
    fun openFocusChat(key: String? = null) {
        val target = key ?: state.value.frame?.info?.focusChatKey ?: return
        cancelAi()
        val token = generation
        mutable.update {
            it.copy(
                focusChatKey = target,
                focusChatDraft = it.focusChatDrafts[target].orEmpty(),
                focusChatMessages = if (it.focusChatKey == target) it.focusChatMessages else emptyList(),
                chromeVisible = false,
                selected = null,
                interaction = null,
            )
        }
        viewModelScope.launch {
            if (token != generation) return@launch
            val history = runCatching { reader?.focusChatHistory(target).orEmpty() }.getOrDefault(emptyList())
            if (token == generation && state.value.focusChatKey == target) {
                mutable.update { it.copy(focusChatMessages = history) }
            }
        }
    }
    fun closeFocusChat() {
        mutable.update {
            val nextDrafts = it.focusChatKey?.let { key ->
                if (it.focusChatDraft.isNotBlank()) it.focusChatDrafts + (key to it.focusChatDraft)
                else it.focusChatDrafts - key
            } ?: it.focusChatDrafts
            it.copy(
                focusChatKey = null,
                focusChatDraft = "",
                focusChatDrafts = nextDrafts,
            )
        }
    }
    fun editFocusChatDraft(text: String) {
        mutable.update {
            val nextDrafts = it.focusChatKey?.let { key ->
                if (text.isNotBlank()) it.focusChatDrafts + (key to text)
                else it.focusChatDrafts - key
            } ?: it.focusChatDrafts
            it.copy(focusChatDraft = text, focusChatDrafts = nextDrafts)
        }
    }
    fun cancelFocusChat() {
        focusChatRequest?.cancel()
    }
    fun clearFocusChat() {
        val key = state.value.focusChatKey ?: return
        if (state.value.focusChatWorking) return
        val token = generation
        runOperation(quietUpdate = true) {
            if (token == generation) {
                reader?.let { session ->
                    session.clearFocusChat(key)
                    publish(session.page(), token)
                    if (token == generation) {
                        mutable.update { it.copy(focusChatMessages = emptyList()) }
                    }
                }
            }
        }
    }
    fun sendFocusChat(question: String) {
        val key = state.value.focusChatKey ?: return
        val trimmed = question.trim()
        if (state.value.focusChatWorking || trimmed.isEmpty()) return
        cancelAi()
        val token = generation
        val request = ChatRequest()
        focusChatRequest = request
        mutable.update {
            it.copy(
                focusChatWorking = true,
                focusChatWorkingKey = key,
                focusChatQuestion = trimmed,
                focusChatContent = "",
                focusChatReasoning = "",
                focusChatActivity = "",
                focusChatDraft = "",
                focusChatDrafts = it.focusChatDrafts - key,
            )
        }
        focusChatJob = viewModelScope.launch {
            try {
                withContext(NonCancellable) {
                    if (token != generation) return@withContext
                    val session = reader ?: return@withContext
                    val messages = session.focusChat(key, trimmed, request, object : ChatListener {
                        override fun update(content: String, reasoning: String, activity: String) {
                            if (token == generation) {
                                mutable.update {
                                    it.copy(
                                        focusChatContent = content,
                                        focusChatReasoning = reasoning,
                                        focusChatActivity = activity,
                                    )
                                }
                            }
                        }
                    })
                    operations.withLock {
                        if (token == generation && reader === session) {
                            publish(session.page(), token)
                        }
                    }
                    if (token == generation && state.value.focusChatKey == key) {
                        mutable.update { it.copy(focusChatMessages = messages) }
                    }
                }
            } catch (e: Exception) {
                if (token == generation) {
                    mutable.update {
                        val restored = it.focusChatDrafts[key].orEmpty().ifBlank { trimmed }
                        it.copy(
                            focusChatDraft = if (it.focusChatKey == key) it.focusChatDraft.ifBlank { restored } else it.focusChatDraft,
                            focusChatDrafts = it.focusChatDrafts + (key to restored),
                            error = if (e.message.orEmpty().contains("已停止")) it.error else e.message,
                        )
                    }
                }
            } finally {
                request.close()
                if (focusChatRequest === request) focusChatRequest = null
                if (token == generation) {
                    mutable.update {
                        it.copy(
                            focusChatWorking = false,
                            focusChatWorkingKey = null,
                            focusChatQuestion = "",
                            focusChatContent = "",
                            focusChatReasoning = "",
                            focusChatActivity = "",
                        )
                    }
                }
            }
        }
    }
    override fun onCleared() {
        clearTurnPreviews()
        // ViewModel survives rotation; closing the owning activity releases the
        // native session on a worker, not in the UI lifecycle callback.
        cancelChat();cancelFocusChat();cancelAi();cancelUpdate();scrollJob?.cancel();scrollJob=null;scrollPending=0f;viewportPending=null;selectionPending=null;selectionHandle=false
        generation++
        CoroutineScope(Dispatchers.IO).launch {
            operations.withLock { reader?.shutdown(); reader?.close(); reader = null }
        }
    }
}

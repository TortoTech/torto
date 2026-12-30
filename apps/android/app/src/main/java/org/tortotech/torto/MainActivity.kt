package org.tortotech.torto

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.*
import androidx.compose.animation.core.tween
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.repeatOnLifecycle
import androidx.lifecycle.viewmodel.compose.viewModel
import kotlinx.coroutines.*
import org.tortotech.torto.core.Annotation
import org.tortotech.torto.core.Provider

class MainActivity : ComponentActivity() {
    private val readerModel: ReaderModel by viewModels()
    private fun handlePreviewIntent(intent: Intent?) {
        if (intent?.getBooleanExtra("preview_onboarding", false) == true) {
            intent.removeExtra("preview_onboarding")
            getSharedPreferences("reading", 0).edit()
                .putBoolean("gestureOnboardingShown", false)
                .putBoolean("focus", true)
                .commit()
            readerModel.requestGestureOnboardingPreview()
        }
    }
    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        if (level >= android.content.ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN) readerModel.trimMemory()
    }
    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handlePreviewIntent(intent)
    }
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState); enableEdgeToEdge()
        handlePreviewIntent(intent)
        setContent { TortoApp(readerModel) }
    }
}
/** Fast cached reader operations need no transient loading UI. Finishing hides it immediately. */
@Composable internal fun loadingVisible(active:Boolean,quietUpdate:Boolean=false,aiProcessing:Boolean=false):Boolean {
    val requested=active&&!quietUpdate&&!aiProcessing
    var visible by remember(requested){mutableStateOf(false)}
    LaunchedEffect(requested){if(requested){delay(200);visible=true}}
    return requested&&visible
}
@OptIn(ExperimentalMaterial3Api::class)
@Composable fun TortoApp(model: ReaderModel = viewModel()) {
    val state by model.state.collectAsStateWithLifecycle()
    val feedback:FeedbackModel=viewModel()
    val feedbackState by feedback.state.collectAsStateWithLifecycle()
    val showBusy=loadingVisible(state.busy,state.quietUpdate)
    val choicePages=remember{ChoicePages()}
    val assistantUi=rememberAssistantUiState(state.active?.id)
    var tab by rememberSaveable { mutableIntStateOf(0) }
    val shelfSavedState = rememberSaveableStateHolder()
    var shelfMode by rememberSaveable { mutableStateOf(ShelfMode.Browse) }
    var shelfSelection by remember { mutableStateOf(emptySet<String>()) }
    val routes=remember { mutableStateListOf<String>() }
    var panel by remember { mutableStateOf<String?>(null) }
    var editing by remember { mutableStateOf<Annotation?>(null) }
    var thoughtClusterIds by remember { mutableStateOf<List<String>>(emptyList()) }
    var pendingDeleteThoughtIds by remember { mutableStateOf<List<String>>(emptyList()) }
    var dismissedUpdateVersion by rememberSaveable { mutableStateOf<String?>(null) }
    var shelfDialogOpen by remember { mutableStateOf(false) }
    val thoughtDragProgress = remember { mutableFloatStateOf(0f) }
    fun closeThoughtCluster() {
        thoughtClusterIds = emptyList()
    }
    LaunchedEffect(state.active?.id) {
        choicePages.close()
        closeThoughtCluster()
    }
    var editingProvider by remember { mutableStateOf<Provider?>(null) }
    val snackbar=remember { SnackbarHostState() }
    val context=LocalContext.current
    val view=LocalView.current
    LaunchedEffect(state.loaded) {
        if(state.loaded) {
            // Let a shelf frame finish before starting discovery or networking.
            withFrameNanos {};withFrameNanos {}
            ReadingFonts.start(context)
            if (!BuildConfig.FDROID) model.checkUpdatesIfNeeded()
        }
    }
    val lifecycle=LocalLifecycleOwner.current.lifecycle
    val lifecycleState by lifecycle.currentStateFlow.collectAsState()
    val window=(context as? android.app.Activity)?.window
    ReadingWindowBrightness(window,state.active!=null,state.readingBrightness)
    val systemBars=remember(window,view){window?.let {WindowCompat.getInsetsController(it,view)}}
    val darkBars=if(state.active!=null)state.dark else when(state.appTheme){"dark"->true;"light"->false;else->isSystemInDarkTheme()}
    DisposableEffect(systemBars){
        val previousBehavior=systemBars?.systemBarsBehavior
        val lightStatus=systemBars?.isAppearanceLightStatusBars
        val lightNavigation=systemBars?.isAppearanceLightNavigationBars
        systemBars?.systemBarsBehavior=WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        onDispose {
            systemBars?.show(WindowInsetsCompat.Type.systemBars())
            previousBehavior?.let {systemBars?.systemBarsBehavior=it}
            lightStatus?.let {systemBars?.isAppearanceLightStatusBars=it}
            lightNavigation?.let {systemBars?.isAppearanceLightNavigationBars=it}
        }
    }
    LaunchedEffect(systemBars,state.active?.id,state.chromeVisible,state.annotationPreviewId,state.completionPage,panel,lifecycleState,darkBars,choicePages.isOpen){
        systemBars?.isAppearanceLightStatusBars=!darkBars
        systemBars?.isAppearanceLightNavigationBars=!darkBars
        if(!choicePages.isOpen&&!feedbackState.visible&&state.active!=null&&!state.completionPage&&(state.annotationPreviewId!=null||!state.chromeVisible||readingBottomPanel(panel)))systemBars?.hide(WindowInsetsCompat.Type.systemBars())
        else systemBars?.show(WindowInsetsCompat.Type.systemBars())
    }
    val picker=rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()){uris->if(uris.isNotEmpty())model.importBooks(uris)}
    val fontPicker=rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()){it?.let(model::importCustomFont)}
    fun open(route:String){ if(route=="ai")editingProvider=null;routes.add(route);if(route in listOf("ai","translation","assistant","sync","layout"))model.loadServices() }
    fun editProvider(provider:Provider){editingProvider=provider;open("provider")}
    fun closeProvider(){if(routes.lastOrNull()=="provider"){routes.removeAt(routes.lastIndex);editingProvider=null}}
    fun reportIssue(description: String? = null){
        val metrics=context.resources.displayMetrics
        feedback.open(model,org.tortotech.torto.core.FeedbackEnvironment("Android ${android.os.Build.VERSION.RELEASE} (API ${android.os.Build.VERSION.SDK_INT})","${android.os.Build.MANUFACTURER} ${android.os.Build.MODEL}",android.os.Build.SUPPORTED_ABIS.firstOrNull() ?: "unknown",metrics.widthPixels.toUInt(),metrics.heightPixels.toUInt(),metrics.density), description)
    }
    fun closePanel(){if(panel=="chat")model.cancelChat();panel=null;editing=null}
    fun readerPanel(name:String){
        if(readingPanelOwner(panel)==name){closePanel();return}
        when(name){"chat"->{model.hideChrome();model.loadChat()};"marks"->model.loadAnnotations()}
        panel=name
    }
    fun exitReading(){closePanel();model.back()}
    fun back(){when{choicePages.isOpen->choicePages.close();panel==null&&thoughtClusterIds.isNotEmpty()->closeThoughtCluster();state.completionPage->exitReading();readingTypographyParent(panel)!=null->panel=readingTypographyParent(panel);panel=="marks-search"->panel="marks";panel=="note"&&editing!=null->{editing=null;panel="marks"};panel!=null->closePanel();state.annotationPreviewId!=null->{model.loadAnnotations();panel="marks"};state.active!=null->exitReading();routes.lastOrNull()=="provider"->{if(!state.busy)closeProvider()};routes.isNotEmpty()->routes.removeAt(routes.lastIndex);tab!=0->tab=0}}
    BackHandler(panel!=null||state.active!=null||routes.isNotEmpty()||tab!=0){back()}
    LaunchedEffect(state.interaction){
        state.interaction?.let {interaction->when(interaction.kind){
            "external"->{
                val uri=Uri.parse(interaction.target)
                if(uri.scheme in listOf("https","http"))try{context.startActivity(Intent(Intent.ACTION_VIEW,uri))}catch(_:android.content.ActivityNotFoundException){}
                model.dismissInteraction()
            }
            "annotation"->{
                val ids=interaction.target.split(",").filter {it.isNotBlank()}
                val matched=ids.mapNotNull {id->state.annotations.firstOrNull {it.id==id}}
                val thoughts=matched.filter {!it.note.isNullOrBlank()}
                if(thoughts.isNotEmpty()){
                    thoughtDragProgress.floatValue = 0f
                    thoughtClusterIds=thoughts.map {it.id}
                }
                model.dismissInteraction()
            }
        }}
    }
    LaunchedEffect(state.active?.id,state.frame?.info?.section,state.frame?.info?.page,state.frame?.info?.regions?.map {it.source},state.autoLayout,state.translated,state.fontSize,state.unified,state.aiOptions,state.reading,state.settingsRevision,state.selected,state.annotationPreviewId,state.completionPage,panel,choicePages.isOpen,feedbackState.visible,state.interaction?.kind,state.chatWorking,state.readerMoving,state.busy,lifecycleState){
        model.processVisible(blocked=lifecycleState!=Lifecycle.State.RESUMED||feedbackState.visible||panel!=null||choicePages.isOpen||state.annotationPreviewId!=null||state.completionPage)
    }
    DisposableEffect(lifecycle){
        model.applicationForeground(lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED))
        val observer=androidx.lifecycle.LifecycleEventObserver {_,event->when(event){Lifecycle.Event.ON_START->model.applicationForeground(true);Lifecycle.Event.ON_STOP->{model.cancelAi();model.cancelChat();model.applicationForeground(false)};else->{}}}
        lifecycle.addObserver(observer);onDispose{lifecycle.removeObserver(observer);model.applicationForeground(false)}
    }
    LaunchedEffect(state.active?.id,panel,choicePages.isOpen,state.busy,state.chatWorking,state.interaction,state.completionPage) {
        if(state.active==null)return@LaunchedEffect
        lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            try {
                if(panel==null&&!choicePages.isOpen&&!state.completionPage&&state.interaction==null&&!state.busy&&!state.chatWorking) {
                    model.readingActivity(true,true)
                    while(isActive){delay(1000);model.readingActivity(true)}
                } else awaitCancellation()
            } finally {withContext(NonCancellable){model.readingActivity(false)}}
        }
    }
    TortoTheme(state) {
        ChoicePageHost(choicePages){
        val resumeNotice=state.notice=="发现其他设备进度"&&state.cloudResume!=null
        val fontNotice=state.notice=="默认字体下载完成"
        val notice = state.notice?.let {
            when {
                fontNotice -> tr(it, "Default fonts downloaded")
                resumeNotice -> tr(it, "Reading progress found on another device")
                it == "同步完成" -> tr(it, "Sync complete")
                else -> it
            }
        }
        val applyFonts=fontNotice&&state.active!=null&&state.fontApplyAvailable
        val applyLabel=tr("应用","Apply")
        val resumeLabel=tr("跳转","Go to")
        val resumeRevision=if(resumeNotice)state.cloudResume?.revisionKey else null
        LaunchedEffect(notice,if(fontNotice)state.fontNoticeUntil else 0,if(fontNotice||resumeNotice)state.active?.id else null,applyFonts,resumeNotice,resumeRevision) {
            if(notice==null){snackbar.currentSnackbarData?.dismiss();return@LaunchedEffect}
            val result=if(fontNotice)withTimeoutOrNull((state.fontNoticeUntil-android.os.SystemClock.uptimeMillis()).coerceAtLeast(0)) {
                snackbar.showSnackbar(notice,actionLabel=if(applyFonts)applyLabel else null,duration=SnackbarDuration.Indefinite)
            }else snackbar.showSnackbar(notice,actionLabel=if(resumeNotice)resumeLabel else null)
            resumeRevision?.let { revision ->
                if(result==SnackbarResult.ActionPerformed)model.resumeCloudProgress(revision)
                else model.dismissCloudResume(revision)
            }
            if(result==SnackbarResult.ActionPerformed&&fontNotice)model.applyDownloadedFonts()
            model.clearNotice(state.notice,if(fontNotice)state.fontNoticeUntil else null,resumeRevision)
        }
        val safe=readerSafePadding()
        val route=routes.lastOrNull()
        ReaderEntryHost(state){state->
        val navDepth=if(state.active!=null)routes.size+1 else routes.size
        val navTarget=if(state.active!=null)"reader" else (route ?: "root:$tab")
        Box(Modifier.fillMaxSize()){
            AnimatedContent(
                targetState = navDepth to navTarget,
                transitionSpec = {
                    when {
                        targetState.first > initialState.first -> ContentTransform(
                            targetContentEnter = slideInHorizontally(tween(280)) { it },
                            initialContentExit = slideOutHorizontally(tween(280)) { -it / 3 },
                            targetContentZIndex = targetState.first.toFloat(),
                        )
                        targetState.first < initialState.first -> ContentTransform(
                            targetContentEnter = slideInHorizontally(tween(280)) { -it / 3 },
                            initialContentExit = slideOutHorizontally(tween(280)) { it },
                            targetContentZIndex = targetState.first.toFloat(),
                        )
                        else -> ContentTransform(
                            targetContentEnter = EnterTransition.None,
                            initialContentExit = ExitTransition.None,
                            targetContentZIndex = targetState.first.toFloat(),
                        )
                    }
                },
                label = "routeTransition",
            ) { (_, target) ->
                if (target == "reader") {
                    Box(Modifier.fillMaxSize().background(readerPaperColor(state))) {
                        if (state.active != null) {
                            val activeThoughts = remember(thoughtClusterIds, state.annotations) {
                                thoughtClusterIds.mapNotNull { id ->
                                    state.annotations.firstOrNull { it.id == id && !it.note.isNullOrBlank() }
                                }
                            }
                            val thoughtOverlayVisible = activeThoughts.isNotEmpty() && panel == null && !state.completionPage
                            var readerViewRef by remember { mutableStateOf<ReaderView?>(null) }
                            Box(Modifier.fillMaxSize().padding(readerContentPadding(state.focus))) {
                                var inlineGapPx by remember(state.focusChatKey) { mutableFloatStateOf(0f) }
                                var inlineUnconstrainedHeightPx by remember(state.focusChatKey) { mutableFloatStateOf(0f) }
                                val inlineDragOffsetPx = remember { mutableFloatStateOf(0f) }
                                LaunchedEffect(state.focusChatKey, state.frame?.rasterId) { inlineDragOffsetPx.floatValue = 0f }
                                var readerHeightPx by remember { mutableIntStateOf(0) }
                                val imeBottomPx = WindowInsets.ime.getBottom(LocalDensity.current)
                                val localDensity = LocalDensity.current
                                val effectiveFocusBadges = remember(state.frame, state.focusChatWorking, state.focusChatWorkingKey, state.focusChatDrafts) {
                                    val info = state.frame?.info
                                    val existing = info?.focusChatBadges.orEmpty()
                                    val currentKey = info?.focusChatKey
                                    val needsWorkingBadge = state.focusChatWorking && state.focusChatWorkingKey != null && state.focusChatWorkingKey == currentKey
                                    val needsDraftBadge = currentKey != null && state.focusChatDrafts[currentKey]?.isNotBlank() == true
                                    if (currentKey != null && (needsWorkingBadge || needsDraftBadge) && existing.none { it.key == currentKey }) {
                                        val maxBottom = info.focusBounds.maxOfOrNull { it.y + it.height }
                                        if (maxBottom != null) existing + org.tortotech.torto.core.FocusChatBadge(currentKey, org.tortotech.torto.core.Rect(0f, maxBottom, 0f, 0f), 1u)
                                        else existing
                                    } else existing
                                }
                                val currentFocusBadge = remember(state.frame, effectiveFocusBadges) {
                                    val key = state.frame?.info?.focusChatKey
                                    if (key != null) effectiveFocusBadges.firstOrNull { it.key == key } else null
                                }
                                val inlineActive = state.focusChatKey != null || (currentFocusBadge != null && panel == null && !state.completionPage)
                                val inlineSplitYDp = remember(state.focusChatKey, currentFocusBadge, state.frame, effectiveFocusBadges) {
                                    if (!inlineActive) -1f
                                    else {
                                        val info = state.frame?.info
                                        val targetKey = state.focusChatKey ?: currentFocusBadge?.key
                                        val badgeRect = effectiveFocusBadges.firstOrNull { it.key == targetKey }?.rect
                                        val boundsBottom = info?.focusBounds?.maxOfOrNull { it.y + it.height }
                                        (badgeRect?.let { it.y + it.height } ?: boundsBottom ?: -1f).let { if (it >= 0f) it + 2f else -1f }
                                    }
                                }
                                val collapsedBadgeHeightPx = with(localDensity) { 66.dp.toPx() }
                                val safeTopPx = with(localDensity) { safe.calculateTopPadding().toPx() }
                                val inlineAvailableBottomPx = remember(readerHeightPx, imeBottomPx) {
                                    readerHeightPx - imeBottomPx - with(localDensity) { 8.dp.toPx() }
                                }
                                val maxInlineCardHeightPx = remember(inlineAvailableBottomPx, safeTopPx) {
                                    (inlineAvailableBottomPx - safeTopPx).coerceAtLeast(with(localDensity) { 280.dp.toPx() })
                                }
                                val effectiveExpandedGapPx = remember(inlineGapPx, inlineUnconstrainedHeightPx, maxInlineCardHeightPx) {
                                    val desired = if (inlineUnconstrainedHeightPx > 0f) maxOf(inlineGapPx, inlineUnconstrainedHeightPx) else inlineGapPx
                                    desired.coerceAtMost(maxInlineCardHeightPx)
                                }
                                val inlineGaps = remember(state.focusChatKey, inlineSplitYDp, effectiveExpandedGapPx, effectiveFocusBadges, panel, state.completionPage, collapsedBadgeHeightPx) {
                                    if (panel != null || state.completionPage) emptyList()
                                    else {
                                        val list = mutableListOf<Pair<Float, Float>>()
                                        val expandedKey = state.focusChatKey
                                        if (expandedKey != null && inlineSplitYDp >= 0f && effectiveExpandedGapPx > 0f) {
                                            list.add(inlineSplitYDp to effectiveExpandedGapPx)
                                        }
                                        effectiveFocusBadges.forEach { badge ->
                                            if (badge.key != expandedKey) {
                                                list.add((badge.rect.y + badge.rect.height + 2f) to collapsedBadgeHeightPx)
                                            }
                                        }
                                        list.sortedBy { it.first }
                                    }
                                }
                                fun cumulativeGapBefore(yDp: Float): Float =
                                    inlineGaps.filter { it.first < yDp - 0.5f }.sumOf { it.second.toDouble() }.toFloat()
                                val inlineShiftPx = remember(state.focusChatKey, inlineSplitYDp, effectiveExpandedGapPx, inlineGaps, inlineAvailableBottomPx, readerHeightPx, safeTopPx) {
                                    if (state.focusChatKey == null || inlineSplitYDp < 0f || effectiveExpandedGapPx <= 0f || readerHeightPx <= 0) 0f
                                    else {
                                        val splitPx = with(localDensity) { inlineSplitYDp.dp.toPx() } + cumulativeGapBefore(inlineSplitYDp)
                                        val maxShift = (splitPx - safeTopPx).coerceAtLeast(0f)
                                        (splitPx + effectiveExpandedGapPx - inlineAvailableBottomPx).coerceIn(0f, maxShift)
                                    }
                                }
                                Box(Modifier.fillMaxSize().onSizeChanged { readerHeightPx = it.height }) {
                                    AndroidView(factory={ReaderView(it).apply {readerViewRef=this;animateOpening=true;onSize=model::measure;onMotion=model::readerMotion;onContentLoading=model::readerContentLoading;onReadingGesture=model::hideChrome;onTap={x,y->if(model.state.value.focusChatKey!=null)model.closeFocusChat()else model.tap(x,y)};onTurn=model::turn;onUnitTurn=model::turnUnit;onScroll=model::scroll;onViewportScroll=model::scrollTo;onSentenceGesture=model::sentenceGesture;onFocusHighlightGesture=model::focusHighlightGesture;onFocusNoteGesture={add->model.focusNoteGesture(add,{panel="note"},{ids->pendingDeleteThoughtIds=ids})};onFocusChatGesture={model.toggleFocusChat()};onFocusBadgeTap={key->model.openFocusChat(key)};onInlineOffsetChange={offset->inlineDragOffsetPx.floatValue=offset};onHandleStart=model::beginHandle;onHandleMove=model::dragHandle;onHandleEnd=model::endHandle;onSelect={x,y,ex,ey->if(!model.state.value.chatWorking&&model.state.value.annotationPreviewId==null&&model.state.value.focusChatKey==null)model.select(x,y,ex,ey)}}},update={it.isEnabled=!state.chatWorking&&!feedbackState.visible&&panel==null&&!choicePages.isOpen&&!state.completionPage&&!thoughtOverlayVisible&&pendingDeleteThoughtIds.isEmpty();it.importantForAccessibility=if(panel!=null||choicePages.isOpen||feedbackState.visible||state.completionPage||thoughtOverlayVisible||pendingDeleteThoughtIds.isNotEmpty())android.view.View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS else android.view.View.IMPORTANT_FOR_ACCESSIBILITY_AUTO;if(state.error!=null)it.cancelPendingNavigation();it.present(state.frame,state.selected,state.previousPage,state.nextPage,state.turnCompletion);it.presentReference(state.interaction?.indicator,org.tortotech.torto.core.referenceColor(state.dark));it.presentInlineGaps(inlineGaps,inlineShiftPx)},modifier=Modifier.fillMaxSize())
                                    if (state.focusChatKey != null && inlineSplitYDp >= 0f && panel == null && !state.completionPage) {
                                        FocusChatInline(
                                            state = state,
                                            splitYDp = inlineSplitYDp,
                                            dragOffsetPx = { inlineDragOffsetPx.floatValue },
                                            cumulativeBeforePx = cumulativeGapBefore(inlineSplitYDp),
                                            safeTopPx = safeTopPx,
                                            availableBottomPx = inlineAvailableBottomPx,
                                            maxCardHeightPx = maxInlineCardHeightPx,
                                            onHeightChanged = { gap, unconstrained ->
                                                inlineGapPx = gap
                                                inlineUnconstrainedHeightPx = unconstrained
                                            },
                                            onOverscrollDrag = { deltaDp -> readerViewRef?.dragFocusExternal(deltaDp) },
                                            onOverscrollEnd = { velocityDp -> readerViewRef?.finishFocusExternal(velocityDp) },
                                            onCollapse = model::closeFocusChat,
                                            onDraftChange = model::editFocusChatDraft,
                                            onSend = model::sendFocusChat,
                                            onCancel = model::cancelFocusChat,
                                            onLink = { url ->
                                                if (url.startsWith("link://j/")) {
                                                    model.closeFocusChat()
                                                    model.followChatCitation(url)
                                                }
                                            },
                                        )
                                    }
                                    if (panel == null && !state.completionPage) {
                                        val focusedKey = state.frame?.info?.focusChatKey
                                        effectiveFocusBadges
                                            .filter { it.key != state.focusChatKey }
                                            .forEach { badge ->
                                                val badgeYDp = badge.rect.y + badge.rect.height + 2f
                                                val extraPx = cumulativeGapBefore(badgeYDp) - inlineShiftPx
                                                FocusChatCollapsedBadge(
                                                    splitYDp = badgeYDp,
                                                    dragOffsetPx = { inlineDragOffsetPx.floatValue },
                                                    extraOffsetPx = extraPx,
                                                    alpha = if (badge.key == focusedKey) 1f else 0.25f,
                                                    onHeightChanged = null,
                                                    onClick = { model.openFocusChat(badge.key) },
                                                )
                                            }
                                    }
                                    ReaderOpeningIndicator(state)
                                }
                                state.frame?.info?.controls?.filter {it.kind!="sentences"&&state.annotationPreviewId==null&&!state.completionPage}?.takeIf {it.isNotEmpty()}?.let {controls->
                                    Row(Modifier.align(Alignment.BottomCenter).padding(bottom=if(state.chromeVisible)ReaderBarHeight else 0.dp).fillMaxWidth().horizontalScroll(rememberScrollState()).background(MaterialTheme.colorScheme.surfaceContainerLow),horizontalArrangement=Arrangement.Center){
                                        controls.forEach {control->TextButton(onClick={model.toggleReadingControl(control)},enabled=!state.busy&&!state.readerMoving){
                                            Text(if(control.kind=="formula")if(control.active)tr("收起公式备注","Hide formula notes") else tr("公式备注","Formula notes")
                                                else if(control.active)tr("显示表格","Show table") else tr("显示图表","Show chart"))
                                        }}
                                    }
                                }
                                if(!state.completionPage&&panel==null&&state.annotationPreviewId==null&&state.interaction==null&&!state.readerMoving)state.selected?.let {selection->
                                    SelectionToolbar(selection,
                                        onCopy={context.getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("",selection.text));model.clearSelection()},
                                        onDismiss=model::clearSelection,
                                        onHighlight=model::toggleSelectionHighlight,
                                        onNote={editing=null;panel="note"})
                                }
                            }
                            ReadingPanelHost(state.active?.id,panel,::closePanel){name->
                                when(name){
                                    "navigation"->ReadingNavigation(state,panel=="navigation",model,::closePanel)
                                    "typography"->ReadingTypographyPanel(state,model){next->panel=next}
                                    "font-style"->ReadingFontStylePanel(state,model,{panel="typography"},onImportFont={fontPicker.launch(arrayOf("*/*"))})
                                    "reading-mode"->ReadingModePanel(state,model){panel="typography"}
                                    "selection"->ReadingSelectionPanel(state,model,::closePanel)
                                    "theme"->ReadingThemePanel(state,model)
                                    "layout-settings"->ReadingLayoutPanel(state,model){panel="typography"}
                                    "translation-settings"->ReadingPanelPage(tr("翻译设置","Translation settings"),{panel="typography"}){ServiceSettingsPanel(state,model,"translation")}
                                    "marks"->AnnotationsPanel(state,model,{panel="marks-search"},::closePanel)
                                    "marks-search"->NotesSearchPanel(state,model,{panel="marks"},::closePanel)
                                    else->if(name.startsWith("font-choice-"))ReadingFontSetting.entries.firstOrNull {it.name==name.removePrefix("font-choice-")}?.let {ReadingFontPicker(it,state,model){panel="font-style"}}
                                }
                            }
                            if(!state.completionPage&&state.annotationPreviewId!=null&&panel==null)NoteReadingChrome(state,
                                onList={model.loadAnnotations();panel="marks"},onClose=model::exitAnnotationPreview,
                                onPrevious={model.stepAnnotation(false)},onNext={model.stepAnnotation(true)})
                            else if(!state.completionPage)ReadingChrome(state,showBusy||state.chatWorking,panel,::back,::readerPanel,
                                onTranslate={model.translate(!state.translated)},onTheme={readerPanel("theme")},
                                onFeedback={ reportIssue() })
                            if(!state.completionPage&&state.interaction?.kind !in listOf("note","reference"))ReaderAiNotice(state,Modifier.align(Alignment.TopCenter).padding(top=safe.calculateTopPadding()+12.dp))
                            if(state.completionPage)ReadingCompletionPage(state,model::closeCompletionPage,::exitReading,model::loadCompletion,model::markCompletionFinished)
                            if(state.gestureOnboardingPending&&state.frame!=null&&!state.openingBook&&state.focus&&!state.completionPage)GestureOnboardingDialog(model::dismissGestureOnboarding)
                            ThoughtClusterOverlay(
                                thoughts = if (thoughtOverlayVisible) activeThoughts else emptyList(),
                                safe = safe,
                                dragProgress = thoughtDragProgress,
                                reader = readerViewRef,
                                onEdit = { item ->
                                    closeThoughtCluster()
                                    editing = item
                                    panel = "note"
                                },
                                onDelete = { id ->
                                    model.deleteAnnotation(id)
                                    thoughtClusterIds = thoughtClusterIds.filterNot { it == id }
                                },
                                onClose = ::closeThoughtCluster,
                            )
                        }
                    }
                } else {
                    val isRoot = target.startsWith("root:")
                    val pageTab = if (target == "root:1") 1 else 0
                    val pageTitle = when (target) {
                        "settings" -> tr("设置", "Settings")
                        "gestures" -> tr("快捷手势", "Gesture shortcuts")
                        "dark-mode" -> tr("深色模式", "Dark mode"); "language" -> tr("界面语言", "Interface language")
                        "layout" -> tr("AI 排版", "AI layout"); "ai" -> tr("AI 提供商", "AI providers"); "translation" -> tr("翻译", "Translation"); "assistant" -> tr("阅读助手", "Reading assistant")
                        "provider" -> if (editingProvider?.id.isNullOrEmpty()) tr("添加 AI 提供商", "Add AI provider") else tr("编辑 AI 提供商", "Edit AI provider")
                        "sync" -> tr("云同步", "Cloud sync"); "about" -> tr("关于", "About"); "statistics" -> tr("阅读统计", "Reading statistics"); "book-statistics" -> tr("阅读详情", "Reading details")
                        else -> if (pageTab == 0) tr("书架", "Library") else tr("我", "Me")
                    }
                    val showingGroup = isRoot && pageTab == 0 && state.shelfPreferences.groupId != null
                    Scaffold(
                        containerColor = if (target == "about") MaterialTheme.colorScheme.surfaceContainerLowest
                            else if (showingGroup) MaterialTheme.colorScheme.surface
                            else if (isRoot) MaterialTheme.colorScheme.background
                            else MaterialTheme.colorScheme.surfaceContainerLow,
                        topBar = {
                            if (!isRoot) CenterAlignedTopAppBar(
                                title = { Text(pageTitle, fontSize = 16.sp) },
                                navigationIcon = { ActionIcon("back", tr("返回", "Back"), target != "provider" || !state.busy) { back() } },
                                actions = { if (target == "ai") ActionIcon("add", tr("添加提供商", "Add provider"), !state.busy) { editProvider(Provider("", "custom", "", "", emptyList(), false)) } },
                                colors = TopAppBarDefaults.topAppBarColors(containerColor = if (target == "about") MaterialTheme.colorScheme.surfaceContainerLowest else MaterialTheme.colorScheme.surfaceContainerLow)
                            ) else if (pageTab == 1) TopAppBar(
                                title = {},
                                navigationIcon = { ActionIcon("feedback", tr("反馈问题", "Report an issue"), onClick = { reportIssue() }) },
                                actions = { ActionIcon("settings", tr("设置", "Settings")) { open("settings") } },
                                colors = TopAppBarDefaults.topAppBarColors(containerColor = MaterialTheme.colorScheme.background)
                            )
                        },
                        bottomBar = {
                            if (isRoot && !showingGroup && (pageTab != 0 || shelfMode == ShelfMode.Browse)) {
                                CompactHomeBar(tab) { tab = it; if (it == 1) model.loadStatistics() }
                            }
                        }
                    ) { padding ->
                        Box(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding)) {
                            when (target) {
                                "settings" -> SettingsScreen(state, ::open)
                                "gestures" -> GestureGuideScreen()
                                "dark-mode" -> DarkModeScreen(state, model)
                                "language" -> InterfaceLanguageScreen(state, model)
                                "ai" -> ProviderManager(state, model, ::editProvider)
                                "provider" -> editingProvider?.let { ProviderEditor(it, state, model, ::closeProvider) }
                                "translation", "assistant", "sync", "layout" -> ServiceSettingsPanel(state, model, target)
                                "statistics" -> StatisticsScreen(state, model) { id -> model.selectStatisticsBook(id); open("book-statistics") }
                                "book-statistics" -> BookStatisticsScreen(state, model)
                                "about" -> AboutScreen(state, model)
                                else -> if (pageTab == 0) shelfSavedState.SaveableStateProvider("shelf") {
                                    ShelfScreen(
                                        state, model, shelfMode, { shelfMode = it },
                                        shelfSelection, { shelfSelection = it },
                                        onImport = { picker.launch(arrayOf("*/*")) },
                                        acceptBack = navTarget == target,
                                        onDialogVisibleChange = { shelfDialogOpen = it },
                                    )
                                } else ProfileScreen(state) { open("statistics") }
                            }
                        }
                    }
                }
            }
            SnackbarHost(snackbar, Modifier.align(Alignment.BottomCenter).navigationBarsPadding())
        }
        }
        AnimatedVisibility(
            visible=feedbackState.visible,
            enter=slideInHorizontally(tween(280)){it},
            exit=slideOutHorizontally(tween(280)){it},
        ){
            FeedbackSheet(feedbackState,feedback,if(state.active!=null)state.readingBrightness else -1f)
        }
        AnimatedVisibility(
            visible=panel=="chat",
            enter=slideInVertically(tween(300)){it/2},
            exit=slideOutVertically(tween(300)){it},
        ){
            BackHandler(onBack=::closePanel)
            ChatPanel(state,model,::closePanel,assistantUi)
        }
        if(panel=="note")NoteComposerDialog(state,editing?.quote ?: state.selected?.text.orEmpty(),editing?.note,::closePanel){text,done->
            editing?.let {model.editAnnotation(it.id,text,done)} ?: model.saveAnnotation(text,done)
        }
        state.interaction?.let {interaction->
            if(interaction.kind in listOf("image","formula"))MediaPreview(interaction,model::dismissInteraction)
            else if(interaction.kind in listOf("note","reference"))ReadingReferenceSheet(interaction,state.fontSize,state.dark,model,state)
        }
        if(pendingDeleteThoughtIds.isNotEmpty()){
            val count = pendingDeleteThoughtIds.size
            AlertDialog(
                onDismissRequest = { pendingDeleteThoughtIds = emptyList() },
                title = { Text(tr("删除想法", "Delete thoughts")) },
                text = {
                    Text(
                        if (count == 1) tr("确定要删除当前段落的这条想法吗？", "Delete this thought on the current paragraph?")
                        else tr("确定要删除当前段落的 {n} 条想法吗？", "Delete {n} thoughts on the current paragraph?", "$count")
                    )
                },
                confirmButton = {
                    TextButton(onClick = {
                        val ids = pendingDeleteThoughtIds
                        pendingDeleteThoughtIds = emptyList()
                        model.deleteAnnotations(ids)
                    }) { Text(tr("删除", "Delete"), color = MaterialTheme.colorScheme.error) }
                },
                dismissButton = {
                    TextButton(onClick = { pendingDeleteThoughtIds = emptyList() }) {
                        Text(tr("取消", "Cancel"))
                    }
                },
            )
        }
        val pendingUpdate = if (BuildConfig.FDROID) null else state.appUpdate
        var hiddenUpdateVersion by rememberSaveable { mutableStateOf<String?>(null) }
        var autoInstalledVersion by rememberSaveable { mutableStateOf<String?>(null) }
        var requestedInstallPermissionVersion by rememberSaveable { mutableStateOf<String?>(null) }
        val activityContext = LocalContext.current
        val safeToAutoInstall =
            state.active == null &&
                tab == 0 &&
                routes.isEmpty() &&
                !shelfDialogOpen &&
                !feedbackState.visible &&
                !choicePages.isOpen &&
                state.error == null
        LaunchedEffect(
            pendingUpdate?.version,
            state.downloadedUpdate,
            lifecycleState,
            safeToAutoInstall,
        ) {
            val version = pendingUpdate?.version ?: return@LaunchedEffect
            if (state.downloadedUpdate != null &&
                lifecycleState == Lifecycle.State.RESUMED &&
                safeToAutoInstall &&
                autoInstalledVersion != version
            ) {
                val canInstall =
                    android.os.Build.VERSION.SDK_INT < android.os.Build.VERSION_CODES.O ||
                        activityContext.packageManager.canRequestPackageInstalls()
                if (canInstall) {
                    autoInstalledVersion = version
                    hiddenUpdateVersion = null
                    model.prepareInstall(activityContext)
                } else if (requestedInstallPermissionVersion != version) {
                    requestedInstallPermissionVersion = version
                    hiddenUpdateVersion = null
                    model.prepareInstall(activityContext)
                }
            }
        }
        if (pendingUpdate != null &&
            dismissedUpdateVersion != pendingUpdate.version &&
            hiddenUpdateVersion != pendingUpdate.version &&
            state.active == null &&
            tab == 0 &&
            routes.isEmpty() &&
            !shelfDialogOpen &&
            !feedbackState.visible &&
            !choicePages.isOpen &&
            state.error == null
        ) {
            UpdatePromptDialog(
                state = state,
                model = model,
                onDismiss = { dismissedUpdateVersion = pendingUpdate.version },
                onHide = { hiddenUpdateVersion = pendingUpdate.version },
            )
        }
        state.folderProgress?.let { FolderProgressDialog(it, model::cancelFolderImport) }
        if (state.folderProgress == null) state.importProblem?.let { problem ->
            ImportProblemDialog(problem, model::dismissImportProblem) { draft ->
                model.dismissImportProblem()
                reportIssue(draft)
            }
        }
        state.error?.let {message->AlertDialog(onDismissRequest=model::clearError,title={Text(tr("暂时无法完成","Unable to complete"))},text={Text(message)},confirmButton={TextButton(onClick=model::clearError){Text(tr("知道了","OK"))}})}
        }
    }
}

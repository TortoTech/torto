package org.tortotech.torto

import androidx.compose.foundation.*
import androidx.compose.animation.core.FastOutLinearInEasing
import androidx.compose.animation.core.MutableTransitionState
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animate
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.rememberTransition
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import org.tortotech.torto.core.Annotation
import kotlin.math.roundToInt

@Composable internal fun AnnotationsPanel(state:ScreenState,model:ReaderModel,search:()->Unit,close:()->Unit){
    val book=state.active
    val cover by produceState(book?.let {model.cachedCover(it.id)},book?.id){value=book?.let {model.cover(it.id)}}
    Column(Modifier.fillMaxSize()){
        LazyColumn(Modifier.weight(1f),contentPadding=PaddingValues(16.dp),verticalArrangement=Arrangement.spacedBy(12.dp)){
            item("summary"){
                SettingsGroup {
                    Row(Modifier.fillMaxWidth().padding(16.dp),verticalAlignment=Alignment.CenterVertically){
                        Column(Modifier.weight(1f)){
                            Text(book?.title.orEmpty(),fontSize=18.sp,fontWeight=FontWeight.SemiBold,maxLines=2,overflow=TextOverflow.Ellipsis)
                            Spacer(Modifier.height(10.dp))
                            Text(tr("共 ${state.annotations.size} 条笔记","${state.annotations.size} "+if(state.annotations.size==1)"note"else"notes"),fontSize=14.sp,color=MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                        cover?.let {bitmap->
                            Spacer(Modifier.width(16.dp))
                            Image(bitmap.asImageBitmap(),null,Modifier.size(54.dp,76.dp),contentScale=ContentScale.Fit)
                        }
                    }
                    HorizontalDivider(Modifier.padding(horizontal=16.dp),thickness=.5.dp,color=MaterialTheme.colorScheme.outlineVariant.copy(alpha=.4f))
                    SettingsItem(tr("搜索笔记","Search notes"),icon="search",onClick=search)
                }
            }
            noteEntries(state.annotations){model.jumpAnnotation(it,close)}
        }
    }
}

@Composable internal fun NotesSearchPanel(state:ScreenState,model:ReaderModel,cancel:()->Unit,close:()->Unit){
    var query by rememberSaveable(state.active?.id){mutableStateOf("")}
    val term=query.trim()
    val results=remember(state.annotations,term){if(term.isEmpty())emptyList()else state.annotations.filter {it.quote.contains(term,true)||it.note.orEmpty().contains(term,true)}}
    val focus=rememberInputFocus()
    val keyboard=LocalSoftwareKeyboardController.current
    val manager=LocalFocusManager.current
    val height=with(LocalDensity.current){maxOf(40.dp,24.sp.toDp()+8.dp)}
    DisposableEffect(Unit){onDispose {manager.clearFocus();keyboard?.hide()}}
    Column(Modifier.fillMaxSize()){
        Box(Modifier.padding(horizontal=16.dp).fillMaxWidth().height(height+8.dp),contentAlignment=Alignment.Center){
            Row(Modifier.fillMaxWidth().height(height).background(MaterialTheme.colorScheme.surfaceContainerHigh,RoundedCornerShape(20.dp)).padding(3.dp),verticalAlignment=Alignment.CenterVertically){
                ReaderSearchInput(query,{query=it},tr("搜索笔记","Search notes"),focus,submit={manager.clearFocus();keyboard?.hide()},cancel=cancel)
            }
        }
        if(term.isNotEmpty()){
            Text(tr("找到 ${results.size} 条笔记","${results.size} "+(if(results.size==1)"note"else"notes")+" found"),Modifier.padding(horizontal=32.dp,vertical=8.dp),style=MaterialTheme.typography.labelMedium,color=MaterialTheme.colorScheme.onSurfaceVariant)
            LazyColumn(Modifier.weight(1f),contentPadding=PaddingValues(16.dp),verticalArrangement=Arrangement.spacedBy(12.dp)){
                noteEntries(results){manager.clearFocus();keyboard?.hide();model.jumpAnnotation(it,close)}
            }
        }else Spacer(Modifier.weight(1f))
    }
}

private fun LazyListScope.noteEntries(notes:List<Annotation>,jump:(Annotation)->Unit){
    // Native metadata supplies repaired TOC identities and source ordering.
    notes.groupBy {it.chapterId}.forEach {(id,chapter)->
        item("chapter:$id"){
            val note=chapter.first()
            Text(note.chapterTitle.ifBlank {
                if(note.sectionIndex==UInt.MAX_VALUE)tr("未归类笔记","Other notes")
                else tr("第 ${note.sectionIndex.toLong()+1} 节","Section ${note.sectionIndex.toLong()+1}")
            },Modifier.padding(start=4.dp,top=12.dp,bottom=2.dp),fontSize=16.sp,fontWeight=FontWeight.Medium,color=MaterialTheme.colorScheme.onSurface,maxLines=1,overflow=TextOverflow.Ellipsis)
        }
        items(chapter,key={"note:${it.id}"}){note->NoteCard(note){jump(note)}}
    }
}

@Composable private fun NoteCard(note:Annotation,jump:()->Unit){
    val annotation=note.note?.takeIf {it.isNotBlank()}
    val label=if(annotation==null)tr("高亮","Highlight")else tr("批注","Note")
    Card(onClick=jump,modifier=Modifier.fillMaxWidth().semantics {contentDescription=label},shape=RoundedCornerShape(14.dp),colors=CardDefaults.cardColors(containerColor=MaterialTheme.colorScheme.surfaceContainerLowest)){
        Row(Modifier.fillMaxWidth().padding(14.dp),verticalAlignment=Alignment.Top){
            Box(Modifier.size(24.dp).background(MaterialTheme.colorScheme.surfaceContainerHigh,androidx.compose.foundation.shape.CircleShape),contentAlignment=Alignment.Center){
                AppIcon(if(annotation==null)"underline"else"thought",size=14.dp,tint=MaterialTheme.colorScheme.onSurfaceVariant)
            }
            Spacer(Modifier.width(10.dp))
            Column(Modifier.weight(1f)){
                if(annotation!=null){
                    Text(annotation,fontSize=16.sp,lineHeight=23.sp,color=MaterialTheme.colorScheme.onSurface)
                    Spacer(Modifier.height(10.dp))
                    Row(Modifier.height(IntrinsicSize.Min)){
                        Box(Modifier.fillMaxHeight().width(2.dp).background(MaterialTheme.colorScheme.outlineVariant))
                        Spacer(Modifier.width(8.dp))
                        Text(note.quote,fontSize=14.sp,lineHeight=20.sp,color=MaterialTheme.colorScheme.onSurfaceVariant,maxLines=3,overflow=TextOverflow.Ellipsis)
                    }
                }else{
                    Text(note.quote,fontSize=15.sp,lineHeight=22.sp,color=MaterialTheme.colorScheme.onSurface,maxLines=3,overflow=TextOverflow.Ellipsis)
                }
            }
        }
    }
}

@Composable private fun ApplyThoughtBackdropBlur(reader: ReaderView?, opacity: State<Float>, progress: FloatState) {
    val density = LocalDensity.current
    LaunchedEffect(reader, density) {
        if (reader == null) return@LaunchedEffect
        val maxRadiusPx = with(density) { 20.dp.toPx() }
        try {
            snapshotFlow {
                val blurRemaining = (1f - 2f * progress.floatValue).coerceAtLeast(0f)
                maxRadiusPx * opacity.value * blurRemaining
            }.collect(reader::setThoughtBlurRadius)
        } finally {
            reader.setThoughtBlurRadius(0f)
        }
    }
}

@Composable internal fun ThoughtClusterOverlay(
    thoughts: List<Annotation>,
    safe: PaddingValues,
    dragProgress: MutableFloatState,
    reader: ReaderView?,
    onEdit: (Annotation) -> Unit,
    onDelete: (String) -> Unit,
    onClose: () -> Unit,
) {
    val visible = thoughts.isNotEmpty()
    val visibility = remember { MutableTransitionState(false) }
    visibility.targetState = visible
    val transition = rememberTransition(visibility, label = "Thought list visibility")
    val opacity = transition.animateFloat(
        transitionSpec = { tween(180) },
        label = "Thought list opacity",
    ) { if (it) 1f else 0f }
    var previousThoughts by remember { mutableStateOf(emptyList<Annotation>()) }
    if (visible) SideEffect { previousThoughts = thoughts }
    if (!visible && visibility.isIdle) {
        if (previousThoughts.isNotEmpty()) SideEffect { previousThoughts = emptyList() }
        return
    }
    val displayedThoughts = if (visible) thoughts else previousThoughts
    val quote = displayedThoughts.firstOrNull()?.quote ?: return
    ApplyThoughtBackdropBlur(reader, opacity, dragProgress)
    val dragLabel = tr("下拉关闭想法列表", "Drag down to close thoughts")
    val closeLabel = tr("关闭想法列表", "Close thoughts")
    val density = LocalDensity.current
    val contentPadding = 12.dp
    val handleHeight = 4.dp
    val handleSpacing = 4.dp
    val cardSpacing = 12.dp
    val scope = rememberCoroutineScope()
    var settling by remember { mutableStateOf<Job?>(null) }
    DisposableEffect(dragProgress) { onDispose { dragProgress.floatValue = 0f } }
    LaunchedEffect(visible) {
        if (!visible) {
            settling?.cancel()
            settling = null
        }
    }
    Box(Modifier.fillMaxSize().graphicsLayer { alpha = opacity.value }) {
        Canvas(
            Modifier.matchParentSize().clickable(
                interactionSource = remember { MutableInteractionSource() },
                indication = null,
                onClickLabel = closeLabel,
                onClick = { if (visible) onClose() },
            ),
        ) {
            drawRect(Color.Black.copy(alpha = 0.52f * (1f - dragProgress.floatValue).coerceAtLeast(0f)))
        }
        // Keep the scrim edge to edge, but clip the moving cards inside the reader's stable safe area.
        BoxWithConstraints(Modifier.matchParentSize().padding(safe).clipToBounds()) {
            // Limit travel only when the handle itself reaches the bottom of the safe area.
            val handleBottomPx = with(density) {
                contentPadding.roundToPx() + handleHeight.roundToPx() + handleSpacing.roundToPx()
            }
            val travelPx = (constraints.maxHeight - handleBottomPx).coerceAtLeast(1).toFloat()
            val topInsetPx = with(density) { safe.calculateTopPadding().roundToPx() }
            val bottomInsetPx = with(density) { safe.calculateBottomPadding().roundToPx() }
            val windowMidpointPx = (constraints.maxHeight + topInsetPx + bottomInsetPx) * 0.5f
            val quoteTopPx = topInsetPx + handleBottomPx + with(density) { cardSpacing.roundToPx() }
            val dismissDistancePx = (windowMidpointPx - quoteTopPx).coerceIn(0f, travelPx)
            val expandedQuoteHeight = maxHeight * 0.4f
            val dragState = rememberDraggableState { delta ->
                dragProgress.floatValue = (dragProgress.floatValue + delta / travelPx).coerceIn(0f, 1f)
            }
            Column(
                Modifier
                    .align(Alignment.TopCenter)
                    .fillMaxWidth()
                    .offset { IntOffset(0, (dragProgress.floatValue * travelPx).roundToInt()) }
                    .draggable(
                        state = dragState,
                        orientation = Orientation.Vertical,
                        enabled = visible,
                        startDragImmediately = settling != null,
                        onDragStarted = {
                            settling?.cancel()
                            settling = null
                        },
                        onDragStopped = {
                            if (!visible) return@draggable
                            val released = dragProgress.floatValue
                            val dismiss = (released * travelPx).roundToInt() >= dismissDistancePx
                            // Slide the handle completely beyond the clipped safe area before closing.
                            val target = if (dismiss) 1f + handleBottomPx / travelPx else 0f
                            settling = scope.launch {
                                val motion = if (dismiss) tween(200, easing = FastOutLinearInEasing)
                                    else spring(
                                        dampingRatio = 0.7f,
                                        stiffness = Spring.StiffnessMediumLow,
                                        visibilityThreshold = 0.001f,
                                    )
                                animate(released, target, animationSpec = motion) { value, _ ->
                                    dragProgress.floatValue = value.coerceAtLeast(0f)
                                }
                                settling = null
                                if (dismiss) onClose()
                            }
                        },
                    )
                    .padding(horizontal = 20.dp, vertical = contentPadding)
                    .padding(bottom = 72.dp),
                verticalArrangement = Arrangement.spacedBy(cardSpacing),
            ) {
                Box(
                    Modifier
                        .align(Alignment.CenterHorizontally)
                        .semantics { contentDescription = dragLabel }
                        .padding(bottom = handleSpacing)
                        .size(width = 36.dp, height = handleHeight)
                        .background(
                            Color.White.copy(alpha = 0.35f),
                            androidx.compose.foundation.shape.CircleShape,
                        )
                )
                ThoughtQuoteCard(quote, expandedMaxHeight = expandedQuoteHeight, enabled = visible)
                LazyColumn(
                    modifier = Modifier.weight(1f, fill = false),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    items(displayedThoughts, key = { it.id }) { item ->
                        val noteText = item.note.orEmpty()
                        Surface(
                            modifier = Modifier
                                .fillMaxWidth()
                                .clickable(
                                    interactionSource = remember { MutableInteractionSource() },
                                    indication = null,
                                    onClick = {},
                                ),
                            shape = RoundedCornerShape(16.dp),
                            color = Color(0xFF2C2C2E),
                        ) {
                            Row(
                                Modifier
                                    .fillMaxWidth()
                                    .padding(start = 16.dp, top = 8.dp, end = 4.dp, bottom = 8.dp),
                                verticalAlignment = Alignment.Top,
                            ) {
                                Text(
                                    noteText,
                                    fontSize = 15.sp,
                                    lineHeight = 22.sp,
                                    color = Color.White.copy(alpha = 0.95f),
                                    modifier = Modifier
                                        .weight(1f)
                                        .padding(top = 13.dp, end = 4.dp),
                                )
                                IconButton(
                                    onClick = { onEdit(item) },
                                    modifier = Modifier.size(48.dp),
                                    enabled = visible,
                                ) {
                                    AppIcon("edit", tr("编辑想法", "Edit thought"), size = 24.dp, tint = Color.White.copy(alpha = 0.72f))
                                }
                                IconButton(
                                    onClick = { onDelete(item.id) },
                                    modifier = Modifier.size(48.dp),
                                    enabled = visible,
                                ) {
                                    AppIcon("close", tr("删除想法", "Delete thought"), size = 24.dp, tint = Color.White.copy(alpha = 0.72f))
                                }
                            }
                        }
                    }
                }
            }
            Surface(
                onClick = { if (visible) onClose() },
                modifier = Modifier
                    .align(Alignment.BottomCenter)
                    .padding(bottom = 24.dp)
                    .size(44.dp)
                    .graphicsLayer { alpha = (1f - dragProgress.floatValue).coerceAtLeast(0f) },
                shape = androidx.compose.foundation.shape.CircleShape,
                color = Color(0xFF1C1C1E),
            ) {
                Box(contentAlignment = Alignment.Center) {
                    AppIcon("close", closeLabel, size = 18.dp, tint = Color.White)
                }
            }
        }
    }
}

@Composable private fun ThoughtQuoteCard(quote: String, expandedMaxHeight: Dp, enabled: Boolean) {
    var expanded by rememberSaveable(quote) { mutableStateOf(false) }
    val measurer = rememberTextMeasurer()
    val density = LocalDensity.current
    val quoteStyle = LocalTextStyle.current.copy(fontSize = 15.sp, lineHeight = 22.sp)
    val collapsedLines = 3
    Surface(
        modifier = Modifier.fillMaxWidth().pointerInput(Unit) { detectTapGestures {} },
        shape = RoundedCornerShape(16.dp),
        color = Color(0xFF2C2C2E),
    ) {
        Column(Modifier.padding(start = 16.dp, top = 12.dp, end = 10.dp, bottom = 16.dp)) {
            AppIcon("quote", size = 22.dp, tint = Color.White.copy(alpha = 0.45f))
            Spacer(Modifier.height(6.dp))
            BoxWithConstraints(Modifier.fillMaxWidth()) {
                val canExpand = measurer.measure(
                    text = AnnotatedString(quote),
                    style = quoteStyle,
                    maxLines = collapsedLines,
                    overflow = TextOverflow.Ellipsis,
                    constraints = Constraints(
                        maxWidth = (constraints.maxWidth - with(density) { 6.dp.roundToPx() })
                            .coerceAtLeast(0),
                    ),
                ).hasVisualOverflow
                val showFullQuote = canExpand && expanded
                Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.Bottom) {
                    Text(
                        text = quote,
                        modifier = Modifier.weight(1f)
                            .padding(end = if (canExpand) 0.dp else 6.dp)
                            .then(
                                if (showFullQuote) Modifier
                                    .heightIn(max = expandedMaxHeight)
                                    .verticalScroll(rememberScrollState())
                                else Modifier,
                            ),
                        style = quoteStyle,
                        color = Color.White.copy(alpha = 0.92f),
                        maxLines = if (showFullQuote) Int.MAX_VALUE else collapsedLines,
                        overflow = if (showFullQuote) TextOverflow.Clip else TextOverflow.Ellipsis,
                    )
                    if (canExpand) {
                        val label = if (showFullQuote) tr("收起引文", "Collapse quotation")
                            else tr("展开引文", "Expand quotation")
                        IconButton(
                            onClick = { expanded = !showFullQuote },
                            enabled = enabled,
                            modifier = Modifier.width(28.dp).height(48.dp),
                        ) {
                            Box(
                                Modifier.size(22.dp).background(
                                    Color.White.copy(alpha = 0.12f),
                                    androidx.compose.foundation.shape.CircleShape,
                                ),
                                contentAlignment = Alignment.Center,
                            ) {
                                AppIcon(
                                    "expand",
                                    label,
                                    Modifier.rotate(if (showFullQuote) 180f else 0f),
                                    size = 16.dp,
                                    tint = Color.White.copy(alpha = 0.9f),
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}

package org.tortotech.torto

import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import org.tortotech.torto.core.PageTurnMode
import org.tortotech.torto.core.FontOption
import org.tortotech.torto.core.ReaderFontCatalog
import org.tortotech.torto.core.ReadingOptions
import org.tortotech.torto.core.readingFontSizeIndex
import kotlin.math.roundToInt

internal enum class ReadingFontSetting { Cjk, CjkLatin, Latin, LatinCjk, Code }

private data class FontChoice(val title:String,val pageTitle:String,val value:String,val options:List<Pair<String,String>>)

private fun fontDisplayName(family:String)=when(family){
    "LXGW WenKai GB Screen"->"霞鹜文楷"
    else->family
}

@Composable private fun fontChoice(setting:ReadingFontSetting,state:ScreenState):FontChoice {
    val reading=state.reading
    val fonts=state.fontFamilies
    val cjk=fonts?.cjk.orEmpty().map {it to fontDisplayName(it)}
    val latin=fonts?.latin.orEmpty().map {it to fontDisplayName(it)}
    return when(setting){
        ReadingFontSetting.Cjk->FontChoice(tr("主要字体","Primary font"),tr("中日韩主要字体","CJK primary font"),reading?.cjkFont.orEmpty(),cjk)
        ReadingFontSetting.CjkLatin->FontChoice(tr("拉丁字体","Latin font"),tr("拉丁字体","Latin font"),reading?.cjkLatinFont.orEmpty(),listOf("" to tr("跟随其他语言字体","Use other-language font"))+latin)
        ReadingFontSetting.Latin->FontChoice(tr("主要字体","Primary font"),tr("其他语言主要字体","Other-language primary font"),reading?.latinFont.orEmpty(),latin)
        ReadingFontSetting.LatinCjk->FontChoice(tr("中日韩字体","CJK font"),tr("中日韩字体","CJK font"),reading?.latinCjkFont.orEmpty(),listOf("" to tr("跟随中日韩主要字体","Use CJK primary font"))+cjk)
        ReadingFontSetting.Code->FontChoice(tr("代码字体","Code font"),tr("代码字体","Code font"),reading?.monospaceFont.orEmpty(),fonts?.monospace.orEmpty().map {it to it})
    }
}

private fun ReadingOptions.withFont(setting:ReadingFontSetting,value:String)=when(setting){
    ReadingFontSetting.Cjk->copy(cjkFont=value)
    ReadingFontSetting.CjkLatin->copy(cjkLatinFont=value)
    ReadingFontSetting.Latin->copy(latinFont=value)
    ReadingFontSetting.LatinCjk->copy(latinCjkFont=value)
    ReadingFontSetting.Code->copy(monospaceFont=value)
}

/** Both settings routes use the same font fields and persistence. Only navigation differs. */
@Composable internal fun TypographyFontGroups(state:ScreenState,model:ReaderModel,openFont:((ReadingFontSetting)->Unit)?=null,general:@Composable ColumnScope.()->Unit={}) {
    LaunchedEffect(model){model.loadFonts()}
    @Composable fun choice(setting:ReadingFontSetting){
        val spec=fontChoice(setting,state)
        val enabled=!state.busy&&state.fontFamilies!=null&&spec.options.isNotEmpty()
        if(openFont==null)SettingChoice(spec.title,spec.value,spec.options,enabled,pageTitle=spec.pageTitle,searchable=true){value->state.reading?.let {model.saveReadingOptions(it.withFont(setting,value))}}
        else SettingsItem(spec.title,value=spec.options.firstOrNull {it.first==spec.value}?.second ?: spec.value,enabled=enabled){openFont(setting)}
    }
    if(state.reading!=null){
        SectionLabel(tr("中日韩书籍","CJK books"))
        SettingsGroup {choice(ReadingFontSetting.Cjk);choice(ReadingFontSetting.CjkLatin)}
        SectionLabel(tr("其他语言书籍","Other-language books"))
        SettingsGroup {choice(ReadingFontSetting.Latin);choice(ReadingFontSetting.LatinCjk)}
    }
    SectionLabel(tr("通用","General"))
    SettingsGroup {if(state.reading!=null)choice(ReadingFontSetting.Code);general()}
}

@Composable internal fun TypographyFontDownloads(state:ScreenState,model:ReaderModel){
    if(state.fontApplyAvailable||!state.fontsReady)SettingsGroup {
        if(state.fontApplyAvailable)SettingsItem(tr("应用已下载字体","Apply downloaded fonts"),enabled=!state.busy,onClick=model::applyDownloadedFonts)
        if(!state.fontsReady)SettingsItem(when {
            state.fontsDownloading->tr("默认字体下载中","Downloading reading fonts")
            state.fontsError!=null->tr("重试下载默认字体","Retry reading font download")
            else->tr("下载默认字体","Download reading fonts")
        },enabled=!state.fontsDownloading,onClick=model::downloadFonts)
    }
}

@Composable internal fun ReadingTypographyPanel(state:ScreenState,model:ReaderModel,open:(String)->Unit){
    var size by remember(state.fontSize){mutableFloatStateOf(readingFontSize(state.fontSize))}
    Column(Modifier.fillMaxWidth().padding(horizontal=20.dp,vertical=16.dp),verticalArrangement=Arrangement.spacedBy(16.dp)){
        ReadingFontSizeSlider(size,!state.busy,{size=it}){value->
            size=value
            val current=model.state.value
            if(size!=current.fontSize)model.configure(size,current.unified,current.dark)
        }
        Row(Modifier.fillMaxWidth(),horizontalArrangement=Arrangement.spacedBy(10.dp)){
            TypographyEntry(tr("字体样式","Font styles"),!state.busy,Modifier.weight(1f)){open("font-style")}
            TypographyEntry(tr("布局样式","Layout style"),!state.busy,Modifier.weight(1f)){open("layout-settings")}
            TypographyEntry(modeTitle(state.pageTurnMode),!state.busy,Modifier.weight(1f)){open("reading-mode")}
        }
    }
}

@Composable private fun TypographyEntry(label:String,enabled:Boolean,modifier:Modifier,onClick:()->Unit){
    Box(modifier.height(48.dp).clickable(enabled=enabled,role=Role.Button,interactionSource=remember {androidx.compose.foundation.interaction.MutableInteractionSource()},indication=null,onClick=onClick),contentAlignment=Alignment.Center){
        Surface(Modifier.fillMaxWidth().height(36.dp),shape=CircleShape,color=if(MaterialTheme.colorScheme.background.luminance()<.5f)MaterialTheme.colorScheme.surfaceContainerHigh else Color(0xfff7f8f8)){
            Row(Modifier.fillMaxSize().padding(horizontal=8.dp),verticalAlignment=Alignment.CenterVertically,horizontalArrangement=Arrangement.Center){
                // The lock only prevents duplicate actions during reflow. Don't flash the label.
                Text(label,Modifier.weight(1f,fill=false),fontSize=14.sp,lineHeight=20.sp,maxLines=1,overflow=TextOverflow.Ellipsis,color=MaterialTheme.colorScheme.onSurface)
                Spacer(Modifier.width(2.dp))
                AppIcon("next",size=12.dp,tint=defaultIconColor())
            }
        }
    }
}

@Composable internal fun ReadingFontSizeSlider(value:Float,enabled:Boolean,onChange:(Float)->Unit,onCommit:(Float)->Unit){
    val sizeLabel=tr("字号","Font size")
    val decrease=tr("减小字号","Decrease font size")
    val increase=tr("增大字号","Increase font size")
    val sizes=readingSizeStops
    val index=remember(value){readingFontSizeIndex(value)}
    val defaultIndex=remember { readingFontSizeIndex(DefaultReadingFontSize).toFloat() }
    fun sizeAt(position:Float)=sizes[position.roundToInt().coerceIn(sizes.indices)]
    ReadingCapsuleSlider(index.toFloat(),enabled,sizeLabel,0f..sizes.lastIndex.toFloat(),
        steps=sizes.size-2,marker=defaultIndex,thumbText=sizes[index].toInt().toString(),
        onChange={onChange(sizeAt(it))},onCommit={onCommit(sizeAt(it))},leading={
            Box(Modifier.fillMaxSize().semantics {contentDescription=decrease}.clickable(enabled=enabled&&index>0,role=Role.Button,onClickLabel=decrease){onCommit(sizes[index-1])},contentAlignment=Alignment.Center){Text("A",fontSize=12.sp,color=defaultIconColor())}
        },trailing={
            Box(Modifier.fillMaxSize().semantics {contentDescription=increase}.clickable(enabled=enabled&&index<sizes.lastIndex,role=Role.Button,onClickLabel=increase){onCommit(sizes[index+1])},contentAlignment=Alignment.Center){Text("A",fontSize=18.sp,color=defaultIconColor())}
        })
}

@Composable internal fun ReadingFontStylePanel(state:ScreenState,model:ReaderModel,back:()->Unit,onImportFont:()->Unit={}){
    LaunchedEffect(state.active?.id){model.loadFonts(force=true)}
    val isCjkBook=state.activeBookIsCjk
    val tabs=remember(isCjkBook){
        if(isCjkBook) listOf(ReadingFontSetting.Cjk,ReadingFontSetting.CjkLatin,ReadingFontSetting.Code)
        else listOf(ReadingFontSetting.Latin,ReadingFontSetting.LatinCjk,ReadingFontSetting.Code)
    }
    var activeTab by rememberSaveable(isCjkBook){mutableStateOf(tabs.first())}
    if(activeTab !in tabs) activeTab=tabs.first()
    val catalog=state.fontCatalog
    val reading=state.reading

    ReadingPanelPage(tr("字体样式","Font styles"),back,fill=false){
        Column(Modifier.fillMaxWidth().padding(horizontal=16.dp).padding(bottom=16.dp),verticalArrangement=Arrangement.spacedBy(12.dp)){
            // Top 3 tabs
            Surface(Modifier.fillMaxWidth(),shape=RoundedCornerShape(16.dp),color=MaterialTheme.colorScheme.surfaceContainerHigh){
                Row(Modifier.fillMaxWidth().padding(3.dp)){
                    tabs.forEach {tab->
                        val selected=activeTab==tab
                        val label=when(tab){
                            ReadingFontSetting.Cjk->tr("中文字体","CJK")
                            ReadingFontSetting.LatinCjk->tr("中日韩字体","CJK")
                            ReadingFontSetting.Latin,ReadingFontSetting.CjkLatin->tr("拉丁字体","Latin")
                            ReadingFontSetting.Code->tr("代码字体","Code")
                        }
                        Surface(
                            onClick={activeTab=tab},
                            modifier=Modifier.weight(1f).height(30.dp),
                            shape=RoundedCornerShape(13.dp),
                            color=if(selected)MaterialTheme.colorScheme.surface else Color.Transparent,
                        ){
                            Box(contentAlignment=Alignment.Center){
                                Text(label,fontSize=13.sp,maxLines=1,overflow=TextOverflow.Ellipsis,
                                    color=if(selected)MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant)
                            }
                        }
                    }
                }
            }

            if(catalog==null||reading==null){
                Box(Modifier.fillMaxWidth().height(160.dp),contentAlignment=Alignment.Center){
                    CircularProgressIndicator(Modifier.size(24.dp),strokeWidth=2.dp)
                }
            } else {
                val currentFamily=when(activeTab){
                    ReadingFontSetting.Cjk->reading.cjkFont
                    ReadingFontSetting.CjkLatin->reading.cjkLatinFont.ifEmpty {reading.latinFont}
                    ReadingFontSetting.Latin->reading.latinFont
                    ReadingFontSetting.LatinCjk->reading.latinCjkFont.ifEmpty {reading.cjkFont}
                    ReadingFontSetting.Code->reading.monospaceFont
                }
                val groups=when(activeTab){
                    ReadingFontSetting.Cjk,ReadingFontSetting.LatinCjk->catalog.cjkGroups
                    ReadingFontSetting.Latin,ReadingFontSetting.CjkLatin->catalog.latinGroups
                    ReadingFontSetting.Code->emptyList()
                }
                var activeGroupId by rememberSaveable(activeTab){
                    mutableStateOf(groups.firstOrNull {g->g.items.any {it.family.equals(currentFamily,true)}}?.id ?: groups.firstOrNull()?.id ?: "")
                }
                if(groups.isNotEmpty()&&groups.none {it.id==activeGroupId}) activeGroupId=groups.first().id

                if(groups.isNotEmpty()){
                    Surface(Modifier.fillMaxWidth(),shape=RoundedCornerShape(14.dp),color=MaterialTheme.colorScheme.surfaceContainerHigh){
                        Row(Modifier.fillMaxWidth().padding(3.dp)){
                            groups.forEach {group->
                                val selected=group.id==activeGroupId
                                val extra=if(group.id=="system"||group.id=="builtin") 1 else 0
                                val text="${tr(group.titleZh,group.titleEn)}(${group.items.size+extra})"
                                Surface(
                                    onClick={activeGroupId=group.id},
                                    modifier=Modifier.weight(1f).height(26.dp),
                                    shape=RoundedCornerShape(11.dp),
                                    color=if(selected)MaterialTheme.colorScheme.surface else Color.Transparent,
                                ){
                                    Box(contentAlignment=Alignment.Center){
                                        Text(text,fontSize=12.sp,maxLines=1,overflow=TextOverflow.Ellipsis,
                                            color=if(selected)MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant)
                                    }
                                }
                            }
                        }
                    }
                }

                val showImport=activeTab==ReadingFontSetting.Code||activeGroupId=="system"||activeGroupId=="builtin"
                val rawItems=if(activeTab==ReadingFontSetting.Code) catalog.monospace else groups.firstOrNull {it.id==activeGroupId}?.items.orEmpty()
                val cards=buildList<Pair<String,FontOption?>> {
                    rawItems.forEach {add(it.family to it)}
                    if(showImport) add("__import__" to null)
                }
                val isDefaultPreload={family:String->family=="LXGW WenKai GB Screen"||family=="Literata"||family=="Maple Mono"}
                val anyDownloading=state.downloadingFontFamily!=null||(state.fontsDownloading&&rawItems.any {!it.downloaded&&isDefaultPreload(it.family)})
                val busy=state.busy||state.downloadingFontFamily!=null
                val gridHeight=if(groups.isEmpty()) 276.dp else 232.dp
                val columns=if(activeTab==ReadingFontSetting.Latin||activeTab==ReadingFontSetting.CjkLatin) 2 else 3
                Column(Modifier.fillMaxWidth().height(gridHeight).verticalScroll(rememberScrollState()),verticalArrangement=Arrangement.spacedBy(8.dp)){
                    cards.chunked(columns).forEach {row->
                        Row(Modifier.fillMaxWidth(),horizontalArrangement=Arrangement.spacedBy(8.dp)){
                            row.forEach {(key,option)->
                                if(option==null){
                                    Surface(
                                        onClick=onImportFont,
                                        enabled=!busy,
                                        modifier=Modifier.weight(1f).height(44.dp),
                                        shape=RoundedCornerShape(8.dp),
                                        color=MaterialTheme.colorScheme.surface,
                                        border=BorderStroke(1.dp,MaterialTheme.colorScheme.outlineVariant),
                                    ){
                                        Row(Modifier.padding(horizontal=6.dp),verticalAlignment=Alignment.CenterVertically,horizontalArrangement=Arrangement.Center){
                                            AppIcon("add",size=16.dp,tint=MaterialTheme.colorScheme.onSurface)
                                            Spacer(Modifier.width(2.dp))
                                            Text(tr("导入字体","Import font"),fontSize=14.sp,maxLines=1,overflow=TextOverflow.Ellipsis,
                                                color=MaterialTheme.colorScheme.onSurface)
                                        }
                                    }
                                } else {
                                    val selected=!anyDownloading&&option.family.equals(currentFamily,true)
                                    val downloading=state.downloadingFontFamily==option.family||(state.fontsDownloading&&!option.downloaded&&isDefaultPreload(option.family))
                                    val isImported=option.family.startsWith("torto-import-")
                                    val label=if(downloading) tr("下载中","Downloading") else if(option.label=="系统字体") tr("系统字体","System font") else option.label
                                    Surface(
                                        onClick={
                                            model.selectFont(option.family,option.downloaded){opts->opts.withFont(activeTab,option.family)}
                                        },
                                        enabled=!busy,
                                        modifier=Modifier.weight(1f).height(44.dp),
                                        shape=RoundedCornerShape(8.dp),
                                        color=MaterialTheme.colorScheme.surface,
                                        border=BorderStroke(if(selected||downloading)1.5.dp else 1.dp,if(selected||downloading)MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.outlineVariant),
                                    ){
                                        Box(Modifier.fillMaxSize()){
                                            if(downloading){
                                                val frac=(state.downloadingFontProgress/100f).coerceIn(0.06f,1f)
                                                Box(Modifier.fillMaxHeight().fillMaxWidth(frac).background(MaterialTheme.colorScheme.primary.copy(alpha=0.18f)))
                                            }
                                            Box(Modifier.fillMaxSize().padding(horizontal=6.dp),contentAlignment=Alignment.Center){
                                                Text(label,fontSize=14.sp,maxLines=1,overflow=TextOverflow.Ellipsis,
                                                    color=if(selected||downloading)MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurface)
                                            }
                                            if(isImported&&!downloading){
                                                Box(
                                                    Modifier.align(Alignment.TopEnd)
                                                        .background(
                                                            if(selected) MaterialTheme.colorScheme.primary.copy(alpha=0.16f)
                                                            else MaterialTheme.colorScheme.onSurface.copy(alpha=0.08f),
                                                            RoundedCornerShape(topEnd=7.dp,bottomStart=5.dp),
                                                        )
                                                        .padding(horizontal=4.dp,vertical=1.dp),
                                                ){
                                                    Text(
                                                        tr("导入","Custom"),
                                                        fontSize=9.sp,
                                                        lineHeight=10.sp,
                                                        color=if(selected) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant,
                                                    )
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            repeat(columns-row.size){Spacer(Modifier.weight(1f))}
                        }
                    }
                }
            }
        }
    }
}

@Composable internal fun ReadingFontPicker(setting:ReadingFontSetting,state:ScreenState,model:ReaderModel,back:()->Unit){
    val spec=fontChoice(setting,state)
    var query by rememberSaveable(setting){mutableStateOf("")}
    val visible=remember(query,spec.options){if(query.isBlank())spec.options else spec.options.filter {it.second.contains(query,true)}}
    val list=rememberLazyListState()
    LaunchedEffect(query){list.scrollToItem(if(query.isBlank())(visible.indexOfFirst {it.first==spec.value}-2).coerceAtLeast(0)else 0)}
    val manager=LocalFocusManager.current;val keyboard=LocalSoftwareKeyboardController.current
    DisposableEffect(Unit){onDispose {manager.clearFocus();keyboard?.hide()}}
    ReadingPanelPage(spec.pageTitle,back,fill=false){
        Column(Modifier.fillMaxWidth().padding(horizontal=16.dp).padding(bottom=16.dp),verticalArrangement=Arrangement.spacedBy(12.dp)){
            TextField(query,{query=it},Modifier.fillMaxWidth(),singleLine=true,placeholder={Text(tr("搜索字体","Search fonts"))},leadingIcon={AppIcon("search")},
                shape=RoundedCornerShape(16.dp),colors=TextFieldDefaults.colors(focusedIndicatorColor=Color.Transparent,unfocusedIndicatorColor=Color.Transparent))
            LazyColumn(Modifier.fillMaxWidth().heightIn(max=400.dp),state=list,verticalArrangement=Arrangement.spacedBy(4.dp)){
                items(visible,key={it.first}){(value,label)->
                    val selected=value==spec.value
                    Row(Modifier.fillMaxWidth().selectable(selected,enabled=!state.busy,role=Role.RadioButton){state.reading?.let {model.saveReadingOptions(it.withFont(setting,value))};back()}.padding(16.dp),verticalAlignment=Alignment.CenterVertically){
                        Text(label,Modifier.weight(1f),fontSize=16.sp,color=if(selected)MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurface)
                        if(selected)AppIcon("check",size=24.dp,tint=MaterialTheme.colorScheme.primary)
                    }
                }
            }
        }
    }
}

private val ScreenState.pageTurnMode get() = when {
    focus -> PageTurnMode.FOCUS
    frame?.info?.vertical == true -> PageTurnMode.VERTICAL
    else -> PageTurnMode.HORIZONTAL
}

@Composable private fun modeTitle(mode: PageTurnMode) = when(mode) {
    PageTurnMode.FOCUS -> tr("专注模式","Focus mode")
    PageTurnMode.HORIZONTAL -> tr("左右滑动","Swipe horizontally")
    PageTurnMode.VERTICAL -> tr("上下滚动","Scroll vertically")
}

@Composable private fun LayoutHelp(title: String, message: String) {
    var show by remember { mutableStateOf(false) }
    val color = MaterialTheme.colorScheme.onSurfaceVariant
    IconButton(onClick = { show = true }, modifier = Modifier.size(36.dp).semantics { contentDescription = "$title?" }) {
        Box(Modifier.size(17.dp).border(1.4.dp, color, CircleShape), contentAlignment = Alignment.Center) {
            Text("?", color = color, fontSize = 12.sp, lineHeight = 14.sp, fontWeight = FontWeight.Medium)
        }
    }
    if (show) AlertDialog(
        onDismissRequest = { show = false },
        title = { Text(title) },
        text = { Text(message, Modifier.verticalScroll(rememberScrollState())) },
        confirmButton = { TextButton(onClick = { show = false }) { Text(tr("知道了", "OK")) } }
    )
}

@Composable internal fun ReadingLayoutPanel(state: ScreenState, model: ReaderModel, back: () -> Unit) {
    var pending by remember(state.active?.id) { mutableStateOf<ULong?>(null) }
    val book = tr("使用书籍排版", "Use book layout")
    val ai = tr("使用 AI 排版", "Use AI layout")
    val empty = tr("本书暂无可删除的 AI 排版缓存", "This book has no AI layout cache to delete.")
    val success = tr("已删除本书的 AI 排版缓存、正文译文缓存和段落可视化", "Deleted the AI layout cache, body translations and passage charts for this book.")
    ReadingPanelPage(tr("布局样式", "Layout style"), back, fill = false) {
        Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(16.dp)) {
            SettingsGroup {
                SettingsSwitch(book, !state.markdown && (!state.focusAvailable || (!state.focus && !state.unified)),
                    enabled = !state.markdown && !state.busy && !state.focus && state.focusAvailable,
                    help = { LayoutHelp(book, if (state.markdown) tr("Markdown 仅使用内置排版", "Markdown uses built-in formatting only.") else if (state.focusAvailable) tr("当翻页模式选择「专注」时，仅能使用内置排版", "Focus mode only supports built-in formatting.") else tr("固定版式仅能使用书籍排版", "Fixed-layout books always use book formatting.")) }
                ) { model.configure(state.fontSize, !it, state.dark) }
                SettingsSwitch(ai, state.autoLayout, enabled = !state.busy,
                    help = { LayoutHelp(ai, tr("生效前提：\n1. 书籍为流式版式，如流式版式的epub和重排后的PDF\n2. 关闭「使用书籍排版」\n3. 在「设置 - AI排版」中，已配置排版模型\n\n功能说明：\n1. 补充未被识别的块（如脚注、引用、代码块等）\n2. 公式图片转latex、公式符号说明、可视化", "Requirements\n1. Reflowable text such as EPUB or reflowed PDF\n2. “Use book layout” is off\n3. A model in Settings → AI layout\n\nFeatures\n1. Identify missed footnotes, quotes and code blocks.\n2. Convert formula images to LaTeX, explain symbols and generate charts.")) },
                    action = {
                        TextButton(onClick = { model.checkLayoutCache(empty) { pending = it } }, enabled = !state.busy,
                            colors = ButtonDefaults.textButtonColors(contentColor = MaterialTheme.colorScheme.error)) {
                            Text(tr("删除缓存", "Delete cache"))
                        }
                    }, change = model::setAiLayoutEnabled)
            }
        }
    }
    pending?.let { generation ->
        AlertDialog(
            onDismissRequest = { pending = null },
            text = { Text(tr("删除本书的 AI 排版缓存后，正文译文缓存和手动生成的段落可视化也会被删除。目录译文和翻译术语表会保留。", "Deleting this book’s AI layout cache also deletes body translations and manually generated passage charts. The translated table of contents and glossary are kept.")) },
            dismissButton = { TextButton(onClick = { pending = null }) { Text(tr("取消", "Cancel")) } },
            confirmButton = {
                TextButton(onClick = { pending = null; model.deleteLayoutCache(generation, success) }, enabled = !state.busy) {
                    Text(tr("删除", "Delete"), color = MaterialTheme.colorScheme.error)
                }
            }
        )
    }
}

@Composable internal fun ReadingModePanel(state:ScreenState,model:ReaderModel,back:()->Unit){
    ReadingPanelPage(tr("翻页模式","Page turning"),back,fill=false){
        Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(16.dp),verticalArrangement=Arrangement.spacedBy(12.dp)){
            for(mode in PageTurnMode.entries){
                val selected = state.pageTurnMode == mode
                ReadingChoiceCard(modeTitle(mode), selected, !state.busy && (mode != PageTurnMode.FOCUS || state.focusAvailable)) {
                    if(!selected) model.pageTurnMode(mode)
                }
            }
        }
    }
}

@Composable internal fun ReadingSelectionPanel(state:ScreenState,model:ReaderModel,back:()->Unit){
    ReadingPanelPage(tr("文字选择模式","Selection mode"),back,fill=false){
        Column(Modifier.fillMaxWidth().padding(16.dp),verticalArrangement=Arrangement.spacedBy(12.dp)){
            val current=if(state.translated)"paragraph"else state.selectionMode
            for((value,title) in listOf("free" to tr("自由","Free"),"word" to tr("单词","Word"),"sentence" to tr("句子","Sentence"),"paragraph" to tr("段落","Paragraph"))){
                if(value=="word"&&!state.wordSelectionAvailable)continue
                ReadingChoiceCard(title,current==value,!state.busy&&!state.translated){if(current!=value)model.selectionMode(value);back()}
            }
        }
    }
}

@Composable private fun ReadingChoiceCard(title:String,selected:Boolean,enabled:Boolean,onClick:()->Unit){
    val accent=MaterialTheme.colorScheme.primary
    Surface(Modifier.fillMaxWidth(),shape=RoundedCornerShape(12.dp),color=if(selected)accent.copy(alpha=.05f)else MaterialTheme.colorScheme.surfaceContainerHigh.copy(alpha=.45f),
        border=if(selected)BorderStroke(1.dp,accent.copy(alpha=.6f))else null){
        Row(Modifier.fillMaxWidth().heightIn(min=56.dp).selectable(selected,enabled=enabled,role=Role.RadioButton,onClick=onClick).padding(16.dp),verticalAlignment=Alignment.CenterVertically){
            Text(title,Modifier.weight(1f),fontSize=16.sp,color=if(selected)accent else MaterialTheme.colorScheme.onSurface)
            if(selected)AppIcon("check",size=24.dp,tint=accent)
        }
    }
}

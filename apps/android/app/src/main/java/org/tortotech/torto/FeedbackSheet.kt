package org.tortotech.torto

import android.content.Intent
import android.graphics.BitmapFactory
import android.net.Uri
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.semantics.*
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext

@OptIn(ExperimentalMaterial3Api::class)
@Composable internal fun FeedbackSheet(state:FeedbackUiState,model:FeedbackModel,brightness:Float=-1f){
    val context=LocalContext.current
    val ebookPicker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) model.setEbook(context, uri)
    }
    val picker=rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(3)){model.addImages(context,it)}
    val waiting by produceState(false,state.retryUntil){
        val remaining=state.retryUntil.toLong()-System.currentTimeMillis()
        value=remaining>0;if(remaining>0){delay(remaining);value=false}
    }
    val disabled=state.loading||state.working||state.sending||state.locked
    val title=tr("反馈问题","Report an issue")
    val descriptionLabel=tr("反馈内容","Feedback description")
    androidx.activity.compose.BackHandler(onBack=model::close)
    val inputFocus=rememberInputFocus(!state.loading&&!state.locked&&state.status!="submitted")
    val safeTop = WindowInsets.safeDrawing.asPaddingValues().calculateTopPadding()
    Column(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background).semantics {paneTitle=title}.padding(top=safeTop+20.dp).windowInsetsPadding(WindowInsets.navigationBars.union(WindowInsets.ime))){
        Box(Modifier.fillMaxWidth().height(64.dp)){
            Text(title,Modifier.align(Alignment.Center),fontSize=16.sp,textAlign=TextAlign.Center)
            ActionIcon("back",tr("返回","Back"),modifier=Modifier.align(Alignment.CenterStart).padding(start=4.dp),onClick=model::close)
        }
            Column(Modifier.weight(1f).verticalScroll(rememberScrollState()).padding(horizontal=16.dp),verticalArrangement=Arrangement.spacedBy(16.dp)){
                if(state.loading)LinearProgressIndicator(Modifier.fillMaxWidth())
                if(state.status=="submitted"){
                    Text(tr("反馈已提交，感谢你的帮助","Feedback submitted. Thank you"),Modifier.padding(top=24.dp),style=MaterialTheme.typography.titleMedium)
                    state.issueUrl?.let {url->TextButton(onClick={context.startActivity(Intent(Intent.ACTION_VIEW,Uri.parse(url)))}){Text(tr("查看反馈","View issue")+" #${state.issueNumber}")}}
                }else{
                    Row(horizontalArrangement=Arrangement.spacedBy(12.dp)){
                        FilterChip(state.kind=="bug",{model.edit(kind="bug")},label={Text(tr("缺陷","Bug"))},enabled=!disabled)
                        FilterChip(state.kind=="feature",{model.edit(kind="feature")},label={Text(tr("功能","Feature"))},enabled=!disabled)
                    }
                    OutlinedTextField(state.description,{if(it.length<=10000)model.edit(description=it)},Modifier.fillMaxWidth().heightIn(min=180.dp).focusRequester(inputFocus).semantics {contentDescription=descriptionLabel},enabled=!disabled,
                        placeholder={Text(if(state.kind=="bug")tr("发生了什么？如何重现？你期望出现什么结果？\n若涉及电子书打开问题、加载问题，请在附件添加电子书，这样问题会被更快解决。","What happened? How can we reproduce it? What did you expect?\nIf a book won’t open or load, attach it to help us resolve the issue faster.")else tr("希望增加什么功能？它能解决什么问题？","What feature would help, and what problem would it solve?"))},
                        supportingText={Text(tr("至少 10 个非空白字符","At least 10 non-whitespace characters")+" · ${state.count}/5000",color=if(state.count>5000u)MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant)})
                    Row(Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),horizontalArrangement=Arrangement.spacedBy(12.dp)){
                        state.images.forEach {image->key(image.index,image.thumbnail){
                            val bitmap by produceState<android.graphics.Bitmap?>(null,image.thumbnail){value=withContext(Dispatchers.Default){BitmapFactory.decodeByteArray(image.thumbnail,0,image.thumbnail.size)}}
                            Column(horizontalAlignment=Alignment.CenterHorizontally){
                                Box(Modifier.size(96.dp,76.dp).clickable(onClickLabel=tr("预览截图","Preview screenshot")){model.preview(image.index)}){
                                    bitmap?.let {Image(it.asImageBitmap(),tr("截图 ${image.index+1u}","Screenshot ${image.index+1u}"),Modifier.fillMaxSize(),contentScale=ContentScale.Fit)}
                                }
                                if(!state.locked)TextButton({model.removeImage(image.index)},enabled=!disabled){Text(tr("移除","Remove"))}
                            }
                        }}
                        if (!state.locked && (state.images.size < 3 || state.ebookLabel == null)) {
                            var expanded by remember { mutableStateOf(false) }
                            Box {
                                OutlinedButton(onClick = { expanded = true }, enabled = !disabled) {
                                    Text(tr("添加附件", "Add attachment"))
                                }
                                DropdownMenu(expanded = expanded, onDismissRequest = { expanded = false }) {
                                    if (state.images.size < 3) {
                                        DropdownMenuItem(text = { Text(tr("图片", "Images")) }, onClick = {
                                            expanded = false
                                            picker.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                                        })
                                    }
                                    if (state.ebookLabel == null) {
                                        DropdownMenuItem(text = { Text(tr("电子书", "Ebook")) }, onClick = {
                                            expanded = false
                                            ebookPicker.launch(arrayOf("*/*"))
                                        })
                                    }
                                }
                            }
                        }
                    }
                    state.ebookLabel?.let { label ->
                        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                            Text(label)
                            if (!state.locked) TextButton({ model.setEbook(context, null) }, enabled = !disabled) {
                                Text(tr("移除电子书", "Remove ebook"))
                            }
                        }
                    }
                    if(state.working)LinearProgressIndicator(Modifier.fillMaxWidth())
                    if(state.kind=="bug"&&state.hasSectionArchive){
                        Row(
                            Modifier.fillMaxWidth().clickable(enabled=!disabled){model.setIncludeSectionArchive(!state.includeSectionArchive)}.padding(vertical=4.dp),
                            verticalAlignment=Alignment.CenterVertically,
                            horizontalArrangement=Arrangement.spacedBy(8.dp),
                        ){
                            Checkbox(
                                checked=state.includeSectionArchive,
                                onCheckedChange={model.setIncludeSectionArchive(it)},
                                enabled=!disabled,
                            )
                            Text(
                                if(state.includesPdfPage) tr("公开附上当前 PDF 页（含批注外观）","Share this PDF page publicly, including visible annotations")
                                else tr("上传当前小节内容辅助排查","Upload current section content to help diagnose"),
                                fontSize=14.sp,
                                color=if(disabled)MaterialTheme.colorScheme.onSurfaceVariant else MaterialTheme.colorScheme.onSurface,
                            )
                        }
                    }
                }
                Spacer(Modifier.height(8.dp))
            }
            HorizontalDivider(thickness=.5.dp,color=MaterialTheme.colorScheme.outlineVariant)
            Column(Modifier.fillMaxWidth().background(MaterialTheme.colorScheme.surface).padding(16.dp),verticalArrangement=Arrangement.spacedBy(8.dp)){
                if(state.status=="pending")Text(tr("暂时无法确认提交结果，内容已保留，请稍后重试","The result is not yet confirmed. Your report is preserved; retry later"),fontSize=13.sp,color=MaterialTheme.colorScheme.onSurfaceVariant)
                state.error?.let {Text(feedbackError(it),fontSize=13.sp,color=MaterialTheme.colorScheme.error)}
                if(waiting)Text(tr("请稍后重试","Please retry later"),fontSize=13.sp,color=MaterialTheme.colorScheme.onSurfaceVariant)
                Button(onClick=if(state.status=="submitted")model::close else model::submit,
                    enabled=state.status=="submitted"||!state.loading&&!state.working&&!state.sending&&!waiting&&state.valid,modifier=Modifier.fillMaxWidth()){
                    if(state.sending){CircularProgressIndicator(Modifier.size(18.dp),strokeWidth=2.dp,color=MaterialTheme.colorScheme.onPrimary);Spacer(Modifier.width(8.dp))}
                    Text(if(state.status=="submitted")tr("完成","Done")else if(state.sending)tr("提交中","Submitting")else if(state.locked)tr("重试","Retry")else tr("提交","Submit"))
                }
            }
        }
    state.preview?.let {FullScreenImagePreview(it,model::closePreview)}
}

@Composable private fun feedbackError(code:String)=when(code){
    "ebook"->tr("请选择支持的电子书文件，大小不超过 32 MiB。","Choose a supported ebook up to 32 MiB.")
    "network"->tr("无法连接反馈服务，内容已保留，请检查网络后重试","Cannot reach the feedback service. Your report is preserved; check your connection and retry")
    "rate_limited"->tr("提交过于频繁，请稍后重试","Too many submissions. Please retry later")
    "invalid"->tr("反馈内容不符合要求，请调整后重新提交","Please correct your report before submitting again")
    "image"->tr("无法读取图片，请选择有效且不超过 20 MiB 的图片","Choose a valid image no larger than 20 MiB")
    "limit"->tr("最多添加三张截图","Attach up to three screenshots")
    "storage"->tr("无法保存或读取反馈草稿，请重试","Could not save or restore the draft. Please retry")
    "configuration"->tr("反馈服务地址配置无效","The feedback service address is invalid")
    "conflict"->tr("反馈编号冲突，内容已保留，请联系维护者","Submission ID conflict. Your report is preserved; contact the maintainer")
    "protocol"->tr("暂时无法确认提交结果，内容已保留，请稍后核对","The result could not be verified. Your report is preserved; check again later")
    else->tr("反馈服务暂时不可用，内容已保留，请稍后重试","The feedback service is unavailable. Your report is preserved; retry later")
}

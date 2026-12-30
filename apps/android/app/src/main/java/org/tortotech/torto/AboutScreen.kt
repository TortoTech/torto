package org.tortotech.torto

import android.content.Intent
import android.net.Uri
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import org.tortotech.torto.core.updateReleaseNotes

@Composable fun AboutScreen(state:ScreenState,model:ReaderModel){
    val context=LocalContext.current
    Surface(Modifier.fillMaxSize(),color=MaterialTheme.colorScheme.surfaceContainerLowest){
        LazyColumn(Modifier.fillMaxSize(),contentPadding=PaddingValues(horizontal=24.dp,vertical=32.dp),verticalArrangement=Arrangement.SpaceBetween,horizontalAlignment=Alignment.CenterHorizontally){
            item {
                Column(Modifier.fillMaxWidth(),horizontalAlignment=Alignment.CenterHorizontally){
                    Image(painterResource(R.drawable.ic_torto),tr("Torto 徽标","Torto logo"),Modifier.padding(top=8.dp).size(104.dp))
                    Spacer(Modifier.height(20.dp))
                    Text("Torto",fontSize=28.sp,fontWeight=FontWeight.SemiBold)
                    Spacer(Modifier.height(12.dp))
                    Text(state.appVersion,fontSize=14.sp,color=MaterialTheme.colorScheme.onSurfaceVariant)
                    Spacer(Modifier.height(16.dp))
                    if (BuildConfig.FDROID) {
                        Text(
                            tr("此版本由 F-Droid 管理更新。可在客户端开启自动更新。",
                                "Updates are managed by F-Droid. Enable automatic updates in your F-Droid client."),
                            fontSize = 13.sp, color = MaterialTheme.colorScheme.onSurfaceVariant,
                            textAlign = TextAlign.Center,
                        )
                    } else {
                        DirectUpdates(state, model)
                    }
                }
            }
            item {
                Column(Modifier.fillMaxWidth().padding(top=32.dp),horizontalAlignment=Alignment.CenterHorizontally){
                    Text("© ${java.time.Year.now().value} TortoTech",fontSize=12.sp,color=MaterialTheme.colorScheme.onSurfaceVariant)
                    TextButton(onClick={context.startActivity(Intent(Intent.ACTION_VIEW,Uri.parse("https://tortotech.github.io/")))}){Text(tr("官方网站","Website"),fontSize=12.sp,color=MaterialTheme.colorScheme.onSurfaceVariant)}
                }
            }
        }
    }
}

@Composable private fun ColumnScope.DirectUpdates(state: ScreenState, model: ReaderModel) {
    val context = LocalContext.current
    val cache=remember{AssistantAssetCache()}
    val language=InterfaceStrings.current.active
    val notes=remember(state.appUpdate?.notes,language){updateReleaseNotes(state.appUpdate?.notes.orEmpty(),language)}
    LaunchedEffect(state.loaded){if(state.loaded)model.checkUpdatesIfNeeded()}
    SettingsGroup {
        SettingsSwitch(
            tr("接受Beta版更新", "Receive Beta updates"),
            checked = state.acceptBetaUpdates,
            enabled = state.loaded,
            change = model::setAcceptBetaUpdates,
        )
    }
    Spacer(Modifier.height(12.dp))
    Text(when {
        state.checkingUpdate||!state.updateChecked&&state.updateError==null->tr("正在检查更新","Checking for updates")
        state.appUpdate!=null->tr("发现新版本 ","New version available: ")+state.appUpdate.version
        state.updateError!=null->tr("暂时无法检查更新","Unable to check for updates")
        else->tr("当前已是最新版本","You are up to date")
    },fontSize=13.sp,color=MaterialTheme.colorScheme.onSurfaceVariant,textAlign=TextAlign.Center)
    if(state.updateError!=null&&state.appUpdate==null)TextButton(onClick=model::checkUpdates){Text(tr("重试","Retry"))}
    state.appUpdate?.let {
        Spacer(Modifier.height(24.dp))
        Column(Modifier.fillMaxWidth(),verticalArrangement=Arrangement.spacedBy(12.dp)){
            if(notes.isNotBlank())AssistantRichText(notes,cache){url->if(url.startsWith("https://"))context.startActivity(Intent(Intent.ACTION_VIEW,Uri.parse(url)))}
            when {
                state.downloadingUpdate->{
                    LinearProgressIndicator(progress={state.updateProgress.toFloat()/100f},modifier=Modifier.fillMaxWidth())
                    Text("${state.updateProgress}%",Modifier.fillMaxWidth(),textAlign=TextAlign.Center)
                    TextButton(onClick=model::cancelUpdate,modifier=Modifier.align(Alignment.CenterHorizontally)){Text(tr("停止下载","Stop download"))}
                }
                state.downloadedUpdate!=null->Button(onClick={model.prepareInstall(context)},modifier=Modifier.align(Alignment.CenterHorizontally)){Text(tr("安装更新","Install update"))}
                else->Button(onClick=model::downloadUpdate,modifier=Modifier.align(Alignment.CenterHorizontally)){Text(tr("下载更新","Download update"))}
            }
            state.updateError?.let {Text(it,color=MaterialTheme.colorScheme.error)}
        }
    }
}

@Composable fun UpdatePromptDialog(
    state: ScreenState,
    model: ReaderModel,
    onDismiss: () -> Unit,
    onHide: () -> Unit = onDismiss,
) {
    val update = state.appUpdate ?: return
    val context = LocalContext.current
    val cache = remember { AssistantAssetCache() }
    val language = InterfaceStrings.current.active
    val notes = remember(update.notes, language) { updateReleaseNotes(update.notes, language) }
    AlertDialog(
        onDismissRequest = if (state.downloadingUpdate) onHide else onDismiss,
        title = {
            Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Text(tr("发现新版本", "Update available"))
                if (state.appVersion.isNotBlank()) {
                    Text(
                        "${state.appVersion}  →  ${update.version}",
                        fontSize = 14.sp,
                        fontWeight = FontWeight.Medium,
                        color = MaterialTheme.colorScheme.primary,
                    )
                }
            }
        },
        text = {
            Column(
                modifier = Modifier.fillMaxWidth(),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                if (notes.isNotBlank()) {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .heightIn(max = 200.dp)
                            .verticalScroll(rememberScrollState()),
                    ) {
                        CompositionLocalProvider(LocalContentColor provides MaterialTheme.colorScheme.onSurface) {
                            ProvideTextStyle(
                                MaterialTheme.typography.bodySmall.copy(
                                    fontSize = 13.sp,
                                    lineHeight = 19.sp,
                                ),
                            ) {
                                AssistantRichText(notes, cache) { url ->
                                    if (url.startsWith("https://")) {
                                        context.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url)))
                                    }
                                }
                            }
                        }
                    }
                }
                if (state.downloadingUpdate) {
                    LinearProgressIndicator(
                        progress = { state.updateProgress.toFloat() / 100f },
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Text(
                        "${state.updateProgress}%",
                        modifier = Modifier.fillMaxWidth(),
                        textAlign = TextAlign.Center,
                        fontSize = 13.sp,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
                state.updateError?.let {
                    Text(it, color = MaterialTheme.colorScheme.error, fontSize = 13.sp)
                }
            }
        },
        confirmButton = {
            when {
                state.downloadingUpdate -> TextButton(onClick = model::cancelUpdate) {
                    Text(tr("停止下载", "Stop download"))
                }
                state.downloadedUpdate != null -> TextButton(onClick = { model.prepareInstall(context) }) {
                    Text(tr("安装更新", "Install update"))
                }
                else -> TextButton(onClick = model::downloadUpdate) {
                    Text(tr("更新", "Update"))
                }
            }
        },
        dismissButton = {
            TextButton(onClick = if (state.downloadingUpdate) onHide else onDismiss) {
                Text(
                    if (state.downloadingUpdate) tr("后台下载", "Hide")
                    else tr("稍后", "Later"),
                )
            }
        },
    )
}

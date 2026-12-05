package org.tortotech.torto

import android.graphics.Bitmap
import androidx.compose.foundation.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.grid.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import org.tortotech.torto.core.*

@OptIn(ExperimentalFoundationApi::class)
@Composable fun ShelfScreen(state: ScreenState,model: ReaderModel,onActions:(BookSummary)->Unit) {
    if(!state.loaded) { Box(Modifier.fillMaxSize(),contentAlignment=Alignment.Center){CircularProgressIndicator()};return }
    var query by remember { mutableStateOf("") }
    var activeGroupId by remember { mutableStateOf<String?>(null) }
    var multiSelect by remember { mutableStateOf(false) }
    var selectedIds by remember { mutableStateOf(setOf<String>()) }
    var showCreateGroup by remember { mutableStateOf(false) }
    var renameGroup by remember { mutableStateOf<BookGroup?>(null) }
    var groupMenuTarget by remember { mutableStateOf<BookGroup?>(null) }
    var showAssignDialog by remember { mutableStateOf(false) }
    var showBatchDeleteConfirm by remember { mutableStateOf(false) }

    LaunchedEffect(state.bookGroups) {
        if (activeGroupId != null && state.bookGroups.none { it.id == activeGroupId }) activeGroupId = null
    }

    val trimmedQuery = query.trim().lowercase()
    val filteredBooks = remember(state.books, trimmedQuery, activeGroupId, state.bookGroupAssignments) {
        state.books.filter { book ->
            val matchesQuery = trimmedQuery.isEmpty() ||
                book.title.lowercase().contains(trimmedQuery) ||
                book.authors.any { it.lowercase().contains(trimmedQuery) }
            val matchesGroup = activeGroupId == null || state.bookGroupAssignments[book.id] == activeGroupId
            matchesQuery && matchesGroup
        }
    }

    Column(Modifier.fillMaxSize()) {
        if (state.books.isNotEmpty()) {
            OutlinedTextField(
                value = query,
                onValueChange = { query = it },
                modifier = Modifier.fillMaxWidth().padding(horizontal = 18.dp, vertical = 8.dp),
                placeholder = { Text(tr("搜索书名或作者…", "Search title or author…"), fontSize = 14.sp) },
                singleLine = true,
                shape = RoundedCornerShape(12.dp),
                trailingIcon = if (query.isNotEmpty()) {
                    { TextButton(onClick = { query = "" }) { Text("×", fontSize = 16.sp) } }
                } else null
            )
            Row(
                Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = 18.dp, vertical = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                FilterChip(
                    selected = activeGroupId == null,
                    onClick = { activeGroupId = null },
                    label = { Text(tr("全部 (${state.books.size})", "All (${state.books.size})"), fontSize = 12.sp) }
                )
                state.bookGroups.forEach { group ->
                    val count = state.bookGroupAssignments.values.count { it == group.id }
                    Box(Modifier.combinedClickable(onClick = { activeGroupId = group.id }, onLongClick = { groupMenuTarget = group })) {
                        FilterChip(
                            selected = activeGroupId == group.id,
                            onClick = { activeGroupId = group.id },
                            label = { Text("${group.name} ($count)", fontSize = 12.sp) }
                        )
                    }
                }
                AssistChip(onClick = { showCreateGroup = true }, label = { Text(tr("+ 分组", "+ Group"), fontSize = 12.sp) })
                FilterChip(
                    selected = multiSelect,
                    onClick = { multiSelect = !multiSelect; if (!multiSelect) selectedIds = emptySet() },
                    label = { Text(if (multiSelect) tr("完成", "Done") else tr("多选", "Select"), fontSize = 12.sp) }
                )
            }
        }

        if (state.books.isEmpty()) {
            Box(Modifier.weight(1f).fillMaxWidth().padding(24.dp), contentAlignment = Alignment.Center) {
                Text(tr("书架还是空的。\n点击 + 导入 EPUB、PDF、TXT、LIT 等电子书。","No books yet.\nTap + to import EPUB, PDF, TXT, LIT, and other e-books."),textAlign=TextAlign.Center)
            }
        } else if (filteredBooks.isEmpty()) {
            Box(Modifier.weight(1f).fillMaxWidth().padding(24.dp), contentAlignment = Alignment.Center) {
                Text(tr("没有匹配的书籍", "No matching books"), textAlign = TextAlign.Center)
            }
        } else {
            LazyVerticalGrid(
                columns = GridCells.Fixed(3),
                modifier = Modifier.weight(1f),
                contentPadding = PaddingValues(start=18.dp,end=18.dp,top=12.dp,bottom=32.dp),
                horizontalArrangement = Arrangement.spacedBy(14.dp),
                verticalArrangement = Arrangement.spacedBy(22.dp)
            ) {
                items(filteredBooks, key = { it.id }) { book ->
                    val cover by produceState<Bitmap?>(model.cachedCover(book.id),book.id,state.cloudStatus.coverRevision){value=model.cover(book.id)}
                    val isSelected = multiSelect && book.id in selectedIds
                    Column(Modifier.combinedClickable(
                        onClick = {
                            if (multiSelect) {
                                selectedIds = if (book.id in selectedIds) selectedIds - book.id else selectedIds + book.id
                            } else {
                                model.open(book)
                            }
                        },
                        onLongClick = {
                            if (!multiSelect) onActions(book)
                        }
                    )) {
                        Box(Modifier.fillMaxWidth().aspectRatio(.7f).shadow(3.dp,RoundedCornerShape(6.dp)).clip(RoundedCornerShape(6.dp)).background(MaterialTheme.colorScheme.surfaceContainerHighest),contentAlignment=Alignment.Center) {
                            cover?.let { Image(it.asImageBitmap(),null,Modifier.fillMaxSize(),contentScale=ContentScale.Crop) } ?: AppIcon("book",size=40.dp,tint=defaultIconColor())
                            if (multiSelect) {
                                Surface(
                                    modifier = Modifier.align(Alignment.TopEnd).padding(6.dp).size(22.dp),
                                    shape = RoundedCornerShape(11.dp),
                                    color = if (isSelected) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.surface.copy(alpha = 0.85f),
                                    border = if (isSelected) null else BorderStroke(1.5.dp, MaterialTheme.colorScheme.outline)
                                ) {
                                    if (isSelected) Box(contentAlignment = Alignment.Center) { Text("✓", color = MaterialTheme.colorScheme.onPrimary, fontSize = 12.sp) }
                                }
                            }
                        }
                        Spacer(Modifier.height(8.dp));Text(book.title,style=MaterialTheme.typography.titleSmall,fontSize=12.sp,maxLines=1,overflow=TextOverflow.Ellipsis)
                    }
                }
            }
        }

        if (multiSelect) {
            Surface(tonalElevation = 4.dp, modifier = Modifier.fillMaxWidth()) {
                Row(
                    Modifier.fillMaxWidth().padding(horizontal = 14.dp, vertical = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween
                ) {
                    Text(tr("已选 ${selectedIds.size} 本", "${selectedIds.size} selected"), style = MaterialTheme.typography.labelLarge)
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        val allSelected = filteredBooks.isNotEmpty() && filteredBooks.all { it.id in selectedIds }
                        TextButton(onClick = {
                            selectedIds = if (allSelected) selectedIds - filteredBooks.map { it.id }.toSet()
                            else selectedIds + filteredBooks.map { it.id }
                        }) { Text(if (allSelected) tr("取消全选", "None") else tr("全选", "All")) }
                        TextButton(enabled = selectedIds.isNotEmpty(), onClick = { showAssignDialog = true }) { Text(tr("分组", "Group")) }
                        TextButton(enabled = selectedIds.isNotEmpty(), onClick = { showBatchDeleteConfirm = true }) { Text(tr("移除", "Remove"), color = MaterialTheme.colorScheme.error) }
                    }
                }
            }
        }
    }

    if (showCreateGroup) {
        var name by remember { mutableStateOf("") }
        AlertDialog(
            onDismissRequest = { showCreateGroup = false },
            title = { Text(tr("新建分组", "New group")) },
            text = { OutlinedTextField(value = name, onValueChange = { name = it }, singleLine = true, placeholder = { Text(tr("输入分组名称", "Group name")) }) },
            confirmButton = { TextButton(onClick = { if (name.trim().isNotEmpty()) { model.createBookGroup(name.trim()); showCreateGroup = false } }) { Text(tr("确定", "Save")) } },
            dismissButton = { TextButton(onClick = { showCreateGroup = false }) { Text(tr("取消", "Cancel")) } }
        )
    }
    renameGroup?.let { group ->
        var name by remember(group.id) { mutableStateOf(group.name) }
        AlertDialog(
            onDismissRequest = { renameGroup = null },
            title = { Text(tr("重命名分组", "Rename group")) },
            text = { OutlinedTextField(value = name, onValueChange = { name = it }, singleLine = true) },
            confirmButton = { TextButton(onClick = { if (name.trim().isNotEmpty()) { model.renameBookGroup(group.id, name.trim()); renameGroup = null } }) { Text(tr("确定", "Save")) } },
            dismissButton = { TextButton(onClick = { renameGroup = null }) { Text(tr("取消", "Cancel")) } }
        )
    }
    groupMenuTarget?.let { group ->
        AlertDialog(
            onDismissRequest = { groupMenuTarget = null },
            title = { Text(group.name) },
            text = {
                Column {
                    TextButton(onClick = { renameGroup = group; groupMenuTarget = null }) { Text(tr("重命名分组", "Rename group")) }
                    TextButton(onClick = { model.deleteBookGroup(group.id); groupMenuTarget = null }) { Text(tr("删除分组", "Delete group"), color = MaterialTheme.colorScheme.error) }
                }
            },
            confirmButton = { TextButton(onClick = { groupMenuTarget = null }) { Text(tr("关闭", "Close")) } }
        )
    }
    if (showAssignDialog) {
        AlertDialog(
            onDismissRequest = { showAssignDialog = false },
            title = { Text(tr("移至分组", "Move to group")) },
            text = {
                Column {
                    state.bookGroups.forEach { group ->
                        TextButton(onClick = {
                            model.setBooksGroup(selectedIds.toList(), group.id)
                            showAssignDialog = false; multiSelect = false; selectedIds = emptySet()
                        }) { Text(group.name) }
                    }
                    TextButton(onClick = {
                        model.setBooksGroup(selectedIds.toList(), null)
                        showAssignDialog = false; multiSelect = false; selectedIds = emptySet()
                    }) { Text(tr("移出分组", "Remove from group")) }
                }
            },
            confirmButton = { TextButton(onClick = { showAssignDialog = false }) { Text(tr("取消", "Cancel")) } }
        )
    }
    if (showBatchDeleteConfirm) {
        AlertDialog(
            onDismissRequest = { showBatchDeleteConfirm = false },
            title = { Text(tr("移除 ${selectedIds.size} 本书籍", "Remove ${selectedIds.size} books")) },
            text = { Text(tr("只会移除这台设备上的本地副本，不会删除云端文件。", "This only removes local copies from this device. Cloud files are not deleted.")) },
            confirmButton = {
                TextButton(onClick = {
                    model.removeBooks(selectedIds.toList())
                    showBatchDeleteConfirm = false; multiSelect = false; selectedIds = emptySet()
                }) { Text(tr("移除", "Remove"), color = MaterialTheme.colorScheme.error) }
            },
            dismissButton = { TextButton(onClick = { showBatchDeleteConfirm = false }) { Text(tr("取消", "Cancel")) } }
        )
    }
}
@Composable fun SettingsRow(icon:String,title:String,subtitle:String?=null,onClick:()->Unit) {
    SettingsItem(title,description=subtitle,icon=icon,onClick=onClick)
}
@Composable fun SectionLabel(text:String) {Text(text,Modifier.padding(start=16.dp,top=4.dp),color=MaterialTheme.colorScheme.onSurfaceVariant,fontSize=13.sp)}
@Composable fun durationLabel(ms: ULong): String {
    val minutes = (ms / 60000uL).toLong()
    return when {
        ms > 0uL && minutes == 0L -> tr("不到 1 分钟", "<1 min")
        minutes < 60 -> tr("$minutes 分钟", "$minutes min")
        else -> tr("${minutes / 60} 小时 ${minutes % 60} 分钟", "${minutes / 60} h ${minutes % 60} min")
    }
}

@Composable fun ProfileScreen(state:ScreenState,onStatistics:()->Unit) {
    LazyColumn(contentPadding=PaddingValues(vertical=12.dp)) {
        item { Card(onClick=onStatistics,modifier=Modifier.padding(start=16.dp,end=16.dp,top=4.dp,bottom=12.dp),colors=CardDefaults.cardColors(containerColor=MaterialTheme.colorScheme.surface)) {
            Row(Modifier.fillMaxWidth().padding(20.dp),verticalAlignment=Alignment.CenterVertically){Column(Modifier.weight(1f)) {
                Text(tr("阅读统计","Reading statistics"),style=MaterialTheme.typography.titleMedium)
                Spacer(Modifier.height(12.dp));Text(state.statistics?.let { durationLabel(it.today) } ?: "—",style=MaterialTheme.typography.headlineMedium)
                Text(tr("今日阅读","Today"));Spacer(Modifier.height(8.dp))
                Text(tr("本周","This week")+" ${state.statistics?.let { durationLabel(it.week) } ?: "—"} · ${state.statistics?.days ?: 0u} "+tr("天","days"),style=MaterialTheme.typography.bodyMedium)
            };AppIcon("next",size=IconSizes.Chevron)}
        } }
    }
}
@Composable fun SettingsScreen(state:ScreenState,open:(String)->Unit) {
    LazyColumn(contentPadding=PaddingValues(start=16.dp,end=16.dp,top=8.dp,bottom=16.dp),verticalArrangement=Arrangement.spacedBy(12.dp)) {
        item { SettingsGroup {
            InterfaceSettingsRows(state,open)
            SettingsRow("type",tr("AI 排版","AI layout")){open("layout")}
            SettingsRow("gesture",tr("快捷手势","Gesture shortcuts")){open("gestures")}
        } }
        item { SettingsGroup {
            SettingsRow("ai",tr("AI 提供商","AI providers")){open("ai")}
            SettingsRow("translate",tr("翻译","Translation")){open("translation")}
            SettingsRow("chat",tr("阅读助手","Reading assistant")){open("assistant")}
        } }
        item { SettingsGroup {
            SettingsRow("cloud",tr("云同步","Cloud sync")){open("sync")}
            SettingsRow("info",tr("关于","About")){open("about")}
        } }
    }
}

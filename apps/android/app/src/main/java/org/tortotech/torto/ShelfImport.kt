package org.tortotech.torto

import android.net.Uri
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.DialogProperties
import org.tortotech.torto.core.BookGroup
import org.tortotech.torto.core.ImportDestination
import org.tortotech.torto.core.InterfaceCatalog
import org.tortotech.torto.core.ShelfFilter
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

@Composable
internal fun ShelfImportMenu(anchor: Rect?, dismiss: () -> Unit, files: () -> Unit, folder: () -> Unit) {
    ShelfAnchoredPopup(anchor, true, tr("关闭导入菜单", "Dismiss import menu"), dismiss) {
        Column(Modifier.padding(start = 18.dp, end = 18.dp, top = 16.dp)) {
            Text(tr("导入书籍", "Import books"), fontSize = 18.sp, fontWeight = FontWeight.SemiBold)
            Spacer(Modifier.height(8.dp))
            Text(tr("支持 ", "Supports ") + bookFormats.flatMap { if (it == "Markdown") listOf("md", "markdown", "mdz", "zip") else it.split('/') }.joinToString(" / ").lowercase(),
                color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodySmall)
            HorizontalDivider(Modifier.padding(top = 18.dp, bottom = 6.dp), color = MaterialTheme.colorScheme.outlineVariant)
        }
        ShelfMenuAction(tr("从本地文件导入", "Import from files"), files, "file", 22.dp)
        ShelfMenuAction(tr("从文件夹导入", "Import from folder"), folder, "folder", 22.dp)
        Spacer(Modifier.height(6.dp))
    }
}

@Composable
internal fun FolderImportDialog(
    busy: Boolean,
    groups: List<BookGroup>,
    initialGroup: BookGroup?,
    initialFilter: ShelfFilter,
    createGroup: (String, (String) -> Unit) -> Unit,
    dismiss: () -> Unit,
    submit: (Uri, List<String>, ImportDestination?) -> Unit,
) {
    var destinationId by rememberSaveable { mutableStateOf(initialGroup?.id) }
    var filter by rememberSaveable { mutableStateOf(initialFilter) }
    val destination = when (filter) {
        ShelfFilter.TO_READ -> ImportDestination.ToRead
        ShelfFilter.FINISHED -> ImportDestination.Finished
        ShelfFilter.ALL -> groups.firstOrNull { it.id == destinationId }?.let { ImportDestination.Group(it.id, it.name) }
    }
    fun select(target: ShelfFilter, groupId: String? = null) {
        filter = target
        destinationId = groupId
    }
    var naming by rememberSaveable { mutableStateOf(false) }
    val app = LocalContext.current.applicationContext
    var tree by rememberSaveable { mutableStateOf<Uri?>(null) }
    var name by rememberSaveable { mutableStateOf("") }
    var selected by rememberSaveable { mutableStateOf<List<String>?>(null) }
    LaunchedEffect(Unit) {
        if (selected == null) selected = withContext(Dispatchers.IO) {
            folderFormats(app.getSharedPreferences("shelf", 0).getStringSet("importFormats", null))
        }
    }
    val picker = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocumentTree()) { uri ->
        if (uri != null) { tree = uri; name = "" }
    }
    LaunchedEffect(tree) {
        val uri = tree ?: return@LaunchedEffect
        name = withContext(Dispatchers.IO) {
            val id = DocumentsContract.getTreeDocumentId(uri)
            runCatching {
                val doc = DocumentsContract.buildDocumentUriUsingTree(uri, id)
                app.contentResolver.query(doc, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
                    ?.use { if (it.moveToFirst()) it.getString(0) else null }
            }.getOrNull() ?: id.substringAfterLast('/').substringAfterLast(':').ifBlank { id }
        }
    }
    val formats = selected.orEmpty()
    val palette = MaterialTheme.colorScheme
    AlertDialog(
        onDismissRequest = dismiss,
        modifier = Modifier.padding(horizontal = 18.dp).widthIn(max = 420.dp).fillMaxWidth(),
        properties = DialogProperties(usePlatformDefaultWidth = false),
        title = { Text(tr("从文件夹导入", "Import from folder")) },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState())) {
                Text(tr("文件夹", "Folder"), color = palette.onSurfaceVariant, fontSize = 14.sp)
                Spacer(Modifier.height(6.dp))
                Surface(Modifier.fillMaxWidth(), shape = RoundedCornerShape(10.dp), color = palette.surface) {
                    Row(Modifier.clickable { picker.launch(tree) }.heightIn(min = 48.dp).padding(horizontal = 12.dp),
                        verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        AppIcon("folder", size = 20.dp)
                        Text(name.ifEmpty { tr("选择一个文件夹", "Choose a folder") },
                            color = if (name.isEmpty()) palette.onSurfaceVariant else palette.onSurface,
                            fontSize = 15.sp, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                }
                Spacer(Modifier.height(16.dp))
                Text(tr("文件格式", "File formats"), color = palette.onSurfaceVariant, fontSize = 14.sp)
                BoxWithConstraints(Modifier.fillMaxWidth()) {
                    val columns = if (maxWidth >= 280.dp * LocalDensity.current.fontScale) 2 else 1
                    Column {
                        for (row in bookFormats.chunked(columns)) Row {
                            row.forEach { group ->
                                val checked = group in formats
                                Row(Modifier.weight(1f).heightIn(min = 46.dp).toggleable(checked,
                                    enabled = selected != null, role = Role.Checkbox,
                                    onValueChange = { selected = if (it) formats + group else formats - group }),
                                    verticalAlignment = Alignment.CenterVertically) {
                                    Checkbox(checked, onCheckedChange = null)
                                    Spacer(Modifier.width(6.dp))
                                    Text(group, fontSize = 14.sp, color = palette.onSurface)
                                }
                            }
                        }
                    }
                }
                ImportGroupSelector(groups, destination, !busy, ::select) { naming = true }
                Spacer(Modifier.height(8.dp))
                Text(tr("将扫描所选文件夹及其所有子文件夹，导入所有符合所选格式的书籍。",
                    "Books in the selected formats will be imported from this folder and all its subfolders."),
                    color = palette.onSurfaceVariant, style = MaterialTheme.typography.bodySmall)
            }
        },
        confirmButton = {
            ShelfTextButton(
                enabled = !busy && tree != null && formats.isNotEmpty(),
                onClick = { tree?.let { submit(it, formats, destination) } },
            ) { Text(tr("导入", "Import")) }
        },
        dismissButton = { ShelfTextButton(onClick = dismiss) { Text(tr("取消", "Cancel")) } },
    )
    if (naming) ShelfGroupNameDialog(null, busy, { naming = false }) { name ->
        naming = false
        createGroup(name) { id -> select(ShelfFilter.ALL, id) }
    }
}

internal fun ImportDestination.label(catalog: InterfaceCatalog) = when (this) {
    ImportDestination.ToRead -> catalog.localized("待读", "To Read")
    ImportDestination.Finished -> catalog.localized("已读完", "Finished")
    is ImportDestination.Group -> name
}

@Composable
private fun ImportGroupSelector(
    groups: List<BookGroup>, selected: ImportDestination?, enabled: Boolean,
    select: (ShelfFilter, String?) -> Unit, create: () -> Unit,
) {
    val colors = MaterialTheme.colorScheme
    val none = tr("不分组", "No group")
    var expanded by remember { mutableStateOf(false) }
    Row(Modifier.fillMaxWidth().heightIn(min = 52.dp), verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        Text(tr("导入分组", "Import into group"), Modifier.weight(1f), color = colors.onSurfaceVariant, fontSize = 14.sp)
        Box(Modifier.widthIn(max = 156.dp)) {
            Surface(onClick = { expanded = true }, enabled = enabled, shape = RoundedCornerShape(10.dp),
                color = colors.surface, border = androidx.compose.foundation.BorderStroke(1.dp, colors.outlineVariant)) {
                Row(Modifier.heightIn(min = 42.dp).padding(horizontal = 12.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text(selected?.label(InterfaceStrings.current) ?: none, Modifier.weight(1f, fill = false), fontSize = 14.sp,
                        maxLines = 1, overflow = TextOverflow.Ellipsis)
                    AppIcon("expand", size = 16.dp, tint = colors.onSurfaceVariant)
                }
            }
            DropdownMenu(expanded, { expanded = false }, Modifier.widthIn(min = 180.dp, max = 280.dp).heightIn(max = 320.dp),
                shape = RoundedCornerShape(14.dp), containerColor = colors.surface) {
                ImportGroupOption(none, selected == null) { expanded = false; select(ShelfFilter.ALL, null) }
                ImportGroupOption(tr("待读", "To Read"), selected == ImportDestination.ToRead) {
                    expanded = false; select(ShelfFilter.TO_READ, null)
                }
                ImportGroupOption(tr("已读完", "Finished"), selected == ImportDestination.Finished) {
                    expanded = false; select(ShelfFilter.FINISHED, null)
                }
                if (groups.isNotEmpty()) HorizontalDivider(color = colors.outlineVariant)
                for (group in groups) {
                    ImportGroupOption(group.name, selected is ImportDestination.Group && selected.id == group.id) {
                        expanded = false; select(ShelfFilter.ALL, group.id)
                    }
                }
                HorizontalDivider(color = colors.outlineVariant)
                ShelfMenuAction(tr("新建分组", "New group"), { expanded = false; create() }, "add")
            }
        }
    }
}

@Composable
private fun ImportGroupOption(label: String, selected: Boolean, click: () -> Unit) {
    DropdownMenuItem(
        text = { Text(label, maxLines = 1, overflow = TextOverflow.Ellipsis) },
        trailingIcon = { if (selected) AppIcon("check", tint = MaterialTheme.colorScheme.primary, size = 18.dp) },
        onClick = click,
    )
}

@Composable
internal fun FolderProgressDialog(progress: FolderProgress, cancel: () -> Unit) {
    AlertDialog(onDismissRequest = {}, title = { Text(tr("正在导入书籍", "Importing books")) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                when {
                    progress.saving -> Text(tr("正在保存…", "Saving…"))
                    progress.stopping -> Text(tr("正在取消…", "Cancelling…"))
                    progress.total == 0 -> Text(tr("正在扫描文件夹…", "Scanning folder…"))
                    else -> {
                        LinearProgressIndicator(progress = { progress.done.toFloat() / progress.total }, modifier = Modifier.fillMaxWidth())
                        Text("${progress.done} / ${progress.total}")
                        Text(progress.current, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    }
                }
            }
        }, confirmButton = { ShelfTextButton(enabled = !progress.stopping && !progress.saving, onClick = cancel) { Text(tr("取消", "Cancel")) } })
}

@Composable
internal fun ImportProblemDialog(problem: ImportProblem, dismiss: () -> Unit, report: (String) -> Unit) {
    val prefix = if (problem.folder) tr("从文件夹导入书籍时出错。", "Error importing books from a folder.")
        else tr("导入本地书籍时出错。", "Error importing local books.")
    AlertDialog(
        onDismissRequest = dismiss,
        modifier = Modifier.padding(horizontal = 18.dp).widthIn(max = 420.dp).fillMaxWidth(),
        properties = DialogProperties(usePlatformDefaultWidth = false),
        containerColor = MaterialTheme.colorScheme.surface,
        textContentColor = MaterialTheme.colorScheme.onSurface,
        title = { Text(tr("导入结果", "Import results"), style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                Text(problem.summary)
                LazyColumn(Modifier.fillMaxWidth().weight(1f, fill = false).heightIn(max = 280.dp),
                    verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    items(problem.failures.size) { index ->
                        val item = problem.failures[index]
                        Column {
                            Text(item.name.ifEmpty { tr("所选文件夹", "Selected folder") }, fontWeight = FontWeight.Medium)
                            val fallback = if (item.stage == "import" || item.stage == "batch") tr("导入失败", "Import failed")
                                else tr("无法读取", "Unable to read")
                            val reason = when (item.category) {
                                "invalid_epub" -> tr("无法解压 EPUB 文件，请检查文件是否完整。", "Could not unpack the EPUB. Check that the file is complete.")
                                "parser_panic" -> tr("解析书籍时发生异常，已跳过这本书。", "Unexpected parser error. This book was skipped.")
                                else -> item.reason.ifBlank { fallback }
                            }
                            Text(reason, style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                    }
                }
            }
        },
        confirmButton = { ShelfTextButton(onClick = { report(problem.draft(prefix)) }) { Text(tr("上报错误日志", "Report error log")) } },
        dismissButton = { ShelfTextButton(onClick = dismiss) { Text(tr("关闭", "Close")) } },
    )
}

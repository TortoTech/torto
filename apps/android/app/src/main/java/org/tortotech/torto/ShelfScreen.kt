package org.tortotech.torto

import android.graphics.Bitmap
import androidx.activity.compose.BackHandler
import androidx.annotation.DrawableRes
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.PressInteraction
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.lazy.grid.rememberLazyGridState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.draw.dropShadow
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.isSpecified
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.RectangleShape
import androidx.compose.ui.graphics.Shadow
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.graphics.shadow.Shadow as DropShadow
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.DpOffset
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import androidx.core.view.WindowCompat
import kotlinx.coroutines.flow.collectLatest
import org.tortotech.torto.core.*

internal enum class ShelfMode { Browse, Select, Search }

private enum class ShelfDialog { Assign, Remove }

private enum class ShelfGrouping { Flat, Collapsed, Directory }

private const val shelfCoverAspect = .696f
private val shelfGroupActionInset = 24.dp

private sealed interface ShelfGridEntry {
    data class Book(val book: BookSummary) : ShelfGridEntry
    data class Group(val group: BookGroup, val books: List<BookSummary>) : ShelfGridEntry
}

private fun shelfGridEntries(
    books: List<BookSummary>,
    groups: List<BookGroup>,
    assignments: Map<String, String>,
    grouping: ShelfGrouping,
): List<ShelfGridEntry> {
    if (grouping == ShelfGrouping.Flat) return books.map(ShelfGridEntry::Book)
    val booksByGroup = books.groupBy { assignments[it.id] }
    if (grouping == ShelfGrouping.Directory) {
        return groups.map { ShelfGridEntry.Group(it, booksByGroup[it.id].orEmpty()) }
    }
    val groupsById = groups.associateBy { it.id }
    val emittedGroups = mutableSetOf<String>()
    return buildList {
        for (book in books) {
            val group = assignments[book.id]?.let(groupsById::get)
            if (group == null) {
                add(ShelfGridEntry.Book(book))
            } else if (emittedGroups.add(group.id)) {
                add(ShelfGridEntry.Group(group, booksByGroup.getValue(group.id)))
            }
        }
    }
}

@Composable
internal fun ShelfScreen(
    state: ScreenState,
    model: ReaderModel,
    mode: ShelfMode,
    onMode: (ShelfMode) -> Unit,
    selectedIds: Set<String>,
    onSelection: (Set<String>) -> Unit,
    onImport: () -> Unit,
    onPreferences: (ShelfPreferences) -> Unit = model::setShelfPreferences,
    acceptBack: Boolean = true,
    onDialogVisibleChange: (Boolean) -> Unit = {},
) {
    val preferences = state.shelfPreferences
    val (filter, groupId) = preferences
    var query by rememberSaveable { mutableStateOf("") }
    var groupDirectory by rememberSaveable { mutableStateOf(false) }
    var dialog by remember { mutableStateOf<ShelfDialog?>(null) }
    var editGroup by remember { mutableStateOf<BookGroup?>(null) }
    var deleteGroup by remember { mutableStateOf<BookGroup?>(null) }
    var createGroup by remember { mutableStateOf(false) }
    var importMenu by rememberSaveable { mutableStateOf(false) }
    var folderDialog by rememberSaveable { mutableStateOf(false) }
    var importAnchor by remember { mutableStateOf<Rect?>(null) }
    val hasLocalDialog = importMenu || folderDialog || state.folderProgress != null || dialog != null || editGroup != null || deleteGroup != null || createGroup
    LaunchedEffect(hasLocalDialog) { onDialogVisibleChange(hasLocalDialog) }
    DisposableEffect(Unit) { onDispose { onDialogVisibleChange(false) } }
    val rootGrid = rememberLazyGridState()
    val groupGrid = key(groupId) { rememberLazyGridState() }
    val directoryGrid = rememberLazyGridState()
    val searching = mode == ShelfMode.Search && groupId == null
    val showGroups = groupDirectory && groupId == null
    val grid = when {
        groupId != null -> groupGrid
        showGroups -> directoryGrid
        else -> rootGrid
    }
    val selecting = mode == ShelfMode.Select
    val currentMode by rememberUpdatedState(mode)
    val currentSelection by rememberUpdatedState(selectedIds)
    fun startSelection(ids: Set<String>) {
        onSelection(ids)
        onMode(ShelfMode.Select)
    }

    fun endSelection() {
        onSelection(emptySet())
        onMode(ShelfMode.Browse)
    }

    BackHandler(acceptBack && (mode != ShelfMode.Browse || groupId != null || showGroups)) {
        when {
            mode != ShelfMode.Browse -> {
                query = ""
                endSelection()
            }
            groupId != null -> onPreferences(preferences.copy(groupId = null))
            else -> {
                groupDirectory = false
                onPreferences(preferences.copy(filter = ShelfFilter.ALL))
            }
        }
    }
    LaunchedEffect(state.loaded, state.bookGroups, groupId) {
        if (state.loaded && groupId != null && state.bookGroups.none { it.id == groupId }) {
            onPreferences(preferences.copy(groupId = null))
            if (selecting) endSelection()
        }
    }

    if (!state.loaded) {
        Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) { CircularProgressIndicator() }
        return
    }

    val snapshot = remember(state.bookGroupAssignments, state.toReadIds, state.finishedIds) {
        BookGroupsSnapshot(emptyList(), state.bookGroupAssignments, state.toReadIds.toList(), state.finishedIds.toList())
    }
    val selectedGroup = state.bookGroups.firstOrNull { it.id == groupId }
    val inGroup = selectedGroup != null
    val bookFilter = if (showGroups || inGroup) ShelfFilter.ALL else filter
    val results = if (searching) null else rememberShelfResults(state.books, snapshot, bookFilter, selectedGroup?.id, "")
    val visibleIds = remember(results, showGroups, state.bookGroups, state.bookGroupAssignments) {
        val groupIds = if (showGroups) state.bookGroups.mapTo(mutableSetOf()) { it.id } else emptySet()
        results.orEmpty().mapNotNullTo(mutableSetOf()) { book ->
            book.id.takeIf { !showGroups || state.bookGroupAssignments[it] in groupIds }
        }
    }
    val selection = selectedIds.intersect(visibleIds)
    val allSelected = visibleIds.isNotEmpty() && selection.size == visibleIds.size
    val actionsEnabled = selection.isNotEmpty() && !state.busy
    val newToRead = selection - state.toReadIds
    val unfinished = selection - state.finishedIds
    fun finishBatch() {
        if (currentMode == ShelfMode.Select && currentSelection == selectedIds) endSelection()
    }
    LaunchedEffect(results, selectedIds, selecting) {
        if (selecting && results != null && selection != selectedIds) onSelection(selection)
    }

    Column(
        Modifier.fillMaxSize().then(if (inGroup) Modifier.background(MaterialTheme.colorScheme.surface) else Modifier),
    ) {
        if (selectedGroup == null) {
            ShelfSearchHeader(
                searching = searching, query = query, onQuery = { query = it }, enabled = !selecting,
                onSearch = {
                    query = ""
                    onMode(ShelfMode.Search)
                },
                onBack = {
                    query = ""
                    onMode(ShelfMode.Browse)
                },
            )
            if (searching) {
                ShelfSearchResults(state, model, snapshot, query, Modifier.weight(1f))
                return@Column
            }
        } else {
            ShelfGroupHeader(selectedGroup.name) {
                if (selecting) endSelection() else onPreferences(preferences.copy(groupId = null))
            }
        }
        val headerInset = when {
            inGroup -> shelfGroupActionInset
            selecting -> 4.dp
            else -> 18.dp
        }
        Row(
            Modifier.fillMaxWidth()
                .padding(horizontal = headerInset)
                .heightIn(min = if (inGroup) 56.dp else 48.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            when {
                selecting -> ShelfSelectionHeader(
                    count = selection.size, allSelected = allSelected,
                    selectAllEnabled = visibleIds.isNotEmpty() && !state.busy,
                    alignLabelsToEdges = inGroup,
                    onSelectAll = { onSelection(if (allSelected) emptySet() else visibleIds) },
                    onCancel = ::endSelection,
                )
                selectedGroup != null -> {
                    ShelfGroupEditMenu(
                        enabled = !state.busy,
                        onRename = { editGroup = selectedGroup },
                        onDelete = { deleteGroup = selectedGroup },
                    )
                    Spacer(Modifier.weight(1f))
                }
                else -> {
                    androidx.compose.foundation.text.BasicText(
                        tr("书架", "Library"), Modifier.weight(1f).padding(end = 6.dp),
                        style = MaterialTheme.typography.titleLarge.copy(
                            color = defaultIconColor(), fontWeight = FontWeight.Bold,
                        ),
                        autoSize = androidx.compose.foundation.text.TextAutoSize.StepBased(
                            minFontSize = 15.sp, maxFontSize = 20.sp, stepSize = 1.sp,
                        ),
                        maxLines = 1, overflow = TextOverflow.Ellipsis,
                    )
                }
            }
            if (!selecting) {
                Row(horizontalArrangement = Arrangement.spacedBy(16.dp)) {
                    Box(Modifier.onGloballyPositioned { coordinates ->
                        val start = coordinates.localToScreen(Offset.Zero)
                        if (start.isSpecified) importAnchor = Rect(start.x, start.y,
                            start.x + coordinates.size.width, start.y + coordinates.size.height)
                    }) {
                        ShelfHeaderAction("add-circle", tr("导入", "Import"), !state.busy) { importMenu = true }
                    }
                    ShelfHeaderAction("check-circle", tr("选择", "Select"), visibleIds.isNotEmpty() && !state.busy) {
                        onMode(ShelfMode.Select)
                    }
                }
            }
        }
        if (!inGroup) {
            Row(
                Modifier.fillMaxWidth().padding(horizontal = 12.dp)
                    .horizontalScroll(rememberScrollState()).selectableGroup(),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                ShelfFilter.entries.forEach { choice ->
                    ShelfCategory(shelfFilterLabel(choice), !showGroups && choice == filter) {
                        if (choice != filter || showGroups) {
                            if (selecting) endSelection()
                            groupDirectory = false
                            onPreferences(preferences.copy(filter = choice))
                        }
                    }
                }
                ShelfCategory(tr("分组", "Groups"), showGroups) {
                    if (!showGroups) {
                        if (selecting) endSelection()
                        groupDirectory = true
                        onPreferences(preferences.copy(filter = ShelfFilter.ALL, groupId = null))
                    }
                }
            }
        }

        val columns = GridCells.Adaptive(if (LocalDensity.current.fontScale >= 1.3f) 138.dp else 92.dp)
        val gridGutter = 20.dp
        Box(Modifier.weight(1f).fillMaxWidth()) {
            // Keep the grid mounted during a reorder so its keyed scroll anchor survives.
            var lastResults by remember(selectedGroup?.id, bookFilter) { mutableStateOf(emptyList<BookSummary>()) }
            LaunchedEffect(results) { if (results != null) lastResults = results }
            val shown = results ?: lastResults
            val grouping = when {
                showGroups -> ShelfGrouping.Directory
                filter == ShelfFilter.ALL && selectedGroup == null -> ShelfGrouping.Collapsed
                else -> ShelfGrouping.Flat
            }
            val entries = remember(shown, state.bookGroups, state.bookGroupAssignments, grouping) {
                shelfGridEntries(shown, state.bookGroups, state.bookGroupAssignments, grouping)
            }
            LazyVerticalGrid(
                columns = columns,
                modifier = Modifier.fillMaxSize(),
                state = grid,
                contentPadding = PaddingValues(
                    start = gridGutter, end = gridGutter, top = if (inGroup) 4.dp else 8.dp, bottom = 24.dp,
                ),
                horizontalArrangement = Arrangement.spacedBy(gridGutter),
                verticalArrangement = Arrangement.spacedBy(if (inGroup) 22.dp else 40.dp),
            ) {
                if (showGroups && !selecting) {
                    item(key = "add-group") {
                        ShelfAddGroupCard(enabled = !state.busy) { createGroup = true }
                    }
                }
                items(entries, key = { entry ->
                    when (entry) {
                        is ShelfGridEntry.Book -> "book:" + entry.book.id
                        is ShelfGridEntry.Group -> "group:" + entry.group.id
                    }
                }) { entry ->
                    val enabled = results != null && !state.busy
                    when (entry) {
                        is ShelfGridEntry.Book -> {
                            val book = entry.book
                            val marked = selecting && book.id in selectedIds
                            ShelfBookCard(
                                book, model, state, selecting, marked, enabled,
                                onClick = {
                                    if (selecting) onSelection(if (marked) selection - book.id else selection + book.id)
                                    else model.open(book)
                                },
                                onLongClick = { startSelection(setOf(book.id)) },
                            )
                        }
                        is ShelfGridEntry.Group -> {
                            val memberIds = remember(entry.books) { entry.books.mapTo(mutableSetOf()) { it.id } }
                            val marked = memberIds.isNotEmpty() && memberIds.all { it in selection }
                            ShelfGroupCard(
                                entry, model, state.cloudStatus.coverRevision,
                                enabled && (!selecting || memberIds.isNotEmpty()),
                                selecting, marked, !marked && memberIds.any { it in selection },
                                onLongClick = if (!selecting && memberIds.isNotEmpty()) {
                                    { startSelection(memberIds) }
                                } else null,
                            ) {
                                if (selecting) onSelection(if (marked) selection - memberIds else selection + memberIds)
                                else onPreferences(preferences.copy(groupId = entry.group.id))
                            }
                        }
                    }
                }
            }
            if (results == null) {
                LinearProgressIndicator(Modifier.fillMaxWidth().align(Alignment.TopCenter))
            } else if (entries.isEmpty() && !showGroups) {
                Column(Modifier.align(Alignment.Center).padding(24.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                    if (inGroup) {
                        Text(tr("分组中还没有书籍", "This group is empty"))
                    } else if (state.books.isEmpty()) {
                        Text(tr("书架还是空的", "Your library is empty"))
                        ShelfTextButton(enabled = !state.busy, onClick = { importMenu = true }) {
                            Text(tr("导入书籍", "Import books"))
                        }
                    } else {
                        Text(tr("当前筛选下没有书籍", "No books match these filters"))
                    }
                }
            }
        }

        if (selecting) {
            ShelfSelectionBar {
                Row(
                    Modifier.fillMaxWidth().padding(horizontal = 12.dp),
                    verticalAlignment = Alignment.Top,
                ) {
                    ShelfAction(
                        R.drawable.ic_shelf_action_folder_move, tr("分组到...", "Move to group"),
                        actionsEnabled, Modifier.weight(1f),
                    ) { dialog = ShelfDialog.Assign }
                    ShelfAction(
                        R.drawable.ic_shelf_action_delete, tr("移出书架", "Remove from shelf"),
                        actionsEnabled, Modifier.weight(1f), color = MaterialTheme.colorScheme.error,
                    ) { dialog = ShelfDialog.Remove }
                    ShelfAction(
                        R.drawable.ic_shelf_action_to_read, tr("添加到待读", "Add to To Read"),
                        actionsEnabled && newToRead.isNotEmpty(), Modifier.weight(1f),
                    ) { model.setShelfToRead(newToRead.toList(), true, ::finishBatch) }
                    ShelfAction(
                        R.drawable.ic_shelf_action_check_circle, tr("标记为读完", "Mark as finished"),
                        actionsEnabled && unfinished.isNotEmpty(), Modifier.weight(1f),
                    ) { model.setShelfFinished(unfinished.toList(), true, ::finishBatch) }
                }
            }
        }
    }

    if (searching) return

    if (importMenu) ShelfImportMenu(importAnchor, { importMenu = false },
        { importMenu = false; onImport() }, { importMenu = false; folderDialog = true })
    if (folderDialog) FolderImportDialog(
        state.busy, state.bookGroups, selectedGroup, bookFilter, model::createImportGroup, { folderDialog = false },
    ) { tree, formats, destination ->
        folderDialog = false
        model.importFolder(tree, formats, destination)
    }
    when (dialog) {
        ShelfDialog.Assign -> if (!createGroup) ShelfGroupAssignment(
            state, sourceGroupId = selectedGroup?.id, onDismiss = { dialog = null },
            onChoose = { id ->
                dialog = null
                if (actionsEnabled && (id != null || inGroup)) {
                    model.setBooksGroup(selection.toList(), id, ::finishBatch)
                }
            },
            onCreate = { createGroup = true },
        )
        ShelfDialog.Remove -> AlertDialog(
            onDismissRequest = { dialog = null },
            title = { Text(tr("将 %d 本书移出书架？", "Remove %d books from the shelf?").format(selection.size)) },
            text = {
                Text(tr(
                    "将移除本机副本。云端和其他设备上的副本会保留。",
                    "This removes the local copies. Copies in the cloud and on other devices will be kept.",
                ))
            },
            confirmButton = {
                ShelfTextButton(enabled = actionsEnabled, color = MaterialTheme.colorScheme.error, onClick = {
                    dialog = null
                    model.removeBooks(selection.toList()) { removed ->
                        val remaining = selection - removed
                        if (currentMode == ShelfMode.Select && currentSelection == selectedIds) {
                            if (remaining.isEmpty()) endSelection() else onSelection(remaining)
                        }
                    }
                }) { Text(tr("移除", "Remove")) }
            },
            dismissButton = { ShelfTextButton(onClick = { dialog = null }) { Text(tr("取消", "Cancel")) } },
        )
        null -> Unit
    }

    if (createGroup || editGroup != null) {
        val group = editGroup
        fun close() { createGroup = false; editGroup = null }
        ShelfGroupNameDialog(group, state.busy, ::close) { name ->
            if (group == null) model.createBookGroup(name) else model.renameBookGroup(group.id, name)
            close()
        }
    }
    deleteGroup?.let { group ->
        AlertDialog(
            onDismissRequest = { deleteGroup = null },
            title = { Text(tr("删除分组「%s」？", "Delete group “%s”?").format(group.name)) },
            text = { Text(tr("书籍会留在书架中。", "Books in this group will stay in your library.")) },
            confirmButton = {
                ShelfTextButton(
                    enabled = !state.busy, color = MaterialTheme.colorScheme.error,
                    onClick = { model.deleteBookGroup(group.id); deleteGroup = null },
                ) { Text(tr("删除分组", "Delete group")) }
            },
            dismissButton = { ShelfTextButton(onClick = { deleteGroup = null }) { Text(tr("取消", "Cancel")) } },
        )
    }
}

@Composable
internal fun ShelfGroupNameDialog(group: BookGroup?, busy: Boolean, dismiss: () -> Unit, save: (String) -> Unit) {
    var name by rememberSaveable(group?.id) { mutableStateOf(group?.name.orEmpty()) }
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text(if (group == null) tr("新建分组", "New group") else tr("修改名称", "Rename group")) },
        text = { OutlinedTextField(name, { name = it }, label = { Text(tr("分组名称", "Group name")) }, singleLine = true) },
        confirmButton = {
            ShelfTextButton(enabled = name.isNotBlank() && !busy, onClick = { save(name.trim()) }) {
                Text(tr("保存", "Save"))
            }
        },
        dismissButton = { ShelfTextButton(onClick = dismiss) { Text(tr("取消", "Cancel")) } },
    )
}

@Composable
private fun rememberShelfResults(
    books: List<BookSummary>,
    snapshot: BookGroupsSnapshot,
    filter: ShelfFilter,
    groupId: String?,
    query: String,
): List<BookSummary>? {
    val unfiltered = filter == ShelfFilter.ALL && groupId == null && query.isBlank()
    var results by remember(books, snapshot, filter, groupId, query) {
        mutableStateOf<List<BookSummary>?>(if (unfiltered) books else null)
    }
    LaunchedEffect(books, snapshot, filter, groupId, query) {
        if (!unfiltered) results = shelfResults(books, snapshot, ShelfOrder.RECENT, filter, groupId, query)
    }
    return results
}

@Composable
private fun ShelfGroupHeader(name: String, onBack: () -> Unit) {
    Column {
        Box(Modifier.fillMaxWidth().heightIn(min = 48.dp)) {
            Text(
                name, Modifier.align(Alignment.Center).padding(horizontal = 48.dp),
                style = MaterialTheme.typography.titleLarge, fontSize = 18.sp,
                fontWeight = FontWeight.Normal, textAlign = TextAlign.Center,
                maxLines = 1, overflow = TextOverflow.Ellipsis,
            )
            // The centered 24dp drawable places its tip at the 20dp cover gutter.
            ActionIcon(
                "shelf-back", tr("返回分组列表", "Back to all groups"),
                modifier = Modifier.align(Alignment.CenterStart), iconSize = 24.dp, onClick = onBack,
            )
        }
        HorizontalDivider(
            Modifier.padding(horizontal = shelfGroupActionInset),
            color = MaterialTheme.colorScheme.outlineVariant,
        )
    }
}

@Composable
private fun ShelfGroupEditMenu(enabled: Boolean, onRename: () -> Unit, onDelete: () -> Unit) {
    var expanded by remember { mutableStateOf(false) }
    var anchor by remember { mutableStateOf<Rect?>(null) }
    val editIconSize = with(LocalDensity.current) { 16.sp.toDp() }
    Box(
        Modifier.onGloballyPositioned { coordinates ->
            val start = coordinates.localToScreen(Offset.Zero)
            if (start.isSpecified) {
                anchor = Rect(start.x, start.y, start.x + coordinates.size.width, start.y + coordinates.size.height)
            }
        },
    ) {
        ShelfHeaderAction("edit-group", tr("修改分组", "Edit group"), enabled, iconSize = editIconSize) {
            expanded = true
        }
        val button = anchor
        if (expanded && button != null) {
            ShelfGroupEditPopup(
                anchor = button, editIconSize = editIconSize, onDismiss = { expanded = false },
                onRename = { expanded = false; onRename() },
                onDelete = { expanded = false; onDelete() },
            )
        }
    }
}

@Composable
private fun ShelfGroupEditPopup(
    anchor: Rect,
    editIconSize: Dp,
    onDismiss: () -> Unit,
    onRename: () -> Unit,
    onDelete: () -> Unit,
) {
    ShelfAnchoredPopup(anchor, false, tr("关闭分组菜单", "Dismiss group menu"), onDismiss) {
        ShelfMenuAction(
            label = tr("修改名称", "Rename group"), icon = "rename-group",
            iconSize = editIconSize, onClick = onRename,
        )
        HorizontalDivider(
            Modifier.padding(horizontal = 16.dp),
            color = MaterialTheme.colorScheme.outlineVariant,
        )
        ShelfMenuAction(
            label = tr("删除分组", "Delete group"), icon = "delete",
            color = MaterialTheme.colorScheme.error, onClick = onDelete,
        )
    }
}

@Composable
internal fun ShelfAnchoredPopup(
    anchor: Rect?, wide: Boolean, closeLabel: String, onDismiss: () -> Unit,
    content: @Composable ColumnScope.() -> Unit,
) {
    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(
            usePlatformDefaultWidth = false, decorFitsSystemWindows = false, dismissOnClickOutside = false,
        ),
    ) {
        val view = LocalView.current
        val window = (view.parent as? DialogWindowProvider)?.window
        SideEffect {
            window?.let {
                it.setDimAmount(0f)
                WindowCompat.getInsetsController(it, view).apply {
                    isAppearanceLightStatusBars = false
                    isAppearanceLightNavigationBars = false
                }
            }
        }
        Box(Modifier.fillMaxSize()) {
            Box(
                Modifier.matchParentSize().background(MaterialTheme.colorScheme.scrim.copy(alpha = .50f))
                    .semantics { contentDescription = closeLabel }
                    .clickable(interactionSource = null, indication = null, onClick = onDismiss),
            )
            var origin by remember { mutableStateOf<Offset?>(null) }
            BoxWithConstraints(
                Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing)
                    .onGloballyPositioned { coordinates ->
                        origin = coordinates.localToScreen(Offset.Zero).takeIf { it.isSpecified }
                    },
            ) {
                val start = origin ?: return@BoxWithConstraints
                val density = LocalDensity.current
                val margin = (if (wide) 18.dp else 12.dp).coerceAtMost(maxWidth / 4)
                val width = (if (wide) 420.dp else 168.dp * density.fontScale.coerceAtLeast(1f))
                    .coerceAtMost(maxWidth - margin * 2)
                if (anchor == null || (wide && with(density) { (anchor.bottom - start.y).toDp() } + 240.dp > maxHeight)) {
                    Surface(Modifier.align(Alignment.Center).width(width), shape = RoundedCornerShape(16.dp)) {
                        Column(Modifier.verticalScroll(rememberScrollState()).padding(vertical = 4.dp), content = content)
                    }
                    return@BoxWithConstraints
                }
                val anchorStart = with(density) { (anchor.left - start.x).toDp() }
                val anchorEnd = with(density) { (anchor.right - start.x).toDp() }
                val preferredLeft = if (wide) (anchorStart + anchorEnd - width) / 2 else if (LocalLayoutDirection.current == LayoutDirection.Ltr) {
                    anchorStart - 4.dp
                } else {
                    anchorEnd + 4.dp - width
                }
                val left = preferredLeft.coerceIn(margin, (maxWidth - margin - width).coerceAtLeast(margin))
                val top = (with(density) { (anchor.bottom - start.y).toDp() } + 6.dp)
                    .coerceIn(0.dp, (maxHeight - 120.dp).coerceAtLeast(0.dp))
                val arrow = ((anchorStart + anchorEnd) / 2 - left).coerceIn(0.dp, width)
                val panel = MaterialTheme.colorScheme.surface
                Column(Modifier.absoluteOffset(x = left, y = top).width(width).heightIn(max = maxHeight - top)) {
                    Canvas(Modifier.fillMaxWidth().height(7.dp)) {
                        val half = minOf(7.dp.toPx(), size.width / 2)
                        val tip = arrow.toPx().coerceIn(half, size.width - half)
                        drawPath(
                            Path().apply {
                                moveTo(tip - half, size.height)
                                lineTo(tip, 0f)
                                lineTo(tip + half, size.height)
                                close()
                            },
                            color = panel,
                        )
                    }
                    Surface(
                        shape = RoundedCornerShape(if (wide) 16.dp else 10.dp), color = panel,
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Column(Modifier.verticalScroll(rememberScrollState()).padding(vertical = 4.dp)) {
                            content()
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun ShelfGroupAssignment(
    state: ScreenState,
    sourceGroupId: String?,
    onDismiss: () -> Unit,
    onChoose: (String?) -> Unit,
    onCreate: () -> Unit,
) {
    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        val view = LocalView.current
        val window = (view.parent as? DialogWindowProvider)?.window
        DisposableEffect(window) {
            window?.setDimAmount(.60f)
            onDispose {}
        }
        Box(
            Modifier.fillMaxWidth().padding(horizontal = 28.dp, vertical = 24.dp),
            contentAlignment = Alignment.Center,
        ) {
            Box(Modifier.matchParentSize().clickable(
                interactionSource = null, indication = null, onClick = onDismiss,
            ))
            Surface(
                Modifier.widthIn(max = 304.dp).fillMaxWidth(),
                shape = RoundedCornerShape(16.dp), color = MaterialTheme.colorScheme.surface,
            ) {
                Column {
                    Text(
                        tr("书籍分组", "Book groups"),
                        Modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, top = 28.dp, bottom = 14.dp),
                        style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.SemiBold,
                        textAlign = TextAlign.Center,
                    )
                    LazyColumn(
                        Modifier.weight(1f, fill = false),
                        contentPadding = PaddingValues(bottom = 16.dp),
                    ) {
                        if (sourceGroupId != null) {
                            item(key = "ungroup") {
                                ShelfGroupAssignmentRow(
                                    "ungroup", tr("从分组中移出", "Remove from group"), !state.busy,
                                    color = MaterialTheme.colorScheme.primary,
                                ) { onChoose(null) }
                            }
                        }
                        item(key = "create") {
                            ShelfGroupAssignmentRow(
                                "add", tr("新建分组", "New group"), !state.busy,
                                color = MaterialTheme.colorScheme.primary, onClick = onCreate,
                            )
                        }
                        items(state.bookGroups, key = { "group:" + it.id }) { group ->
                            ShelfGroupAssignmentRow(
                                "folder", group.name, !state.busy, current = group.id == sourceGroupId,
                            ) { onChoose(group.id) }
                        }
                    }
                    val palette = MaterialTheme.colorScheme
                    ShelfTextButton(
                        onClick = onDismiss, color = palette.onPrimary,
                        modifier = Modifier.fillMaxWidth().heightIn(min = 52.dp).background(palette.primary),
                    ) { Text(tr("取消", "Cancel"), fontSize = 16.sp) }
                }
            }
        }
    }
}

@Composable
private fun ShelfGroupAssignmentRow(
    icon: String,
    label: String,
    enabled: Boolean,
    color: Color = MaterialTheme.colorScheme.onSurface,
    current: Boolean = false,
    onClick: () -> Unit,
) {
    val interaction = remember { MutableInteractionSource() }
    val ink = shelfTextInk(if (enabled) color else color.copy(alpha = .38f), interaction)
    val currentGroupLabel = tr("当前分组", "Current group")
    Row(
        Modifier.fillMaxWidth().heightIn(min = 48.dp)
            .clickable(interactionSource = interaction, indication = null, enabled = enabled, role = Role.Button, onClick = onClick)
            .then(if (current) Modifier.semantics { stateDescription = currentGroupLabel } else Modifier)
            .padding(horizontal = 22.dp, vertical = 6.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        AppIcon(icon, tint = ink, size = 18.dp)
        Text(label, Modifier.weight(1f), color = ink, style = MaterialTheme.typography.bodyLarge)
        if (current) AppIcon("check", tint = MaterialTheme.colorScheme.primary, size = 18.dp)
    }
}

@Composable
private fun ShelfAddGroupCard(enabled: Boolean, onClick: () -> Unit) {
    val interaction = remember { MutableInteractionSource() }
    val color = defaultIconColor()
    val ink = shelfTextInk(if (enabled) color else color.copy(alpha = .38f), interaction)
    Column(
        Modifier.fillMaxWidth()
            .clickable(interactionSource = interaction, indication = null, enabled = enabled, role = Role.Button, onClick = onClick),
    ) {
        Box(
            Modifier.fillMaxWidth().aspectRatio(shelfCoverAspect).background(MaterialTheme.colorScheme.surfaceContainerHigh),
            contentAlignment = Alignment.Center,
        ) {
            AppIcon("add", tint = ink, size = 44.dp)
        }
        ShelfCardTitle(tr("新建分组", "New group"))
    }
}

@Composable
private fun ShelfCategory(label: String, active: Boolean, onClick: () -> Unit) {
    val interaction = remember { MutableInteractionSource() }
    val color = if (active) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.onSurfaceVariant
    val ink = shelfTextInk(color, interaction)
    Box(
        Modifier.heightIn(min = 48.dp)
            .selectable(
                selected = active, role = Role.Tab, interactionSource = interaction, indication = null, onClick = onClick,
            )
            .padding(start = 7.dp, end = 7.dp, bottom = 8.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            label, fontSize = 14.sp, fontWeight = FontWeight.Bold, color = ink, maxLines = 1,
        )
    }
}

@Composable
private fun ShelfSearchHeader(
    searching: Boolean,
    query: String,
    onQuery: (String) -> Unit,
    enabled: Boolean,
    onSearch: () -> Unit,
    onBack: () -> Unit,
) {
    val focus = remember { FocusRequester() }
    val keyboard = androidx.compose.ui.platform.LocalSoftwareKeyboardController.current
    val leadingInset = remember { Animatable(if (searching) 40f else 18f) }
    LaunchedEffect(searching) {
        leadingInset.animateTo(if (searching) 40f else 18f, tween(durationMillis = 160))
    }
    // Mount and focus the editor after the capsule has made room for the back button.
    val editingSearch = searching && leadingInset.value == 40f
    LaunchedEffect(editingSearch) {
        if (editingSearch) {
            withFrameNanos {}
            focus.requestFocus()
            keyboard?.show()
        }
    }

    Box(Modifier.fillMaxWidth().padding(top = 4.dp).heightIn(min = 48.dp)) {
        Box(
            Modifier.fillMaxWidth().padding(start = leadingInset.value.dp, end = 18.dp).heightIn(min = 48.dp),
            contentAlignment = Alignment.Center,
        ) {
            if (editingSearch) {
                BasicTextField(
                    value = query,
                    onValueChange = onQuery,
                    modifier = Modifier.fillMaxWidth().focusRequester(focus),
                    singleLine = true,
                    textStyle = MaterialTheme.typography.bodyLarge.copy(color = MaterialTheme.colorScheme.onSurface),
                    cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                    keyboardActions = KeyboardActions(onSearch = { keyboard?.hide() }),
                    decorationBox = { innerField ->
                        ShelfSearchBar {
                            if (query.isEmpty()) ShelfSearchPlaceholder()
                            innerField()
                        }
                    },
                )
                if (query.isNotEmpty()) {
                    val interaction = remember { MutableInteractionSource() }
                    val ink = shelfTextInk(MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = .48f), interaction)
                    Box(
                        Modifier.align(Alignment.CenterEnd).size(48.dp)
                            .clickable(interactionSource = interaction, indication = null, role = Role.Button) { onQuery("") },
                        contentAlignment = Alignment.Center,
                    ) {
                        Icon(
                            painterResource(R.drawable.ic_shelf_search_clear), tr("清空搜索", "Clear search"),
                            modifier = Modifier.offset(x = 4.dp).size(16.dp), tint = ink,
                        )
                    }
                }
            } else {
                Surface(
                    onClick = onSearch, enabled = enabled && !searching, shape = CircleShape, color = Color.Transparent,
                    modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        ShelfSearchBar { ShelfSearchPlaceholder() }
                    }
                }
            }
        }
        if (searching) {
            ActionIcon(
                "shelf-back", tr("返回书架", "Back to library"),
                modifier = Modifier.width(40.dp).align(Alignment.CenterStart).graphicsLayer {
                    alpha = ((leadingInset.value - 28f) / 12f).coerceIn(0f, 1f)
                },
                iconSize = 24.dp,
            ) {
                keyboard?.hide()
                onBack()
            }
        }
    }
}

@Composable
private fun ShelfSearchPlaceholder() {
    Text(
        tr("搜索书名或作者", "Search title or author"),
        style = MaterialTheme.typography.bodyLarge,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        maxLines = 1, overflow = TextOverflow.Ellipsis,
    )
}

@Composable
private fun ShelfSearchResults(
    state: ScreenState,
    model: ReaderModel,
    snapshot: BookGroupsSnapshot,
    query: String,
    modifier: Modifier,
) {
    val keyboard = androidx.compose.ui.platform.LocalSoftwareKeyboardController.current
    val matches = rememberShelfResults(state.books, snapshot, ShelfFilter.ALL, null, query)
    Column(modifier.fillMaxWidth().imePadding()) {
        if (query.isBlank()) return@Column
        if (matches == null) {
            LinearProgressIndicator(Modifier.fillMaxWidth())
        } else if (matches.isEmpty()) {
            Text(tr("没有匹配的书籍", "No matching books"), Modifier.fillMaxWidth().padding(24.dp), textAlign = TextAlign.Center)
        } else {
            LazyColumn(contentPadding = PaddingValues(start = 18.dp, end = 18.dp, top = 6.dp, bottom = 16.dp)) {
                items(matches, key = { it.id }) { book ->
                    Surface(
                        onClick = { keyboard?.hide(); model.open(book) },
                        enabled = !state.busy,
                        color = MaterialTheme.colorScheme.surface,
                        shape = RoundedCornerShape(10.dp),
                        modifier = Modifier.fillMaxWidth().padding(bottom = 4.dp),
                    ) {
                        Row(
                            Modifier.padding(10.dp),
                            horizontalArrangement = Arrangement.spacedBy(14.dp),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            ShelfCover(book.id, model, state.cloudStatus.coverRevision, Modifier.width(54.dp).aspectRatio(.7f))
                            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                                ShelfMatchedText(book.title, query, true)
                                if (book.authors.isNotEmpty()) ShelfMatchedText(book.authors.joinToString(" · "), query, false)
                                val progress = when {
                                    book.id in state.finishedIds -> tr("读完", "Finished")
                                    book.progress > 0 -> "%.1f%%".format(book.progress * 100)
                                    else -> null
                                }
                                if (progress != null) Text(progress, style = MaterialTheme.typography.labelSmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun ShelfSearchBar(field: @Composable () -> Unit) {
    Row(
        Modifier.fillMaxWidth()
            .background(MaterialTheme.colorScheme.surfaceContainerHigh, CircleShape)
            .heightIn(min = 40.dp)
            .padding(start = 12.dp, end = 48.dp, top = 5.dp, bottom = 5.dp),
        horizontalArrangement = Arrangement.spacedBy(7.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        AppIcon("search", size = 20.dp)
        Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) { field() }
    }
}

@Composable
private fun ShelfMatchedText(value: String, query: String, title: Boolean) {
    val accent = MaterialTheme.colorScheme.primary
    val needle = query.trim()
    val text = remember(value, needle, accent) {
        buildAnnotatedString {
            var start = 0
            var match = value.indexOf(needle, ignoreCase = true)
            while (needle.isNotEmpty() && match >= 0) {
                append(value.substring(start, match))
                start = match + needle.length
                withStyle(SpanStyle(color = accent)) { append(value.substring(match, start)) }
                match = value.indexOf(needle, start, ignoreCase = true)
            }
            append(value.substring(start))
        }
    }
    Text(
        text, maxLines = 2, overflow = TextOverflow.Ellipsis,
        style = if (title) MaterialTheme.typography.titleMedium else MaterialTheme.typography.bodySmall,
        color = if (title) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant,
    )
}

@Composable
private fun ShelfBookCard(
    book: BookSummary,
    model: ReaderModel,
    state: ScreenState,
    selecting: Boolean,
    selected: Boolean,
    enabled: Boolean,
    onClick: () -> Unit,
    onLongClick: (() -> Unit)?,
) {
    Column(
        Modifier.fillMaxWidth().combinedClickable(
            enabled = enabled, onClick = onClick,
            onLongClick = if (selecting) null else onLongClick,
        ).then(if (selecting) Modifier.semantics { this.selected = selected } else Modifier),
    ) {
        Box(Modifier.fillMaxWidth().aspectRatio(shelfCoverAspect).shelfCoverShadow()) {
            ShelfCover(book.id, model, state.cloudStatus.coverRevision, Modifier.fillMaxSize())
            if (book.id in state.finishedIds) {
                Text(
                    tr("读完", "Finished"),
                    Modifier.align(Alignment.TopEnd)
                        .background(Color(0xFFFFA649))
                        .padding(horizontal = 4.dp, vertical = 1.dp),
                    style = MaterialTheme.typography.labelSmall.copy(shadow = Shadow(Color(0x993E2200), blurRadius = 2f)),
                    color = Color.White, fontSize = 9.sp, lineHeight = 12.sp, fontWeight = FontWeight.Medium,
                    maxLines = 1,
                )
            }
            if (selecting) ShelfSelectionBadge(selected, modifier = Modifier.align(Alignment.BottomEnd))
        }
        ShelfCardTitle(book.title)
    }
}

private fun Modifier.shelfCoverShadow() = dropShadow(
    shape = RectangleShape,
    shadow = DropShadow(
        radius = 8.dp,
        color = Color.Black.copy(alpha = .10f),
        offset = DpOffset(0.dp, 4.dp),
    ),
)

@Composable
private fun ShelfCardTitle(title: String) {
    Text(
        title, Modifier.padding(top = 8.dp), style = MaterialTheme.typography.titleSmall,
        fontSize = 12.sp, maxLines = 1, overflow = TextOverflow.Ellipsis,
    )
}

@Composable
private fun ShelfGroupCard(
    entry: ShelfGridEntry.Group,
    model: ReaderModel,
    coverRevision: Long,
    enabled: Boolean,
    selecting: Boolean,
    marked: Boolean,
    partial: Boolean,
    onLongClick: (() -> Unit)?,
    onClick: () -> Unit,
) {
    val partialLabel = tr("部分已选", "Partially selected")
    Column(
        Modifier.fillMaxWidth().combinedClickable(enabled = enabled, onClick = onClick, onLongClick = onLongClick)
            .semantics {
                if (partial) stateDescription = partialLabel
                if (selecting) selected = marked
            },
    ) {
        Box(
            Modifier.fillMaxWidth().aspectRatio(shelfCoverAspect).shelfCoverShadow().background(Color.White),
        ) {
            Column(
                Modifier.fillMaxSize().padding(horizontal = 9.dp, vertical = 11.dp),
                verticalArrangement = Arrangement.spacedBy(5.dp),
            ) {
                repeat(2) { row ->
                    Row(
                        Modifier.fillMaxWidth().weight(1f),
                        horizontalArrangement = Arrangement.spacedBy(5.dp),
                    ) {
                        repeat(2) { column ->
                            val book = entry.books.getOrNull(row * 2 + column)
                            val slot = Modifier.weight(1f).fillMaxHeight()
                            if (book != null) ShelfCover(book.id, model, coverRevision, slot, iconSize = 15.dp)
                            else Spacer(slot)
                        }
                    }
                }
            }
            if (entry.books.isEmpty()) {
                AppIcon("library", modifier = Modifier.align(Alignment.Center), tint = Color(0xFF707781), size = 26.dp)
            }
            if (selecting) ShelfSelectionBadge(marked, partial, Modifier.align(Alignment.BottomEnd))
        }
        ShelfCardTitle(entry.group.name)
    }
}

@Composable
private fun ShelfSelectionBadge(marked: Boolean, partial: Boolean = false, modifier: Modifier = Modifier) {
    val badge = modifier.padding(4.dp).size(24.dp)
    if (!marked && !partial) {
        Box(
            badge.drawBehind {
                val radius = size.minDimension / 2 - 1.5.dp.toPx()
                drawCircle(Color.Black.copy(alpha = .16f), radius, style = Stroke(3.dp.toPx()))
                drawCircle(Color.White.copy(alpha = .80f), radius, style = Stroke(1.5.dp.toPx()))
            },
            contentAlignment = Alignment.Center,
        ) {
            AppIcon("check", modifier = Modifier.offset(y = .75.dp), size = 18.dp, tint = Color.Black.copy(alpha = .30f))
            AppIcon("check", size = 18.dp, tint = Color.White.copy(alpha = .80f))
        }
        return
    }

    Surface(
        badge,
        shape = CircleShape,
        color = MaterialTheme.colorScheme.primary,
        contentColor = MaterialTheme.colorScheme.onPrimary,
        border = androidx.compose.foundation.BorderStroke(1.dp, MaterialTheme.colorScheme.outlineVariant),
    ) {
        Box(contentAlignment = Alignment.Center) {
            if (marked) AppIcon("check", size = 18.dp, tint = MaterialTheme.colorScheme.onPrimary)
            else HorizontalDivider(Modifier.width(9.dp), thickness = 2.dp, color = MaterialTheme.colorScheme.onPrimary)
        }
    }
}

@Composable
private fun ShelfCover(
    id: String, model: ReaderModel, coverRevision: Long, modifier: Modifier,
    iconSize: androidx.compose.ui.unit.Dp = 28.dp,
) {
    val cover by produceState<Bitmap?>(model.cachedCover(id), id, coverRevision) {
        value = model.cover(id)
    }
    Box(
        modifier.background(MaterialTheme.colorScheme.surfaceContainerHighest),
        contentAlignment = Alignment.Center,
    ) {
        val bitmap = cover
        if (bitmap == null) AppIcon("book", size = iconSize)
        else Image(bitmap.asImageBitmap(), null, Modifier.fillMaxSize(), contentScale = ContentScale.Crop)
    }
}

@Composable
private fun shelfTextInk(color: Color, interaction: MutableInteractionSource): Color {
    val alpha = remember { Animatable(1f) }
    LaunchedEffect(interaction) {
        interaction.interactions.collectLatest { event ->
            when (event) {
                is PressInteraction.Press -> alpha.snapTo(.45f)
                is PressInteraction.Release -> {
                    // Quick taps can emit press and release in the same frame.
                    alpha.snapTo(.45f)
                    alpha.animateTo(1f, tween(durationMillis = 160))
                }
                is PressInteraction.Cancel -> alpha.animateTo(1f, tween(durationMillis = 100))
            }
        }
    }
    val ink by animateColorAsState(color, tween(durationMillis = 160), label = "Shelf text color")
    return ink.copy(alpha = ink.alpha * alpha.value)
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ShelfTextButton(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    color: Color = MaterialTheme.colorScheme.primary,
    contentPadding: PaddingValues = ButtonDefaults.TextButtonContentPadding,
    content: @Composable RowScope.() -> Unit,
) {
    val interaction = remember { MutableInteractionSource() }
    val ink = shelfTextInk(
        if (enabled) color else MaterialTheme.colorScheme.onSurface.copy(alpha = .38f), interaction,
    )
    CompositionLocalProvider(LocalRippleConfiguration provides null) {
        TextButton(
            onClick = onClick, modifier = modifier, enabled = enabled,
            interactionSource = interaction, contentPadding = contentPadding,
            colors = ButtonDefaults.textButtonColors(contentColor = ink, disabledContentColor = ink),
            content = content,
        )
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ShelfMenuAction(
    label: String,
    onClick: () -> Unit,
    icon: String? = null,
    iconSize: Dp = 20.dp,
    enabled: Boolean = true,
    color: Color = MaterialTheme.colorScheme.onSurface,
) {
    val interaction = remember { MutableInteractionSource() }
    val ink = shelfTextInk(color, interaction)
    CompositionLocalProvider(LocalRippleConfiguration provides null) {
        DropdownMenuItem(
            text = { Text(label) }, onClick = onClick, enabled = enabled,
            leadingIcon = icon?.let { name -> { AppIcon(name, tint = LocalContentColor.current, size = iconSize) } },
            interactionSource = interaction,
            colors = MenuDefaults.itemColors(textColor = ink, leadingIconColor = ink),
        )
    }
}

@Composable
private fun ShelfHeaderAction(
    icon: String,
    label: String,
    enabled: Boolean,
    iconSize: Dp = 16.dp,
    onClick: () -> Unit,
) {
    val palette = MaterialTheme.colorScheme
    val ink = lerp(palette.onSurface, palette.onSurfaceVariant, .55f)
    ShelfTextButton(
        enabled = enabled, onClick = onClick,
        modifier = Modifier.heightIn(min = 48.dp),
        color = ink,
        contentPadding = PaddingValues(horizontal = 0.dp, vertical = 6.dp),
    ) {
        AppIcon(icon, tint = LocalContentColor.current, size = iconSize)
        Spacer(Modifier.width(2.dp))
        Text(label, fontSize = 14.sp, fontWeight = FontWeight.Medium, maxLines = 1)
    }
}

@Composable
private fun ShelfSelectionHeader(
    count: Int,
    allSelected: Boolean,
    selectAllEnabled: Boolean,
    alignLabelsToEdges: Boolean,
    onSelectAll: () -> Unit,
    onCancel: () -> Unit,
) {
    val ink = defaultIconColor()
    val edgeWidth = if (alignLabelsToEdges) Modifier.fillMaxWidth() else Modifier
    val padding = PaddingValues(horizontal = if (alignLabelsToEdges) 0.dp else 4.dp, vertical = 6.dp)
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
        Box(Modifier.weight(1f), contentAlignment = Alignment.CenterStart) {
            ShelfTextButton(
                enabled = selectAllEnabled, color = ink, onClick = onSelectAll, modifier = edgeWidth,
                contentPadding = padding,
            ) {
                Text(
                    if (allSelected) tr("取消全选", "Deselect all") else tr("全选", "Select all"),
                    modifier = edgeWidth, textAlign = TextAlign.Start,
                )
            }
        }
        Column(Modifier.weight(2f), horizontalAlignment = Alignment.CenterHorizontally) {
            Text(
                tr("选择书籍", "Select books"), style = MaterialTheme.typography.titleSmall,
                fontWeight = FontWeight.SemiBold, textAlign = TextAlign.Center,
            )
            Text(
                tr("已选择 %d 本书籍", "%d selected").format(count),
                style = MaterialTheme.typography.labelMedium, textAlign = TextAlign.Center,
            )
        }
        Box(Modifier.weight(1f), contentAlignment = Alignment.CenterEnd) {
            ShelfTextButton(
                onClick = onCancel, color = ink, modifier = edgeWidth, contentPadding = padding,
            ) { Text(tr("取消", "Cancel"), modifier = edgeWidth, textAlign = TextAlign.End) }
        }
    }
}

@Composable
private fun ShelfSelectionBar(content: @Composable ColumnScope.() -> Unit) {
    Surface(color = MaterialTheme.colorScheme.surface, modifier = Modifier.fillMaxWidth()) {
        Column {
            HorizontalDivider(color = MaterialTheme.colorScheme.outlineVariant)
            Column(Modifier.padding(vertical = 4.dp), content = content)
        }
    }
}

@Composable
private fun ShelfAction(
    @DrawableRes icon: Int,
    label: String,
    enabled: Boolean,
    modifier: Modifier = Modifier,
    color: Color = defaultIconColor(),
    onClick: () -> Unit,
) {
    ShelfTextButton(
        enabled = enabled, onClick = onClick, modifier = modifier.heightIn(min = 48.dp),
        color = color, contentPadding = PaddingValues(horizontal = 4.dp, vertical = 6.dp),
    ) {
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Icon(painterResource(icon), contentDescription = null, modifier = Modifier.size(30.dp))
            Text(
                label, fontSize = 10.sp, lineHeight = 14.sp, textAlign = TextAlign.Center,
                maxLines = 2, overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
private fun shelfFilterLabel(filter: ShelfFilter) = when (filter) {
    ShelfFilter.ALL -> tr("全部", "All")
    ShelfFilter.TO_READ -> tr("待读", "To Read")
    ShelfFilter.FINISHED -> tr("已读完", "Finished")
}

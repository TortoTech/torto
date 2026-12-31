package org.tortotech.torto

import android.graphics.Rect
import android.os.Build
import android.os.Bundle
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.view.accessibility.AccessibilityNodeInfo
import androidx.activity.compose.setContent
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.lifecycle.ViewModelProvider
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.tortotech.torto.core.BookGroup
import org.tortotech.torto.core.BookSummary
import org.tortotech.torto.core.ImportDestination
import org.tortotech.torto.core.ShelfFilter
import org.tortotech.torto.core.ShelfOrder
import org.tortotech.torto.core.shelfResults
import java.io.File

@RunWith(AndroidJUnit4::class)
class ShelfManagementTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val automation = instrumentation.uiAutomation

    @Test
    fun selectingAllUsesTheWholeFilteredGridAndSearchReturnsToTheSameShelf() {
        val books = (1..18).map { number ->
            BookSummary(0.0, 0uL, (19 - number).toULong(), "shelf-test-$number", "Shelf volume $number", listOf("Test Author"))
        }
        val group = BookGroup("shelf-test-group", "Desk")
        val emptyGroup = BookGroup("shelf-test-empty", "Archive")
        val screen = ScreenState(
            loaded = true, language = "en", appTheme = "light",
            books = books, bookGroups = listOf(group, emptyGroup),
            bookGroupAssignments = books.take(14).associate { it.id to group.id },
            toReadIds = setOf(books[1].id, books[16].id),
            finishedIds = setOf(books[14].id),
            shelfPreferences = ShelfPreferences(groupId = group.id),
        )
        val monitor = instrumentation.addMonitor(MainActivity::class.java.name, null, false)
        var activity: MainActivity? = null
        try {
            shell("am start -W -f 0x10008000 -n org.tortotech.torto.debug/org.tortotech.torto.MainActivity")
            activity = monitor.waitForActivityWithTimeout(5000) as MainActivity
            val host = activity
            instrumentation.runOnMainSync {
                val model = ViewModelProvider(host)[ReaderModel::class.java]
                host.setContent {
                    var mode by remember { mutableStateOf(ShelfMode.Browse) }
                    var selected by remember { mutableStateOf(emptySet<String>()) }
                    var state by remember { mutableStateOf(screen) }
                    TortoTheme(state) {
                        ShelfScreen(
                            state, model, mode, { mode = it }, selected, { selected = it },
                            onImport = {}, onPreferences = { state = state.copy(shelfPreferences = it) },
                        )
                    }
                }
            }

            await("Desk")
            assertFalse("Group details should not show shelf search", exists("Search title or author"))
            assertFalse("Group details should not have shelf categories", exists("To Read"))
            click("Import")
            click("Import from folder")
            await("Import into group")
            click("Desk")
            click("Archive")
            await("Archive")
            click("Archive")
            click("New group")
            await("Group name")
            click("Cancel")
            await("Import into group")
            await("Archive")
            click("Cancel")
            await("Desk")
            if (host.resources.configuration.fontScale < 1.3f) {
                val edit = clickableBounds("Edit group")
                val cover = clickableBounds("Shelf volume 1")
                val density = host.resources.displayMetrics.density
                val back = clickableBounds("Back to all groups")
                assertTrue("The back chevron starts at the first cover gutter",
                    kotlin.math.abs(cover.left - back.left - 20f * density) <= 2f)
                assertTrue("Group actions use the inset divider edges",
                    kotlin.math.abs(edit.left - cover.left - 4f * density) <= 2f)
                assertTrue("The first cover follows the toolbar with a small gap",
                    kotlin.math.abs(cover.top - edit.bottom - 8f * density) <= 2f)
            }
            val editAnchor = clickableBounds("Edit group")
            click("Edit group")
            val renameAction = clickableBounds("Rename group")
            await("Delete group")
            assertTrue("The group menu opens below its trigger", renameAction.top >= editAnchor.bottom)
            assertTrue("The menu starts at the cover gutter", renameAction.left <= editAnchor.left)
            click("Dismiss group menu")
            await("Edit group")
            assertFalse("The scrim dismisses the group menu", exists("Rename group"))
            click("Edit group")
            await("Rename group")
            click("Rename group")
            await("Group name")
            click("Cancel")
            click("Edit group")
            click("Delete group")
            await("Books in this group will stay in your library.")
            click("Cancel")

            val actions = listOf("Move to group", "Remove from shelf", "Add to To Read", "Mark as finished")
            longClick("Shelf volume 1")
            await("1 selected")
            val groupPositions = actions.map { clickableBounds(it).left }
            assertTrue("Group selection uses the shelf batch actions in order",
                groupPositions.zipWithNext().all { (a, b) -> a < b })
            click("Select all")
            await("14 selected")
            assertFalse("Removing books from a group is offered inside the picker", exists("Remove from group"))
            click("Move to group")
            await("Book groups")
            val remove = clickableBounds("Remove from group")
            val newGroup = clickableBounds("New group")
            assertTrue("Remove from group is the first option in group details", remove.top < newGroup.top)
            assertEquals("Current group", clickable("Desk").stateDescription?.toString())
            click("Cancel")
            await("14 selected")
            click("Cancel")
            await("Edit group")
            click("Back to all groups")
            await("Library")
            assertFalse("The categories no longer have a shelf menu", exists("Shelf options"))

            val entryBounds = Rect().also { await("Search title or author").getBoundsInScreen(it) }
            click("Search title or author")
            val field = await("search input") { it.isEditable && it.isFocused }
            val placeholderBounds = Rect().also { await("Search title or author").getBoundsInScreen(it) }
            assertEquals("The shelf search transition must keep the vertical position", entryBounds.top, placeholderBounds.top)
            assertTrue("The return button takes space only in search", entryBounds.left < placeholderBounds.left)
            val editingBounds = Rect().also(field::getBoundsInScreen)
            assertTrue(field.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, Bundle().apply {
                putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, "Shelf volume 17")
            }))
            await("Shelf volume 17")
            val typedBounds = Rect().also { await("search input") { it.isEditable }.getBoundsInScreen(it) }
            // The clear button can trim the editable node's accessible width.
            assertTrue("Typing keeps the search field on the same row", kotlin.math.abs(editingBounds.centerY() - typedBounds.centerY()) <= 1)
            click("Clear search")
            await("Search title or author")
            await("search input") { it.isEditable && it.isFocused }
            assertFalse("The clear button is hidden after clearing the query", exists("Clear search"))
            click("Back to library")
            await("Library")
            await("Desk")
            assertFalse("Grouped books should only appear inside the group on the All tab", exists("Shelf volume 1"))
            assertFalse("Empty groups belong in the directory", exists("Archive"))
            val configuration = host.resources.configuration
            if (configuration.screenWidthDp in 356..467 && configuration.screenHeightDp >= 640 &&
                configuration.fontScale < 1.3f
            ) {
                val density = host.resources.displayMetrics.density
                val tab = clickableBounds("To Read")
                val first = clickableBounds("Desk")
                val second = clickableBounds("Shelf volume 15")
                val third = clickableBounds("Shelf volume 16")
                val nextRow = clickableBounds("Shelf volume 17")
                fun assertGap(expectedDp: Int, actualPx: Int, label: String) {
                    assertTrue(label + ": " + actualPx / density + " dp", kotlin.math.abs(actualPx - expectedDp * density) <= 2f)
                }
                assertEquals("Three covers fit on the first row at phone widths", first.top, second.top)
                assertEquals(first.top, third.top)
                assertGap(8, first.top - tab.bottom, "Gap below the categories")
                assertGap(20, second.left - first.right, "First cover gutter")
                assertGap(20, third.left - second.right, "Second cover gutter")
                assertGap(40, nextRow.top - first.bottom, "Gap between card rows")
                android.util.Log.i("ShelfManagementTest", "Shelf grid: tab=$tab, first=$first, second=$second, third=$third, next=$nextRow")
            }
            longClick("Shelf volume 16")
            await("1 selected")
            val positions = actions.map { clickableBounds(it).left }
            assertEquals("The same batch toolbar is shown in both views", groupPositions, positions)
            assertFalse("Shelf long press opens selection directly", exists("Select this book"))
            click("Select all")
            await("18 selected")
            click("Deselect all")
            await("0 selected")
            click("Shelf volume 16")
            await("1 selected")
            click("Move to group")
            await("Book groups")
            val create = clickableBounds("New group")
            val desk = clickableBounds("Desk")
            assertTrue("New group comes before folder choices", create.top < desk.top)
            assertFalse("Ungrouped selection needs no remove-from-group action", exists("Remove from group"))
            click("New group")
            await("Group name")
            click("Cancel")
            await("Book groups")
            click("Cancel")
            await("1 selected")
            click("Remove from shelf")
            await("This removes the local copies. Copies in the cloud and on other devices will be kept.")
            click("Cancel")
            await("1 selected")
            click("Cancel")
            await("Select")
            longClick("Desk")
            await("14 selected")
            click("Move to group")
            await("Book groups")
            val firstOption = clickableBounds("New group")
            val existingGroup = clickableBounds("Desk")
            assertTrue("New group is first on the main shelf", firstOption.top < existingGroup.top)
            assertFalse("The main shelf picker does not offer removing even for a grouped selection",
                exists("Remove from group"))
            click("Cancel")
            await("14 selected")
            click("Cancel")
            await("Select")
            click("To Read")
            await("Shelf volume 2")
            await("Shelf volume 17")
            click("Import")
            click("Import from folder")
            await("Import into group")
            click("To Read")
            click("Finished")
            await("Finished")
            click("Cancel")
            assertFalse("Status tabs show individual books", exists("Desk"))
            longClick("Shelf volume 2")
            await("1 selected")
            click("Select all")
            await("2 selected")
            click("Cancel")
            await("Select")
            click("Finished")
            await("Shelf volume 15")
            click("Import")
            click("Import from folder")
            await("Import into group")
            click("Finished")
            click("No group")
            await("No group")
            click("Cancel")
            click("Groups")
            val add = clickableBounds("New group")
            val firstGroup = clickableBounds("Desk")
            await("Archive")
            assertTrue("The New group card is the first item",
                add.top < firstGroup.top || (add.top == firstGroup.top && add.left < firstGroup.left))
            assertFalse("The group directory does not list ungrouped books", exists("Shelf volume 15"))
            click("New group")
            await("Group name")
            click("Cancel")
            await("New group")
            click("Archive")
            await("This group is empty")
            click("Back to all groups")
            await("Archive")
            click("Desk")
            await("Shelf volume 1")
        } finally {
            instrumentation.runOnMainSync { activity?.finish() }
            instrumentation.removeMonitor(monitor)
        }
    }

    @Test
    fun folderImportGroupsOnlyNewBooks() = runBlocking {
        val context = instrumentation.targetContext
        val core = NativeRuntime.core(context)
        val token = SystemClock.elapsedRealtimeNanos()
        val file = File(context.cacheDir, "folder-$token.txt")
        val ids = mutableListOf<String>()
        val groups = mutableListOf<String>()
        try {
            repeat(2) { groups += core.createImportGroup("Group $token").id }
            assertTrue(groups[0] != groups[1])
            file.writeText("First book $token")
            core.beginFolderImport().use { batch ->
                batch.stageBook(file.absolutePath)
                ids += batch.finish(ImportDestination.Group(groups[0], "Group $token")).addedIds.single()
            }
            core.beginFolderImport().use { batch ->
                batch.stageBook(file.absolutePath)
                file.writeText("Second book $token")
                batch.stageBook(file.absolutePath)
                batch.stageBook(file.absolutePath)
                file.delete()
                val result = batch.finish(ImportDestination.Group(groups[1], "Group $token"))
                assertFalse(result.groupFailed)
                ids += result.addedIds.single()
            }
            for (target in listOf(ImportDestination.ToRead, ImportDestination.Finished)) {
                core.beginFolderImport().use { batch ->
                    file.writeText("First book $token")
                    assertFalse(batch.stageBook(file.absolutePath))
                    file.writeText("New book ${ids.size} $token")
                    assertTrue(batch.stageBook(file.absolutePath))
                    val result = batch.finish(target)
                    assertFalse(result.groupFailed)
                    ids += result.addedIds.single()
                }
            }
            val shelf = core.bookGroups()
            assertEquals(groups[0], shelf.assignments[ids[0]])
            assertEquals(groups[1], shelf.assignments[ids[1]])
            assertEquals(listOf(ids[2]), ids.filter { it in shelf.toReadIds })
            assertEquals(listOf(ids[3]), ids.filter { it in shelf.finishedIds })
            assertTrue(ids.drop(2).none { it in shelf.assignments })
        } finally {
            if (ids.size > 2) core.setShelfToRead(listOf(ids[2]), false)
            if (ids.size > 3) core.setShelfFinished(listOf(ids[3]), false)
            groups.forEach { core.deleteBookGroup(it) }
            ids.forEach { core.removeBook(it) }
            file.delete()
        }
    }

    @Test
    fun shelfOperationsRoundTripThroughTheNativeLibrary(): Unit = runBlocking {
        val context = instrumentation.targetContext
        val core = NativeRuntime.core(context)
        val token = SystemClock.elapsedRealtimeNanos()
        val title = "Shelf native fixture $token"
        val fixture = File(context.cacheDir, "shelf-$token.fb2")
        fixture.writeText("""
            <?xml version="1.0" encoding="UTF-8"?>
            <FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0">
              <description><title-info><book-title>$title</book-title><lang>en</lang></title-info></description>
              <body><section><p>Shelf test book.</p></section></body>
            </FictionBook>
        """.trimIndent())
        var bookId: String? = null
        var groupId: String? = null
        try {
            val book = core.importBook(fixture.absolutePath).single { it.title == title }
            bookId = book.id
            val group = core.createBookGroup(title).groups.single { it.name == title }
            groupId = group.id
            assertEquals("Renamed $title", core.renameBookGroup(group.id, "Renamed $title").groups.single { it.id == group.id }.name)
            assertEquals(group.id, core.setBooksGroup(listOf(book.id), group.id).assignments[book.id])
            assertTrue(book.id in core.setShelfToRead(listOf(book.id), true).toReadIds)
            val finished = core.setShelfFinished(listOf(book.id), true)
            val matches = shelfResults(core.books(), finished, ShelfOrder.TITLE, ShelfFilter.FINISHED, group.id, title)
            assertEquals(listOf(book.id), matches.map { it.id })
            assertFalse(book.id in core.setShelfFinished(listOf(book.id), false).finishedIds)
            assertFalse(book.id in core.setShelfToRead(listOf(book.id), false).toReadIds)
            assertFalse(book.id in core.setBooksGroup(listOf(book.id), null).assignments)
            assertTrue(core.books().any { it.id == book.id })
            assertEquals(group.id, core.setBooksGroup(listOf(book.id), group.id).assignments[book.id])
            core.deleteBookGroup(group.id)
            groupId = null
            assertTrue(core.books().any { it.id == book.id })
            core.removeBook(book.id)
            bookId = null
            assertFalse(core.books().any { it.id == book.id })
        } finally {
            groupId?.let { core.deleteBookGroup(it) }
            bookId?.let { core.removeBook(it) }
            fixture.delete()
        }
    }

    private fun nodes(): List<AccessibilityNodeInfo> {
        if (Build.VERSION.SDK_INT >= 33) automation.clearCache()
        val queue = ArrayDeque<AccessibilityNodeInfo>()
        automation.rootInActiveWindow?.let(queue::add)
        val result = mutableListOf<AccessibilityNodeInfo>()
        while (queue.isNotEmpty()) {
            val node = queue.removeFirst()
            if (node.isVisibleToUser) result.add(node)
            repeat(node.childCount) { index -> node.getChild(index)?.let(queue::add) }
        }
        return result
    }

    private fun AccessibilityNodeInfo.hasLabel(text: String) =
        this.text?.toString() == text || contentDescription?.toString() == text

    private fun find(text: String) = nodes().filter { it.hasLabel(text) }

    private fun exists(text: String) = find(text).isNotEmpty()

    private fun await(text: String, match: (AccessibilityNodeInfo) -> Boolean = { it.hasLabel(text) }): AccessibilityNodeInfo {
        val until = SystemClock.uptimeMillis() + 8000
        do {
            nodes().firstOrNull(match)?.let { return it }
            SystemClock.sleep(60)
        } while (SystemClock.uptimeMillis() < until)
        throw AssertionError("Could not find $text. Visible labels: " +
            nodes().mapNotNull { it.text ?: it.contentDescription }.joinToString())
    }

    private fun clickable(text: String): AccessibilityNodeInfo {
        var node: AccessibilityNodeInfo? = await(text)
        while (node != null && !node.isClickable) node = node.parent
        return checkNotNull(node) { "Expected an actionable target for $text" }
    }

    private fun clickableBounds(text: String): Rect = Rect().also(clickable(text)::getBoundsInScreen)

    private fun click(text: String) {
        assertTrue("Expected an actionable target for $text", clickable(text).performAction(AccessibilityNodeInfo.ACTION_CLICK))
    }

    private fun longClick(text: String) {
        assertTrue("Expected a long-press action for $text", clickable(text).performAction(AccessibilityNodeInfo.ACTION_LONG_CLICK))
    }

    private fun shell(command: String) {
        ParcelFileDescriptor.AutoCloseInputStream(automation.executeShellCommand(command)).use { it.readBytes() }
    }
}

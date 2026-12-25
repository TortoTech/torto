package org.tortotech.torto

import android.content.ContentResolver
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document

internal val bookFormats = listOf("EPUB", "PDF", "MOBI/AZW/AZW3", "FB2/FBZ", "CBZ", "TXT", "CHM", "LIT")

internal fun folderFormats(saved: Set<String>?) =
    bookFormats.filter { saved?.contains(it) == true }.ifEmpty { bookFormats.take(2) }

internal fun bookSuffixes(groups: List<String>): Set<String> = buildSet {
    for (group in groups) {
        for (ext in group.split('/')) add("." + ext.lowercase())
        if (group == "FB2/FBZ") add(".fb2.zip")
    }
}

internal data class BookDocument(val id: String, val name: String, val directory: Boolean)
internal data class FolderScan(val books: List<BookDocument>, val unreadable: Int)

// Document IDs are opaque. Providers can expose the same directory through several parents.
internal fun scanBookTree(
    root: String, groups: List<String>, stopped: () -> Boolean,
    children: (String, (BookDocument) -> Unit) -> Unit,
): FolderScan {
    val extensions = bookSuffixes(groups)
    val pending = ArrayDeque<String>()
    pending.add(root)
    val seen = hashSetOf(root)
    val books = mutableListOf<BookDocument>()
    var unreadable = 0
    while (pending.isNotEmpty() && !stopped()) {
        val parent = pending.removeLast()
        try {
            children(parent) { item ->
                if (item.directory) {
                    if (seen.add(item.id)) pending.add(item.id)
                } else if (extensions.any { item.name.length > it.length && item.name.endsWith(it, ignoreCase = true) }
                    && seen.add(item.id)) {
                    books.add(item)
                }
            }
        } catch (e: Exception) {
            if (parent == root) throw e
            unreadable++
        }
    }
    return FolderScan(books, unreadable)
}

internal fun ContentResolver.scanBooks(tree: Uri, groups: List<String>, stopped: () -> Boolean): FolderScan {
    val columns = arrayOf(Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE)
    return scanBookTree(DocumentsContract.getTreeDocumentId(tree), groups, stopped) { parent, visit ->
        val children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, parent)
        checkNotNull(query(children, columns, null, null, null)).use { cursor ->
            while (!stopped() && cursor.moveToNext()) {
                val id = cursor.getString(0) ?: continue
                visit(BookDocument(id, cursor.getString(1).orEmpty(), cursor.getString(2) == Document.MIME_TYPE_DIR))
            }
            check(!cursor.extras.getBoolean(DocumentsContract.EXTRA_LOADING))
        }
    }
}

data class FolderProgress(val done: Int = 0, val total: Int = 0, val current: String = "", val stopping: Boolean = false)

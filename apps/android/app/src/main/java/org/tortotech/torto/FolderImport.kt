package org.tortotech.torto

import android.content.ContentResolver
import org.tortotech.torto.core.markdownImagePaths
import android.net.Uri
import java.io.File
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document

internal val bookFormats = listOf("EPUB", "PDF", "MOBI/AZW/AZW3", "FB2/FBZ", "CBZ", "TXT", "Markdown", "CHM", "LIT")

internal fun folderFormats(saved: Set<String>?) =
    bookFormats.filter { saved?.contains(it) == true }.ifEmpty { bookFormats.take(2) }

internal fun bookSuffixes(groups: List<String>): Set<String> = buildSet {
    for (group in groups) {
        for (ext in group.split('/')) add("." + ext.lowercase())
        if (group == "Markdown") addAll(listOf(".md", ".mdz", ".md.zip", ".markdown.zip"))
        if (group == "FB2/FBZ") add(".fb2.zip")
    }
}

internal data class BookDocument(val id: String, val name: String, val directory: Boolean, val parentId: String? = null, val relativeName: String = name)
internal data class FolderScan(val books: List<BookDocument>, val failures: List<ImportFailure>) {
    val unreadable get() = failures.size
}

private val knownSuffixes = bookSuffixes(bookFormats).sortedByDescending { it.length }

data class ImportFailure(val name: String, val reason: String, val stage: String, val index: Int = 0) {
    // Only a known extension, stage and ordinal can leave the local results dialog.
    val category get() = when {
        reason.startsWith("EPUB parsing failed: invalid EPUB archive") -> "invalid_epub"
        reason == "Book parser encountered an unexpected error" -> "parser_panic"
        else -> stage
    }

    fun diagnostic(): String {
        if (index == 0) return if (stage == "batch") "batch" else "scan"
        val format = knownSuffixes.firstOrNull { name.endsWith(it, ignoreCase = true) }
            ?.drop(1)?.uppercase() ?: "unknown"
        return "#$index $format · $category"
    }
}

data class ImportProblem(val summary: String, val failures: List<ImportFailure>, val folder: Boolean) {
    fun draft(prefix: String) = buildString {
        appendLine(prefix)
        append(summary)
        for (item in failures.take(8)) append("\n" + item.diagnostic())
    }
}

// Document IDs are opaque. Providers can expose the same directory through several parents.
internal fun scanBookTree(
    root: String, groups: List<String>, stopped: () -> Boolean,
    rootName: String = "",
    children: (String, (BookDocument) -> Unit) -> Unit,
): FolderScan {
    val extensions = bookSuffixes(groups)
    val pending = ArrayDeque<BookDocument>()
    pending.add(BookDocument(root, rootName, true))
    val seen = hashSetOf(root)
    val books = mutableListOf<BookDocument>()
    val failures = mutableListOf<ImportFailure>()
    while (pending.isNotEmpty() && !stopped()) {
        val parent = pending.removeLast()
        try {
            if (parent.name.endsWith(".epub", ignoreCase = true)) {
                var meta: String? = null
                children(parent.id) { if (it.directory && it.name == "META-INF") meta = it.id }
                var container = false
                meta?.let { id ->
                    children(id) { if (!it.directory && it.name == "container.xml") container = true }
                }
                if (container) {
                    if (".epub" in extensions) books.add(parent)
                    continue
                }
            }
            children(parent.id) { child ->
                val item = if (parent.id == root) child else child.copy(relativeName = "${parent.relativeName}/${child.name}")
                if (item.directory) {
                    if (seen.add(item.id)) pending.add(item)
                } else if (extensions.any { item.name.length > it.length && item.name.endsWith(it, ignoreCase = true) }
                    && seen.add(item.id)) {
                    books.add(item.copy(parentId = parent.id))
                }
            }
        } catch (e: Exception) {
            if (parent.id == root) throw e
            if (!stopped()) failures.add(ImportFailure(parent.relativeName, e.message.orEmpty().take(512), "scan"))
        }
    }
    return FolderScan(books, failures)
}

internal fun ContentResolver.scanBooks(tree: Uri, groups: List<String>, stopped: () -> Boolean): FolderScan {
    val root = DocumentsContract.getTreeDocumentId(tree)
    val uri = DocumentsContract.buildDocumentUriUsingTree(tree, root)
    val name = runCatching {
        query(uri, arrayOf(Document.COLUMN_DISPLAY_NAME), null, null, null)?.use {
            if (it.moveToFirst()) it.getString(0) else null
        }
    }.getOrNull().orEmpty()
    return scanBookTree(root, groups, stopped, name) { parent, visit ->
        visitChildren(tree, parent, stopped, visit)
    }
}

private fun ContentResolver.visitChildren(
    tree: Uri, parent: String, stopped: () -> Boolean, visit: (BookDocument) -> Unit,
) {
    val columns = arrayOf(Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE)
    val children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, parent)
    checkNotNull(query(children, columns, null, null, null)).use { cursor ->
        while (!stopped() && cursor.moveToNext()) {
            val id = cursor.getString(0) ?: continue
            visit(BookDocument(id, cursor.getString(1).orEmpty(), cursor.getString(2) == Document.MIME_TYPE_DIR))
        }
        check(!cursor.extras.getBoolean(DocumentsContract.EXTRA_LOADING))
    }
}

// SAF has no filesystem path. Stage one bounded package for the shared EPUB importer.
internal fun ContentResolver.stageBook(uri: Uri, target: File, directory: Boolean, parentId: String? = null, stopped: () -> Boolean) {
    var remaining = 256L * 1024 * 1024
    val buffer = ByteArray(64 * 1024)
    fun copy(source: Uri, file: File, limit: Long = remaining) {
        var available = limit
        checkNotNull(openInputStream(source)) { "无法读取文件" }.use { input ->
            file.outputStream().use { out ->
                while (true) {
                    check(!stopped()) { "已取消" }
                    val n = input.read(buffer)
                    if (n < 0) break
                    available -= n
                    require(available >= 0) { "文件过大" }
                    remaining -= n
                    require(remaining >= 0) { "书籍超过 256 MiB" }
                    out.write(buffer, 0, n)
                }
            }
        }
    }
    if (!directory) {
        copy(uri, target)
        // A single SAF document grant cannot enumerate siblings. A tree grant
        // can, but its opaque IDs must be resolved through the provider.
        if (parentId != null && target.extension.lowercase() in setOf("md", "markdown")) {
            val directories = mutableMapOf<String, Map<String, BookDocument>>()
            for (path in markdownImagePaths(target.absolutePath)) {
                check(!stopped()) { "已取消" }
                val destination = File(target.parentFile, path)
                if (destination.exists()) continue
                try {
                    var current = BookDocument(parentId, "", true)
                    for (part in path.split('/')) {
                        check(current.directory)
                        val parent = current.id
                        val children = directories.getOrPut(parent) {
                            buildMap {
                                visitChildren(uri, parent, stopped) { put(it.name, it) }
                            }
                        }
                        current = checkNotNull(children[part])
                    }
                    if (current.directory) continue
                    destination.parentFile?.mkdirs()
                    copy(DocumentsContract.buildDocumentUriUsingTree(uri, current.id), destination, 32L * 1024 * 1024)
                } catch (_: Exception) {
                    destination.delete()
                    check(!stopped()) { "已取消" }
                }
            }
        }
        return
    }
    val root = DocumentsContract.getDocumentId(uri)
    val pending = ArrayDeque<Pair<String, File>>()
    pending.add(root to target)
    val seen = hashSetOf(root)
    while (pending.isNotEmpty()) {
        check(!stopped()) { "已取消" }
        val (id, folder) = pending.removeLast()
        check(folder.mkdir())
        visitChildren(uri, id, stopped) { child ->
            val name = child.name
            require(name.isNotBlank() && name != "." && name != ".." && '/' !in name && '\\' !in name)
            require(seen.add(child.id) && seen.size <= 10001)
            val file = File(folder, name)
            require(!file.exists())
            if (child.directory) pending.add(child.id to file)
            else copy(DocumentsContract.buildDocumentUriUsingTree(uri, child.id), file)
        }
    }
    check(!stopped()) { "已取消" }
}

data class FolderProgress(val done: Int = 0, val total: Int = 0, val current: String = "", val stopping: Boolean = false, val saving: Boolean = false)

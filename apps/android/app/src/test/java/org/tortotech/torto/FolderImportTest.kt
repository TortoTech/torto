package org.tortotech.torto

import org.junit.Assert.*
import org.junit.Test

class FolderImportTest {
    @Test fun defaultsAndSavedGroups() {
        assertEquals(listOf("EPUB", "PDF"), folderFormats(null))
        assertEquals(listOf("EPUB", "PDF"), folderFormats(setOf("obsolete")))
        assertEquals(listOf("PDF", "TXT"), folderFormats(setOf("TXT", "PDF", "old")))
        assertEquals(setOf(".mobi", ".azw", ".azw3"), bookSuffixes(listOf("MOBI/AZW/AZW3")))
    }

    @Test fun markdownScanOnlyPicksDocumentsAndNamedPackages() {
        val scan = scanBookTree("root", listOf("Markdown"), { false }) { _, visit ->
            listOf("a.MD", "b.markdown", "c.mdz", "d.md.zip", "ordinary.zip", "book.fb2.zip").forEach {
                visit(BookDocument(it, it, false))
            }
        }
        assertEquals(listOf("a.MD", "b.markdown", "c.mdz", "d.md.zip"), scan.books.map { it.name })
        assertTrue(scan.books.all { it.parentId == "root" })
    }

    @Test fun recursiveScanSkipsCyclesAndKeepsOtherBranchesAfterAnError() {
        val result = scanBookTree("root", listOf("EPUB", "FB2/FBZ"), { false }) { id, visit ->
            when (id) {
                "root" -> {
                    visit(BookDocument("one", "novel.EPUB", false))
                    visit(BookDocument("two", "novel.pdf", false))
                    visit(BookDocument("sub", "More", true))
                    visit(BookDocument("bad", "Offline", true))
                }
                "sub" -> {
                    visit(BookDocument("one", "duplicate.epub", false))
                    visit(BookDocument("three", "book.FB2.Zip", false))
                    visit(BookDocument("four", "ordinary.zip", false))
                    visit(BookDocument("root", "Loop", true))
                    visit(BookDocument("five", "book.epub.tmp", false))
                }
                else -> throw SecurityException()
            }
        }
        assertEquals(listOf("one", "three"), result.books.map { it.id })
        assertEquals(1, result.unreadable)
        assertEquals("Offline", result.failures.single().name)
        assertEquals("More/book.FB2.Zip", result.books.last().relativeName)
    }

    @Test fun importDraftExcludesPrivateDetailsAndLimitsExamples() {
        val items = (1..20).map { ImportFailure("private/book.EPUB", "error in /path", "import", it) }
        val draft = ImportProblem("20 failed", items, true).draft("Folder")
        assertTrue(draft.contains("#8 EPUB · import"))
        assertFalse(draft.contains("#9"))
        assertFalse(draft.contains("private"))
        assertFalse(draft.contains("/path"))
    }

    @Test fun packageIsOneBookEvenWithEmbeddedBooks() {
        fun scan(formats: List<String>) = scanBookTree("root", formats, { false }) { id, visit ->
            when (id) {
                "root" -> visit(BookDocument("package", "novel.EPUB", true))
                "package" -> {
                    visit(BookDocument("meta", "META-INF", true))
                    visit(BookDocument("embedded", "embedded.pdf", false))
                }
                "meta" -> visit(BookDocument("xml", "container.xml", false))
            }
        }
        assertEquals(listOf("package"), scan(bookFormats).books.map { it.id })
        assertTrue(scan(listOf("PDF")).books.isEmpty())
    }

    @Test fun cancellationStopsTraversal() {
        var cancelled = false
        val result = scanBookTree("root", bookFormats, { cancelled }) { id, visit ->
            assertEquals("root", id)
            visit(BookDocument("sub", "More", true))
            cancelled = true
        }
        assertTrue(result.books.isEmpty())
    }
}

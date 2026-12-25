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

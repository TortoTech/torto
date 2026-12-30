package org.tortotech.torto

import java.util.Locale
import org.junit.Assert.*
import org.junit.Test

class ReadingLanguageTest {
    @Test fun metadataAliasesUseSameScriptHints() {
        for ((a,b) in listOf("deu" to "ger","fra" to "fre","zh-Hant" to "chi","ru" to "rus")) {
            assertEquals(readingLanguage(Locale.forLanguageTag(a)),readingLanguage(Locale.forLanguageTag(b)))
        }
        assertNull(readingLanguage(Locale.ROOT))
    }
}

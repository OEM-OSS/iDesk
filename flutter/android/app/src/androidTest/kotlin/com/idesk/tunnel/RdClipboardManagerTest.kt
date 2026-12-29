package com.idesk.tunnel

import android.content.ClipData
import android.content.ClipDescription
import org.junit.Assert.assertEquals
import org.junit.Test

class RdClipboardManagerTest {
    @Test
    fun onlyAdvertisedRepresentationsAreRead() {
        val item = ClipData.Item("text", "<b>text</b>", null, null)
        fun advertised(vararg types: String) = ClipDescription("label", types).supportedText(item)
        val plain = ClipDescription.MIMETYPE_TEXT_PLAIN
        val html = ClipDescription.MIMETYPE_TEXT_HTML
        assertEquals(null to null, advertised("image/png"))
        assertEquals("text" to null, advertised(plain))
        assertEquals(null to "<b>text</b>", advertised(html))
        assertEquals("text" to "<b>text</b>", advertised(html, plain))
    }
}

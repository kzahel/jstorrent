package org.rstorrent.bootstrap

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ProductTorrentTransferControllerTest {
    private val v1 = "0123456789abcdef".repeat(3).take(40)
    private val v2 = "0123456789abcdef".repeat(4)

    @Test
    fun hybridMagnetReportsBothHashesInLowerCase() {
        val magnet = "magnet:?xt=URN:BTIH:${v1.uppercase()}&xt=urn:btmh:1220${v2.uppercase()}"
        assertEquals(v1, magnetV1(magnet))
        assertEquals(v2, magnetV2(magnet))
    }

    @Test
    fun missingAndNonHexadecimalHashesAreNotReported() {
        assertNull(magnetV1("magnet:?xt=urn:btmh:1220$v2"))
        assertNull(magnetV2("magnet:?xt=urn:btih:$v1"))
        assertNull(magnetV1("magnet:?xt=urn:btih:${"A".repeat(16)}${"Z".repeat(16)}"))
    }
}

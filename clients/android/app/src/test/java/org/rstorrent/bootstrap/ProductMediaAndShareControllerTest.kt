package org.rstorrent.bootstrap

import org.junit.Assert.assertEquals
import org.junit.Test
import org.rstorrent.session.uniffi.FileSelectionView
import org.rstorrent.session.uniffi.FileView
import org.rstorrent.session.uniffi.MediaFileAvailability

class ProductMediaAndShareControllerTest {
    @Test
    fun contentPathNamesTheTorrentFolderExactlyOnce() {
        assertEquals(
            listOf("Show", "one.mkv"),
            completedContentPath("Show", file(listOf("one.mkv"))),
        )
        assertEquals(
            listOf("Show", "one.mkv"),
            completedContentPath("Show", file(listOf("Show", "one.mkv"))),
        )
        assertEquals(listOf("one.mkv"), completedContentPath("one.mkv", file(listOf("one.mkv"))))
    }

    private fun file(path: List<String>) =
        FileView(
            safety = null,
            fileId = "file",
            fileIndex = 0U,
            path = path,
            lengthBytes = "1024",
            torrentOffsetBytes = "0",
            firstPiece = 0U,
            lastPiece = 0U,
            selection = FileSelectionView.NORMAL,
            padding = false,
            doneBytes = "1024",
            verifiedBytes = "1024",
            mediaAvailability = MediaFileAvailability.UNVERIFIED,
        )
}

package org.rstorrent.bootstrap

import java.io.FileNotFoundException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ProductExternalIntakeManagerTest {
    private val unknown = ExternalContentHint("application/octet-stream", pathHasTorrentSuffix = false)

    @Test
    fun contentNeedsOneIndependentSignThatItIsATorrent() {
        val anonymous = ExternalContentMetadata("download.bin", 10, "application/octet-stream")
        assertEquals(
            ExternalMetadataDisposition.Rejected("unsupported_content"),
            classifyExternalContent(anonymous, unknown),
        )

        val accepted =
            listOf(
                anonymous to unknown.copy(announcedMimeType = "Application/X-BitTorrent"),
                anonymous to unknown.copy(pathHasTorrentSuffix = true),
                anonymous to unknown.copy(pickedInApp = true),
                anonymous.copy(providerMimeType = "application/x-bittorrent") to unknown,
                anonymous.copy(displayLabel = "linux.TORRENT") to unknown,
            )
        for ((metadata, hint) in accepted) {
            assertEquals(
                ExternalMetadataDisposition.Accepted(metadata.displayLabel, 10),
                classifyExternalContent(metadata, hint),
            )
        }
    }

    @Test
    fun aDirectoryIsRejectedEvenWhenTheIntentLooksLikeATorrent() {
        assertEquals(
            ExternalMetadataDisposition.Rejected("directory"),
            classifyExternalContent(
                ExternalContentMetadata("x.torrent", null, "vnd.android.document/directory"),
                unknown.copy(pathHasTorrentSuffix = true, pickedInApp = true),
            ),
        )
    }

    @Test
    fun onlyProviderFailuresCanBeRetried() {
        val retryable =
            mapOf(
                SecurityException() to "permission",
                FileNotFoundException() to "provider_missing",
                TorrentSourceReadTimeoutException() to "timeout",
            )
        for ((error, reason) in retryable) {
            assertTrue(isRetryableExternalFailure(error))
            assertEquals(reason, externalFailureReason(error))
        }
        val terminal =
            mapOf(
                EmptyTorrentSourceException() to "empty",
                OversizedTorrentSourceException() to "oversized",
                IllegalStateException("engine") to "invalid_or_engine_failure",
            )
        for ((error, reason) in terminal) {
            assertFalse(isRetryableExternalFailure(error))
            assertEquals(reason, externalFailureReason(error))
        }
    }
}

package org.rstorrent.bootstrap

import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.rstorrent.bootstrap.uniffi.SafStorageFailureKind

class ProductDataResetControllerTest {
    private val torrentId = "t1-${"a".repeat(32)}"
    private val journal =
        ProductDataResetJournal.capture(true, listOf(torrentId, "t1-${"b".repeat(32)}"), emptyList())

    @Test
    fun retryResumesTheFailedTorrentButNotALaterPhase() {
        val failedTorrent =
            journal.copy(failure = ProductDataResetFailure("torrent_timeout", "late", torrentId))
        val resumed = requireNotNull(failedTorrent.resumedAfterFailure())
        assertEquals(journal.copy(retryCurrentTorrent = true), resumed)
        resumed.validate()

        val failedProfile =
            journal.copy(
                phase = ProductDataResetPhase.RESETTING_PROFILE,
                nextTorrentIndex = 2,
                failure = ProductDataResetFailure("internal_failure", "profile"),
            )
        assertEquals(failedProfile.copy(failure = null), failedProfile.resumedAfterFailure())
        assertNull(journal.resumedAfterFailure())
    }

    @Test
    fun keepingRemainingFilesOnlyDowngradesAFailedDeletion() {
        val failed =
            journal.copy(failure = ProductDataResetFailure("provider_refused", "denied", torrentId))
        val resumed = requireNotNull(failed.resumedKeepingRemainingFiles())
        assertTrue(resumed.downgradedToKeep)
        assertTrue(resumed.retryCurrentTorrent)
        assertNull(resumed.failure)
        resumed.validate()

        assertNull(journal.resumedKeepingRemainingFiles())
        assertNull(failed.copy(deleteRemainingData = false).resumedKeepingRemainingFiles())
        assertNull(
            failed
                .copy(
                    phase = ProductDataResetPhase.RELEASING_ROOTS,
                    nextTorrentIndex = 2,
                ).resumedKeepingRemainingFiles(),
        )
    }

    @Test
    fun failureDetailStaysWithinTheJournalBoundWithoutSplittingACharacter() {
        val limit = ProductDataResetJournal.MAX_FAILURE_DETAIL_BYTES
        val exact = "a".repeat(limit)
        assertEquals(exact, boundedDataResetDetail(exact))
        assertEquals(exact, boundedDataResetDetail(exact + "b"))

        // The four-byte character would straddle the limit, so it is dropped whole.
        val prefix = "a".repeat(limit - 3)
        assertEquals(prefix, boundedDataResetDetail(prefix + "\uD83D\uDCC1" + "tail"))
    }

    @Test
    fun failureCodesSatisfyTheJournalContract() {
        val timeout =
            runBlocking {
                runCatching { withTimeout(1) { kotlinx.coroutines.awaitCancellation() } }
            }.exceptionOrNull()
        assertTrue(timeout is TimeoutCancellationException)
        val codes =
            listOf(
                SafStorageRequestException(SafStorageFailureKind.GRANT_UNAVAILABLE, "x") to
                    "grant_unavailable",
                requireNotNull(timeout) to "torrent_timeout",
                SecurityException() to "security_rejected",
                IllegalArgumentException() to "unsafe_state",
                IllegalStateException() to "operation_failed",
                RuntimeException() to "internal_failure",
            )
        for ((error, code) in codes) {
            assertEquals(code, dataResetFailureCode(error))
            journal.copy(failure = ProductDataResetFailure(code, "detail", torrentId)).validate()
        }
    }
}

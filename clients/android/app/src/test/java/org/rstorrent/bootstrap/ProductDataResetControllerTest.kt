package org.rstorrent.bootstrap

import android.content.Context
import java.util.ArrayDeque
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.coroutines.CoroutineContext
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.rstorrent.bootstrap.uniffi.AndroidApplicationClient
import org.rstorrent.bootstrap.uniffi.NoHandle
import org.rstorrent.bootstrap.uniffi.SafStorageFailureKind
import org.rstorrent.session.uniffi.ActiveSeedLimit
import org.rstorrent.session.uniffi.ClientSettings
import org.rstorrent.session.uniffi.Command
import org.rstorrent.session.uniffi.EncryptionPolicy
import org.rstorrent.session.uniffi.FileSafetyPreset
import org.rstorrent.session.uniffi.FileSafetySettings
import org.rstorrent.session.uniffi.HttpsServerAuthenticationPolicy
import org.rstorrent.session.uniffi.ListenerPolicy
import org.rstorrent.session.uniffi.PortMappingPolicy
import org.rstorrent.session.uniffi.ResponseEnvelope
import org.rstorrent.session.uniffi.ResponseOutcome
import org.rstorrent.session.uniffi.SeedStopLimit
import org.rstorrent.session.uniffi.ServiceSnapshot
import org.rstorrent.session.uniffi.StorageSettingsSnapshot
import org.rstorrent.session.uniffi.TransferRateLimit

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

    @Test
    fun clearAllDataIsIgnoredOnceStoppedOrCancelled() = runBlocking {
        val fixture = ResetFixture()
        try {
            fixture.stopped.set(true)
            fixture.controller.clearAllData(deleteDownloadedFiles = true)
            fixture.dispatcher.runAll()

            assertFalse(fixture.controller.isActive)
            assertEquals(0, fixture.lifecycleRefreshes)
            assertTrue(fixture.persistedJournals.isEmpty())
            assertTrue(fixture.errors.isEmpty())
        } finally {
            fixture.scope.cancel()
        }
    }

    @Test
    fun cancelAndJoinRetiresInFlightAdmissionBeforePersistingOrDriving() = runBlocking {
        val fixture = ResetFixture()
        val snapshotEntered = CompletableDeferred<Unit>()
        val snapshotGate = CompletableDeferred<ResponseEnvelope>()
        fixture.dispatchHandler = {
            snapshotEntered.complete(Unit)
            snapshotGate.await()
        }
        try {
            fixture.controller.clearAllData(deleteDownloadedFiles = false)
            fixture.dispatcher.runAll()
            assertTrue(fixture.controller.isActive)
            assertTrue(snapshotEntered.isCompleted)

            val cancelling =
                async(start = CoroutineStart.UNDISPATCHED) { fixture.controller.cancelAndJoin() }
            fixture.dispatcher.runAll()
            cancelling.await()

            assertFalse(fixture.controller.isActive)
            assertTrue(fixture.persistedJournals.isEmpty())
            assertEquals(0, fixture.reopenCalls)
            assertEquals(0, fixture.closeCalls)
            assertTrue(fixture.errors.isEmpty())

            // A later clearAllData or resumeDataReset after shutdown is also ignored.
            fixture.controller.clearAllData(deleteDownloadedFiles = false)
            fixture.controller.resumeDataReset(journal)
            fixture.dispatcher.runAll()
            assertFalse(fixture.controller.isActive)
            assertTrue(fixture.persistedJournals.isEmpty())
        } finally {
            fixture.scope.cancel()
        }
    }

    @Test
    fun cancelAndJoinBeforeAdmissionStartsClearsActiveWithoutRunning() = runBlocking {
        val fixture = ResetFixture()
        fixture.clientReady = CompletableDeferred()
        try {
            fixture.controller.clearAllData(deleteDownloadedFiles = true)
            val cancelling =
                async(start = CoroutineStart.UNDISPATCHED) { fixture.controller.cancelAndJoin() }
            fixture.dispatcher.runAll()
            cancelling.await()

            fixture.clientReady.complete(Unit)
            fixture.dispatcher.runAll()

            assertFalse(fixture.controller.isActive)
            assertTrue(fixture.persistedJournals.isEmpty())
            assertTrue(fixture.errors.isEmpty())
        } finally {
            fixture.scope.cancel()
        }
    }

    @Test
    fun cancelAndJoinJoinsDriveJobStartedByAdmission() = runBlocking {
        val fixture = ResetFixture()
        val closeEntered = CompletableDeferred<Unit>()
        val closeGate = CompletableDeferred<Unit>()
        fixture.onCloseProductApplication = {
            closeEntered.complete(Unit)
            withContext(NonCancellable) { closeGate.await() }
        }
        try {
            fixture.controller.clearAllData(deleteDownloadedFiles = false)
            fixture.dispatcher.runAll()
            assertEquals(1, fixture.persistedJournals.size)
            assertTrue(closeEntered.isCompleted)

            val cancelling =
                async(start = CoroutineStart.UNDISPATCHED) { fixture.controller.cancelAndJoin() }
            fixture.dispatcher.runAll()
            assertFalse(cancelling.isCompleted)

            closeGate.complete(Unit)
            fixture.dispatcher.runAll()
            cancelling.await()

            // Persisted journal stays clean (no spurious failure recorded on shutdown cancel).
            assertNull(fixture.persistedJournals.last().failure)
            assertTrue(fixture.errors.isEmpty())
        } finally {
            fixture.scope.cancel()
        }
    }

    @Test
    fun normalAdmissionFailureResetsActiveAndReportsError() = runBlocking {
        val fixture = ResetFixture()
        fixture.rootRegistryState =
            ProductSafRootRegistryState(
                roots = emptyList(),
                selectionCandidate = "content://example/tree",
            )
        try {
            fixture.controller.clearAllData(deleteDownloadedFiles = false)
            fixture.dispatcher.runAll()

            assertFalse(fixture.controller.isActive)
            assertEquals(2, fixture.lifecycleRefreshes)
            assertEquals(1, fixture.errors.size)
            assertTrue(fixture.persistedJournals.isEmpty())
        } finally {
            fixture.scope.cancel()
        }
    }

    private class ResetFixture {
        val dispatcher = QueuedDispatcher()
        val scope = CoroutineScope(SupervisorJob() + dispatcher)
        val state = MutableStateFlow(ProductState())
        var clientReady = CompletableDeferred(Unit)
        val stopped = AtomicBoolean(false)
        var lifecycleRefreshes = 0
        var reopenCalls = 0
        var closeCalls = 0
        var rootRegistryState = ProductSafRootRegistryState()
        val persistedJournals = mutableListOf<ProductDataResetJournal>()
        val errors = mutableListOf<Throwable>()
        var onCloseProductApplication: suspend () -> Unit = {}
        var dispatchHandler: suspend (Command) -> ResponseEnvelope = {
            ResponseEnvelope(
                version = 1U.toUShort(),
                requestId = "req-1",
                revision = "1",
                result = null,
                outcome = ResponseOutcome.Success(emptySnapshot()),
            )
        }
        val fakeClient =
            object : AndroidApplicationClient(NoHandle) {
                override suspend fun stopChromeosCompanion() = Unit
            }
        val lifecycleCoordinator =
            ProductLifecycleCoordinator(
                scope = scope,
                clockMillis = { 0L },
                initialPreferences = ProductLifecyclePreferences(),
                initialNotificationEligible = false,
                onDecision = {},
            )
        val host =
            object : ProductServiceHost {
                override val context: Context get() = error("unused in unit test")
                override val scope: CoroutineScope get() = this@ResetFixture.scope
                override val mutableState: MutableStateFlow<ProductState> get() = state
                override val client: AndroidApplicationClient get() = fakeClient
                override val clientOpen: Boolean get() = true
                override val clientReady get() = this@ResetFixture.clientReady
                override val stopped: Boolean get() = this@ResetFixture.stopped.get()
                override val dataResetActive: Boolean get() = controller.isActive
                override val notifications: AndroidNotificationCoordinator get() = error("unused")
                override val lifecycle: ProductLifecycleCoordinator get() = lifecycleCoordinator
                override val interactionLeaseCount: Int get() = 0

                override fun rejectMutationDuringDataReset(): Boolean = controller.isActive

                override fun reportError(error: Throwable) {
                    errors += error
                }

                override fun nextRequestId(): String = "req-test"

                override fun currentSafRootForAdd(): String? = null

                override fun dispatch(command: Command) = error("unused")

                override suspend fun dispatchAwait(command: Command) {
                    dispatchForResponse(command)
                }

                override suspend fun dispatchForResponse(
                    command: Command,
                    expectedRevision: String?,
                    dataResetOwner: Boolean,
                ): ResponseEnvelope = dispatchHandler(command)

                override suspend fun <T> withProductCommand(mutation: suspend () -> T): T =
                    mutation()

                override suspend fun awaitProductCommands() = Unit
            }
        val transfers = ProductTorrentTransferController(host) { _, _, _ -> false }
        val saf = ProductSafStorageController(host, transfers) {}
        val settings = ProductSettingsAndNetworkController(host, AtomicBoolean(false)) {}
        val companion = ProductCompanionController(host, saf, settings)
        val controller: ProductDataResetController =
            ProductDataResetController(
                host = host,
                saf = saf,
                companion = companion,
                settings = settings,
                refreshLifecycleInteractions = { lifecycleRefreshes++ },
                reopenProductApplication = { reopenCalls++ },
                closeProductApplication = {
                    closeCalls++
                    onCloseProductApplication()
                },
                withRootRegistry = { read -> read(rootRegistryState) },
                persistJournal = { persistedJournals += it },
                logInfo = {},
                logError = { _, _ -> },
            )
    }

    private class QueuedDispatcher : CoroutineDispatcher() {
        private val queue = ArrayDeque<Runnable>()

        override fun dispatch(context: CoroutineContext, block: Runnable) {
            queue.addLast(block)
        }

        fun runAll() {
            while (queue.isNotEmpty()) queue.removeFirst().run()
        }
    }

    companion object {
        private fun emptySnapshot(): ServiceSnapshot =
            ServiceSnapshot(
                profileId = "default",
                revision = "1",
                storage = StorageSettingsSnapshot(emptyList(), null, true, true),
                clientSettings =
                    ClientSettings(
                        fileSafety = FileSafetySettings(true, FileSafetyPreset.RECOMMENDED, emptyList(), true),
                        listener = ListenerPolicy.Disabled,
                        preferredListenPort = 6_881U.toUShort(),
                        portMapping = PortMappingPolicy.DISABLED,
                        peerConnectionLimit = 200U,
                        uploadSlots = 8U.toUShort(),
                        activeDownloads = 3U.toUShort(),
                        activeSeeds = ActiveSeedLimit.Limited(5U.toUShort()),
                        shareRatioLimitPercent = 200U,
                        finishedDownloadRatioLimitPercent = 700U,
                        finishedTimeLimitSeconds = 86_400U,
                        seedStopRatioPercent = SeedStopLimit.Off,
                        seedStopTimeSeconds = SeedStopLimit.Off,
                        uploadRateLimit = TransferRateLimit.Unlimited,
                        downloadRateLimit = TransferRateLimit.Unlimited,
                        encryption = EncryptionPolicy.ALLOW,
                        ipv6Enabled = true,
                        dhtEnabled = true,
                        peerExchangeEnabled = true,
                        trackerHttpsServerAuthentication = HttpsServerAuthenticationPolicy.SYSTEM_TRUST,
                    ),
                torrents = emptyList(),
            )
    }
}

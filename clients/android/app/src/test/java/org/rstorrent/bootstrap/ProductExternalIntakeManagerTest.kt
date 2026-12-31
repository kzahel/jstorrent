package org.rstorrent.bootstrap

import android.content.Context
import java.io.FileNotFoundException
import java.util.ArrayDeque
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.coroutines.CoroutineContext
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.rstorrent.bootstrap.uniffi.AndroidApplicationClient
import org.rstorrent.session.uniffi.AddTorrentDisposition
import org.rstorrent.session.uniffi.AddTorrentResult
import org.rstorrent.session.uniffi.ClientSettings
import org.rstorrent.session.uniffi.Command
import org.rstorrent.session.uniffi.CommandResult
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
import org.rstorrent.session.uniffi.ActiveSeedLimit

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

    @Test
    fun queuedRootAvailabilityCallbackDoesNotSubmitAfterClose() = runBlocking {
        val fixture = IntakeFixture()
        try {
            assertTrue(
                fixture.manager.holdForStorageRoot(
                    ExternalIntakeKind.MAGNET,
                    listOf(MAGNET_A),
                    awaitFileSelection = false,
                ),
            )
            fixture.dispatcher.runAll()
            assertEquals(0, fixture.dispatchedCommands.size)

            fixture.safRoot = "root-1"
            // Queue the SAF callback on the dispatcher before close() runs.
            fixture.manager.rootAvailabilityChanged(true)

            val closing = async(start = CoroutineStart.UNDISPATCHED) { fixture.manager.close() }
            fixture.dispatcher.runAll()
            closing.await()

            // A callback arriving after close() is also ignored.
            fixture.manager.rootAvailabilityChanged(true)
            fixture.dispatcher.runAll()

            assertTrue(fixture.dispatchedCommands.isEmpty())
            assertFalse(
                fixture.manager.holdForStorageRoot(
                    ExternalIntakeKind.MAGNET,
                    listOf(MAGNET_B),
                    awaitFileSelection = false,
                ),
            )
        } finally {
            fixture.scope.cancel()
        }
    }

    @Test
    fun closingAnActiveSubmissionDoesNotScheduleNextHeldAddFromFinally() = runBlocking {
        val fixture = IntakeFixture()
        val firstDispatchEntered = CompletableDeferred<Unit>()
        val firstDispatchRelease = CompletableDeferred<ResponseEnvelope>()
        fixture.dispatchHandler = { command ->
            fixture.dispatchedCommands += command
            firstDispatchEntered.complete(Unit)
            firstDispatchRelease.await()
        }
        try {
            assertTrue(
                fixture.manager.holdForStorageRoot(
                    ExternalIntakeKind.MAGNET,
                    listOf(MAGNET_A, MAGNET_B),
                    awaitFileSelection = false,
                ),
            )
            fixture.dispatcher.runAll()

            fixture.safRoot = "root-1"
            fixture.manager.rootAvailabilityChanged(true)
            fixture.dispatcher.runAll()
            assertTrue(firstDispatchEntered.isCompleted)
            assertEquals(1, fixture.dispatchedCommands.size)

            val closing = async(start = CoroutineStart.UNDISPATCHED) { fixture.manager.close() }
            fixture.dispatcher.runAll()
            closing.await()

            // Cancelling the first held submission must not drain the second one.
            assertEquals(1, fixture.dispatchedCommands.size)
        } finally {
            fixture.scope.cancel()
        }
    }

    @Test
    fun rootAvailabilityBeforeCloseSubmitsHeldMagnet() = runBlocking {
        val fixture = IntakeFixture()
        try {
            assertTrue(
                fixture.manager.holdForStorageRoot(
                    ExternalIntakeKind.MAGNET,
                    listOf(MAGNET_A),
                    awaitFileSelection = true,
                ),
            )
            fixture.dispatcher.runAll()
            assertTrue(fixture.dispatchedCommands.isEmpty())

            fixture.safRoot = "root-1"
            fixture.manager.rootAvailabilityChanged(true)
            fixture.dispatcher.runAll()

            assertEquals(1, fixture.dispatchedCommands.size)
            assertTrue(fixture.dispatchedCommands.single() is Command.AddMagnet)
        } finally {
            fixture.scope.cancel()
        }
    }

    private class IntakeFixture {
        val dispatcher = QueuedDispatcher()
        val scope = CoroutineScope(SupervisorJob() + dispatcher)
        val state = MutableStateFlow(ProductState())
        val clientReady = CompletableDeferred(Unit)
        val stopped = AtomicBoolean(false)
        @Volatile var safRoot: String? = null
        val dispatchedCommands = mutableListOf<Command>()
        var dispatchHandler: suspend (Command) -> ResponseEnvelope = { command ->
            dispatchedCommands += command
            ResponseEnvelope(
                version = 1U.toUShort(),
                requestId = "req-1",
                revision = "1",
                result =
                    CommandResult.AddTorrent(
                        AddTorrentResult(
                            torrentId = "t1-${"a".repeat(32)}",
                            disposition = AddTorrentDisposition.Added,
                            resultingRevision = "1",
                        ),
                    ),
                outcome = ResponseOutcome.Success(emptySnapshot()),
            )
        }
        val host =
            object : ProductServiceHost {
                override val context: Context get() = error("unused in unit test")
                override val scope: CoroutineScope get() = this@IntakeFixture.scope
                override val mutableState: MutableStateFlow<ProductState> get() = state
                override val client: AndroidApplicationClient get() = error("unused in unit test")
                override val clientOpen: Boolean get() = true
                override val clientReady get() = this@IntakeFixture.clientReady
                override val stopped: Boolean get() = this@IntakeFixture.stopped.get()
                override val dataResetActive: Boolean get() = false
                override val notifications: AndroidNotificationCoordinator get() = error("unused")
                override val lifecycle: ProductLifecycleCoordinator get() = error("unused")
                override val interactionLeaseCount: Int get() = 0

                override fun rejectMutationDuringDataReset(): Boolean = false

                override fun reportError(error: Throwable) {
                    throw AssertionError("unexpected error", error)
                }

                override fun nextRequestId(): String = "req-test"

                override fun currentSafRootForAdd(): String? = safRoot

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
        val manager =
            ProductExternalIntakeManager(
                host = host,
                transfers = transfers,
                clockMillis = { 0L },
                logLine = {},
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
        private const val MAGNET_A = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567"
        private const val MAGNET_B = "magnet:?xt=urn:btih:fedcba9876543210fedcba9876543210fedcba98"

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

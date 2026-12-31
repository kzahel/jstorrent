package org.rstorrent.bootstrap

import android.content.Context
import android.content.Intent
import android.os.Handler
import android.os.Looper
import android.util.Log
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.rstorrent.bootstrap.uniffi.AndroidApplicationClient
import org.rstorrent.bootstrap.uniffi.AndroidViewSubscription
import org.rstorrent.session.uniffi.ActiveSeedLimit
import org.rstorrent.session.uniffi.CatalogPageRequest
import org.rstorrent.session.uniffi.ClientSettings
import org.rstorrent.session.uniffi.ClientSettingsApplicationState
import org.rstorrent.session.uniffi.ClientSettingsRuntimeView
import org.rstorrent.session.uniffi.Command
import org.rstorrent.session.uniffi.DeliveryPolicy
import org.rstorrent.session.uniffi.EncryptionPolicy
import org.rstorrent.session.uniffi.FileSafetyPreset
import org.rstorrent.session.uniffi.FileSafetySettings
import org.rstorrent.session.uniffi.HttpsServerAuthenticationPolicy
import org.rstorrent.session.uniffi.ListenerPolicy
import org.rstorrent.session.uniffi.ListenerStatus
import org.rstorrent.session.uniffi.PortMappingPolicy
import org.rstorrent.session.uniffi.RemovalDataPolicy
import org.rstorrent.session.uniffi.SeedStopLimit
import org.rstorrent.session.uniffi.SubscriptionSpec
import org.rstorrent.session.uniffi.TorrentState
import org.rstorrent.session.uniffi.TrackerView
import org.rstorrent.session.uniffi.TransferRateLimit
import org.rstorrent.session.uniffi.ViewPatch
import org.rstorrent.session.uniffi.ViewProjection
import org.rstorrent.session.uniffi.ViewSelector
import org.rstorrent.session.uniffi.ViewSnapshot
import org.rstorrent.session.uniffi.ViewUpdatePayload

private const val TAG = "RSTorrentProduct"
private const val PRODUCT_QUOTA_RESTART_DELAY_MILLIS = 3_000L

/**
 * Debug-only entry points for evidence runners and instrumentation. Every public
 * entry checks that the build is debuggable; production paths only retire what a
 * test started.
 */
internal class ProductServiceTestHarness(
    private val host: ProductServiceHost,
    private val transfers: ProductTorrentTransferController,
    private val media: ProductMediaAndShareController,
    private val settings: ProductSettingsAndNetworkController,
    private val diagnostics: () -> ProductEngineDiagnostics,
    private val captureResources: () -> ProductEngineService.ResourceSnapshot,
) {
    private val context: Context
        get() = host.context
    private val scope = host.scope
    private val mutableState = host.mutableState
    private val client: AndroidApplicationClient
        get() = host.client

    private val productQuotaRestartEvidenceArmed = AtomicBoolean(false)
    private val trackerEvidence =
        TrackerEvidenceSession(
            scope = scope,
            clientReady = host.clientReady,
            clientOpen = { host.clientOpen },
            stopped = { host.stopped },
            subscribe = { spec -> client.subscribe(spec) },
            reportError = host::reportError,
        )

    fun addMagnetWithTrackerPolicyForTest(
        magnet: String,
        policyName: String,
        startContent: Boolean,
    ) {
        check(ProductSafDocuments.isDebuggable(context)) {
            "tracker authentication injection is debug-only"
        }
        val storageRoot = host.currentSafRootForAdd()
        if (storageRoot == null) {
            mutableState.update { it.copy(error = ProductError.Code.SELECT_DOWNLOAD_FOLDER) }
            return
        }
        val policy =
            when (policyName) {
                "system_trust" -> HttpsServerAuthenticationPolicy.SYSTEM_TRUST
                "disabled" -> HttpsServerAuthenticationPolicy.DISABLED
                else -> error("unknown tracker HTTPS authentication policy")
            }
        val v1InfoHash = magnetV1(magnet)
        scope.launch {
            try {
                host.clientReady.await()
                host.dispatchAwait(
                    Command.UpdateClientSettings(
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
                            trackerHttpsServerAuthentication = policy,
                        ).asPatch(),
                    ),
                )
                awaitTrackerPolicy(policy)
                val torrentId = transfers.dispatchAddAwait(
                    Command.AddMagnet(
                        magnet.trim(),
                        storageRoot,
                        startContent,
                        false,
                        emptyList(),
                    ),
                    v1InfoHash,
                )
                subscribeTrackerEvidenceForTest(torrentId)
            } catch (error: Throwable) {
                host.reportError(error)
            }
        }
    }

    fun addMagnetWithEncryptionPolicyForTest(
        magnet: String,
        policyName: String,
        skipFiles: List<UInt>,
    ) {
        check(ProductSafDocuments.isDebuggable(context)) {
            "peer encryption injection is debug-only"
        }
        val storageRoot = host.currentSafRootForAdd()
        if (storageRoot == null) {
            mutableState.update { it.copy(error = ProductError.Code.SELECT_DOWNLOAD_FOLDER) }
            return
        }
        val policy =
            when (policyName) {
                "disabled" -> EncryptionPolicy.DISABLED
                "allow" -> EncryptionPolicy.ALLOW
                "prefer" -> EncryptionPolicy.PREFER
                "required" -> EncryptionPolicy.REQUIRED
                else -> error("unknown peer encryption policy")
            }
        scope.launch {
            try {
                host.clientReady.await()
                host.dispatchAwait(
                    Command.UpdateClientSettings(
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
                            encryption = policy,
                            ipv6Enabled = true,
                            dhtEnabled = true,
                            peerExchangeEnabled = true,
                            trackerHttpsServerAuthentication =
                                HttpsServerAuthenticationPolicy.SYSTEM_TRUST,
                        ).asPatch(),
                    ),
                )
                awaitEncryptionPolicy(policy)
                transfers.dispatchAddAwait(
                    Command.AddMagnet(magnet.trim(), storageRoot, true, false, skipFiles),
                    magnetV1(magnet),
                )
            } catch (error: Throwable) {
                host.reportError(error)
            }
        }
    }

    fun exerciseProductLifecycleForTest(mode: String) {
        check(ProductSafDocuments.isDebuggable(context)) {
            "product lifecycle evidence is debug-only"
        }
        when (mode) {
            "observe" -> Unit
            "enable_background" -> settings.setBackgroundDownloadsEnabled(true)
            "disable_background" -> settings.setBackgroundDownloadsEnabled(false)
            "enable_seeding" -> settings.setKeepSeedingInBackground(true)
            "disable_seeding" -> settings.setKeepSeedingInBackground(false)
            else -> error("unknown product lifecycle evidence mode")
        }
        val lifecycle = host.lifecycle.snapshot()
        val product = mutableState.value
        val resources = captureResources()
        Log.i(
            TAG,
            "lifecycle_evidence mode=$mode " +
                "background=${product.lifecycle.backgroundDownloadsEnabled} " +
                "effective=${product.lifecycle.effectiveBackgroundDownloads} " +
                "keep_seeding=${product.lifecycle.keepSeedingEnabled} " +
                "foreground=${resources.foreground} admitted=${resources.backgroundAdmitted} " +
                "revision=${lifecycle?.revision ?: 0} " +
                "deadline=${lifecycle?.scheduledDeadlineMillis ?: "none"} " +
                "reason=${product.lifecycle.reason ?: "none"}",
        )
    }

    fun armProductQuotaRestartEvidenceForTest() {
        check(ProductSafDocuments.isDebuggable(context)) {
            "product quota restart evidence is debug-only"
        }
        productQuotaRestartEvidenceArmed.set(true)
        Log.i(TAG, "product_quota_restart armed=true")
    }

    /** Restarts the service after its quota expires, when a test armed it. */
    fun scheduleQuotaRestartIfArmed() {
        if (productQuotaRestartEvidenceArmed.compareAndSet(true, false)) {
            scheduleProductQuotaRestartEvidence()
        }
    }

    private fun scheduleProductQuotaRestartEvidence() {
        val application = context.applicationContext
        Handler(Looper.getMainLooper()).postDelayed(
            {
                val outcome =
                    runCatching {
                        application.startForegroundService(
                            Intent(application, ProductEngineService::class.java),
                        )
                        "accepted"
                    }.fold(
                        onSuccess = { it },
                        onFailure = { failure ->
                            "rejected_${failure.javaClass.simpleName}"
                        },
                    )
                Log.i(TAG, "product_quota_restart outcome=$outcome")
            },
            PRODUCT_QUOTA_RESTART_DELAY_MILLIS,
        )
    }

    fun exerciseTorrentActionForTest(
        torrentId: String,
        action: String,
    ) {
        check(ProductSafDocuments.isDebuggable(context)) {
            "torrent lifecycle injection is debug-only"
        }
        scope.launch {
            try {
                host.clientReady.await()
                when {
                    action.startsWith("download_file:") -> {
                        val fileIndex =
                            action.substringAfter(':').toUIntOrNull()
                                ?: error("download-file action has an invalid index")
                        host.dispatchAwait(Command.DownloadFiles(torrentId, listOf(fileIndex)))
                    }
                    action.startsWith("play_file:") -> {
                        val fileIndex =
                            action.substringAfter(':').toUIntOrNull()
                                ?: error("play-file action has an invalid index")
                        media.startMediaPlayback(torrentId, fileIndex, "Controlled media")
                    }
                    action.startsWith("seek_media:") -> {
                        val positionMillis =
                            action.substringAfter(':').toLongOrNull()?.takeIf { it >= 0L }
                                ?: error("media-seek action has an invalid position")
                        withContext(Dispatchers.Main.immediate) {
                            context.startActivity(
                                PlayerActivity.controlIntent(
                                    context,
                                    positionMillis,
                                ),
                            )
                        }
                    }
                    action == "close_media" ->
                        withContext(Dispatchers.Main.immediate) {
                            context.startActivity(
                                PlayerActivity.controlIntent(
                                    context,
                                    positionMillis = null,
                                ),
                            )
                        }
                    action == "pause" -> host.dispatchAwait(Command.Pause(torrentId))
                    action == "resume" -> host.dispatchAwait(Command.Resume(torrentId))
                    action == "observe" -> {
                        val torrent =
                            withTimeout(10_000) {
                                while (true) {
                                    mutableState.value.torrents[torrentId]?.let {
                                        return@withTimeout it
                                    }
                                    delay(25)
                                }
                                error("unreachable")
                            }
                        Log.i(
                            TAG,
                            "torrent_state torrent=$torrentId state=${torrent.state} " +
                                "operational=${torrent.operationalState} " +
                                "progress=${torrent.progress.reason}",
                        )
                    }
                    action == "observe_incoming" -> {
                        val snapshot = withTimeout(10_000) { client.incomingPeerSnapshot() }
                        if (snapshot == null) {
                            Log.i(TAG, "incoming_peer_snapshot torrent=$torrentId available=false")
                        } else {
                            val counts = snapshot.rejectionCounts.joinToString(",") { "${it.reason}:${it.count}" }
                            val recent = snapshot.recentRejections.joinToString(",") { "${it.reason}:${it.infoHash ?: "none"}" }
                            Log.i(TAG, "incoming_peer_snapshot torrent=$torrentId available=true " +
                                "port=${snapshot.listenPort} registrations=${snapshot.registrations} " +
                                "pending=${snapshot.pending} established=${snapshot.established} " +
                                "payload=${snapshot.payloadBytesSent} rejections=$counts " +
                                "recent=$recent counts_truncated=${snapshot.rejectionCountsTruncated} " +
                                "recent_truncated=${snapshot.recentRejectionsTruncated}")
                        }
                    }
                    action == "force_recheck" -> forceRecheckAndAwaitForTest(torrentId)
                    action == "remove" ->
                        host.dispatchAwait(
                            Command.RemoveTorrent(
                                torrentId,
                                RemovalDataPolicy.DELETE_DATA,
                            ),
                        )
                    action == "enable_upload" -> {
                        diagnostics().awaitIpv6Policy(null)
                        host.dispatchAwait(
                            Command.UpdateClientSettings(
                                clientSettingsPatch(
                                    listener = ListenerPolicy.FixedLocalNetwork(6_881U.toUShort()),
                                    preferredListenPort = 6_881U.toUShort(),
                                    portMapping = PortMappingPolicy.DISABLED,
                                ),
                            ),
                        )
                        awaitFixedListener(6_881U.toUShort())
                    }
                    else -> error("unknown torrent lifecycle action")
                }
                Log.i(TAG, "torrent_action_completed torrent=$torrentId action=$action")
            } catch (error: Throwable) {
                host.reportError(error)
            }
        }
    }

    private suspend fun awaitFixedListener(port: UShort): ClientSettingsRuntimeView {
        val subscription =
            client.subscribe(
                SubscriptionSpec(
                    ViewSelector.TorrentList,
                    ViewProjection.SUMMARY,
                    DeliveryPolicy(0U, 256U * 1024U),
                    null,
                    null,
                ),
            )
        try {
            return withTimeout(10_000) {
                while (true) {
                    val update = subscription.nextUpdate() ?: error("settings view closed")
                    val settings =
                        when (val payload = update.payload) {
                            is ViewUpdatePayload.Snapshot ->
                                (payload.snapshot as? ViewSnapshot.TorrentList)?.clientSettings
                            is ViewUpdatePayload.Patch ->
                                (payload.patch as? ViewPatch.TorrentList)?.clientSettings
                            is ViewUpdatePayload.ResetRequired -> {
                                subscription.resync()
                                null
                            }
                        }
                    val listener = settings?.listenerStatus
                    if (listener is ListenerStatus.Listening && listener.port == port) {
                        return@withTimeout settings
                    }
                    if (listener is ListenerStatus.BindFailed) {
                        error("fixed upload listener failed: ${listener.detail}")
                    }
                }
                error("unreachable")
            }
        } finally {
            subscription.close()
        }
    }

    private suspend fun forceRecheckAndAwaitForTest(torrentId: String) {
        val subscription =
            client.subscribe(
                SubscriptionSpec(
                    ViewSelector.Torrent(torrentId),
                    ViewProjection.SUMMARY,
                    DeliveryPolicy(0U, 256U * 1024U),
                    null,
                    null,
                ),
            )
        try {
            host.dispatchAwait(Command.ForceRecheck(torrentId))
            withTimeout(10_000) {
                var sawChecking = false
                var productState = ProductState()
                while (true) {
                    val update = subscription.nextUpdate() ?: error("torrent view closed")
                    val torrent =
                        when (update.payload) {
                            is ViewUpdatePayload.ResetRequired -> {
                                subscription.resync()
                                productState = ProductState()
                                null
                            }
                            else -> {
                                productState = ProductStateReducer.reduce(productState, update)
                                productState.torrents[torrentId]
                            }
                        }
                    when (torrent?.state) {
                        TorrentState.CHECKING -> {
                            sawChecking = true
                            torrent.checking?.let { progress ->
                                Log.i(
                                    TAG,
                                    "force_recheck_progress torrent=$torrentId " +
                                        "processed=${progress.piecesProcessed} " +
                                        "matched=${progress.piecesMatched} " +
                                        "absent=${progress.piecesAbsent} " +
                                        "mismatched=${progress.piecesMismatched}",
                                )
                            }
                        }
                        TorrentState.COMPLETE -> if (sawChecking) return@withTimeout
                        else -> {}
                    }
                }
            }
        } finally {
            subscription.close()
        }
    }

    private suspend fun awaitTrackerPolicy(policy: HttpsServerAuthenticationPolicy) {
        val subscription =
            client.subscribe(
                SubscriptionSpec(
                    ViewSelector.TorrentList,
                    ViewProjection.SUMMARY,
                    DeliveryPolicy(0U, 256U * 1024U),
                    null,
                    null,
                ),
            )
        try {
            withTimeout(10_000) {
                while (true) {
                    val update = subscription.nextUpdate() ?: error("settings view closed")
                    val settings =
                        when (val payload = update.payload) {
                            is ViewUpdatePayload.Snapshot ->
                                (payload.snapshot as? ViewSnapshot.TorrentList)?.clientSettings
                            is ViewUpdatePayload.Patch ->
                                (payload.patch as? ViewPatch.TorrentList)?.clientSettings
                            is ViewUpdatePayload.ResetRequired -> {
                                subscription.resync()
                                null
                            }
                        }
                    if (
                        settings?.configured?.trackerHttpsServerAuthentication == policy &&
                        settings.effectiveTrackerHttpsServerAuthentication == policy &&
                        settings.trackerHttpsAuthenticationApplication is
                            ClientSettingsApplicationState.Applied
                    ) {
                        Log.i(
                            TAG,
                            "tracker_https_settings configured=$policy effective=$policy " +
                                "application=APPLIED",
                        )
                        return@withTimeout
                    }
                }
            }
        } finally {
            subscription.close()
        }
    }

    private suspend fun awaitEncryptionPolicy(policy: EncryptionPolicy) {
        val subscription =
            client.subscribe(
                SubscriptionSpec(
                    ViewSelector.TorrentList,
                    ViewProjection.SUMMARY,
                    DeliveryPolicy(0U, 256U * 1024U),
                    null,
                    null,
                ),
            )
        try {
            withTimeout(10_000) {
                while (true) {
                    val update = subscription.nextUpdate() ?: error("settings view closed")
                    val settings =
                        when (val payload = update.payload) {
                            is ViewUpdatePayload.Snapshot ->
                                (payload.snapshot as? ViewSnapshot.TorrentList)?.clientSettings
                            is ViewUpdatePayload.Patch ->
                                (payload.patch as? ViewPatch.TorrentList)?.clientSettings
                            is ViewUpdatePayload.ResetRequired -> {
                                subscription.resync()
                                null
                            }
                        }
                    if (
                        settings?.configured?.encryption == policy &&
                        settings.effectiveEncryption == policy &&
                        settings.encryptionApplication is ClientSettingsApplicationState.Applied
                    ) {
                        Log.i(
                            TAG,
                            "mse_settings configured=$policy effective=$policy application=APPLIED",
                        )
                        return@withTimeout
                    }
                }
            }
        } finally {
            subscription.close()
        }
    }

    fun subscribeTrackerEvidenceForTest(torrentId: String) {
        check(ProductSafDocuments.isDebuggable(context)) {
            "tracker evidence subscription is debug-only"
        }
        trackerEvidence.subscribe(torrentId)
    }

    /** Closes the tracker evidence stream before its client goes away. */
    suspend fun closeTrackerEvidence() {
        trackerEvidence.close()
    }

    fun resourceSnapshotForTest(): ProductEngineService.ResourceSnapshot {
        check(ProductSafDocuments.isDebuggable(context)) { "resource snapshot is debug-only" }
        return captureResources()
    }
}

/**
 * Owns the single debug tracker-evidence subscription. Waits for [clientReady]
 * so a cold-bound activity can request evidence immediately, and retires both
 * active and superseded subscription jobs before [close] returns.
 */
internal class TrackerEvidenceSession(
    private val scope: CoroutineScope,
    private val clientReady: Deferred<Unit>,
    private val clientOpen: () -> Boolean,
    private val stopped: () -> Boolean,
    private val subscribe: suspend (SubscriptionSpec) -> AndroidViewSubscription,
    private val reportError: (Throwable) -> Unit,
    private val logTracker: (String, TrackerView) -> Unit = ::logTrackerEvidence,
) {
    private val ownership = Any()
    private var generation = 0L
    private var subscription: AndroidViewSubscription? = null
    private var currentJob: Job? = null
    private val activeJobs = mutableSetOf<Job>()

    fun subscribe(torrentId: String) {
        var previousJob: Job? = null
        var previousSubscription: AndroidViewSubscription? = null
        var nextJob: Job? = null
        synchronized(ownership) {
            previousJob = currentJob
            previousSubscription = subscription
            currentJob = null
            subscription = null
            val currentGeneration = ++generation
            if (!stopped()) {
                lateinit var job: Job
                job =
                    scope.launch(start = CoroutineStart.LAZY) {
                        collect(torrentId, currentGeneration, job)
                    }
                activeJobs += job
                currentJob = job
                nextJob = job
            }
        }
        previousJob?.cancel()
        previousSubscription?.close()
        nextJob?.start()
    }

    suspend fun close() {
        val (jobsToJoin, activeSubscription) =
            synchronized(ownership) {
                generation++
                val jobs = activeJobs.toList()
                val currentSubscription = subscription
                currentJob = null
                subscription = null
                jobs to currentSubscription
            }
        jobsToJoin.forEach { it.cancel() }
        activeSubscription?.close()
        jobsToJoin.forEach { it.join() }
    }

    private suspend fun collect(
        torrentId: String,
        currentGeneration: Long,
        job: Job,
    ) {
        var activeSubscription: AndroidViewSubscription? = null
        try {
            clientReady.await()
            if (!isCurrentAndOpen(currentGeneration)) return
            val opened =
                subscribe(
                    SubscriptionSpec(
                        ViewSelector.Torrent(torrentId),
                        ViewProjection.TRACKERS,
                        DeliveryPolicy(0U, 256U * 1024U),
                        null,
                        CatalogPageRequest(0U, 1_024U),
                    ),
                )
            val accepted =
                synchronized(ownership) {
                    if (currentGeneration == generation && !stopped() && clientOpen()) {
                        subscription = opened
                        true
                    } else {
                        false
                    }
                }
            if (!accepted) {
                opened.close()
                return
            }
            activeSubscription = opened
            while (true) {
                val update = opened.nextUpdate() ?: break
                val trackers =
                    when (val payload = update.payload) {
                        is ViewUpdatePayload.Snapshot ->
                            (payload.snapshot as? ViewSnapshot.Trackers)?.trackers.orEmpty()
                        is ViewUpdatePayload.Patch ->
                            (payload.patch as? ViewPatch.Trackers)?.upsert.orEmpty()
                        is ViewUpdatePayload.ResetRequired -> {
                            opened.resync()
                            emptyList()
                        }
                    }
                trackers.forEach { tracker -> logTracker(torrentId, tracker) }
            }
        } catch (error: Throwable) {
            if (!stopped() && error !is CancellationException) reportError(error)
        } finally {
            synchronized(ownership) {
                if (activeSubscription != null && subscription === activeSubscription) {
                    subscription = null
                }
                if (currentJob === job) {
                    currentJob = null
                }
                activeJobs.remove(job)
            }
            activeSubscription?.close()
        }
    }

    private fun isCurrentAndOpen(currentGeneration: Long): Boolean =
        synchronized(ownership) {
            currentGeneration == generation && !stopped() && clientOpen()
        }
}

private fun logTrackerEvidence(
    torrentId: String,
    tracker: TrackerView,
) {
    Log.i(
        TAG,
        "tracker_evidence torrent=$torrentId security=${tracker.security} " +
            "status=${tracker.status} attempts=${tracker.totalAttempts} " +
            "failures=${tracker.consecutiveFailures} " +
            "peer_count=${tracker.lastPeerCount ?: -1} " +
            "error=${tracker.lastError != null} " +
            "error_detail=${tracker.lastError ?: "none"}",
    )
}

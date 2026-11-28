package org.rstorrent.bootstrap

import android.content.Context
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeout
import org.rstorrent.bootstrap.uniffi.AndroidApplicationClient
import org.rstorrent.session.uniffi.ActiveSeedLimit
import org.rstorrent.session.uniffi.ClientSettingsApplicationState
import org.rstorrent.session.uniffi.ClientSettingsRuntimeView
import org.rstorrent.session.uniffi.Command
import org.rstorrent.session.uniffi.DeliveryPolicy
import org.rstorrent.session.uniffi.SeedAdmissionView
import org.rstorrent.session.uniffi.SubscriptionSpec
import org.rstorrent.session.uniffi.TransferRateLimit
import org.rstorrent.session.uniffi.ViewPatch
import org.rstorrent.session.uniffi.ViewProjection
import org.rstorrent.session.uniffi.ViewSelector
import org.rstorrent.session.uniffi.ViewSnapshot
import org.rstorrent.session.uniffi.ViewUpdatePayload

/** Controlled engine diagnostics run in the foreground service's owned scope. */
internal class ProductEngineDiagnostics(
    private val context: Context,
    private val scope: CoroutineScope,
    private val clientReady: Deferred<Unit>,
    private val currentClient: () -> AndroidApplicationClient,
    private val state: StateFlow<ProductState>,
    private val dispatchAwait: suspend (Command) -> Unit,
    private val setUnmeteredNetworksOnly: (Boolean) -> Unit,
    private val reportError: (Throwable) -> Unit,
) {
    private val client: AndroidApplicationClient
        get() = currentClient()

    fun logMseDhEvidenceForTest() {
        check(ProductSafDocuments.isDebuggable(context)) {
            "MSE DH evidence is debug-only"
        }
        scope.launch {
            try {
                clientReady.await()
                val snapshot = client.mseDhWorkSnapshot()
                Log.i(
                    TAG,
                    "mse_dh_work waiting=${snapshot.waiting} active=${snapshot.active} " +
                        "high_water=${snapshot.highWater} tracked=${snapshot.tracked} " +
                        "closed=${snapshot.closed}",
                )
            } catch (error: Throwable) {
                reportError(error)
            }
        }
    }

    fun logDownloadAdmissionEvidenceForTest(mode: String) {
        check(ProductSafDocuments.isDebuggable(context)) {
            "download admission evidence is debug-only"
        }
        scope.launch {
            try {
                clientReady.await()
                val expectedActive =
                    when (mode) {
                        "active" -> 2U.toUShort()
                        "terminal" -> 0U.toUShort()
                        else -> error("unknown download admission evidence mode")
                    }
                val settings = awaitDownloadAdmission(expectedActive)
                val queued =
                    withTimeout(10_000) {
                        while (true) {
                            val count =
                                state.value.torrents.values.count {
                                    it.operationalState.name == "QUEUED"
                                }
                            if ((mode == "active" && count >= 1) || (mode == "terminal" && count == 0)) {
                                return@withTimeout count
                            }
                            delay(25)
                        }
                        error("unreachable")
                    }
                val resources =
                    withTimeout(10_000) {
                        while (true) {
                            val snapshot = client.downloadResourceSnapshot()
                            if (mode != "terminal" || snapshot.registeredGenerations == 0UL) {
                                return@withTimeout snapshot
                            }
                            delay(25)
                        }
                        error("unreachable")
                    }
                Log.i(
                    TAG,
                    "download_admission mode=$mode " +
                        "configured=${settings.configured.activeDownloads} " +
                        "effective=${settings.effectiveActiveDownloads} " +
                        "active=${settings.activeDownloadCount} queued=$queued " +
                        "registered=${resources.registeredGenerations} " +
                        "registered_high=${resources.registeredGenerationsHighWater} " +
                        "request_high=${resources.outstandingRequestHighWater} " +
                        "payload_high=${resources.bufferedPayloadHighWater} " +
                        "piece_bytes_high=${resources.activePieceBytesHighWater} " +
                        "pieces_high=${resources.activePiecesHighWater} " +
                        "writes_high=${resources.activeStorageWritesHighWater} " +
                        "hashes_high=${resources.activeStorageHashesHighWater}",
                )
            } catch (error: Throwable) {
                reportError(error)
            }
        }
    }

    fun logSeedAdmissionEvidenceForTest(mode: String) {
        check(ProductSafDocuments.isDebuggable(context)) {
            "seed admission evidence is debug-only"
        }
        scope.launch {
            try {
                clientReady.await()
                val expected = ActiveSeedLimit.Limited(1U.toUShort())
                when (mode) {
                    "configure_one" ->
                        dispatchAwait(
                            Command.UpdateClientSettings(
                                clientSettingsPatch(activeSeeds = expected),
                            ),
                        )
                    "reopened_one", "background_one" -> Unit
                    else -> error("unknown seed admission evidence mode")
                }
                val (settings, admissions) =
                    awaitSeedAdmission(expected, active = 1, queued = 2)
                Log.i(
                    TAG,
                    "seed_admission mode=$mode configured=1 effective=1 " +
                        "share=${settings.configured.shareRatioLimitPercent} " +
                        "finished_ratio=${settings.configured.finishedDownloadRatioLimitPercent} " +
                        "finished_time=${settings.configured.finishedTimeLimitSeconds} " +
                        "active=${admissions.active} queued=${admissions.queued} " +
                        "inactive=${admissions.inactive} ineligible=${admissions.ineligible} " +
                        "counted=${settings.activeSeedCount} exempt=${settings.inactiveSeedCount}",
                )
            } catch (error: Throwable) {
                reportError(error)
            }
        }
    }

    private data class SeedAdmissionCounts(
        val active: Int,
        val queued: Int,
        val inactive: Int,
        val ineligible: Int,
    )

    private suspend fun awaitSeedAdmission(
        expected: ActiveSeedLimit,
        active: Int,
        queued: Int,
    ): Pair<ClientSettingsRuntimeView, SeedAdmissionCounts> =
        withTimeout(10_000) {
            while (true) {
                val product = state.value
                val settings = product.clientSettings
                val admissions =
                    SeedAdmissionCounts(
                        active =
                            product.torrents.values.count {
                                it.seeding.admission == SeedAdmissionView.ACTIVE
                            },
                        queued =
                            product.torrents.values.count {
                                it.seeding.admission == SeedAdmissionView.QUEUED
                            },
                        inactive =
                            product.torrents.values.count {
                                it.seeding.admission == SeedAdmissionView.INACTIVE_EXEMPT
                            },
                        ineligible =
                            product.torrents.values.count {
                                it.seeding.admission == SeedAdmissionView.INELIGIBLE
                            },
                    )
                if (
                    settings?.configured?.activeSeeds == expected &&
                    settings.effectiveActiveSeeds == expected &&
                    settings.activeSeedCount.toInt() == active &&
                    admissions.active == active &&
                    admissions.queued == queued
                ) {
                    return@withTimeout settings to admissions
                }
                delay(25)
            }
            error("unreachable")
        }

    private suspend fun awaitDownloadAdmission(active: UShort): ClientSettingsRuntimeView {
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
                    if (settings != null && settings.activeDownloadCount == active) {
                        return@withTimeout settings
                    }
                }
                error("unreachable")
            }
        } finally {
            subscription.close()
        }
    }

    fun exerciseIpv6PolicyForTest(mode: String) {
        check(ProductSafDocuments.isDebuggable(context)) {
            "IPv6 policy evidence is debug-only"
        }
        Log.i(TAG, "ipv6_settings_begin mode=$mode")
        scope.launch {
            try {
                clientReady.await()
                val current = awaitIpv6Policy(null)
                if (mode == "disable_sequence") {
                    logIpv6Evidence("initial", current)
                    dispatchAwait(
                        Command.UpdateClientSettings(
                            clientSettingsPatch(ipv6Enabled = false),
                        ),
                    )
                    logIpv6Evidence("disabled", awaitIpv6Policy(false))
                    return@launch
                }
                if (mode == "enable_sequence") {
                    logIpv6Evidence("restarted", current)
                    dispatchAwait(
                        Command.UpdateClientSettings(
                            clientSettingsPatch(ipv6Enabled = true),
                        ),
                    )
                    logIpv6Evidence("reenabled", awaitIpv6Policy(true))
                    return@launch
                }
                val desired =
                    when (mode) {
                        "observe" -> null
                        "disable" -> false
                        "enable" -> true
                        else -> error("unknown IPv6 policy evidence mode")
                    }
                val observed =
                    if (desired == null) {
                        current
                    } else {
                        dispatchAwait(
                            Command.UpdateClientSettings(
                                clientSettingsPatch(ipv6Enabled = desired),
                            ),
                        )
                        awaitIpv6Policy(desired)
                    }
                logIpv6Evidence(mode, observed)
            } catch (error: Throwable) {
                reportError(error)
            }
        }
    }

    fun exerciseUnmeteredNetworkPolicyForTest(mode: String) {
        check(ProductSafDocuments.isDebuggable(context)) {
            "unmetered network policy evidence is debug-only"
        }
        scope.launch {
            try {
                clientReady.await()
                val (expectedEnabled, expectedAllowed) =
                    when (mode) {
                        "default" -> false to true
                        "enable" -> true to true
                        "metered", "restart_metered" -> true to false
                        "unmetered" -> true to true
                        "disable" -> false to true
                        else -> error("unknown unmetered network policy evidence mode")
                    }
                when (mode) {
                    "enable" -> setUnmeteredNetworksOnly(true)
                    "disable" -> setUnmeteredNetworksOnly(false)
                }
                val observed = awaitUnmeteredNetworkPolicy(expectedEnabled, expectedAllowed)
                logUnmeteredNetworkPolicyEvidence(mode, observed)
            } catch (error: Throwable) {
                reportError(error)
            }
        }
    }

    fun exerciseBandwidthPolicyForTest(mode: String) {
        check(ProductSafDocuments.isDebuggable(context)) {
            "bandwidth policy evidence is debug-only"
        }
        scope.launch {
            try {
                clientReady.await()
                if (mode == "configure") {
                    awaitIpv6Policy(null)
                    val limit = TransferRateLimit.Limited(ANDROID_RATE_BYTES_PER_SECOND.toUInt())
                    dispatchAwait(
                        Command.UpdateClientSettings(
                            clientSettingsPatch(
                                uploadRateLimit = limit,
                                downloadRateLimit = limit,
                            ),
                        ),
                    )
                }
                logBandwidthEvidence(mode, awaitBandwidthPolicy(mode))
            } catch (error: Throwable) {
                reportError(error)
            }
        }
    }

    private suspend fun awaitBandwidthPolicy(mode: String): ClientSettingsRuntimeView =
        withTimeout(30_000) {
            while (true) {
                val settings = state.value.clientSettings
                val configured =
                    (settings?.configured?.downloadRateLimit as? TransferRateLimit.Limited)
                        ?.bytesPerSecond
                val effective =
                    (settings?.effectiveDownloadRateLimit as? TransferRateLimit.Limited)
                        ?.bytesPerSecond
                val download = settings?.bandwidth?.download
                val policyApplied =
                    configured == ANDROID_RATE_BYTES_PER_SECOND.toUInt() &&
                        effective == ANDROID_RATE_BYTES_PER_SECOND.toUInt() &&
                        settings?.bandwidthApplication is ClientSettingsApplicationState.Applied
                val ready =
                    when (mode) {
                        "configured", "configure" -> policyApplied
                        "active" ->
                            policyApplied &&
                                settings?.activeDownloadCount == 2U.toUShort() &&
                                download != null &&
                                download.grantedBytes.toULong() > 0UL &&
                                download.throttleWaitHighWaterMicros.toULong() > 0UL
                        "terminal" ->
                            policyApplied &&
                                settings?.activeDownloadCount == 0U.toUShort() &&
                                download != null &&
                                download.grantedBytes.toULong() > 0UL &&
                                download.activeWaiters == 0U &&
                                download.queuedRequestedBytes.toULong() == 0UL
                        else -> error("unknown bandwidth policy evidence mode")
                    }
                if (ready) return@withTimeout requireNotNull(settings)
                delay(25)
            }
            error("unreachable")
        }

    private fun logBandwidthEvidence(
        mode: String,
        settings: ClientSettingsRuntimeView,
    ) {
        val configured =
            (settings.configured.downloadRateLimit as TransferRateLimit.Limited).bytesPerSecond
        val effective =
            (settings.effectiveDownloadRateLimit as TransferRateLimit.Limited).bytesPerSecond
        val download = settings.bandwidth.download
        Log.i(
            TAG,
            "bandwidth_policy mode=$mode configured=$configured effective=$effective " +
                "application=APPLIED registered=${download.registeredTorrents} " +
                "active_downloads=${settings.activeDownloadCount} " +
                "active_waiters=${download.activeWaiters} " +
                "queued=${download.queuedRequestedBytes} granted=${download.grantedBytes} " +
                "returned=${download.returnedBytes} " +
                "wait_high=${download.throttleWaitHighWaterMicros} " +
                "burst=${download.currentBurstCreditBytes}",
        )
    }

    private fun logIpv6Evidence(mode: String, observed: ClientSettingsRuntimeView) {
        val application =
            when (observed.ipv6Application) {
                is ClientSettingsApplicationState.Applied -> "APPLIED"
                is ClientSettingsApplicationState.Applying -> "APPLYING"
                is ClientSettingsApplicationState.Degraded -> "DEGRADED"
            }
        val ipv6 = observed.transportFamilies.firstOrNull { it.family.name == "IPV6" }
        Log.i(
            TAG,
            "ipv6_settings mode=$mode configured=${observed.configured.ipv6Enabled} " +
                "effective=${observed.effectiveIpv6Enabled} application=$application " +
                "tcp=${ipv6?.tcpEndpoint ?: "none"} udp=${ipv6?.udpEndpoint ?: "none"}",
        )
    }

    private suspend fun awaitUnmeteredNetworkPolicy(
        expectedEnabled: Boolean,
        expectedAllowed: Boolean,
    ): ProductState =
        withTimeout(30_000) {
            while (true) {
                val product = state.value
                val application = product.clientSettings?.applicationNetwork
                val expectedState = if (expectedAllowed) "ALLOWED" else "BLOCKED"
                if (
                    product.ready &&
                        product.network.unmeteredNetworksOnly == expectedEnabled &&
                        product.network.effectiveNetworkAllowed == expectedAllowed &&
                        application?.state?.name == expectedState
                ) {
                    return@withTimeout product
                }
                delay(25)
            }
            error("unreachable")
        }

    private fun logUnmeteredNetworkPolicyEvidence(
        mode: String,
        product: ProductState,
    ) {
        val network = product.network
        val settings = requireNotNull(product.clientSettings)
        val application = settings.applicationNetwork
        val tcpEndpoints =
            settings.transportFamilies.count { it.tcpEndpoint != null }
        val udpEndpoints =
            settings.transportFamilies.count { it.udpEndpoint != null }
        val connectedPeers =
            product.peers.values.sumOf { peers ->
                peers.values.count { it.lifecycle.name == "CONNECTED" }
            }
        Log.i(
            TAG,
            "network_policy mode=$mode enabled=${network.unmeteredNetworksOnly} " +
                "eligibility=${network.eligibility} allowed=${network.effectiveNetworkAllowed} " +
                "generation=${network.effectiveGeneration} callback=${network.callbackRegistered} " +
                "application=${application.state} requested=${application.requestedPrerequisite} " +
                "effective=${application.effectivePrerequisite} tcp=$tcpEndpoints udp=$udpEndpoints " +
                "listener=${settings.listenerStatus} mapping=${settings.portMappingStatus} " +
                "udp_mapping=${settings.udpPortMappingStatus} dht=${product.dht?.lifecycle} " +
                "connected_peers=$connectedPeers",
        )
    }

    suspend fun awaitIpv6Policy(configured: Boolean?): ClientSettingsRuntimeView {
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
                    if (
                        settings != null &&
                        (configured == null || settings.configured.ipv6Enabled == configured) &&
                        settings.ipv6Application !is ClientSettingsApplicationState.Applying
                    ) {
                        return@withTimeout settings
                    }
                }
                error("unreachable")
            }
        } finally {
            subscription.close()
        }
    }

    private companion object {
        const val TAG = "RSTorrentProduct"
        const val ANDROID_RATE_BYTES_PER_SECOND = 24 * 1024
    }
}

package org.rstorrent.bootstrap

import android.app.NotificationManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.Build
import android.util.Log
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import org.rstorrent.bootstrap.ui.productFailureDetail
import org.rstorrent.bootstrap.uniffi.AndroidApplicationClient
import org.rstorrent.bootstrap.uniffi.AndroidApplicationNetworkPrerequisite
import org.rstorrent.session.uniffi.ClientSettingsPatch
import org.rstorrent.session.uniffi.Command
import org.rstorrent.session.uniffi.TorrentSettingsPatch

private const val TAG = "RSTorrentProduct"

/**
 * Applies client, torrent, lifecycle and notification preferences, and keeps the
 * engine's network prerequisite in step with Android's default network. Settings
 * drafts allow one request in flight per resource.
 */
internal class ProductSettingsAndNetworkController(
    private val host: ProductServiceHost,
    /** Closed while recovery has not yet justified opening the network. */
    val recoveryNetworkGateClosed: AtomicBoolean,
    private val requestStop: (reason: String) -> Unit,
) {
    private val context: Context
        get() = host.context
    private val scope = host.scope
    private val mutableState = host.mutableState
    private val client: AndroidApplicationClient
        get() = host.client

    private val lifecyclePreferenceStore by lazy { ProductLifecyclePreferenceStore(context) }
    @Volatile
    var lifecyclePreferences = ProductLifecyclePreferences()
        private set
    private val lifecyclePreferenceOwnership = Any()
    private val notificationEligibilityMutation = Mutex()
    private var notificationBlockReceiver: BroadcastReceiver? = null
    private val clientSettingsRequestActive = AtomicBoolean(false)
    private val torrentSettingsRequestActive = AtomicBoolean(false)
    private lateinit var defaultNetworkObserver: AndroidDefaultNetworkObserver
    private val networkPreferenceMutation = Mutex()
    private val networkNativeMutation = Mutex()
    private val networkConvergenceWake = Channel<Unit>(Channel.CONFLATED)
    private var networkConvergenceJob: Job? = null

    fun loadLifecyclePreferences(): ProductLifecyclePreferences =
        lifecyclePreferenceStore.read().also { lifecyclePreferences = it }

    /**
     * Follows Android's default network. A prerequisite that stops holding
     * closes native networking on the callback thread; reopening waits for the
     * convergence job.
     */
    fun startNetworkObserver(unmeteredNetworksOnly: Boolean): Boolean {
        defaultNetworkObserver =
            AndroidDefaultNetworkObserver(context, unmeteredNetworksOnly) observer@{ networkState ->
                if (
                    desiredNetworkPrerequisite(networkState) ==
                        AndroidApplicationNetworkPrerequisite.WAITING_FOR_UNMETERED_NETWORK &&
                        host.clientOpen
                ) {
                    runCatching { client.closeNetworkPrerequisite() }.onFailure { error ->
                        Log.e(TAG, "synchronous network prerequisite close failed", error)
                        mutableState.update {
                            it.copy(
                                network =
                                    it.network.copy(
                                        runtimeError =
                                            ProductError.Technical(
                                                productFailureDetail(error, context.getString(R.string.error_operation_failed)),
                                            ),
                                    ),
                            )
                        }
                        requestStop("network_prerequisite_close_failed")
                        return@observer
                    }
                }
                mutableState.update {
                    it.copy(
                        network =
                            it.network.copy(
                                unmeteredNetworksOnly = networkState.unmeteredNetworksOnly,
                                eligibility = networkState.eligibility,
                                observationRevision = networkState.revision,
                            ),
                    )
                }
                networkConvergenceWake.trySend(Unit)
            }
        return defaultNetworkObserver.start()
    }

    fun networkState(): AndroidDefaultNetworkState = defaultNetworkObserver.snapshot()

    fun isNetworkCallbackRegistered(): Boolean =
        ::defaultNetworkObserver.isInitialized && defaultNetworkObserver.isRegistered()

    fun closeNetworkObserver() {
        if (::defaultNetworkObserver.isInitialized) defaultNetworkObserver.close()
    }

    fun startNetworkConvergence() {
        networkConvergenceJob =
            scope.launch {
                for (ignored in networkConvergenceWake) {
                    if (!host.clientOpen) continue
                    val observed = defaultNetworkObserver.snapshot()
                    runCatching {
                        applyNativeNetworkPrerequisite(
                            desiredNetworkPrerequisite(observed),
                        )
                    }.onFailure { error ->
                        if (error is CancellationException && host.stopped) return@onFailure
                        Log.e(TAG, "network prerequisite convergence failed", error)
                        mutableState.update {
                            it.copy(
                                network =
                                    it.network.copy(
                                        runtimeError =
                                            ProductError.Technical(
                                                productFailureDetail(error, context.getString(R.string.error_operation_failed)),
                                            ),
                                    ),
                            )
                        }
                    }
                }
            }
        networkConvergenceWake.trySend(Unit)
    }

    suspend fun stopNetworkConvergence() {
        networkConvergenceJob?.cancelAndJoin()
        networkConvergenceJob = null
    }

    fun requestNetworkConvergence() {
        networkConvergenceWake.trySend(Unit)
    }

    /** The prerequisite the engine must hold for the observed default network. */
    fun desiredNetworkPrerequisite(
        state: AndroidDefaultNetworkState = networkState(),
    ): AndroidApplicationNetworkPrerequisite =
        desiredNetworkPrerequisite(state, recoveryNetworkGateClosed.get())

    fun resetClientSettings() {
        if (host.rejectMutationDuringDataReset()) return
        host.dispatch(Command.ResetClientSettings)
    }

    fun updateClientSettings(patch: ClientSettingsPatch) {
        if (host.rejectMutationDuringDataReset()) return
        val changes = patch.fieldValues()
        if (changes.isEmpty()) {
            mutableState.update { it.copy(error = ProductError.Code.SETTINGS_UPDATE_EMPTY) }
            return
        }
        mutableState.update { product ->
            val configured = product.clientSettings?.configured
                ?: return@update product.copy(error = ProductError.Code.SETTINGS_LOADING)
            val initialized =
                if (product.clientSettingsDraft.resourceKey == null) {
                    product.clientSettingsDraft.authority(
                        "client-settings",
                        product.latestDurableRevision(),
                        configured.fieldValues(),
                    )
                } else {
                    product.clientSettingsDraft
                }
            product.copy(clientSettingsDraft = initialized.edit(changes), error = null)
        }
        driveClientSettingsMutation()
    }

    fun setPreventSleepDuringActiveDownloads(enabled: Boolean) {
        if (host.rejectMutationDuringDataReset()) return
        if (!ProductPowerPreference.persist(context, enabled)) {
            mutableState.update {
                it.copy(error = ProductError.Code.POWER_SETTING_SAVE_FAILED)
            }
            return
        }
        mutableState.update {
            it.copy(
                preventSleepDuringActiveDownloads = enabled,
                error = null,
            )
        }
        Log.i(TAG, "prevent_sleep_setting enabled=$enabled")
    }

    fun updateTorrentSettings(
        torrentId: String,
        patch: TorrentSettingsPatch,
    ) {
        if (host.rejectMutationDuringDataReset()) return
        val changes = patch.fieldValues()
        if (changes.isEmpty()) {
            mutableState.update {
                it.copy(error = ProductError.Code.TORRENT_SETTINGS_UPDATE_EMPTY)
            }
            return
        }
        mutableState.update { product ->
            val torrent = product.torrents[torrentId]
                ?: return@update product.copy(error = ProductError.Code.TORRENT_MISSING)
            val initialized =
                if (product.torrentSettingsDraft.resourceKey != torrentId) {
                    product.torrentSettingsDraft.authority(
                        torrentId,
                        product.latestDurableRevision(),
                        torrent.settingsFieldValues(),
                    )
                } else {
                    product.torrentSettingsDraft
                }
            product.copy(torrentSettingsDraft = initialized.edit(changes), error = null)
        }
        driveTorrentSettingsMutation()
    }

    fun driveSettingsMutations() {
        driveClientSettingsMutation()
        driveTorrentSettingsMutation()
    }

    private fun driveClientSettingsMutation() {
        if (!clientSettingsRequestActive.compareAndSet(false, true)) return
        var request: SettingsDraftRequest<ClientSettingsField>? = null
        mutableState.update { product ->
            val captured =
                captureSettingsDraftRequest(
                    product.clientSettingsDraft,
                    product.latestDurableRevision(),
                )
            request = captured.request
            product.copy(clientSettingsDraft = captured.draft)
        }
        val outbound = request
        if (outbound == null) {
            clientSettingsRequestActive.set(false)
            if (mutableState.value.clientSettingsDraft.hasDispatchableSettingsDraft()) {
                driveClientSettingsMutation()
            }
            return
        }
        scope.launch {
            try {
                host.clientReady.await()
                val response =
                    host.dispatchForResponse(
                        Command.UpdateClientSettings(outbound.values.toClientSettingsPatch()),
                        outbound.expectedRevision,
                    )
                mutableState.update {
                    it.copy(
                        clientSettingsDraft =
                            it.clientSettingsDraft.accepted(
                                outbound.resourceKey,
                                response.revision,
                            ),
                    )
                }
            } catch (error: Throwable) {
                mutableState.update {
                    it.copy(
                        clientSettingsDraft =
                            it.clientSettingsDraft.failed(
                                outbound.resourceKey,
                                productFailureDetail(error, context.getString(R.string.error_operation_failed)),
                            ),
                    )
                }
                host.reportError(error)
            } finally {
                clientSettingsRequestActive.set(false)
                driveClientSettingsMutation()
            }
        }
    }

    private fun driveTorrentSettingsMutation() {
        if (!torrentSettingsRequestActive.compareAndSet(false, true)) return
        var request: SettingsDraftRequest<TorrentSettingsField>? = null
        mutableState.update { product ->
            val captured =
                captureSettingsDraftRequest(
                    product.torrentSettingsDraft,
                    product.latestDurableRevision(),
                )
            request = captured.request
            product.copy(torrentSettingsDraft = captured.draft)
        }
        val outbound = request
        if (outbound == null) {
            torrentSettingsRequestActive.set(false)
            if (mutableState.value.torrentSettingsDraft.hasDispatchableSettingsDraft()) {
                driveTorrentSettingsMutation()
            }
            return
        }
        scope.launch {
            try {
                host.clientReady.await()
                val response =
                    host.dispatchForResponse(
                        Command.UpdateTorrentSettings(
                            outbound.resourceKey,
                            outbound.values.toTorrentSettingsPatch(),
                        ),
                        outbound.expectedRevision,
                    )
                mutableState.update {
                    it.copy(
                        torrentSettingsDraft =
                            it.torrentSettingsDraft.accepted(
                                outbound.resourceKey,
                                response.revision,
                            ),
                    )
                }
            } catch (error: Throwable) {
                mutableState.update {
                    it.copy(
                        torrentSettingsDraft =
                            it.torrentSettingsDraft.failed(
                                outbound.resourceKey,
                                productFailureDetail(error, context.getString(R.string.error_operation_failed)),
                            ),
                    )
                }
                host.reportError(error)
            } finally {
                torrentSettingsRequestActive.set(false)
                driveTorrentSettingsMutation()
            }
        }
    }

    fun setNotificationPreference(
        preference: ProductNotificationPreference,
        enabled: Boolean,
    ) {
        if (host.rejectMutationDuringDataReset()) return
        host.notifications.setPreference(preference, enabled, host.interactionLeaseCount)
    }

    fun setUnmeteredNetworksOnly(enabled: Boolean) {
        if (host.rejectMutationDuringDataReset()) return
        scope.launch {
            networkPreferenceMutation.withLock {
                if (host.stopped) return@withLock
                val current = mutableState.value.network
                if (enabled == current.unmeteredNetworksOnly) return@withLock
                host.clientReady.await()
                if (enabled) {
                    applyNativeNetworkPrerequisite(
                        AndroidApplicationNetworkPrerequisite.WAITING_FOR_UNMETERED_NETWORK,
                    )
                }
                if (!ProductNetworkPreference.persist(context, enabled)) {
                    if (enabled) {
                        applyNativeNetworkPrerequisite(
                            AndroidApplicationNetworkPrerequisite.ALLOWED,
                        )
                    }
                    mutableState.update {
                        it.copy(
                            network =
                                it.network.copy(
                                    preferenceError =
                                        ProductError.Code.NETWORK_PREFERENCE_SAVE_FAILED,
                                ),
                        )
                    }
                    return@withLock
                }
                val updated = defaultNetworkObserver.setUnmeteredNetworksOnly(enabled)
                applyNativeNetworkPrerequisite(desiredNetworkPrerequisite(updated))
                mutableState.update {
                    it.copy(
                        network =
                            it.network.copy(
                                unmeteredNetworksOnly = enabled,
                                eligibility = updated.eligibility,
                                observationRevision = updated.revision,
                                preferenceError = null,
                                runtimeError = null,
                            ),
                    )
                }
            }
        }
    }

    private suspend fun applyNativeNetworkPrerequisite(
        prerequisite: AndroidApplicationNetworkPrerequisite,
    ) {
        networkNativeMutation.withLock {
            val result = client.setNetworkPrerequisite(prerequisite)
            mutableState.update {
                it.copy(
                    network =
                        it.network.copy(
                            effectiveNetworkAllowed = result.allowed,
                            effectiveGeneration = result.effectiveGeneration,
                            runtimeError = null,
                        ),
                )
            }
        }
    }

    fun setBackgroundDownloadsEnabled(enabled: Boolean) {
        if (host.rejectMutationDuringDataReset()) return
        synchronized(lifecyclePreferenceOwnership) {
            val eligible =
                host.notifications
                    .refreshPlatformState(host.interactionLeaseCount)
                    .backgroundNotificationVisible
            host.lifecycle.updateNotificationEligibility(eligible)
            publishLifecyclePreferences(eligible)
            if (enabled && !eligible) {
                mutableState.update {
                    it.copy(
                        lifecycle =
                            it.lifecycle.copy(
                                preferenceError =
                                    ProductError.Code.BACKGROUND_NOTIFICATION_REQUIRED,
                            ),
                    )
                }
                return
            }
            persistLifecyclePreferences(
                lifecyclePreferences.copy(backgroundDownloadsEnabled = enabled),
            )
        }
    }

    fun setKeepSeedingInBackground(enabled: Boolean) {
        if (host.rejectMutationDuringDataReset()) return
        synchronized(lifecyclePreferenceOwnership) {
            if (enabled && !lifecyclePreferences.backgroundDownloadsEnabled) {
                mutableState.update {
                    it.copy(
                        lifecycle =
                            it.lifecycle.copy(
                                preferenceError =
                                    ProductError.Code.BACKGROUND_DOWNLOADS_REQUIRED,
                            ),
                    )
                }
                return
            }
            persistLifecyclePreferences(
                lifecyclePreferences.copy(
                    completionPolicy =
                        if (enabled) {
                            ProductBackgroundCompletionPolicy.KEEP_SEEDING
                        } else {
                            ProductBackgroundCompletionPolicy.STOP_WHEN_DOWNLOADS_COMPLETE
                        },
                ),
            )
        }
    }

    private fun persistLifecyclePreferences(requested: ProductLifecyclePreferences) {
        when (
            val result =
                persistProductLifecyclePreferences(
                    lifecyclePreferences,
                    requested,
                    lifecyclePreferenceStore::write,
                )
        ) {
            is ProductLifecyclePreferenceResult.Applied -> {
                lifecyclePreferences = result.preferences
                publishLifecyclePreferences(
                    mutableState.value.notifications.eligibility.backgroundNotificationVisible,
                    preferenceError = null,
                )
                host.lifecycle.updatePreferences(result.preferences)
                Log.i(
                    TAG,
                    "lifecycle_preferences background=" +
                        "${result.preferences.backgroundDownloadsEnabled} " +
                        "keep_seeding=${result.preferences.keepSeedingEnabled}",
                )
            }
            ProductLifecyclePreferenceResult.Failed ->
                mutableState.update {
                    it.copy(
                        lifecycle =
                            it.lifecycle.copy(
                                preferenceError =
                                    ProductError.Code.BACKGROUND_SETTING_SAVE_FAILED,
                            ),
                    )
                }
        }
    }

    private fun disableBackgroundAfterPermissionRevocation() {
        synchronized(lifecyclePreferenceOwnership) {
            if (!lifecyclePreferences.backgroundDownloadsEnabled) return
            persistLifecyclePreferences(
                lifecyclePreferences.copy(backgroundDownloadsEnabled = false),
            )
        }
    }

    fun publishLifecyclePreferences(
        notificationEligible: Boolean,
        preferenceError: ProductError? = mutableState.value.lifecycle.preferenceError,
    ) {
        mutableState.update {
            it.copy(
                lifecycle =
                    it.lifecycle.copy(
                        backgroundDownloadsEnabled =
                            lifecyclePreferences.backgroundDownloadsEnabled,
                        keepSeedingEnabled =
                            lifecyclePreferences.completionPolicy ==
                                ProductBackgroundCompletionPolicy.KEEP_SEEDING,
                        effectiveBackgroundDownloads =
                            lifecyclePreferences.backgroundDownloadsEnabled &&
                                notificationEligible,
                        preferenceError = preferenceError,
                    ),
            )
        }
    }

    fun refreshNotificationEligibility(reason: String) {
        if (host.stopped) return
        scope.launch {
            notificationEligibilityMutation.withLock {
                if (host.stopped) return@withLock
                val eligibility =
                    host.notifications.refreshPlatformState(host.interactionLeaseCount)
                if (!eligibility.permissionGranted) {
                    disableBackgroundAfterPermissionRevocation()
                }
                host.lifecycle.updateNotificationEligibility(
                    eligibility.backgroundNotificationVisible,
                )
                publishLifecyclePreferences(eligibility.backgroundNotificationVisible)
                Log.i(
                    TAG,
                    "notification_eligibility reason=$reason visible=" +
                        "${eligibility.backgroundNotificationVisible} " +
                        "interaction=${eligibility.interactionLeaseCount > 0}",
                )
            }
        }
    }

    /** Follows notification blocking in Android settings while the service runs. */
    fun registerNotificationBlockReceiver() {
        val receiver =
            object : BroadcastReceiver() {
                override fun onReceive(
                    context: Context?,
                    intent: Intent?,
                ) {
                    refreshNotificationEligibility("block_state")
                }
            }
        val filter =
            IntentFilter().apply {
                addAction(NotificationManager.ACTION_APP_BLOCK_STATE_CHANGED)
                addAction(NotificationManager.ACTION_NOTIFICATION_CHANNEL_BLOCK_STATE_CHANGED)
            }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            context.registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
        } else {
            @Suppress("DEPRECATION")
            context.registerReceiver(receiver, filter)
        }
        notificationBlockReceiver = receiver
    }

    fun unregisterNotificationBlockReceiver() {
        notificationBlockReceiver?.let { receiver ->
            runCatching { context.unregisterReceiver(receiver) }
        }
        notificationBlockReceiver = null
    }

    fun isNotificationReceiverRegistered(): Boolean = notificationBlockReceiver != null

    /** Chrome needs a visible notification before the companion may stay up. */
    suspend fun requireVisibleNotificationsForCompanion() {
        notificationEligibilityMutation.withLock {
            val eligibility = host.notifications.refreshPlatformState(host.interactionLeaseCount)
            check(eligibility.backgroundNotificationVisible) { "Chrome requires visible Android notifications" }
            host.lifecycle.updateNotificationEligibility(true)
            publishLifecyclePreferences(true)
        }
    }

    fun resetLifecyclePreferenceStore(): Boolean = lifecyclePreferenceStore.reset()

    /** Adopts default preferences after a data reset cleared their stores. */
    fun restoreDefaultsAfterDataReset() {
        lifecyclePreferences = ProductLifecyclePreferences()
        host.lifecycle.updatePreferences(lifecyclePreferences)
        val network = defaultNetworkObserver.setUnmeteredNetworksOnly(false)
        mutableState.update {
            it.copy(
                preventSleepDuringActiveDownloads = true,
                sharePeerHintChoice = SharePeerHintChoice.ASK,
                lifecycle =
                    it.lifecycle.copy(
                        backgroundDownloadsEnabled = false,
                        keepSeedingEnabled = false,
                        effectiveBackgroundDownloads = false,
                        companionConnections = 0,
                        preferenceError = null,
                    ),
                network =
                    it.network.copy(
                        unmeteredNetworksOnly = false,
                        eligibility = network.eligibility,
                        observationRevision = network.revision,
                        preferenceError = null,
                        runtimeError = null,
                    ),
            )
        }
    }
}

/** Networking waits while recovery is unjustified or the unmetered policy is unmet. */
internal fun desiredNetworkPrerequisite(
    state: AndroidDefaultNetworkState,
    recoveryGateClosed: Boolean,
): AndroidApplicationNetworkPrerequisite =
    if (recoveryGateClosed) {
        AndroidApplicationNetworkPrerequisite.WAITING_FOR_UNMETERED_NETWORK
    } else if (
        state.unmeteredNetworksOnly &&
            state.eligibility != AndroidNetworkEligibility.UNRESTRICTED
    ) {
        AndroidApplicationNetworkPrerequisite.WAITING_FOR_UNMETERED_NETWORK
    } else {
        AndroidApplicationNetworkPrerequisite.ALLOWED
    }

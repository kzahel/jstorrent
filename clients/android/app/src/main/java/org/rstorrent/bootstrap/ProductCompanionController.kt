package org.rstorrent.bootstrap

import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.util.Log
import kotlinx.coroutines.Job
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import org.rstorrent.bootstrap.uniffi.AndroidApplicationClient
import org.rstorrent.bootstrap.uniffi.AndroidCompanionConnectionSubscription
import org.rstorrent.bootstrap.uniffi.AndroidCompanionRootRequest

private const val TAG = "RSTorrentProduct"
private const val COMPANION_ROOT_PENDING_INTENT_ID = 43
private const val COMPANION_PAIRING_POLL_MILLIS = 250L

/**
 * Runs the ChromeOS companion listener for the browser extension: pairing,
 * connection counts, and folder requests. [companionOwnerMutation] serializes
 * starting and stopping its jobs.
 */
internal class ProductCompanionController(
    private val host: ProductServiceHost,
    private val saf: ProductSafStorageController,
    private val settings: ProductSettingsAndNetworkController,
) {
    private val context: Context
        get() = host.context
    private val scope = host.scope
    private val mutableState = host.mutableState
    private val client: AndroidApplicationClient
        get() = host.client

    private var companionPairingJob: Job? = null
    private var companionRootJob: Job? = null
    private var companionRootRemovalJob: Job? = null
    private var companionConnectionJob: Job? = null
    private var companionConnectionSubscription: AndroidCompanionConnectionSubscription? = null
    private val companionOwnerMutation = Mutex()

    fun approveCompanionPairing(requestId: String) {
        if (host.rejectMutationDuringDataReset()) return
        resolveCompanionPairing(requestId, approve = true)
    }

    fun rejectCompanionPairing(requestId: String) {
        if (host.rejectMutationDuringDataReset()) return
        resolveCompanionPairing(requestId, approve = false)
    }

    private fun resolveCompanionPairing(requestId: String, approve: Boolean) {
        scope.launch {
            try {
                host.clientReady.await()
                if (approve) client.approveCompanionPairing(requestId)
                else client.rejectCompanionPairing(requestId)
                mutableState.update {
                    if (it.companionPairing?.requestId == requestId) {
                        it.copy(companionPairing = null)
                    } else {
                        it
                    }
                }
            } catch (error: Throwable) {
                host.reportError(error)
            }
        }
    }

    fun enableChromeOsCompanion() {
        if (host.rejectMutationDuringDataReset()) return
        if (!isChromeOs()) {
            Log.w(TAG, "ignored ChromeOS companion enable request on a non-ChromeOS device")
            return
        }
        ProductCompanionPreference.enable(context)
        scope.launch {
            try {
                host.clientReady.await()
                startChromeOsCompanionOwners()
            } catch (error: Throwable) {
                host.reportError(error)
            }
        }
    }

    suspend fun prepareChromeExtensionSetup() {
        check(!host.rejectMutationDuringDataReset()) { "Data reset is in progress" }
        check(isChromeOs()) { "Chrome extension setup requires ChromeOS" }
        ProductCompanionPreference.enable(context)
        host.clientReady.await()
        settings.requireVisibleNotificationsForCompanion()
        startChromeOsCompanionOwners()
        host.lifecycle.companionSetupRequested()
    }

    suspend fun startChromeOsCompanionOwners() {
        companionOwnerMutation.withLock {
            check(isChromeOs()) { "ChromeOS companion listener is unavailable on this device" }
            val port = client.startChromeosCompanion()
            mutableState.update { it.copy(companionPort = port) }
            if (companionConnectionJob?.isActive != true) {
                val subscription = client.observeChromeosCompanionConnections()
                companionConnectionSubscription = subscription
                companionConnectionJob =
                    scope.launch {
                        while (!host.stopped) {
                            val count = subscription.nextCount() ?: return@launch
                            host.lifecycle.updateCompanionConnections(count.toInt())
                        }
                    }
            }
            host.lifecycle.companionStarted()
            if (companionPairingJob?.isActive != true) {
                companionPairingJob =
                    scope.launch {
                        while (!host.stopped) {
                            val pending = client.pendingCompanionPairing()
                            mutableState.update {
                                it.copy(
                                    companionPairing =
                                        pending?.let { request ->
                                            CompanionPairingState(
                                                request.requestId,
                                                request.extensionId,
                                                request.extensionName,
                                                request.installationId,
                                                request.expiresInSeconds,
                                            )
                                        },
                                )
                            }
                            delay(COMPANION_PAIRING_POLL_MILLIS)
                        }
                    }
            }
            if (companionRootJob?.isActive != true) {
                companionRootJob =
                    scope.launch {
                        while (!host.stopped) {
                            val request = client.nextCompanionRootRequest() ?: return@launch
                            presentCompanionRootRequest(request)
                        }
                    }
            }
            if (companionRootRemovalJob?.isActive != true) {
                companionRootRemovalJob =
                    scope.launch {
                        while (!host.stopped) {
                            val request =
                                client.nextCompanionRootRemovalRequest() ?: return@launch
                            saf.executeCompanionRootRemoval(request)
                        }
                    }
            }
            Log.i(TAG, "chromeos_companion_ready port=$port")
        }
    }

    private fun presentCompanionRootRequest(request: AndroidCompanionRootRequest) {
        val open =
            Intent(context, MainActivity::class.java).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
                putExtra(MainActivity.EXTRA_COMPANION_ROOT_REQUEST, request.requestId)
                request.repairRoot?.let {
                    putExtra(MainActivity.EXTRA_COMPANION_REPAIR_ROOT, it)
                }
            }
        val pending =
            PendingIntent.getActivity(
                context,
                COMPANION_ROOT_PENDING_INTENT_ID,
                open,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
        val posted = host.notifications.showCompanionRootNotification(pending)
        runCatching { context.startActivity(open) }
            .onFailure {
                if (posted) {
                    Log.i(TAG, "companion root picker waits for notification action")
                } else {
                    Log.i(TAG, "companion root picker requires visible Android interaction")
                }
            }
    }

    fun isChromeOs(): Boolean =
        context.packageManager.hasSystemFeature("org.chromium.arc") ||
            context.packageManager.hasSystemFeature("org.chromium.arc.device_management")

    /** Stops the companion before a data reset removes what it controls. */
    suspend fun stopCompanionForDataReset() {
        companionOwnerMutation.withLock {
            companionConnectionSubscription?.close()
            companionConnectionJob?.cancelAndJoin()
            companionPairingJob?.cancelAndJoin()
            companionRootJob?.cancelAndJoin()
            companionRootRemovalJob?.cancelAndJoin()
            companionConnectionSubscription = null
            companionConnectionJob = null
            companionPairingJob = null
            companionRootJob = null
            companionRootRemovalJob = null
            client.stopChromeosCompanion()
            host.lifecycle.updateCompanionConnections(0)
            mutableState.update { it.copy(companionPort = null, companionPairing = null) }
        }
    }

    /** Cancels companion work without waiting; [join] follows native shutdown. */
    fun cancel() {
        companionConnectionJob?.cancel()
        companionConnectionSubscription?.close()
        companionPairingJob?.cancel()
        companionRootJob?.cancel()
        companionRootRemovalJob?.cancel()
    }

    suspend fun join() {
        companionConnectionJob?.join()
        companionPairingJob?.join()
        companionRootJob?.join()
        companionRootRemovalJob?.join()
    }
}

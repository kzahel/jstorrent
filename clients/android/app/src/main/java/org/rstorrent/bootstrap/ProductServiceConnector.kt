package org.rstorrent.bootstrap

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.net.Uri
import android.os.IBinder
import android.util.Log
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.viewModels
import androidx.compose.runtime.mutableStateOf
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import org.rstorrent.session.uniffi.CatalogRecoveryStatus

/**
 * Owns one activity's binding to [ProductEngineService]: starting and binding
 * it, replacing it when it stops itself, and delivering the work that arrived
 * while none was bound.
 */
internal class ProductServiceConnector(
    private val activity: ComponentActivity,
    private val requests: ProductPendingRequests,
    private val testLaunch: ProductTestLaunchState,
) {
    private val catalogRecovery: CatalogRecoveryModel by activity.viewModels()
    private val productUi: ProductUiModel by activity.viewModels()
    private val boundService = mutableStateOf<ProductEngineService?>(null)
    private val startFailedState = mutableStateOf(false)
    private val pendingExternalIntakes = ArrayDeque<Intent>()
    private var pendingServiceAction: String? = null
    private var bound = false
    private var startRequested = false
    private var stopWatch: Job? = null

    /** The bound service, or null while there is none. Compose observes it. */
    val service: ProductEngineService?
        get() = boundService.value

    /** The last start was refused or the service gave no binding. Compose observes it. */
    val startFailed: Boolean
        get() = startFailedState.value

    private val connection =
        object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) {
                connected((binder as ProductEngineService.LocalBinder).service)
            }

            override fun onServiceDisconnected(name: ComponentName) {
                cancelStopWatch()
                present(null)
            }

            override fun onNullBinding(name: ComponentName) {
                if (!bound) return
                activity.unbindService(this)
                bound = false
                startRequested = false
                startFailedState.value = true
            }
        }

    fun start() {
        // Recovery mode does not retry the catalog behind the screen.
        if (catalogRecovery.active) return
        if (!startRequested && !requestStart(serviceIntent())) return
        startFailedState.value = false
        bind()
        if (service != null) deliverPendingStarts()
    }

    fun startIfResumed() {
        if (isAtLeast(Lifecycle.State.RESUMED)) start()
    }

    fun onStop() {
        cancelStopWatch()
        unbind()
        startRequested = false
    }

    /** Drops the service and the starts queued for it when the product UI is replaced. */
    fun abandon() {
        startRequested = false
        pendingServiceAction = null
        pendingExternalIntakes.clear()
        startFailedState.value = false
        unbind()
    }

    fun enableChromeOsCompanion() {
        pendingServiceAction = ProductEngineService.ACTION_ENABLE_CHROMEOS_COMPANION
    }

    fun queueExternalIntake(command: Intent) {
        if (catalogRecovery.active) {
            // Recovery mode does not open the catalog for an added torrent.
            Log.i(TAG, "external_intake_skipped catalog_recovery=true")
        } else if (pendingExternalIntakes.size < MAX_EXTERNAL_INTAKE_DESCRIPTORS) {
            pendingExternalIntakes.addLast(command)
        } else {
            Toast.makeText(activity, R.string.intake_queue_full, Toast.LENGTH_LONG).show()
        }
    }

    fun recordForegroundIfPending() {
        val service = service ?: return
        if (ProductForegroundSessionEpoch.claimCurrent()) service.recordProductForegroundSession()
    }

    private fun connected(service: ProductEngineService) {
        if (
            requests.backgroundEnable && !requests.notificationSettingsReturn &&
                activity.notificationPermissionGranted()
        ) {
            requests.backgroundEnable = false
            service.setBackgroundDownloadsEnabled(true)
        }
        deliverFolderRequests(service)
        present(service)
        if (isAtLeast(Lifecycle.State.RESUMED)) {
            deliverPendingStarts()
            // The activity unbinds in onStop and binding is asynchronous, so
            // onResume usually ran with no service and its folder grant
            // recheck did nothing.
            service.refreshSafStorageState()
        }
        watchForStop(service)
        recordForegroundIfPending()
        testLaunch.deliverMagnet(service)
        requests.deliverDocuments(service)
        testLaunch.deliverCommands(service)
    }

    private fun deliverFolderRequests(service: ProductEngineService) {
        val registry = ProductSafRootRegistry.load(activity)
        registry.selectionCandidate?.let { encoded ->
            service.setSafTree(
                Uri.parse(encoded),
                registry.selectionRepairRootId,
                requests.companionRootRequestId,
            )
            requests.companionRootRequestId = null
        }
        requests.companionCancelledRequestId?.let {
            requests.companionCancelledRequestId = null
            service.cancelCompanionRootRequest(it)
        }
    }

    private fun watchForStop(service: ProductEngineService) {
        stopWatch?.cancel()
        stopWatch =
            activity.lifecycleScope.launch {
                val settled =
                    service.state.first { it.serviceStopped || it.catalogRecovery != null }
                val recovery = settled.catalogRecovery
                if (recovery != null) {
                    enterCatalogRecovery(service, recovery)
                } else {
                    reconnectStopped(service)
                }
            }
    }

    /**
     * Tactical 369: the catalog did not open. Show recovery and release the
     * failed service so it can stop; nothing restarts it until the activity
     * is created again, so the catalog is not retried behind the screen.
     */
    private fun enterCatalogRecovery(failed: ProductEngineService, status: CatalogRecoveryStatus) {
        catalogRecovery.enter(status)
        stopWatch = null
        if (service === failed) unbind()
    }

    /**
     * The service can stop itself while this activity is still bound, for
     * example after a lifecycle stop decision. Its engine client is closed by
     * then, so rebind to a fresh service instead of showing stale state that
     * rejects every command.
     */
    private fun reconnectStopped(stopped: ProductEngineService) {
        if (
            service !== stopped || !bound || activity.isFinishing ||
            !isAtLeast(Lifecycle.State.STARTED)
        ) {
            return
        }
        Log.i(TAG, "product_service_reconnect")
        stopWatch = null
        unbind()
        startRequested = false
        startIfResumed()
    }

    private fun deliverPendingStarts() {
        // A platform-accepted request can still be refused in service creation.
        // Keep link inputs until the product service has actually bound.
        while (pendingExternalIntakes.isNotEmpty()) {
            if (!requestStart(pendingExternalIntakes.first())) return
            pendingExternalIntakes.removeFirst()
        }
        pendingServiceAction?.let { action ->
            if (!requestStart(serviceIntent().setAction(action))) return
            pendingServiceAction = null
        }
    }

    private fun requestStart(intent: Intent): Boolean {
        if (tryProductForegroundStart("activity") { activity.startForegroundService(intent) }) {
            startRequested = true
            return true
        }
        startFailedState.value = true
        if (service != null) {
            Toast.makeText(activity, R.string.error_operation_failed, Toast.LENGTH_LONG).show()
        }
        return false
    }

    private fun bind() {
        if (bound || catalogRecovery.active) return
        bound = activity.bindService(serviceIntent(), connection, Context.BIND_AUTO_CREATE)
    }

    private fun unbind() {
        if (!bound) return
        activity.unbindService(connection)
        bound = false
        present(null)
    }

    /** The UI model follows the bound service and keeps its last state without one. */
    private fun present(service: ProductEngineService?) {
        boundService.value = service
        productUi.attach(service)
    }

    private fun cancelStopWatch() {
        stopWatch?.cancel()
        stopWatch = null
    }

    private fun serviceIntent(): Intent = Intent(activity, ProductEngineService::class.java)

    private fun isAtLeast(state: Lifecycle.State): Boolean =
        activity.lifecycle.currentState.isAtLeast(state)

    private companion object {
        const val TAG = "RSTorrentProduct"
    }
}

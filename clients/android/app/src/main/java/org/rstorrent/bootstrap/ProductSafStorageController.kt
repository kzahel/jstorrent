package org.rstorrent.bootstrap

import android.content.Context
import android.net.Uri
import android.os.CancellationSignal
import android.os.SystemClock
import android.util.Log
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import org.rstorrent.bootstrap.ui.productFailureDetail
import org.rstorrent.bootstrap.uniffi.AndroidApplicationClient
import org.rstorrent.bootstrap.uniffi.AndroidCompanionRootRemovalRequest
import org.rstorrent.bootstrap.uniffi.SafStorageFailureKind
import org.rstorrent.bootstrap.uniffi.SafStorageOperation
import org.rstorrent.session.uniffi.Command
import org.rstorrent.session.uniffi.RemovalDataPolicy
import org.rstorrent.session.uniffi.RemovalState
import org.rstorrent.session.uniffi.ResponseOutcome
import org.rstorrent.session.uniffi.StorageRootAvailability
import org.rstorrent.session.uniffi.StorageSettingsSnapshot
import org.rstorrent.session.uniffi.TorrentState

private const val TAG = "RSTorrentProduct"
private const val ROOT_DATA_REMOVAL_TIMEOUT_MILLIS = 300_000L
private const val SAF_PROVIDER_CONCURRENCY = 4

/**
 * Owns SAF download folders: registry operations, grants, the default folder,
 * and the responders that serve the engine's storage requests.
 * [safRootMutation] serializes every registry and native root change.
 */
internal class ProductSafStorageController(
    private val host: ProductServiceHost,
    private val transfers: ProductTorrentTransferController,
    private val onRootAvailability: (Boolean) -> Unit,
) {
    private val context: Context
        get() = host.context
    private val scope = host.scope
    private val mutableState = host.mutableState
    private val client: AndroidApplicationClient
        get() = host.client

    @Volatile private var safStorageJobs: List<Job> = emptyList()
    @Volatile private var defaultSafRootId: String? = null
    /** The storage view the published root state was derived from. */
    @Volatile private var presentedSafStorage: StorageSettingsSnapshot? = null
    private val safRootMutation = Mutex()
    private val safWork = ConcurrentHashMap.newKeySet<String>()
    private val safDirectCompletions = ConcurrentHashMap.newKeySet<String>()

    /** Starts the bounded responders that serve engine requests against SAF. */
    fun startProviderResponders() {
        safStorageJobs =
            List(SAF_PROVIDER_CONCURRENCY) {
                scope.launch(Dispatchers.IO) { driveSafStorageRequests() }
            }
    }

    /** Joins the responders, which return once the client has shut down. */
    suspend fun joinProviderResponders() {
        safStorageJobs.forEach { it.join() }
        safStorageJobs = emptyList()
    }

    /** Forgets the presented storage view so a newly opened client republishes it. */
    fun forgetPresentedStorage() {
        presentedSafStorage = null
    }

    /** Reads the root registry while no download-folder operation can change it. */
    suspend fun <T> withRootRegistry(read: (ProductSafRootRegistryState) -> T): T =
        safRootMutation.withLock { read(ProductSafRootRegistry.load(context)) }

    fun setSafTree(
        treeUri: Uri,
        repairRootId: String?,
        companionRequestId: String?,
    ) {
        if (host.rejectMutationDuringDataReset()) return
        ProductSafRootRegistry.recordSelectionCandidate(context, treeUri, repairRootId)
        scope.launch {
            try {
                host.clientReady.await()
                reconcileSafRootRegistry()
                val storageRootHealthy = client.probeSafStorageRoots()
                refreshSafRootState()
                Log.i(TAG, "saf_root_health source=selection available=$storageRootHealthy")
                Log.i(TAG, "saf_tree_ready root=${defaultSafRootId ?: "none"}")
                if (companionRequestId != null) {
                    completeCompanionRootSelection(companionRequestId, repairRootId)
                }
                if (!storageRootHealthy) return@launch
                // The native probe reconciles durable run intent. A delayed
                // AwaitingStorage view must not become a new Resume request.
                advanceSaf(mutableState.value)
            } catch (error: Throwable) {
                if (companionRequestId != null && host.clientOpen) {
                    client.failCompanionRootRequest(
                        companionRequestId,
                        error.message ?: "Unable to use the selected download folder",
                    )
                    cancelCompanionRootNotification()
                }
                host.reportError(error)
            }
        }
    }

    fun cancelCompanionRootRequest(requestId: String) {
        if (host.rejectMutationDuringDataReset()) return
        scope.launch {
            try {
                host.clientReady.await()
                client.completeCompanionRootRequest(requestId, null)
                cancelCompanionRootNotification()
            } catch (error: Throwable) {
                if (!host.stopped) host.reportError(error)
            }
        }
    }

    private suspend fun completeCompanionRootSelection(
        requestId: String,
        repairRootId: String?,
    ) {
        val storage = client.safStorageSnapshot()
        val selectedRootId = repairRootId ?: storage.defaultRoot
        val root = storage.roots.singleOrNull { it.rootId == selectedRootId }
        if (root?.availability != StorageRootAvailability.AVAILABLE) {
            client.failCompanionRootRequest(
                requestId,
                "The selected download folder is unavailable",
            )
        } else {
            client.completeCompanionRootRequest(requestId, root)
        }
        cancelCompanionRootNotification()
    }

    private fun cancelCompanionRootNotification() {
        host.notifications.cancelCompanionRootNotification()
    }

    fun makeSafRootCurrent(rootId: String) {
        if (host.rejectMutationDuringDataReset()) return
        scope.launch {
            try {
                host.clientReady.await()
                safRootMutation.withLock {
                    val storage = client.safStorageSnapshot()
                    val root = requireNotNull(storage.roots.singleOrNull { it.rootId == rootId }) {
                        "Download folder is not registered"
                    }
                    require(root.availability == StorageRootAvailability.AVAILABLE) {
                        "Repair this download folder before making it current"
                    }
                    if (storage.defaultRoot == rootId) return@withLock
                    executeSafRootOperation(
                        ProductSafRootRegistry.beginSetDefault(
                            context,
                            rootId,
                        ),
                    )
                    refreshSafRootState()
                }
                mutableState.update { it.copy(error = null) }
            } catch (error: Throwable) {
                host.reportError(error)
            }
        }
    }

    /**
     * Stops using a download folder and releases Android's access to it. Files
     * are kept unless [deleteData], which first removes the torrents using the
     * folder with their data. Otherwise those torrents wait for the folder to
     * be chosen again.
     */
    fun removeSafRoot(rootId: String, deleteData: Boolean) {
        if (host.rejectMutationDuringDataReset()) return
        scope.launch {
            try {
                host.clientReady.await()
                if (deleteData) removeRootTorrentsWithData(rootId)
                safRootMutation.withLock {
                    require(client.safStorageSnapshot().roots.any { it.rootId == rootId }) {
                        "Download folder is not registered"
                    }
                    executeSafRootOperation(
                        ProductSafRootRegistry.beginDetach(
                            context,
                            rootId,
                        ),
                    )
                    refreshSafRootState()
                }
                mutableState.update { it.copy(error = null) }
            } catch (error: Throwable) {
                host.reportError(error)
            }
        }
    }

    private suspend fun removeRootTorrentsWithData(rootId: String) {
        val torrentIds =
            mutableState.value.torrents.values
                .filter { it.storageRoot == rootId }
                .map { it.torrentId }
        if (torrentIds.isEmpty()) return
        transfers.dispatchBatchAwait(
            torrentIds.map { Command.RemoveTorrent(it, RemovalDataPolicy.DELETE_DATA) },
        )
        val settled =
            withTimeoutOrNull(ROOT_DATA_REMOVAL_TIMEOUT_MILLIS) {
                mutableState.first { state ->
                    torrentIds.none { it in state.torrents } ||
                        torrentIds.any { state.torrents[it]?.removalState == RemovalState.FAILED }
                }
            } ?: error("Deleting this folder's downloads is taking too long")
        // The folder keeps its access so a failed deletion can be retried.
        check(torrentIds.none { it in settled.torrents }) {
            "Some downloaded files could not be deleted"
        }
    }

    suspend fun reconcileSafRootRegistry() {
        safRootMutation.withLock {
            var state = ProductSafRootRegistry.load(context)
            if (state.pending != null) executeSafRootOperation(state.pending)
            state = ProductSafRootRegistry.load(context)
            if (state.selectionCandidate != null) {
                val candidate = Uri.parse(state.selectionCandidate)
                val label = ProductSafDocuments.treeLabel(context, candidate)
                val operation =
                    state.selectionRepairRootId?.let { rootId ->
                        ProductSafRootRegistry.beginRepair(
                            context,
                            rootId,
                            candidate,
                            label,
                        )
                    } ?: ProductSafRootRegistry.beginSelection(
                        context,
                        client.allocateSafStorageRootId(),
                        label,
                    )
                executeSafRootOperation(operation)
            }
            refreshSafRootState()
        }
    }

    suspend fun executeCompanionRootRemoval(
        request: AndroidCompanionRootRemovalRequest,
    ) {
        val command = request.applicationRequest.command as? Command.RemoveStorageRoot
        if (command == null) {
            client.failCompanionRootRemovalRequest(
                request.requestId,
                "Companion root-removal request has the wrong command",
            )
            return
        }
        var nativeMutationComplete = false
        try {
            safRootMutation.withLock {
                val operation =
                    ProductSafRootRegistry.beginRemoval(
                        context,
                        command.storageRoot,
                    )
                val response = client.dispatch(request.applicationRequest)
                if (response.outcome is ResponseOutcome.Error) {
                    ProductSafRootRegistry.abandonPendingRemoval(context)
                } else {
                    nativeMutationComplete = true
                    ProductSafRootRegistry.completePending(context)
                    operation.previous?.let { previous ->
                        runCatching {
                            ProductSafDocuments.releaseGrantIfUnregistered(
                                context,
                                Uri.parse(previous.treeUri),
                            )
                        }.onFailure { releaseError ->
                            Log.w(TAG, "could not release removed SAF grant", releaseError)
                        }
                    }
                    refreshSafRootState()
                }
                client.completeCompanionRootRemovalRequest(request.requestId, response)
            }
        } catch (error: Throwable) {
            runCatching {
                if (
                    !nativeMutationComplete &&
                    ProductSafRootRegistry.load(context)
                        .pending?.kind == ProductSafRootOperationKind.REMOVE
                ) {
                    ProductSafRootRegistry.abandonPendingRemoval(context)
                }
            }.onFailure(error::addSuppressed)
            client.failCompanionRootRemovalRequest(
                request.requestId,
                error.message ?: "Android root removal failed",
            )
            host.reportError(error)
        }
    }

    private suspend fun executeSafRootOperation(operation: ProductSafRootOperation) {
        var nativeMutationComplete = false
        try {
            when (operation.kind) {
                ProductSafRootOperationKind.ADD,
                ProductSafRootOperationKind.SET_DEFAULT,
                -> client.installSafStorageRoot(
                    operation.rootId,
                    operation.label,
                    operation.makeDefault,
                )
                ProductSafRootOperationKind.REPAIR -> {
                    val mutation =
                        client.repairSafStorageRoot(operation.rootId, operation.label)
                    mutation.restartTorrentIds.forEach(transfers::resume)
                }
                ProductSafRootOperationKind.REMOVE -> {
                    if (
                        client.safStorageSnapshot().roots.any {
                            it.rootId == operation.rootId
                        }
                    ) {
                        host.dispatchAwait(Command.RemoveStorageRoot(operation.rootId))
                    }
                }
                ProductSafRootOperationKind.DETACH -> {
                    // A replay after process death finds the root already gone.
                    val removed =
                        if (client.safStorageSnapshot().roots.any { it.rootId == operation.rootId }) {
                            client.detachSafStorageRoot(operation.rootId).removed
                        } else {
                            true
                        }
                    ProductSafRootRegistry.completeDetach(context, removed)
                    ProductSafDocuments.releaseGrant(context, Uri.parse(operation.treeUri))
                }
            }
            nativeMutationComplete = true
            ProductSafRootRegistry.completePending(context)
            operation.previous?.let { previous ->
                runCatching {
                    ProductSafDocuments.releaseGrantIfUnregistered(
                        context,
                        Uri.parse(previous.treeUri),
                    )
                }.onFailure { releaseError ->
                    Log.w(TAG, "could not release replaced SAF grant", releaseError)
                }
            }
            Log.i(
                TAG,
                "saf_root_operation kind=${operation.kind.name.lowercase()} " +
                    "root=${operation.rootId} result=complete",
            )
        } catch (error: Throwable) {
            if (nativeMutationComplete) throw error
            when (operation.kind) {
                ProductSafRootOperationKind.ADD -> {
                    ProductSafRootRegistry.rollbackAdd(context)
                    releaseFailedSafSelection(operation)
                }
                ProductSafRootOperationKind.REPAIR -> {
                    ProductSafRootRegistry.rollbackRepair(context)
                    releaseFailedSafSelection(operation)
                    client.probeSafStorageRoots()
                }
                ProductSafRootOperationKind.SET_DEFAULT ->
                    ProductSafRootRegistry.abandonPendingDefault(context)
                ProductSafRootOperationKind.REMOVE,
                ProductSafRootOperationKind.DETACH,
                -> ProductSafRootRegistry.abandonPendingRemoval(context)
            }
            throw error
        }
    }

    private fun releaseFailedSafSelection(operation: ProductSafRootOperation) {
        runCatching {
            ProductSafDocuments.releaseGrantIfUnregistered(context, Uri.parse(operation.treeUri))
        }.onFailure { releaseError ->
            Log.w(TAG, "could not release rejected SAF grant", releaseError)
        }
    }

    /**
     * Rechecks the download folder's persisted grant, which Android settings
     * can revoke while the app is away. Call it when the activity resumes.
     */
    fun refreshSafStorageState() {
        // Startup and a data reset derive this state themselves.
        if (!host.clientOpen || host.dataResetActive) return
        scope.launch {
            try {
                host.clientReady.await()
                safRootMutation.withLock {
                    if (host.clientOpen && !host.dataResetActive) refreshSafRootState()
                }
            } catch (error: CancellationException) {
                throw error
            } catch (error: Throwable) {
                // A stop or reset may close the client under this read.
                if (!host.stopped && !host.dataResetActive) host.reportError(error)
            }
        }
    }

    suspend fun refreshSafRootState() {
        val storage = client.safStorageSnapshot()
        defaultSafRootId = storage.defaultRoot
        presentedSafStorage = storage
        val current = storage.roots.singleOrNull { it.rootId == storage.defaultRoot }
        val ready =
            current?.availability == StorageRootAvailability.AVAILABLE &&
                ProductSafRootRegistry.treeForRoot(context, current.rootId) != null
        mutableState.update {
            it.copy(
                storage = storage,
                storageRootReady = ready,
                storageRootLabel = current?.label,
                error =
                    when {
                        current == null -> null
                        ready -> it.error?.takeUnless {
                            it == ProductError.Code.STORAGE_UNAVAILABLE
                        }
                        else -> ProductError.Code.STORAGE_UNAVAILABLE
                    },
            )
        }
        onRootAvailability(ready)
    }

    /**
     * Follows engine storage changes. Resolving the grant decodes the registry
     * and calls the system, so an unchanged view is skipped; changes to the
     * registry or its grants go through [refreshSafRootState].
     */
    fun updateSafRootState(product: ProductState) {
        val storage = product.storage ?: return
        if (storage == presentedSafStorage) return
        presentedSafStorage = storage
        defaultSafRootId = storage.defaultRoot
        val current = storage.roots.singleOrNull { it.rootId == storage.defaultRoot }
        val ready =
            current?.availability == StorageRootAvailability.AVAILABLE &&
                ProductSafRootRegistry.treeForRoot(context, current.rootId) != null
        mutableState.update {
            it.copy(
                storageRootReady = ready,
                storageRootLabel = current?.label,
            )
        }
        onRootAvailability(ready)
    }

    fun currentSafRootForAdd(): String? {
        val rootId = defaultSafRootId ?: return null
        val root = mutableState.value.storage?.roots?.singleOrNull { it.rootId == rootId }
        return rootId.takeIf {
            root?.availability == StorageRootAvailability.AVAILABLE &&
                ProductSafRootRegistry.treeForRoot(context, rootId) != null
        }
    }

    fun advanceSaf(product: ProductState) {
        safDirectCompletions.retainAll(product.torrents.keys)
        reportDirectCompletions(
            product.torrents.values
                .filter { it.state == TorrentState.COMPLETE && it.removalState == null }
                .map { it.torrentId }
                .filter(safDirectCompletions::add),
        )
        for (torrent in product.torrents.values) {
            if (torrent.removalState != RemovalState.AWAITING_PLATFORM) continue
            if (host.dataResetActive) continue
            val action = "removal"
            val key = "${torrent.torrentId}:$action"
            if (!safWork.add(key)) continue
            scope.launch {
                try {
                    when (action) {
                        "removal" -> {
                            Log.i(TAG, "saf_removal_begin torrent=${torrent.torrentId}")
                            val plan = client.safRemovalPlan(torrent.torrentId)
                            val treeUri =
                                ProductSafRootRegistry.treeForRoot(
                                    context,
                                    plan.storageRoot,
                                ) ?: throw SafStorageRequestException(
                                    SafStorageFailureKind.GRANT_UNAVAILABLE,
                                    "persisted SAF grant is unavailable for the torrent root",
                                )
                            ProductSafDocuments.deleteData(
                                context,
                                treeUri,
                                plan,
                            )
                            client.confirmSafRemoval(torrent.torrentId, plan.operationId)
                            safDirectCompletions.remove(torrent.torrentId)
                            Log.i(TAG, "saf_removal_confirmed torrent=${torrent.torrentId}")
                        }
                        else -> error("unknown SAF action $action")
                    }
                } catch (error: Throwable) {
                    if (action == "removal") {
                        try {
                            val plan = client.safRemovalPlan(torrent.torrentId)
                            client.failSafRemoval(
                                torrent.torrentId,
                                plan.operationId,
                                productFailureDetail(error, context.getString(R.string.error_operation_failed)),
                            )
                        } catch (markError: Throwable) {
                            error.addSuppressed(markError)
                        }
                    }
                    host.reportError(error)
                } finally {
                    safWork.remove(key)
                }
            }
        }
    }

    /** One pool snapshot per batch: startup restores every completed torrent at once. */
    private fun reportDirectCompletions(torrentIds: List<String>) {
        if (torrentIds.isEmpty()) return
        scope.launch {
            try {
                val snapshot = client.safStoragePoolSnapshot()
                for (torrentId in torrentIds) {
                    Log.i(
                        TAG,
                        "saf_direct_complete torrent=$torrentId " +
                            "limit=${snapshot.limit} " +
                            "owned_high_water=${snapshot.ownedHighWater} " +
                            "pending_high_water=${snapshot.platformPendingHighWater}",
                    )
                }
            } catch (error: Throwable) {
                torrentIds.forEach(safDirectCompletions::remove)
                host.reportError(error)
            }
        }
    }

    private suspend fun driveSafStorageRequests() {
        while (!host.stopped) {
            val request = client.nextSafStorageRequest() ?: return
            val startupRequest = BuildConfig.DEBUG && !host.clientReady.isCompleted
            val requestStarted = SystemClock.elapsedRealtime()
            val cancellation = CancellationSignal()
            try {
                withTimeout(request.timeoutMillis.toLong()) {
                    val treeUri =
                        ProductSafRootRegistry.treeForRoot(
                            context,
                            request.rootId,
                        )
                            ?: throw SafStorageRequestException(
                                SafStorageFailureKind.GRANT_UNAVAILABLE,
                                "persisted SAF grant is unavailable",
                            )
                    when (request.operation) {
                        SafStorageOperation.DELETE -> {
                            ProductSafDocuments.deleteDynamic(
                                context,
                                treeUri,
                                request,
                            )
                            client.completeSafStorageDelete(request.requestId)
                        }
                        SafStorageOperation.OBSERVE -> {
                            val observation =
                                ProductSafDocuments.observeDynamic(
                                    context,
                                    treeUri,
                                    request,
                                )
                            client.completeSafStorageObservation(request.requestId, observation)
                        }
                        SafStorageOperation.OPEN -> {
                            ProductSafDocuments
                                .openDynamic(
                                    context,
                                    treeUri,
                                    request,
                                    cancellation,
                                ).use { descriptor ->
                                    client.completeSafStorageRequest(
                                        request.requestId,
                                        descriptor.fd,
                                        request.access,
                                    )
                                }
                        }
                    }
                }
            } catch (error: TimeoutCancellationException) {
                cancellation.cancel()
                client.failSafStorageRequest(
                    request.requestId,
                    SafStorageFailureKind.DEADLINE_EXCEEDED,
                    "SAF provider request exceeded its deadline",
                )
            } catch (error: SafStorageRequestException) {
                client.failSafStorageRequest(request.requestId, error.kind, error.message ?: "")
            } catch (error: SecurityException) {
                client.failSafStorageRequest(
                    request.requestId,
                    SafStorageFailureKind.GRANT_UNAVAILABLE,
                    error.message ?: "SAF grant is unavailable",
                )
            } catch (error: Throwable) {
                client.failSafStorageRequest(
                    request.requestId,
                    SafStorageFailureKind.PROVIDER_REFUSED,
                    productFailureDetail(error, context.getString(R.string.error_operation_failed)),
                )
            } finally {
                cancellation.cancel()
                if (startupRequest) {
                    Log.i(TAG, "saf_startup_request operation=${request.operation} elapsed_ms=${SystemClock.elapsedRealtime() - requestStarted}")
                }
            }
        }
    }
}

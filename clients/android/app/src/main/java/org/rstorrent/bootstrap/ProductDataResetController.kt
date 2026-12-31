package org.rstorrent.bootstrap

import android.content.Context
import android.net.Uri
import android.util.Log
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.rstorrent.bootstrap.ui.productFailureDetail
import org.rstorrent.bootstrap.uniffi.AndroidApplicationClient
import org.rstorrent.bootstrap.uniffi.SafStorageFailureKind
import org.rstorrent.session.uniffi.Command
import org.rstorrent.session.uniffi.RemovalDataPolicy
import org.rstorrent.session.uniffi.RemovalState
import org.rstorrent.session.uniffi.ResponseOutcome
import org.rstorrent.session.uniffi.ServiceSnapshot

private const val TAG = "RSTorrentProduct"
private const val DATA_RESET_POLL_MILLIS = 50L
private const val DATA_RESET_TORRENT_TIMEOUT_MILLIS = 120_000L

/**
 * Clears all application data through a persisted journal, so a reset survives
 * failure, retry and process death. While [isActive], every other mutation is
 * rejected and only this controller may command the engine.
 */
internal class ProductDataResetController(
    private val host: ProductServiceHost,
    private val saf: ProductSafStorageController,
    private val companion: ProductCompanionController,
    private val settings: ProductSettingsAndNetworkController,
    private val refreshLifecycleInteractions: () -> Unit,
    /** Opens a client on the current registry, without its companion. */
    private val reopenProductApplication: suspend () -> Unit,
    private val closeProductApplication: suspend () -> Unit,
    private val withRootRegistry: suspend ((ProductSafRootRegistryState) -> List<ProductSafRootGrant>) -> List<ProductSafRootGrant> =
        { read -> saf.withRootRegistry(read) },
    private val persistJournal: (ProductDataResetJournal) -> Unit = { journal ->
        ProductDataResetJournalStore.persist(host.context, journal)
    },
    private val logInfo: (String) -> Unit = { Log.i(TAG, it) },
    private val logError: (String, Throwable) -> Unit = { message, error ->
        Log.e(TAG, message, error)
    },
) {
    private val context: Context
        get() = host.context
    private val scope = host.scope
    private val mutableState = host.mutableState
    private val client: AndroidApplicationClient
        get() = host.client

    private val active = AtomicBoolean(false)
    private val closed = AtomicBoolean(false)
    private val jobLock = Any()
    private val dataResetOwnerMutation = Mutex()
    @Volatile private var dataResetJournal: ProductDataResetJournal? = null
    @Volatile private var dataResetProcessKillAfterTorrentsForTest: Int? = null
    private var admissionJob: Job? = null
    private var dataResetJob: Job? = null

    private fun isClosed(): Boolean = closed.get() || host.stopped

    /** True from admission until a fresh profile is verified, across restarts. */
    val isActive: Boolean
        get() = active.get()

    /** Reloads a reset interrupted by process death and fences other mutations. */
    fun recoverJournal(): Result<ProductDataResetJournal?> {
        val recoveredDataReset = runCatching { ProductDataResetJournalStore.load(context) }
        val recoveredJournal = recoveredDataReset.getOrNull()
        if (recoveredJournal != null) {
            dataResetJournal = recoveredJournal
            active.set(true)
            publishDataReset(recoveredJournal)
        } else if (recoveredDataReset.isFailure) {
            active.set(true)
            mutableState.update {
                it.copy(
                    dataReset =
                        ProductDataResetState(
                            operationId = null,
                            phase = null,
                            completedTorrents = 0,
                            totalTorrents = 0,
                            deleteDataRequested = false,
                            downgradedToKeep = false,
                            failure =
                                ProductDataResetFailureState(
                                    "journal_invalid",
                                    boundedDataResetDetail(
                                        recoveredDataReset.exceptionOrNull()?.message
                                            ?: "data reset journal is invalid",
                                    ),
                                ),
                        ),
                    error = ProductError.Code.DATA_RESET_IN_PROGRESS,
                )
            }
        }
        return recoveredDataReset
    }

    /** Retires any admission or driving job; a persisted journal resumes later. */
    suspend fun cancelAndJoin() {
        while (true) {
            val (pendingAdmission, activeDrive) =
                synchronized(jobLock) {
                    closed.set(true)
                    val admission = admissionJob
                    val drive = dataResetJob
                    admissionJob = null
                    dataResetJob = null
                    admission to drive
                }
            if (pendingAdmission == null && activeDrive == null) return
            pendingAdmission?.cancelAndJoin()
            if (pendingAdmission != null && dataResetJournal == null) {
                active.set(false)
            }
            activeDrive?.cancelAndJoin()
        }
    }

    fun clearAllData(deleteDownloadedFiles: Boolean) {
        val launched =
            synchronized(jobLock) {
                if (isClosed()) {
                active.set(false)
                return
            }
                if (!active.compareAndSet(false, true)) {
                    null
                } else {
                    lateinit var job: Job
                    job =
                        scope.launch(start = CoroutineStart.LAZY) {
                            try {
                                admitDataReset(deleteDownloadedFiles)
                            } finally {
                                synchronized(jobLock) {
                                    if (admissionJob === job) admissionJob = null
                                }
                            }
                        }
                    admissionJob = job
                    job
                }
            }
        if (launched == null) {
            host.rejectMutationDuringDataReset()
            return
        }
        logInfo("data_reset_requested delete=$deleteDownloadedFiles")
        if (!isClosed()) refreshLifecycleInteractions()
        launched.start()
    }

    private suspend fun admitDataReset(deleteDownloadedFiles: Boolean) {
        try {
            host.clientReady.await()
            host.awaitProductCommands()
            val snapshot = dataResetSnapshot()
            check(snapshot.torrents.none { it.removalState != null }) {
                "wait for the current torrent removal to finish before clearing data"
            }
            val roots =
                withRootRegistry { registry ->
                    check(registry.pending == null) {
                        "wait for the current download-folder operation to finish"
                    }
                    check(
                        registry.selectionCandidate == null &&
                            registry.selectionRepairRootId == null,
                    ) { "finish or cancel the current download-folder selection" }
                    check(
                        registry.roots.map(ProductSafRootGrant::rootId).sorted() ==
                            snapshot.storage.roots.map { it.rootId }.sorted(),
                    ) { "Android and application download-folder registries differ" }
                    registry.roots.sortedBy(ProductSafRootGrant::rootId)
                }
            if (isClosed()) {
                active.set(false)
                return
            }
            val journal =
                ProductDataResetJournal.capture(
                    deleteData = deleteDownloadedFiles,
                    torrentIds = snapshot.torrents.map { it.torrentId },
                    roots = roots,
                )
            persistDataReset(journal)
            resumeDataReset(journal)
        } catch (error: Throwable) {
            if (dataResetJournal == null) {
                active.set(false)
                if (!isClosed()) refreshLifecycleInteractions()
            }
            if (error is CancellationException && isClosed()) return
            if (dataResetJournal == null) {
                logError(
                    "data_reset_start_failed delete=$deleteDownloadedFiles",
                    error,
                )
            }
            host.reportError(error)
        }
    }

    fun clearAllDataWithProcessKillForTest(
        deleteDownloadedFiles: Boolean,
        completedTorrents: Int,
    ) {
        check(ProductSafDocuments.isDebuggable(context)) {
            "data reset process-kill injection is debug-only"
        }
        require(completedTorrents > 0) { "process-kill cursor must be positive" }
        if (isClosed()) return
        dataResetProcessKillAfterTorrentsForTest = completedTorrents
        clearAllData(deleteDownloadedFiles)
    }

    fun retryDataReset() {
        if (isClosed()) return
        val resumed = dataResetJournal?.resumedAfterFailure() ?: return
        runCatching {
            persistDataReset(resumed)
            resumeDataReset(resumed)
        }.onFailure(host::reportError)
    }

    fun finishDataResetKeepingRemainingFiles() {
        if (isClosed()) return
        val resumed = dataResetJournal?.resumedKeepingRemainingFiles() ?: return
        runCatching {
            persistDataReset(resumed)
            resumeDataReset(resumed)
        }.onFailure(host::reportError)
    }

    fun dismissCompletedDataReset() {
        if (active.get()) return
        mutableState.update { it.copy(dataReset = null) }
    }

    fun resumeDataReset(journal: ProductDataResetJournal) {
        val launched =
            synchronized(jobLock) {
                if (isClosed()) {
                active.set(false)
                return
            }
                dataResetJournal = journal
                active.set(true)
                if (dataResetJob?.isActive == true) {
                    null
                } else {
                    lateinit var job: Job
                    job =
                        scope.launch(start = CoroutineStart.LAZY) {
                            try {
                                dataResetOwnerMutation.withLock {
                                    driveDataReset()
                                }
                            } finally {
                                synchronized(jobLock) {
                                    if (dataResetJob === job) dataResetJob = null
                                }
                            }
                        }
                    dataResetJob = job
                    job
                }
            }
        publishDataReset(journal)
        if (!isClosed()) refreshLifecycleInteractions()
        launched?.start()
    }

    private suspend fun driveDataReset() {
        val starting = dataResetJournal ?: return
        if (starting.failure != null) return
        try {
            var journal = starting
            while (true) {
                when (journal.phase) {
                    ProductDataResetPhase.REMOVING_TORRENTS -> {
                        if (!host.clientOpen) {
                            reopenProductApplication()
                        }
                        companion.stopCompanionForDataReset()
                        while (journal.nextTorrentIndex < journal.torrentIds.size) {
                            val torrentId = journal.torrentIds[journal.nextTorrentIndex]
                            removeDataResetTorrent(journal, torrentId)
                            journal = requireNotNull(dataResetJournal)
                            journal =
                                persistDataReset(
                                    journal.copy(
                                        nextTorrentIndex = journal.nextTorrentIndex + 1,
                                        failure = null,
                                    ),
                                )
                            maybeKillDataResetProcessForTest(journal)
                        }
                        closeProductApplication()
                        journal =
                            persistDataReset(
                                journal.copy(
                                    phase = ProductDataResetPhase.RESETTING_PROFILE,
                                    failure = null,
                                ),
                            )
                    }
                    ProductDataResetPhase.RESETTING_PROFILE -> {
                        check(!host.clientOpen) { "application client still owns the private profile" }
                        withContext(Dispatchers.IO) {
                            ProductPrivateProfileReset.reset(context.filesDir)
                            ProductPrivateProductStateReset.reset(context.noBackupFilesDir)
                        }
                        journal =
                            persistDataReset(
                                journal.copy(
                                    phase = ProductDataResetPhase.RELEASING_ROOTS,
                                    failure = null,
                                ),
                            )
                    }
                    ProductDataResetPhase.RELEASING_ROOTS -> {
                        releaseDataResetRoots(journal)
                        journal = requireNotNull(dataResetJournal)
                        journal =
                            persistDataReset(
                                journal.copy(
                                    phase = ProductDataResetPhase.RESETTING_PREFERENCES,
                                    failure = null,
                                ),
                            )
                    }
                    ProductDataResetPhase.RESETTING_PREFERENCES -> {
                        resetProductPreferencesForDataReset()
                        resetPresentationStateForDataReset()
                        journal =
                            persistDataReset(
                                journal.copy(
                                    phase = ProductDataResetPhase.RESTARTING_APPLICATION,
                                    failure = null,
                                ),
                            )
                    }
                    ProductDataResetPhase.RESTARTING_APPLICATION -> {
                        settings.recoveryNetworkGateClosed.set(false)
                        if (!host.clientOpen) {
                            reopenProductApplication()
                        }
                        journal =
                            persistDataReset(
                                journal.copy(
                                    phase = ProductDataResetPhase.VERIFYING_APPLICATION,
                                    failure = null,
                                ),
                            )
                    }
                    ProductDataResetPhase.VERIFYING_APPLICATION -> {
                        settings.recoveryNetworkGateClosed.set(false)
                        if (!host.clientOpen) {
                            reopenProductApplication()
                        }
                        val snapshot = dataResetSnapshot()
                        check(snapshot.revision == "0") { "fresh profile revision is not zero" }
                        check(snapshot.torrents.isEmpty()) { "fresh profile still contains torrents" }
                        check(snapshot.storage.roots.isEmpty()) {
                            "fresh profile still contains download folders"
                        }
                        check(snapshot.storage.defaultRoot == null) {
                            "fresh profile still has a default download folder"
                        }
                        check(snapshot.storage.showAddOptions && snapshot.storage.showFileSelection) {
                            "fresh profile add preferences are not defaults"
                        }
                        ProductDataResetJournalStore.clear(context)
                        dataResetJournal = null
                        active.set(false)
                        refreshLifecycleInteractions()
                        Log.i(
                            TAG,
                            "data_reset_completed operation=${journal.operationId} " +
                                "torrents=${journal.torrentIds.size} " +
                                "delete=${journal.deleteDataRequested} " +
                                "downgraded=${journal.downgradedToKeep}",
                        )
                        mutableState.update {
                            it.copy(
                                ready = true,
                                error = null,
                                dataReset =
                                    ProductDataResetState(
                                        operationId = journal.operationId,
                                        phase = ProductDataResetPhase.VERIFYING_APPLICATION,
                                        completedTorrents = journal.torrentIds.size,
                                        totalTorrents = journal.torrentIds.size,
                                        deleteDataRequested = journal.deleteDataRequested,
                                        downgradedToKeep = journal.downgradedToKeep,
                                        complete = true,
                                    ),
                            )
                        }
                        return
                    }
                }
            }
        } catch (error: Throwable) {
            if (error is CancellationException && isClosed()) return
            val current = dataResetJournal ?: return
            val failure =
                ProductDataResetFailure(
                    code = dataResetFailureCode(error),
                    detail = boundedDataResetDetail(productFailureDetail(error, context.getString(R.string.error_operation_failed))),
                    torrentId =
                        current.torrentIds.getOrNull(current.nextTorrentIndex)
                            ?.takeIf {
                                current.phase == ProductDataResetPhase.REMOVING_TORRENTS
                            },
                )
            runCatching {
                persistDataReset(
                    current.copy(retryCurrentTorrent = false, failure = failure),
                )
            }
                .onFailure(error::addSuppressed)
            Log.e(TAG, "product data reset failed phase=${current.phase}", error)
            mutableState.update { it.copy(error = null) }
        }
    }

    private fun maybeKillDataResetProcessForTest(journal: ProductDataResetJournal) {
        val completed = dataResetProcessKillAfterTorrentsForTest ?: return
        if (journal.completedTorrentCount != completed) return
        dataResetProcessKillAfterTorrentsForTest = null
        Log.i(
            TAG,
            "data_reset_process_kill operation=${journal.operationId} " +
                "completed=${journal.completedTorrentCount} total=${journal.torrentIds.size}",
        )
        android.os.Process.killProcess(android.os.Process.myPid())
    }

    private suspend fun removeDataResetTorrent(
        journal: ProductDataResetJournal,
        torrentId: String,
    ) {
        withTimeout(DATA_RESET_TORRENT_TIMEOUT_MILLIS) {
            var currentJournal = journal
            while (true) {
                val torrent = dataResetSnapshot().torrents.singleOrNull { it.torrentId == torrentId }
                if (torrent == null) {
                    if (currentJournal.retryCurrentTorrent) {
                        persistDataReset(currentJournal.copy(retryCurrentTorrent = false))
                    }
                    return@withTimeout
                }
                if (currentJournal.retryCurrentTorrent) {
                    when (torrent.removalState) {
                        RemovalState.FAILED -> {
                            host.dispatchForResponse(
                                Command.RemoveTorrent(
                                    torrentId,
                                    if (currentJournal.deleteRemainingData) {
                                        RemovalDataPolicy.DELETE_DATA
                                    } else {
                                        RemovalDataPolicy.KEEP
                                    },
                                ),
                                dataResetOwner = true,
                            )
                            currentJournal =
                                persistDataReset(currentJournal.copy(retryCurrentTorrent = false))
                            continue
                        }
                        RemovalState.AWAITING_PLATFORM -> {
                            if (!currentJournal.deleteRemainingData) {
                                val plan = client.safRemovalPlan(torrentId)
                                client.failSafRemoval(
                                    torrentId,
                                    plan.operationId,
                                    "clear data explicitly continued without deleting files",
                                )
                                host.dispatchForResponse(
                                    Command.RemoveTorrent(torrentId, RemovalDataPolicy.KEEP),
                                    dataResetOwner = true,
                                )
                                currentJournal =
                                    persistDataReset(
                                        currentJournal.copy(retryCurrentTorrent = false),
                                    )
                                continue
                            }
                        }
                        else -> Unit
                    }
                    currentJournal =
                        persistDataReset(currentJournal.copy(retryCurrentTorrent = false))
                }
                when (torrent.removalState) {
                    RemovalState.FAILED -> error(torrent.error ?: "torrent removal failed")
                    RemovalState.AWAITING_PLATFORM -> {
                        check(currentJournal.deleteRemainingData) {
                            "keep-files clear unexpectedly requested platform deletion"
                        }
                        val plan = client.safRemovalPlan(torrentId)
                        try {
                            val treeUri =
                                ProductSafRootRegistry.treeForRoot(
                                    context,
                                    plan.storageRoot,
                                ) ?: throw SafStorageRequestException(
                                    SafStorageFailureKind.GRANT_UNAVAILABLE,
                                    "persisted SAF grant is unavailable for the torrent root",
                                )
                            withContext(Dispatchers.IO) {
                                ProductSafDocuments.deleteData(
                                    context,
                                    treeUri,
                                    plan,
                                )
                            }
                            client.confirmSafRemoval(torrentId, plan.operationId)
                        } catch (error: Throwable) {
                            runCatching {
                                client.failSafRemoval(
                                    torrentId,
                                    plan.operationId,
                                    boundedDataResetDetail(productFailureDetail(error, context.getString(R.string.error_operation_failed))),
                                )
                            }.onFailure(error::addSuppressed)
                            throw error
                        }
                    }
                    null -> {
                        host.dispatchForResponse(
                            Command.RemoveTorrent(
                                torrentId,
                                if (currentJournal.deleteRemainingData) {
                                    RemovalDataPolicy.DELETE_DATA
                                } else {
                                    RemovalDataPolicy.KEEP
                                },
                            ),
                            dataResetOwner = true,
                        )
                    }
                    else -> delay(DATA_RESET_POLL_MILLIS)
                }
            }
        }
    }

    private fun releaseDataResetRoots(starting: ProductDataResetJournal) {
        var journal = starting
        val currentRegistry = ProductSafRootRegistry.load(context)
        if (currentRegistry.roots.isNotEmpty()) {
            ProductSafRootRegistry.clearCaptured(context, journal.roots)
        } else {
            check(currentRegistry.pending == null && currentRegistry.selectionCandidate == null) {
                "empty SAF registry retains a pending operation"
            }
        }
        while (journal.nextRootIndex < journal.roots.size) {
            val root = journal.roots[journal.nextRootIndex]
            ProductSafDocuments.releaseGrantIfUnregistered(context, Uri.parse(root.treeUri))
            journal =
                persistDataReset(
                    journal.copy(nextRootIndex = journal.nextRootIndex + 1, failure = null),
                )
        }
    }

    private fun resetProductPreferencesForDataReset() {
        check(settings.resetLifecyclePreferenceStore()) { "could not reset lifecycle preferences" }
        check(ProductNetworkPreference.reset(context)) { "could not reset network preferences" }
        check(ProductPowerPreference.reset(context)) { "could not reset power preferences" }
        check(SharePeerHintPreference.reset(context)) { "could not reset share preference" }
        check(ProductCompanionPreference.reset(context)) { "could not reset companion preference" }
        check(ProductDataSyncQuotaFence.clearForUserVisibleStart(context)) {
            "could not reset data-sync quota state"
        }
        check(host.notifications.resetProductPreferencesAndEvents(host.interactionLeaseCount)) {
            "could not reset notification preferences or posted product notifications"
        }
        settings.restoreDefaultsAfterDataReset()
    }

    private fun resetPresentationStateForDataReset() {
        mutableState.update { current ->
            ProductState(
                ready = false,
                dataReset = current.dataReset,
                lifecycle = current.lifecycle,
                preventSleepDuringActiveDownloads = current.preventSleepDuringActiveDownloads,
                sharePeerHintChoice = current.sharePeerHintChoice,
                network = current.network,
                notifications = current.notifications,
                presentationGeneration = current.presentationGeneration,
            )
        }
    }

    private suspend fun dataResetSnapshot(): ServiceSnapshot {
        val outcome =
            host.dispatchForResponse(Command.Snapshot, dataResetOwner = true).outcome
                as? ResponseOutcome.Success
                ?: error("data reset snapshot failed")
        return outcome.snapshot
    }

    private fun persistDataReset(journal: ProductDataResetJournal): ProductDataResetJournal {
        persistJournal(journal)
        dataResetJournal = journal
        publishDataReset(journal)
        return journal
    }

    private fun publishDataReset(journal: ProductDataResetJournal) {
        mutableState.update {
            it.copy(
                dataReset =
                    ProductDataResetState(
                        operationId = journal.operationId,
                        phase = journal.phase,
                        completedTorrents = journal.completedTorrentCount,
                        totalTorrents = journal.torrentIds.size,
                        deleteDataRequested = journal.deleteDataRequested,
                        downgradedToKeep = journal.downgradedToKeep,
                        failure =
                            journal.failure?.let { failure ->
                                ProductDataResetFailureState(
                                    failure.code,
                                    failure.detail,
                                    failure.torrentId,
                                )
                            },
                    ),
                error = null,
            )
        }
    }
}

/** The journal to retry a failed reset with, or null when it has not failed. */
internal fun ProductDataResetJournal.resumedAfterFailure(): ProductDataResetJournal? {
    val failed = failure ?: return null
    return copy(
        retryCurrentTorrent =
            phase == ProductDataResetPhase.REMOVING_TORRENTS && failed.torrentId != null,
        failure = null,
    )
}

/**
 * The journal that continues a failed deletion while keeping the files that
 * remain, or null when there is no failed deletion to downgrade.
 */
internal fun ProductDataResetJournal.resumedKeepingRemainingFiles(): ProductDataResetJournal? =
    if (
        phase != ProductDataResetPhase.REMOVING_TORRENTS ||
        failure == null ||
        !deleteRemainingData
    ) {
        null
    } else {
        copy(
            deleteRemainingData = false,
            retryCurrentTorrent = true,
            failure = null,
        )
    }

/** Truncates [detail] on a code point boundary to the journal's byte limit. */
internal fun boundedDataResetDetail(detail: String): String {
    if (detail.toByteArray(Charsets.UTF_8).size <= ProductDataResetJournal.MAX_FAILURE_DETAIL_BYTES) {
        return detail
    }
    var bytes = 0
    var boundary = 0
    while (boundary < detail.length) {
        val codePoint = detail.codePointAt(boundary)
        val encodedBytes = String(Character.toChars(codePoint)).toByteArray(Charsets.UTF_8).size
        if (bytes + encodedBytes > ProductDataResetJournal.MAX_FAILURE_DETAIL_BYTES) break
        bytes += encodedBytes
        boundary += Character.charCount(codePoint)
    }
    return detail.substring(0, boundary)
}

/** The bounded failure code persisted in the reset journal. */
internal fun dataResetFailureCode(error: Throwable): String =
    when (error) {
        is SafStorageRequestException -> error.kind.name.lowercase()
        is TimeoutCancellationException -> "torrent_timeout"
        is SecurityException -> "security_rejected"
        is IllegalArgumentException -> "unsafe_state"
        is IllegalStateException -> "operation_failed"
        else -> "internal_failure"
    }

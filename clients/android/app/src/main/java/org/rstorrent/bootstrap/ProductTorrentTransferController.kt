package org.rstorrent.bootstrap

import android.content.Context
import android.net.Uri
import android.os.CancellationSignal
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import android.util.Log
import java.io.FileNotFoundException
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.runInterruptible
import kotlinx.coroutines.supervisorScope
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import org.rstorrent.bootstrap.ui.productFailureDetail
import org.rstorrent.bootstrap.uniffi.AndroidApplicationClient
import org.rstorrent.session.uniffi.AddTorrentBytesRequest
import org.rstorrent.session.uniffi.AddTorrentDisposition
import org.rstorrent.session.uniffi.AddTorrentResult
import org.rstorrent.session.uniffi.Command
import org.rstorrent.session.uniffi.CommandResult
import org.rstorrent.session.uniffi.FilePriority
import org.rstorrent.session.uniffi.FileSafetySettings
import org.rstorrent.session.uniffi.FileSelectionIntent
import org.rstorrent.session.uniffi.FileSelectionOverride
import org.rstorrent.session.uniffi.PendingFileSelectionBase
import org.rstorrent.session.uniffi.RemovalDataPolicy
import org.rstorrent.session.uniffi.ResponseEnvelope
import org.rstorrent.session.uniffi.ResponseOutcome
import org.rstorrent.session.uniffi.TorrentListImportTarget

private const val TAG = "RSTorrentProduct"

/**
 * Adds, imports, exports and controls torrents on behalf of the product
 * service. Owns the FIFO batch mutex that keeps an Undo from interleaving with
 * the batch it reverses, and the single torrent-list transfer slot.
 */
internal class ProductTorrentTransferController(
    private val host: ProductServiceHost,
    /** Queues adds made before a usable download folder exists. */
    private val holdForStorageRoot: (
        kind: ExternalIntakeKind,
        values: List<String>,
        awaitFileSelection: Boolean,
    ) -> Boolean,
) {
    private val context: Context
        get() = host.context
    private val scope = host.scope
    private val mutableState = host.mutableState
    private val client: AndroidApplicationClient
        get() = host.client

    private val torrentCommandFailureSequence = AtomicLong()
    private val alreadyPresentSequence = AtomicLong()
    private val torrentListNoticeSequence = AtomicLong()
    private val torrentListBusy = AtomicBoolean(false)

    // Serializes torrent command batches so an Undo cannot interleave with the
    // batch it reverses. Mutex waiters are served in FIFO order.
    private val torrentCommandBatches = Mutex()

    fun addMagnet(
        magnet: String,
        skipFiles: List<UInt>,
        startContent: Boolean,
        awaitFileSelection: Boolean,
        downloadAll: Boolean,
    ) {
        addMagnets(
            listOf(magnet),
            skipFiles,
            startContent,
            awaitFileSelection,
            downloadAll,
            summarize = false,
        )
    }

    /**
     * Adds [magnets] in order. A failed add does not stop later ones, and
     * matches already in the session are reported together once the batch ends.
     * With [summarize], the batch ends with one added/already present/failed
     * summary instead of per-add messages.
     */
    fun addMagnets(
        magnets: List<String>,
        skipFiles: List<UInt>,
        startContent: Boolean,
        awaitFileSelection: Boolean,
        downloadAll: Boolean,
        summarize: Boolean,
    ) {
        if (magnets.isEmpty() || host.rejectMutationDuringDataReset()) return
        val storageRoot = host.currentSafRootForAdd()
        if (storageRoot == null) {
            val held =
                startContent && skipFiles.isEmpty() &&
                    holdForStorageRoot(
                        ExternalIntakeKind.MAGNET,
                        if (summarize) magnets.take(MAX_BATCH_ADD_ITEMS) else magnets,
                        awaitFileSelection && !downloadAll,
                    )
            if (!held) {
                mutableState.update { it.copy(error = ProductError.Code.SELECT_DOWNLOAD_FOLDER) }
            }
            return
        }
        if (summarize && !beginTorrentListActivity(TorrentListActivity.ADDING, export = false)) return
        val batch = if (summarize) magnets.take(MAX_BATCH_ADD_ITEMS) else magnets
        if (downloadAll) mutableState.update { it.copy(quickAddsInFlight = it.quickAddsInFlight + 1) }
        scope.launch {
            try {
                host.clientReady.await()
                val alreadyPresent = mutableListOf<String>()
                val summary = TorrentAddSummaryBuilder()
                for (magnet in batch) {
                    try {
                        val result = dispatchAddResult(
                            Command.AddMagnet(
                                magnet = magnet.trim(),
                                storageRoot = storageRoot,
                                startContent = startContent,
                                awaitFileSelection = awaitFileSelection || downloadAll,
                                skipFiles = skipFiles,
                            ),
                        )
                        if (downloadAll && result.disposition == AddTorrentDisposition.Added) {
                            downloadAllPendingAwait(result.torrentId)
                        }
                        if (result.disposition == AddTorrentDisposition.AlreadyPresent) {
                            alreadyPresent += result.torrentId
                        }
                        if (result.disposition == AddTorrentDisposition.Added) {
                            summary.added()
                        } else {
                            summary.alreadyPresent()
                        }
                        logAddResult(result, magnetV1(magnet), magnetV2(magnet))
                    } catch (error: Throwable) {
                        if (error is CancellationException) throw error
                        if (summarize) {
                            Log.w(TAG, "magnet_batch_add_failed", error)
                            summary.failed(magnetDisplayName(magnet), torrentAddFailureReason(error))
                        } else {
                            host.reportError(error)
                        }
                    }
                }
                if (summarize) {
                    summary.failedUnlisted(magnets.size - batch.size)
                    publishTorrentListNotice { TorrentListNotice.Summary(it, summary.build()) }
                } else {
                    publishAlreadyPresent(alreadyPresent, startContent)
                }
            } catch (error: Throwable) {
                host.reportError(error)
            } finally {
                if (downloadAll) mutableState.update { it.copy(quickAddsInFlight = it.quickAddsInFlight - 1) }
                if (summarize) endTorrentListActivity()
            }
        }
    }

    fun publishAlreadyPresent(torrentIds: List<String>, resumeOnRestore: Boolean) {
        if (torrentIds.isEmpty()) return
        val sequence = alreadyPresentSequence.incrementAndGet()
        mutableState.update { state ->
            state.copy(
                alreadyPresentNotice =
                    alreadyPresentNotice(sequence, torrentIds, state.torrents, resumeOnRestore),
            )
        }
    }

    fun clearAlreadyPresentNotice(sequence: Long) {
        mutableState.update {
            if (it.alreadyPresentNotice?.sequence == sequence) it.copy(alreadyPresentNotice = null)
            else it
        }
    }

    fun addTorrentFile(
        uri: Uri,
        startContent: Boolean,
        awaitFileSelection: Boolean,
    ) {
        if (host.rejectMutationDuringDataReset()) return
        val storageRoot = host.currentSafRootForAdd()
        if (storageRoot == null) {
            val held =
                startContent &&
                    holdForStorageRoot(
                        ExternalIntakeKind.TORRENT_FILE,
                        listOf(uri.toString()),
                        awaitFileSelection,
                    )
            if (!held) {
                mutableState.update { it.copy(error = ProductError.Code.SELECT_DOWNLOAD_FOLDER) }
            }
            return
        }
        scope.launch(Dispatchers.IO) {
            try {
                host.clientReady.await()
                val source = readTorrentSource(uri)
                dispatchTorrentSource(
                    source,
                    startContent,
                    storageRoot = storageRoot,
                    awaitFileSelection = awaitFileSelection,
                )
            } catch (error: Throwable) {
                host.reportError(error)
            }
        }
    }

    /**
     * Adds several picked .torrent files one after another and ends with one
     * added/already present/failed summary. Without a usable download folder
     * the files wait in the intake dialog like a single in-app pick.
     */
    fun addTorrentFiles(
        uris: List<Uri>,
        awaitFileSelection: Boolean,
    ) {
        if (uris.isEmpty() || host.rejectMutationDuringDataReset()) return
        val batch = uris.take(MAX_BATCH_ADD_ITEMS)
        val storageRoot = host.currentSafRootForAdd()
        if (storageRoot == null) {
            val held =
                holdForStorageRoot(
                    ExternalIntakeKind.TORRENT_FILE,
                    batch.map(Uri::toString),
                    awaitFileSelection,
                )
            if (!held) {
                mutableState.update { it.copy(error = ProductError.Code.SELECT_DOWNLOAD_FOLDER) }
            }
            return
        }
        if (!beginTorrentListActivity(TorrentListActivity.ADDING, export = false)) return
        scope.launch(Dispatchers.IO) {
            try {
                host.clientReady.await()
                val summary = TorrentAddSummaryBuilder()
                for (uri in batch) {
                    try {
                        val add =
                            dispatchTorrentSourceResult(
                                readTorrentSource(uri),
                                startContent = true,
                                selection = FileSelectionIntent.All,
                                storageRoot = storageRoot,
                                awaitFileSelection = awaitFileSelection,
                            )
                        logAddResult(add, null)
                        if (add.disposition == AddTorrentDisposition.Added) {
                            summary.added()
                        } else {
                            summary.alreadyPresent()
                        }
                    } catch (error: Throwable) {
                        if (error is CancellationException) throw error
                        Log.w(TAG, "torrent_file_batch_add_failed", error)
                        summary.failed(
                            pickedDocumentMetadata(uri).displayLabel
                                ?: uri.lastPathSegment
                                ?: context.getString(R.string.torrent_file),
                            torrentAddFailureReason(error),
                        )
                    }
                }
                summary.failedUnlisted(uris.size - batch.size)
                publishTorrentListNotice { TorrentListNotice.Summary(it, summary.build()) }
            } catch (error: Throwable) {
                if (error is CancellationException) throw error
                host.reportError(error)
            } finally {
                endTorrentListActivity()
            }
        }
    }

    /** Writes the engine's torrent list bundle to a document the user created. */
    fun exportTorrentList(destination: Uri) {
        if (!beginTorrentListActivity(TorrentListActivity.EXPORTING, export = true)) return
        scope.launch(Dispatchers.IO) {
            var written = false
            try {
                host.clientReady.await()
                val bundle = client.exportTorrentList()
                try {
                    runInterruptible {
                        val output =
                            context.contentResolver.openOutputStream(destination, "w")
                                ?: throw FileNotFoundException()
                        output.use { it.write(bundle) }
                    }
                } catch (error: Exception) {
                    if (error is CancellationException) throw error
                    Log.w(TAG, "torrent_list_export_write_failed", error)
                    publishTorrentListNotice {
                        TorrentListNotice.Failed(it, export = true, TorrentListFailure.WRITE_FAILED)
                    }
                    return@launch
                }
                written = true
                Log.i(TAG, "torrent_list_exported bytes=${bundle.size}")
                publishTorrentListNotice { TorrentListNotice.Exported(it) }
            } catch (error: Throwable) {
                if (error is CancellationException) throw error
                Log.e(TAG, "torrent_list_export_failed", error)
                publishTorrentListNotice {
                    TorrentListNotice.Failed(
                        it,
                        export = true,
                        TorrentListFailure.ENGINE,
                        productFailureDetail(error, context.getString(R.string.error_operation_failed)),
                    )
                }
            } finally {
                // Do not leave an empty or partial bundle behind.
                if (!written) {
                    runCatching { DocumentsContract.deleteDocument(context.contentResolver, destination) }
                }
                endTorrentListActivity()
            }
        }
    }

    /**
     * Imports a torrent list bundle into the current default download folder.
     * Torrents whose saved folder name matches another folder keep it.
     */
    fun importTorrentList(source: Uri) {
        if (host.rejectMutationDuringDataReset()) return
        val storageRoot = host.currentSafRootForAdd()
        if (storageRoot == null) {
            publishTorrentListNotice {
                TorrentListNotice.Failed(it, export = false, TorrentListFailure.NO_DOWNLOAD_FOLDER)
            }
            return
        }
        if (!beginTorrentListActivity(TorrentListActivity.IMPORTING, export = false)) return
        scope.launch(Dispatchers.IO) {
            try {
                host.clientReady.await()
                val bundle =
                    try {
                        readPickedTorrentListBundle(source)
                    } catch (error: Exception) {
                        if (error is CancellationException) throw error
                        Log.w(TAG, "torrent_list_import_read_failed", error)
                        val failure =
                            when (error) {
                                is OversizedTorrentSourceException -> TorrentListFailure.TOO_LARGE
                                is EmptyTorrentSourceException -> TorrentListFailure.EMPTY
                                else -> TorrentListFailure.READ_FAILED
                            }
                        publishTorrentListNotice {
                            TorrentListNotice.Failed(it, export = false, failure)
                        }
                        return@launch
                    }
                val report =
                    host.withProductCommand {
                        client.importTorrentBundle(
                            bundle,
                            TorrentListImportTarget(
                                storageRoot = storageRoot,
                                keepMatchingLocations = true,
                            ),
                        )
                    }
                Log.i(
                    TAG,
                    "torrent_list_imported bytes=${bundle.size} added=${report.added} " +
                        "already_present=${report.alreadyPresent} failed=${report.failed.size}",
                )
                publishTorrentListNotice {
                    TorrentListNotice.Summary(it, torrentListImportSummary(report))
                }
            } catch (error: Throwable) {
                if (error is CancellationException) throw error
                Log.e(TAG, "torrent_list_import_failed", error)
                publishTorrentListNotice {
                    TorrentListNotice.Failed(
                        it,
                        export = false,
                        TorrentListFailure.ENGINE,
                        torrentAddFailureReason(error),
                    )
                }
            } finally {
                endTorrentListActivity()
            }
        }
    }

    fun clearTorrentListNotice(sequence: Long) {
        mutableState.update {
            if (it.torrentListNotice?.sequence == sequence) it.copy(torrentListNotice = null) else it
        }
    }

    private suspend fun readPickedTorrentListBundle(uri: Uri): ByteArray {
        val knownLength = pickedDocumentMetadata(uri).knownLength
        val cancellation = CancellationSignal()
        return readTorrentListBundle(
            openInput = {
                val descriptor =
                    context.contentResolver.openFileDescriptor(uri, "r", cancellation)
                        ?: throw FileNotFoundException()
                ParcelFileDescriptor.AutoCloseInputStream(descriptor)
            },
            knownLength = knownLength,
            cancelled = { cancellation.isCanceled },
            onCancel = cancellation::cancel,
        )
    }

    /** Name and size of a picked document; empty when the provider does not answer. */
    private suspend fun pickedDocumentMetadata(uri: Uri): ExternalContentMetadata =
        supervisorScope {
            val cancellation = CancellationSignal()
            val query =
                async(Dispatchers.IO) {
                    runCatching {
                        runInterruptible {
                            context.contentResolver
                                .query(
                                    uri,
                                    arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE),
                                    null,
                                    null,
                                    null,
                                    cancellation,
                                ).use(::externalContentMetadataFromCursor)
                        }
                    }.getOrNull()
                }
            try {
                withTimeoutOrNull(EXTERNAL_PROVIDER_TIMEOUT_MILLIS) { query.await() }
                    ?: ExternalContentMetadata(null, null, null)
            } finally {
                cancellation.cancel()
                query.cancelAndJoin()
            }
        }

    private fun beginTorrentListActivity(
        activity: TorrentListActivity,
        export: Boolean,
    ): Boolean {
        if (!torrentListBusy.compareAndSet(false, true)) {
            publishTorrentListNotice {
                TorrentListNotice.Failed(it, export, TorrentListFailure.BUSY)
            }
            return false
        }
        // Keep the service running until the work finishes, even off screen.
        ProductInteractionRegistry.setLease(ProductEngineService.INTERACTION_TORRENT_LIST_TRANSFER, true)
        mutableState.update { it.copy(torrentListActivity = activity) }
        return true
    }

    private fun endTorrentListActivity() {
        mutableState.update { it.copy(torrentListActivity = null) }
        ProductInteractionRegistry.setLease(ProductEngineService.INTERACTION_TORRENT_LIST_TRANSFER, false)
        torrentListBusy.set(false)
    }

    private fun publishTorrentListNotice(notice: (Long) -> TorrentListNotice) {
        val sequence = torrentListNoticeSequence.incrementAndGet()
        mutableState.update { it.copy(torrentListNotice = notice(sequence)) }
    }

    /** A reason for one failed add: plain copy for local causes, else the engine's message. */
    private fun torrentAddFailureReason(error: Throwable): String {
        val reason =
            when (error) {
                is EmptyTorrentSourceException -> R.string.add_failure_empty_file
                is OversizedTorrentSourceException -> R.string.add_failure_file_too_large
                is TorrentSourceReadTimeoutException -> R.string.add_failure_read_timeout
                is TorrentSourceReadException,
                is SecurityException,
                is FileNotFoundException,
                -> R.string.add_failure_read_failed
                is ProductDataResetInProgressException -> R.string.error_data_reset_in_progress
                else -> null
            }
        return reason?.let(context::getString)
            ?: productFailureDetail(error, context.getString(R.string.error_operation_failed))
    }

    fun addTorrentBytes(
        source: ByteArray,
        startContent: Boolean,
        selection: FileSelectionIntent,
        awaitFileSelection: Boolean,
    ) {
        if (host.rejectMutationDuringDataReset()) return
        val storageRoot = host.currentSafRootForAdd()
        if (storageRoot == null) {
            mutableState.update { it.copy(error = ProductError.Code.SELECT_DOWNLOAD_FOLDER) }
            return
        }
        scope.launch(Dispatchers.IO) {
            try {
                host.clientReady.await()
                require(source.isNotEmpty()) { "Torrent file is empty" }
                require(source.size <= MAX_TORRENT_SOURCE_BYTES) {
                    "Torrent file exceeds the ${MAX_TORRENT_SOURCE_BYTES / (1024 * 1024)} MiB limit"
                }
                dispatchTorrentSource(
                    source,
                    startContent,
                    selection,
                    storageRoot,
                    awaitFileSelection,
                )
            } catch (error: Throwable) {
                host.reportError(error)
            }
        }
    }

    private suspend fun dispatchTorrentSource(
        source: ByteArray,
        startContent: Boolean,
        selection: FileSelectionIntent = FileSelectionIntent.All,
        storageRoot: String,
        awaitFileSelection: Boolean,
    ) {
        val add =
            dispatchTorrentSourceResult(
                source,
                startContent,
                selection,
                storageRoot,
                awaitFileSelection,
            )
        if (add.disposition == AddTorrentDisposition.AlreadyPresent) {
            publishAlreadyPresent(listOf(add.torrentId), startContent)
        }
        logAddResult(add, null)
    }

    suspend fun dispatchTorrentSourceResult(
        source: ByteArray,
        startContent: Boolean,
        selection: FileSelectionIntent,
        storageRoot: String,
        awaitFileSelection: Boolean = false,
    ): AddTorrentResult {
        val request =
            AddTorrentBytesRequest(
                version = 1U.toUShort(),
                requestId = host.nextRequestId(),
                expectedRevision = null,
                storageRoot = storageRoot,
                startContent = startContent,
                awaitFileSelection = awaitFileSelection,
                selection = selection,
                sourceLength = source.size.toUInt(),
            )
        val response =
            host.withProductCommand {
                client.addTorrentBytes(request, source)
            }
        val outcome = response.outcome
        if (outcome is ResponseOutcome.Error) error(outcome.error.message)
        return addResult(response)
    }

    private suspend fun readTorrentSource(uri: Uri): ByteArray =
        BoundedTorrentSourceReader.read(
            openInput = {
                context.contentResolver.openInputStream(uri) ?: throw FileNotFoundException()
            },
        ).bytes

    fun pause(torrentId: String) {
        dispatchTorrentCommands(listOf(Command.Pause(torrentId)))
    }

    fun resume(torrentId: String) {
        dispatchTorrentCommands(listOf(Command.Resume(torrentId)))
    }

    fun forceRecheck(torrentId: String) {
        dispatchTorrentCommands(listOf(Command.ForceRecheck(torrentId)))
    }

    fun moveDownloadToTop(torrentId: String) {
        dispatchTorrentCommands(listOf(Command.MoveDownloadToTop(torrentId)))
    }

    fun moveDownloadToBottom(torrentId: String) {
        dispatchTorrentCommands(listOf(Command.MoveDownloadToBottom(torrentId)))
    }

    fun archive(torrentIds: Collection<String>) {
        dispatchTorrentCommands(torrentIds.map(Command::Archive))
    }

    /** Restores in order, then resumes [resume] (used to undo an archive). */
    fun restoreArchive(
        torrentIds: Collection<String>,
        resume: Collection<String>,
    ) {
        dispatchTorrentCommands(
            torrentIds.map(Command::RestoreArchive) + resume.map(Command::Resume),
        )
    }

    fun removeTorrent(
        torrentId: String,
        policy: RemovalDataPolicy,
    ) {
        dispatchTorrentCommands(listOf(Command.RemoveTorrent(torrentId, policy)))
    }

    fun moveDownloadsToTop(torrentIds: List<String>) {
        // Moving each to the top in reverse keeps the selection's list order.
        dispatchTorrentCommands(torrentIds.reversed().map(Command::MoveDownloadToTop))
    }

    fun moveDownloadsToBottom(torrentIds: List<String>) {
        dispatchTorrentCommands(torrentIds.map(Command::MoveDownloadToBottom))
    }

    fun clearTorrentCommandFailure(sequence: Long) {
        mutableState.update {
            if (it.torrentCommandFailure?.sequence == sequence) it.copy(torrentCommandFailure = null)
            else it
        }
    }

    /**
     * Runs torrent commands in order, one batch at a time, so dependent
     * commands and later batches keep their order. A rejected command is
     * reported as a transient failure rather than the library error card, and
     * later commands still run.
     */
    private fun dispatchTorrentCommands(commands: List<Command>) {
        if (commands.isEmpty()) return
        scope.launch {
            try {
                host.clientReady.await()
            } catch (error: Throwable) {
                host.reportError(error)
                return@launch
            }
            torrentCommandBatches.withLock {
                for (command in commands) {
                    try {
                        host.dispatchAwait(command)
                    } catch (error: Throwable) {
                        if (error is CancellationException) throw error
                        reportTorrentCommandFailure(error)
                    }
                }
            }
        }
    }

    /** Runs one batch in order and stops at the first rejected command. */
    suspend fun dispatchBatchAwait(commands: List<Command>) {
        torrentCommandBatches.withLock {
            commands.forEach { host.dispatchAwait(it) }
        }
    }

    fun reportTorrentCommandFailure(error: Throwable) {
        if (error is ProductDataResetInProgressException) {
            host.reportError(error)
            return
        }
        Log.e(TAG, "torrent command failed", error)
        val sequence = torrentCommandFailureSequence.incrementAndGet()
        mutableState.update {
            it.copy(
                torrentCommandFailure =
                    TorrentCommandFailure(
                        sequence,
                        productFailureDetail(error, context.getString(R.string.error_operation_failed)),
                    ),
            )
        }
    }

    fun setShowFileSelection(show: Boolean) {
        host.dispatch(Command.SetShowFileSelection(show))
    }

    fun confirmPendingFileSelection(
        torrentId: String,
        catalogId: String,
        base: PendingFileSelectionBase,
        overrides: List<FileSelectionOverride>,
        disableFuture: Boolean,
    ) {
        host.dispatch(
            Command.ConfirmPendingFileSelection(
                torrentId,
                catalogId,
                base,
                overrides,
                disableFuture,
            ),
        )
    }

    fun downloadAllPendingAdd(
        torrentId: String,
        disableFuture: Boolean,
    ) {
        host.dispatch(Command.DownloadAllPendingAdd(torrentId, disableFuture))
    }

    fun cancelPendingAdd(torrentId: String) {
        host.dispatch(Command.CancelPendingAdd(torrentId))
    }

    fun setFileSafetyOverride(torrentId: String, files: List<UInt>, allowed: Boolean) {
        if (files.isEmpty()) return
        dispatchTorrentCommands(listOf(Command.SetFileSafetyOverride(torrentId, files, allowed)))
    }

    fun updateFileSafety(settings: FileSafetySettings, expected: FileSafetySettings) {
        if (host.rejectMutationDuringDataReset()) return
        scope.launch {
            try {
                host.clientReady.await()
                val current = mutableState.value
                check(current.clientSettings?.configured?.fileSafety == expected) { context.getString(R.string.safety_conflict) }
                host.dispatchForResponse(Command.UpdateFileSafetySettings(settings), current.latestDurableRevision())
            } catch (error: Throwable) { host.reportError(error) }
        }
    }

    fun setFilePriority(
        torrentId: String,
        fileIndices: List<UInt>,
        priority: FilePriority,
    ) {
        if (fileIndices.isEmpty()) return
        dispatchTorrentCommands(
            listOf(
                Command.SetFilePriority(
                    torrentId,
                    fileIndices,
                    priority,
                ),
            ),
        )
    }

    fun downloadFilesNow(
        torrentId: String,
        fileIndices: List<UInt>,
    ) {
        if (fileIndices.isEmpty()) return
        dispatchTorrentCommands(listOf(Command.DownloadFiles(torrentId, fileIndices)))
    }

    suspend fun dispatchAddAwait(
        command: Command,
        v1InfoHash: String?,
        v2InfoHash: String? = null,
    ): String = logAddResult(dispatchAddResult(command), v1InfoHash, v2InfoHash)

    suspend fun downloadAllPendingAwait(torrentId: String) {
        // Add-time Download all is per-add consent; the preference is untouched.
        host.dispatchForResponse(Command.DownloadAllPendingAdd(torrentId, disableFuture = false))
        // Keep the intermediate pending add off screen until its authoritative
        // summary catches up with the durable receipt.
        withTimeout(5_000) {
            mutableState.first { it.torrents[torrentId]?.awaitingFileSelection == false }
        }
    }

    suspend fun dispatchAddResult(command: Command): AddTorrentResult =
        addResult(host.dispatchForResponse(command))

    private fun addResult(
        response: ResponseEnvelope,
    ): AddTorrentResult =
        (response.result as? CommandResult.AddTorrent)?.result
            ?: error("add response omitted its result")

    private fun logAddResult(
        add: AddTorrentResult,
        v1InfoHash: String?,
        v2InfoHash: String? = null,
    ): String {
        Log.i(
            TAG,
            "torrent_added torrent=${add.torrentId} " +
                "protocol_v1=${v1InfoHash ?: "unknown"} " +
                "protocol_v2=${v2InfoHash ?: "unknown"} " +
                "disposition=${add.disposition::class.simpleName}",
        )
        return add.torrentId
    }
}

/** The v1 info hash a magnet link names in hexadecimal, for add evidence. */
internal fun magnetV1(magnet: String): String? =
    Regex("(?i)urn:btih:([0-9a-f]{40})")
        .find(magnet)
        ?.groupValues
        ?.get(1)
        ?.lowercase()

/** The v2 info hash a magnet link names in hexadecimal, for add evidence. */
internal fun magnetV2(magnet: String): String? =
    Regex("(?i)urn:btmh:1220([0-9a-f]{64})")
        .find(magnet)
        ?.groupValues
        ?.get(1)
        ?.lowercase()

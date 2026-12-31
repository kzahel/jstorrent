package org.rstorrent.bootstrap

import android.content.Context
import android.content.Intent
import android.database.Cursor
import android.net.Uri
import android.os.CancellationSignal
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import android.util.Log
import java.io.FileNotFoundException
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.runInterruptible
import kotlinx.coroutines.supervisorScope
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.rstorrent.session.uniffi.AddTorrentDisposition
import org.rstorrent.session.uniffi.Command
import org.rstorrent.session.uniffi.FileSelectionIntent

private const val TAG = "RSTorrentProduct"

/** How long a document provider may take to describe one document. */
internal const val EXTERNAL_PROVIDER_TIMEOUT_MILLIS = 30_000L

internal data class ExternalContentHint(
    val announcedMimeType: String?,
    val pathHasTorrentSuffix: Boolean,
    val pickedInApp: Boolean = false,
) {
    val independentlyEligible: Boolean
        get() =
            pickedInApp ||
                announcedMimeType.equals(BITTORRENT_MIME_TYPE, ignoreCase = true) ||
                pathHasTorrentSuffix
}

internal data class ExternalContentMetadata(
    val displayLabel: String?,
    val knownLength: Long?,
    val providerMimeType: String?,
)

internal sealed interface ExternalMetadataDisposition {
    data class Accepted(
        val displayLabel: String?,
        val knownLength: Long?,
    ) : ExternalMetadataDisposition

    data class Rejected(val reason: String) : ExternalMetadataDisposition
}

/**
 * Admits torrents handed over by other apps, and in-app adds waiting for a
 * download folder, one submission at a time. [externalIntakeMutation] guards the
 * queue, hints and job slots; [externalContentMutation] keeps a single provider
 * source open.
 */
internal class ProductExternalIntakeManager(
    private val host: ProductServiceHost,
    private val transfers: ProductTorrentTransferController,
    private val clockMillis: () -> Long = SystemClock::elapsedRealtime,
    private val logLine: (String) -> Unit = { Log.i(TAG, it) },
) {
    private val context: Context
        get() = host.context
    private val scope = host.scope
    private val mutableState = host.mutableState

    private val closed = AtomicBoolean(false)
    private val externalIntakeController = ExternalIntakeController()
    private val externalIntakeMutation = Mutex()
    private val externalContentMutation = Mutex()
    private val externalAdmissionHints = mutableMapOf<Long, ExternalContentHint>()
    private var externalAdmissionJob: Job? = null
    private var externalSubmissionJob: Job? = null
    @Volatile private var externalCancellationSignal: CancellationSignal? = null
    @Volatile private var externalAdmissionCancellationSignal: CancellationSignal? = null
    private var externalNoticeSequence = 0L

    private fun isClosed(): Boolean = closed.get() || host.stopped

    fun admitExternalIntent(command: Intent) {
        if (isClosed()) return
        scope.launch {
            val started = clockMillis()
            externalIntakeMutation.withLock {
                if (isClosed()) return@withLock
                val forwardedRejection =
                    command.getStringExtra(MainActivity.EXTRA_EXTERNAL_REJECTION)
                if (forwardedRejection != null) {
                    val reason =
                        runCatching { ExternalIntentRejection.valueOf(forwardedRejection) }
                            .getOrNull()
                            ?.name
                            ?.lowercase()
                            ?: "invalid_forward"
                    rejectExternalIntent(reason, started)
                    return@withLock
                }
                val sourceValue = command.getStringExtra(MainActivity.EXTRA_EXTERNAL_SOURCE)
                val sourceUri = sourceValue?.let(Uri::parse)
                val classification =
                    ExternalIntentClassifier.classify(
                        ExternalIntentInput(
                            action = EXTERNAL_VIEW_ACTION,
                            data = sourceValue,
                            scheme = sourceUri?.scheme,
                            mimeType =
                                command.getStringExtra(MainActivity.EXTRA_EXTERNAL_MIME_TYPE),
                            path = sourceUri?.path,
                            hasSelector = false,
                            hasClipData = false,
                            packageOverride = null,
                            hasReadGrant =
                                command.flags and Intent.FLAG_GRANT_READ_URI_PERMISSION != 0,
                        ),
                    )
                when (classification) {
                    ExternalIntentClassification.NotExternalView ->
                        rejectExternalIntent("invalid_forward", started)
                    is ExternalIntentClassification.Rejected ->
                        rejectExternalIntent(classification.reason.name.lowercase(), started)
                    is ExternalIntentClassification.Magnet ->
                        admitExternalSource(
                            classification.source,
                            hint = null,
                            started = started,
                        )
                    is ExternalIntentClassification.Content ->
                        admitExternalSource(
                            classification.source,
                            ExternalContentHint(
                                classification.announcedMimeType,
                                classification.pathHasTorrentSuffix,
                            ),
                            started,
                        )
                }
            }
        }
    }

    private fun admitExternalSource(
        source: ExternalIntakeSource,
        hint: ExternalContentHint?,
        started: Long,
        heldInApp: Boolean = false,
        awaitFileSelection: Boolean? = null,
    ) {
        val result =
            externalIntakeController.receive(
                source,
                needsMetadataValidation = hint != null,
                rootReady = host.currentSafRootForAdd() != null,
                heldInApp = heldInApp,
                awaitFileSelection = awaitFileSelection,
            )
        val intakeId = result.intakeId
        when (result.disposition) {
            ExternalAdmissionDisposition.ADMITTED -> {
                if (hint != null && intakeId != null) externalAdmissionHints[intakeId] = hint
                logExternalIntake(
                    intakeId,
                    source.kind,
                    "received",
                    "accepted",
                    durationMillis = clockMillis() - started,
                    disposition = "admitted",
                )
                publishExternalSnapshot()
                if (hint == null) {
                    if (host.currentSafRootForAdd() != null) {
                        logExternalIntake(intakeId, source.kind, "presented", "ready")
                    } else {
                        logExternalIntake(intakeId, source.kind, "awaiting_root", "no_root")
                    }
                    submitHeldAddLocked()
                } else {
                    scheduleExternalAdmissionLocked()
                }
            }
            ExternalAdmissionDisposition.COALESCED ->
                logExternalIntake(
                    intakeId,
                    source.kind,
                    "duplicate",
                    "exact_source",
                    durationMillis = clockMillis() - started,
                    disposition = "coalesced",
                )
            ExternalAdmissionDisposition.QUEUE_FULL -> {
                publishExternalNotice(ExternalIntakeNoticeKind.QUEUE_FULL)
                logExternalIntake(
                    null,
                    source.kind,
                    "rejected",
                    "queue_full",
                    durationMillis = clockMillis() - started,
                    disposition = "queue_full",
                )
            }
        }
    }

    /**
     * Queues in-app adds made before a usable download folder exists. The
     * intake dialog asks for the folder; each add then submits with
     * [awaitFileSelection] as if it had been made with the folder ready.
     * Returns false when a source cannot be held, leaving the caller to report.
     */
    fun holdForStorageRoot(
        kind: ExternalIntakeKind,
        values: List<String>,
        awaitFileSelection: Boolean,
    ): Boolean {
        if (isClosed()) return false
        val sources =
            values.map {
                runCatching { ExternalIntakeSource.create(kind, it.trim()) }.getOrNull()
                    ?: return false
            }
        val hint =
            if (kind == ExternalIntakeKind.TORRENT_FILE) {
                ExternalContentHint(null, pathHasTorrentSuffix = false, pickedInApp = true)
            } else {
                null
            }
        scope.launch {
            val started = clockMillis()
            externalIntakeMutation.withLock {
                if (isClosed()) return@withLock
                for (source in sources) {
                    admitExternalSource(
                        source,
                        hint,
                        started,
                        heldInApp = true,
                        awaitFileSelection = awaitFileSelection,
                    )
                }
            }
        }
        return true
    }

    private fun submitHeldAddLocked() {
        if (isClosed() || externalSubmissionJob?.isActive == true) return
        val work =
            externalIntakeController.takeHeldSubmission(host.currentSafRootForAdd() != null)
                ?: return
        publishExternalSnapshot()
        scheduleExternalSubmissionLocked(work)
    }

    private fun rejectExternalIntent(
        reason: String,
        started: Long,
    ) {
        publishExternalNotice(ExternalIntakeNoticeKind.REJECTED)
        logExternalIntake(
            null,
            null,
            "rejected",
            reason,
            durationMillis = clockMillis() - started,
            disposition = "rejected",
        )
    }

    private fun scheduleExternalAdmissionLocked() {
        if (isClosed() || externalAdmissionJob?.isActive == true) return
        lateinit var job: Job
        job =
            scope.launch(start = CoroutineStart.LAZY) {
                try {
                    while (true) {
                        val pending =
                            externalIntakeMutation.withLock {
                                if (isClosed()) {
                                    if (externalAdmissionJob === job) externalAdmissionJob = null
                                    return@withLock null
                                }
                                val work = externalIntakeController.nextReceived()
                                if (work == null) {
                                    if (externalAdmissionJob === job) externalAdmissionJob = null
                                    null
                                } else {
                                    work to externalAdmissionHints.getValue(work.intakeId)
                                }
                            } ?: return@launch
                        val started = clockMillis()
                        val disposition = inspectExternalContent(pending.first, pending.second)
                        externalIntakeMutation.withLock {
                            if (isClosed()) return@withLock
                            externalAdmissionHints.remove(pending.first.intakeId)
                            when (disposition) {
                                is ExternalMetadataDisposition.Accepted -> {
                                    externalIntakeController.completeContentAdmission(
                                        pending.first.intakeId,
                                        accepted = true,
                                        displayLabel = disposition.displayLabel,
                                        knownLength = disposition.knownLength,
                                        rootReady = host.currentSafRootForAdd() != null,
                                    )
                                    logExternalIntake(
                                        pending.first.intakeId,
                                        ExternalIntakeKind.TORRENT_FILE,
                                        "presented",
                                        "metadata_accepted",
                                        durationMillis =
                                            clockMillis() - started,
                                        disposition = "admitted",
                                    )
                                }
                                is ExternalMetadataDisposition.Rejected -> {
                                    externalIntakeController.completeContentAdmission(
                                        pending.first.intakeId,
                                        accepted = false,
                                        displayLabel = null,
                                        knownLength = null,
                                        rootReady = host.currentSafRootForAdd() != null,
                                    )
                                    publishExternalNotice(ExternalIntakeNoticeKind.REJECTED)
                                    logExternalIntake(
                                        pending.first.intakeId,
                                        ExternalIntakeKind.TORRENT_FILE,
                                        "rejected",
                                        disposition.reason,
                                        durationMillis =
                                            clockMillis() - started,
                                        disposition = "rejected",
                                    )
                                }
                            }
                            publishExternalSnapshot()
                            submitHeldAddLocked()
                        }
                    }
                } finally {
                    withContext(NonCancellable) {
                        externalIntakeMutation.withLock {
                            if (externalAdmissionJob === job) externalAdmissionJob = null
                        }
                    }
                }
            }
        externalAdmissionJob = job
        job.start()
    }

    private suspend fun inspectExternalContent(
        work: ExternalIntakeWork,
        hint: ExternalContentHint,
    ): ExternalMetadataDisposition =
        externalContentMutation.withLock {
            val metadata =
                try {
                    queryExternalContentMetadata(Uri.parse(work.source.reveal()))
                } catch (error: CancellationException) {
                    throw error
                } catch (error: Throwable) {
                    return@withLock if (hint.independentlyEligible) {
                        ExternalMetadataDisposition.Accepted(null, null)
                    } else {
                        ExternalMetadataDisposition.Rejected("metadata_unavailable")
                    }
                }
            classifyExternalContent(metadata, hint)
        }

    private suspend fun queryExternalContentMetadata(uri: Uri): ExternalContentMetadata =
        supervisorScope {
            val cancellation = CancellationSignal()
            externalAdmissionCancellationSignal = cancellation
            val query =
                async(Dispatchers.IO) {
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
                }
            try {
                val result =
                    withTimeoutOrNull(EXTERNAL_PROVIDER_TIMEOUT_MILLIS) {
                        query.await()
                    }
                if (result == null) {
                    cancellation.cancel()
                    query.cancelAndJoin()
                    throw TorrentSourceReadTimeoutException()
                }
                result.copy(
                    providerMimeType = runInterruptible(Dispatchers.IO) {
                        context.contentResolver.getType(uri)
                    },
                )
            } finally {
                externalAdmissionCancellationSignal = null
                cancellation.cancel()
            }
        }

    fun setExternalIntakeStartContent(
        intakeId: Long,
        startContent: Boolean,
    ) {
        if (isClosed() || host.rejectMutationDuringDataReset()) return
        scope.launch {
            externalIntakeMutation.withLock {
                if (isClosed()) return@withLock
                if (externalIntakeController.setStartContent(intakeId, startContent)) {
                    publishExternalSnapshot()
                }
            }
        }
    }

    fun confirmExternalIntake(intakeId: Long, awaitFileSelection: Boolean?) {
        if (isClosed() || host.rejectMutationDuringDataReset()) return
        scope.launch {
            externalIntakeMutation.withLock {
                if (isClosed()) return@withLock
                val work =
                    externalIntakeController.confirm(
                        intakeId,
                        rootReady = host.currentSafRootForAdd() != null,
                        awaitFileSelection = awaitFileSelection,
                    )
                publishExternalSnapshot()
                if (work != null) scheduleExternalSubmissionLocked(work)
            }
        }
    }

    fun retryExternalIntake(intakeId: Long) {
        if (isClosed() || host.rejectMutationDuringDataReset()) return
        scope.launch {
            externalIntakeMutation.withLock {
                if (isClosed()) return@withLock
                val work =
                    externalIntakeController.retry(
                        intakeId,
                        rootReady = host.currentSafRootForAdd() != null,
                    )
                publishExternalSnapshot()
                if (work != null) scheduleExternalSubmissionLocked(work)
            }
        }
    }

    fun cancelExternalIntake(intakeId: Long) {
        if (isClosed() || host.rejectMutationDuringDataReset()) return
        scope.launch {
            val submission =
                externalIntakeMutation.withLock {
                    if (isClosed()) return@launch
                    if (!externalIntakeController.cancel(intakeId, host.currentSafRootForAdd() != null)) {
                        return@withLock null
                    }
                    externalAdmissionHints.remove(intakeId)
                    externalCancellationSignal?.cancel()
                    publishExternalSnapshot()
                    externalSubmissionJob
                }
            submission?.cancelAndJoin()
            externalIntakeMutation.withLock {
                if (isClosed()) return@launch
                submitHeldAddLocked()
            }
            logExternalIntake(intakeId, null, "cancelled", "user")
        }
    }

    private fun scheduleExternalSubmissionLocked(work: ExternalIntakeWork) {
        if (isClosed()) return
        check(externalSubmissionJob?.isActive != true) {
            "external intake already has a submission job"
        }
        lateinit var job: Job
        job =
            scope.launch(start = CoroutineStart.LAZY) {
                val started = clockMillis()
                try {
                    host.clientReady.await()
                    if (isClosed()) return@launch
                    val storageRoot = host.currentSafRootForAdd()
                    if (storageRoot == null) {
                        externalIntakeMutation.withLock {
                            if (isClosed()) return@withLock
                            externalIntakeController.submissionRootUnavailable(work.intakeId)
                            publishExternalSnapshot()
                        }
                        logExternalIntake(
                            work.intakeId,
                            work.source.kind,
                            "awaiting_root",
                            "root_unavailable",
                        )
                        return@launch
                    }
                    val downloadAll = work.startContent && work.awaitFileSelection == false
                    val awaitFileSelection =
                        work.startContent &&
                            (work.awaitFileSelection ?: mutableState.value.storage?.showFileSelection ?: true)
                    val result =
                        when (work.source.kind) {
                            ExternalIntakeKind.MAGNET ->
                                transfers.dispatchAddResult(
                                    Command.AddMagnet(
                                        magnet = work.source.reveal().trim(),
                                        storageRoot = storageRoot,
                                        startContent = work.startContent,
                                        awaitFileSelection = awaitFileSelection || downloadAll,
                                        skipFiles = emptyList(),
                                    ),
                                )
                            ExternalIntakeKind.TORRENT_FILE -> {
                                externalContentMutation.withLock {
                                    val source = readExternalTorrentSource(work)
                                    logExternalIntake(
                                        work.intakeId,
                                        work.source.kind,
                                        "source_read",
                                        "complete",
                                        byteCount = source.sourceBytes,
                                        peakSourceBytes = source.peakOwnedBytes,
                                    )
                                    transfers.dispatchTorrentSourceResult(
                                        source.bytes,
                                        work.startContent,
                                        FileSelectionIntent.All,
                                        storageRoot,
                                        awaitFileSelection || downloadAll,
                                    )
                                }
                            }
                        }
                    if (downloadAll && result.disposition == AddTorrentDisposition.Added) {
                        transfers.downloadAllPendingAwait(result.torrentId)
                    }
                    val notice =
                        when (result.disposition) {
                            AddTorrentDisposition.Added -> ExternalIntakeNoticeKind.ADDED
                            AddTorrentDisposition.AlreadyPresent ->
                                ExternalIntakeNoticeKind.ALREADY_PRESENT
                            is AddTorrentDisposition.SelectionExpanded ->
                                ExternalIntakeNoticeKind.SELECTION_EXPANDED
                        }
                    externalIntakeMutation.withLock {
                        if (isClosed()) return@withLock
                        if (host.currentSafRootForAdd() == null) {
                            if (
                                externalIntakeController.submissionRootUnavailable(
                                    work.intakeId,
                                )
                            ) {
                                publishExternalSnapshot()
                                logExternalIntake(
                                    work.intakeId,
                                    work.source.kind,
                                    "awaiting_root",
                                    "root_unavailable",
                                    durationMillis =
                                        clockMillis() - started,
                                )
                            }
                            return@withLock
                        }
                        if (
                            externalIntakeController.completeSubmission(
                                work.intakeId,
                                host.currentSafRootForAdd() != null,
                            )
                        ) {
                            // A held in-app add reports like any other in-app add.
                            if (
                                notice == ExternalIntakeNoticeKind.ALREADY_PRESENT &&
                                (work.heldInApp ||
                                    mutableState.value.torrents[result.torrentId]?.archived == true)
                            ) {
                                transfers.publishAlreadyPresent(listOf(result.torrentId), work.startContent)
                            } else if (!(work.heldInApp && notice == ExternalIntakeNoticeKind.ADDED)) {
                                publishExternalNotice(notice)
                            }
                            publishExternalSnapshot()
                            logExternalIntake(
                                work.intakeId,
                                work.source.kind,
                                when (notice) {
                                    ExternalIntakeNoticeKind.ALREADY_PRESENT -> "duplicate"
                                    else -> "success"
                                },
                                "complete",
                                durationMillis = clockMillis() - started,
                                disposition = notice.name.lowercase(),
                            )
                        }
                    }
                } catch (error: CancellationException) {
                    throw error
                } catch (error: Throwable) {
                    val retryable = isRetryableExternalFailure(error)
                    val reason = externalFailureReason(error)
                    externalIntakeMutation.withLock {
                        if (isClosed()) return@withLock
                        val failureDisposition =
                            externalIntakeController.failSubmission(
                                work.intakeId,
                                retryable,
                                host.currentSafRootForAdd() != null,
                            )
                        if (failureDisposition != null) {
                            if (
                                failureDisposition ==
                                ExternalSubmissionFailureDisposition.TERMINAL
                            ) {
                                publishExternalNotice(
                                    ExternalIntakeNoticeKind.TERMINAL_FAILURE,
                                )
                            }
                            publishExternalSnapshot()
                            logExternalIntake(
                                work.intakeId,
                                work.source.kind,
                                when (failureDisposition) {
                                    ExternalSubmissionFailureDisposition.RETRYABLE -> "retry"
                                    ExternalSubmissionFailureDisposition.TERMINAL -> "terminal"
                                },
                                reason,
                                durationMillis = clockMillis() - started,
                                disposition =
                                    when (failureDisposition) {
                                        ExternalSubmissionFailureDisposition.RETRYABLE -> "retryable"
                                        ExternalSubmissionFailureDisposition.TERMINAL -> "failed"
                                    },
                            )
                        }
                    }
                } finally {
                    externalCancellationSignal = null
                    withContext(NonCancellable) {
                        externalIntakeMutation.withLock {
                            if (externalSubmissionJob === job) {
                                externalSubmissionJob = null
                            }
                            if (!isClosed()) {
                                submitHeldAddLocked()
                            }
                        }
                    }
                }
            }
        externalSubmissionJob = job
        job.start()
    }

    private suspend fun readExternalTorrentSource(work: ExternalIntakeWork): BoundedTorrentSource {
        val cancellation = CancellationSignal()
        externalCancellationSignal = cancellation
        val uri = Uri.parse(work.source.reveal())
        return BoundedTorrentSourceReader.read(
            openInput = {
                val descriptor =
                    context.contentResolver.openFileDescriptor(uri, "r", cancellation)
                        ?: throw FileNotFoundException()
                ParcelFileDescriptor.AutoCloseInputStream(descriptor)
            },
            knownLength = work.knownLength,
            cancelled = { cancellation.isCanceled },
            onCancel = cancellation::cancel,
        )
    }

    private fun publishExternalSnapshot() {
        val snapshot = externalIntakeController.snapshot()
        mutableState.update {
            it.copy(
                externalIntake = snapshot.presentation,
                externalIntakeDepth = snapshot.descriptorCount,
            )
        }
    }

    private fun publishExternalNotice(kind: ExternalIntakeNoticeKind) {
        externalNoticeSequence += 1
        mutableState.update {
            it.copy(
                externalIntakeNotice = ExternalIntakeNotice(externalNoticeSequence, kind),
            )
        }
    }

    private fun logExternalIntake(
        intakeId: Long?,
        kind: ExternalIntakeKind?,
        phase: String,
        reason: String,
        durationMillis: Long = 0L,
        disposition: String = "none",
        byteCount: Int = 0,
        peakSourceBytes: Int = 0,
    ) {
        logLine(
            "external_intake id=${intakeId ?: 0L} " +
                "kind=${kind?.name?.lowercase() ?: "unknown"} phase=$phase " +
                "reason=$reason count=1 depth=${externalIntakeController.descriptorCount()} " +
                "duration_ms=$durationMillis disposition=$disposition " +
                "bytes=$byteCount peak_source_bytes=$peakSourceBytes",
        )
    }

    /** Re-evaluates queued adds once the default download folder changes state. */
    fun rootAvailabilityChanged(ready: Boolean) {
        if (isClosed()) return
        scope.launch {
            externalIntakeMutation.withLock {
                if (isClosed()) return@withLock
                externalIntakeController.rootAvailabilityChanged(ready)
                publishExternalSnapshot()
                submitHeldAddLocked()
            }
        }
    }

    /** Stops admitting or scheduling intake work, cancels provider reads, and retires both intake jobs. */
    suspend fun close() {
        closed.set(true)
        externalAdmissionCancellationSignal?.cancel()
        externalCancellationSignal?.cancel()
        while (true) {
            val (admission, submission) =
                externalIntakeMutation.withLock {
                    val admissionJob = externalAdmissionJob
                    val submissionJob = externalSubmissionJob
                    externalAdmissionJob = null
                    externalSubmissionJob = null
                    admissionJob to submissionJob
                }
            if (admission == null && submission == null) return
            externalAdmissionCancellationSignal?.cancel()
            externalCancellationSignal?.cancel()
            admission?.cancelAndJoin()
            submission?.cancelAndJoin()
        }
    }
}

/** Decides whether provider metadata or the original intent identifies a torrent file. */
internal fun classifyExternalContent(
    metadata: ExternalContentMetadata,
    hint: ExternalContentHint,
): ExternalMetadataDisposition {
    if (metadata.providerMimeType == DocumentsContract.Document.MIME_TYPE_DIR) {
        return ExternalMetadataDisposition.Rejected("directory")
    }
    val accepted =
        hint.independentlyEligible ||
            metadata.providerMimeType.equals(BITTORRENT_MIME_TYPE, ignoreCase = true) ||
            hasTorrentSuffix(metadata.displayLabel)
    return if (accepted) {
        ExternalMetadataDisposition.Accepted(
            boundedExternalDisplayLabel(metadata.displayLabel),
            metadata.knownLength,
        )
    } else {
        ExternalMetadataDisposition.Rejected("unsupported_content")
    }
}

/** Provider failures the user can retry; anything else ends the intake. */
internal fun isRetryableExternalFailure(error: Throwable): Boolean =
    error is SecurityException ||
        error is FileNotFoundException ||
        error is TorrentSourceReadTimeoutException ||
        error is TorrentSourceProviderException

/** The bounded reason code recorded for a failed external submission. */
internal fun externalFailureReason(error: Throwable): String =
    when (error) {
        is SecurityException -> "permission"
        is FileNotFoundException -> "provider_missing"
        is TorrentSourceReadTimeoutException -> "timeout"
        is TorrentSourceProviderException -> "provider_failure"
        is EmptyTorrentSourceException -> "empty"
        is OversizedTorrentSourceException -> "oversized"
        else -> "invalid_or_engine_failure"
    }

/** Reads the name and size a provider reports, tolerating missing columns. */
internal fun externalContentMetadataFromCursor(cursor: Cursor?): ExternalContentMetadata {
    if (cursor == null || !cursor.moveToFirst()) {
        return ExternalContentMetadata(null, null, null)
    }
    val nameIndex = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
    val sizeIndex = cursor.getColumnIndex(OpenableColumns.SIZE)
    return ExternalContentMetadata(
        displayLabel =
            nameIndex.takeIf { it >= 0 && !cursor.isNull(it) }?.let(cursor::getString),
        knownLength =
            sizeIndex.takeIf { it >= 0 && !cursor.isNull(it) }
                ?.let(cursor::getLong)
                ?.takeIf { it >= 0L },
        providerMimeType = null,
    )
}

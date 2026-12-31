package org.rstorrent.bootstrap

import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.rstorrent.bootstrap.uniffi.AndroidApplicationClient
import org.rstorrent.bootstrap.uniffi.AndroidViewSubscription
import org.rstorrent.session.uniffi.CatalogPageRequest
import org.rstorrent.session.uniffi.DeliveryPolicy
import org.rstorrent.session.uniffi.DiagnosticCategory
import org.rstorrent.session.uniffi.DiagnosticFilter
import org.rstorrent.session.uniffi.DiagnosticProfile
import org.rstorrent.session.uniffi.DiagnosticSeverity
import org.rstorrent.session.uniffi.SpeedMetric
import org.rstorrent.session.uniffi.SpeedRange
import org.rstorrent.session.uniffi.SubscriptionSpec
import org.rstorrent.session.uniffi.ViewProjection
import org.rstorrent.session.uniffi.ViewSelector
import org.rstorrent.session.uniffi.ViewUpdate

/** Rows in one file catalog page. Rows are in file-index order, padding included. */
internal const val FILE_CATALOG_PAGE_ROWS = 1_024U

/** 4 MiB, the contract ceiling; a full page of any large view fits within it. */
private const val LARGE_VIEW_QUEUE_BYTES = 4_194_304U

/** 512 KiB, for views whose size does not grow with torrents, peers, files or pieces. */
private const val SMALL_VIEW_QUEUE_BYTES = 524_288U

/** Library pages kept so returning to one shows it while its lease refreshes. */
private const val MAX_RETAINED_LIBRARY_PAGES = 4

/**
 * Owns the bounded set of subscriptions that feed the Android product surface.
 *
 * Each [Slot] is independent: a slow acquisition or teardown delays only later
 * requests for the same slot. A request takes its epoch in the caller, and the
 * latest epoch of a slot decides which lease survives.
 */
internal class AndroidPresentationRepository(
    private val scope: CoroutineScope,
    private val state: MutableStateFlow<ProductState>,
    private val stopped: AtomicBoolean,
    private val onUpdate: (ViewUpdate, ProductState, Boolean) -> Unit,
    private val onTorrentListUpdate: (ViewUpdate, ProductState) -> Unit = { _, _ -> },
    private val onTorrentListReset: () -> Unit = {},
    private val onError: (Throwable) -> Unit,
    /** Debug evidence reads diagnostics from the log without opening Logs. */
    private val diagnosticsAlwaysActive: Boolean = BuildConfig.DEBUG,
) {
    /** One screen area's leases. [leases] is touched only while holding [transition]. */
    private class Slot {
        val transition = Mutex()
        val epoch = AtomicLong()
        val leases = mutableListOf<OwnedSubscription>()

        suspend fun release() {
            leases.forEach(OwnedSubscription::stop)
            leases.forEach { it.job.join() }
            leases.clear()
        }
    }

    // Guards request admission, closure and the desired values below. Never
    // held across suspension.
    private val admission = Any()
    @Volatile private var closed = false
    @Volatile private lateinit var client: AndroidApplicationClient

    // The torrent list, and the session rates that feed the library status
    // line and the Speed screen, live as long as the repository.
    private val core = Slot()
    private val detail = Slot()
    private val pendingSelection = Slot()
    private val global = Slot()
    private val library = Slot()
    private val diagnostics = Slot()
    private val slots = listOf(core, detail, pendingSelection, global, library, diagnostics)

    private var selectedTorrent: String? = null
    private var diagnosticFilter =
        DiagnosticFilter(DiagnosticProfile.NORMAL, DiagnosticSeverity.INFO, emptyList())
    private var diagnosticTorrentOnly = false
    private var diagnosticsActive = false

    /** The torrent the latest detail request presents. */
    @Volatile private var detailTorrent: String? = null

    /** The screen instance behind [detailTorrent], when it named itself. */
    private var detailOwner: Any? = null

    /** The torrent whose `files` entry belongs to a detail lease. */
    @Volatile private var detailFilesTorrent: String? = null

    /**
     * Least recently used first. The library transition touches it only while
     * no library collector runs, and a failing collector only before it ends,
     * so launch and join order every access.
     */
    private val libraryPages = LinkedHashMap<LibraryMediaRequest, LibraryMediaViewState>()

    suspend fun start(client: AndroidApplicationClient) {
        val epoch =
            synchronized(admission) {
                check(!closed) { "presentation repository is closed" }
                this.client = client
                core.epoch.incrementAndGet()
            }
        core.transition.withLock {
            acquire(core, epoch, listOf(torrentListSpec()), driveSaf = true)
            acquire(core, epoch, listOf(currentRatesSpec()))
        }
        val diagnosticEpoch = synchronized(admission) { diagnostics.epoch.incrementAndGet() }
        diagnostics.transition.withLock { applyDiagnostics(diagnosticEpoch) }
    }

    fun selectTorrent(torrentId: String) {
        val changed =
            synchronized(admission) {
                if (closed || stopped.get()) return
                select(torrentId)
            }
        if (changed) requestDiagnostics()
    }

    fun presentTorrent(
        torrentId: String,
        presentation: TorrentPresentation,
        ownerToken: Any? = null,
    ) {
        presentDetail(torrentId, ownerToken, torrentSpecs(torrentId, presentation))
    }

    /**
     * Releases the detail lease only while it still belongs to [torrentId],
     * and to [ownerToken] when given. The token tells two screens of one
     * torrent apart; without it any presenter of the torrent matches.
     */
    fun clearTorrent(
        torrentId: String,
        ownerToken: Any? = null,
    ) {
        request(
            detail,
            admit = {
                // A screen leaves after its replacement has already presented.
                val owned =
                    detailTorrent == torrentId && (ownerToken == null || ownerToken == detailOwner)
                if (owned) {
                    detailTorrent = null
                    detailOwner = null
                }
                owned
            },
        ) {
            detail.release()
            detailFilesTorrent = null
            state.update { it.withPendingSelectionMirror() }
        }
    }

    fun presentCatalogPage(
        torrentId: String,
        presentation: TorrentPresentation,
        offset: UInt,
        ownerToken: Any? = null,
    ) {
        require(
            presentation == TorrentPresentation.FILES ||
                presentation == TorrentPresentation.TRACKERS,
        ) { "only paged catalog presentations accept an offset" }
        val projection =
            if (presentation == TorrentPresentation.FILES) {
                ViewProjection.FILES
            } else {
                ViewProjection.TRACKERS
            }
        presentDetail(torrentId, ownerToken, listOf(catalogSpec(torrentId, projection, offset)))
    }

    private fun presentDetail(
        torrentId: String,
        ownerToken: Any?,
        specs: List<SubscriptionSpec>,
    ) {
        var selectionChanged = false
        request(
            detail,
            admit = {
                detailTorrent = torrentId
                detailOwner = ownerToken
                selectionChanged = select(torrentId)
                true
            },
        ) { epoch ->
            detail.release()
            detailFilesTorrent =
                torrentId.takeIf { specs.any { it.projection == ViewProjection.FILES } }
            state.update { it.retainingDetail(torrentId).withPendingSelectionMirror() }
            acquire(detail, epoch, specs)
        }
        if (selectionChanged) requestDiagnostics()
    }

    fun presentPendingFileSelection(
        torrentId: String,
        offset: UInt,
    ) {
        request(pendingSelection) { epoch ->
            releasePendingSelection(torrentId)
            acquire(
                pendingSelection,
                epoch,
                listOf(catalogSpec(torrentId, ViewProjection.FILES, offset)),
                reduce = ::reducePendingSelection,
            )
        }
    }

    fun clearPendingFileSelection() {
        request(pendingSelection) { releasePendingSelection(null) }
    }

    fun presentGlobal(
        presentation: GlobalPresentation,
        speedRange: SpeedRange = SpeedRange.MINUTES2,
    ) {
        request(global) { epoch ->
            global.release()
            acquire(
                global,
                epoch,
                when (presentation) {
                    GlobalPresentation.NONE -> emptyList()
                    GlobalPresentation.SPEED -> listOf(speedHistorySpec(speedRange))
                    GlobalPresentation.DHT -> listOf(dhtSpec())
                },
            )
        }
    }

    /**
     * Leases one Library page; null releases it. The last page stays in the
     * state after a release, stamped with the request it answers, so returning
     * to the Library does not blank it.
     */
    fun presentLibrary(request: LibraryMediaRequest?) {
        request(library) { epoch ->
            library.release()
            // The previous collector has stopped, so its page is final.
            state.value.libraryMedia?.let(::retainLibraryPage)
            if (request == null) return@request
            // Never another request's page: a miss clears it.
            state.update { it.copy(libraryMedia = libraryPages[request]) }
            val dropPage = { if (isCurrent(library, epoch)) dropLibraryPage(request) }
            try {
                acquire(
                    library,
                    epoch,
                    listOf(libraryMediaSpec(request)),
                    onEnded = dropPage,
                ) { current, update -> reduceLibrary(current, update, request) }
            } catch (error: Throwable) {
                dropPage()
                throw error
            }
        }
    }

    private fun reduceLibrary(
        current: ProductState,
        update: ViewUpdate,
        request: LibraryMediaRequest,
    ): ProductState {
        val reduced = ProductStateReducer.reduce(current, update)
        val page = reduced.libraryMedia
        return if (page == null || page.request == request) {
            reduced
        } else {
            reduced.copy(libraryMedia = page.copy(request = request))
        }
    }

    /** Without a lease nothing refreshes the page, so it must not look current. */
    private fun dropLibraryPage(request: LibraryMediaRequest) {
        libraryPages.remove(request)
        state.update { if (it.libraryMedia?.request == request) it.copy(libraryMedia = null) else it }
    }

    private fun retainLibraryPage(page: LibraryMediaViewState) {
        val request = page.request ?: return
        libraryPages.remove(request)
        libraryPages[request] = page
        while (libraryPages.size > MAX_RETAINED_LIBRARY_PAGES) {
            libraryPages.remove(libraryPages.keys.first())
        }
    }

    fun configureDiagnostics(
        profile: DiagnosticProfile,
        severity: DiagnosticSeverity,
        categories: List<DiagnosticCategory>,
        torrentOnly: Boolean,
    ) {
        synchronized(admission) {
            diagnosticFilter = DiagnosticFilter(profile, severity, categories)
            diagnosticTorrentOnly = torrentOnly
        }
        requestDiagnostics()
    }

    /** Leases diagnostics while a screen shows them. */
    fun setDiagnosticsActive(active: Boolean) {
        synchronized(admission) { diagnosticsActive = active }
        requestDiagnostics()
    }

    /** Terminal: no later request subscribes, and every lease has ended on return. */
    suspend fun close() {
        synchronized(admission) {
            closed = true
            slots.forEach { it.epoch.incrementAndGet() }
        }
        coroutineScope {
            slots.forEach { slot -> launch { slot.transition.withLock { slot.release() } } }
        }
    }

    /** Requires [admission]. */
    private fun select(torrentId: String): Boolean {
        if (selectedTorrent == torrentId) return false
        selectedTorrent = torrentId
        state.update { it.copy(selectedTorrent = torrentId) }
        return true
    }

    private fun isCurrent(
        slot: Slot,
        epoch: Long,
    ) = !closed && !stopped.get() && slot.epoch.get() == epoch

    /**
     * Takes the slot's next epoch in the caller, then applies [action] if it
     * is still the latest. [admit] runs under [admission] with the epoch, so
     * desired values and request order agree; false drops the request.
     */
    private fun request(
        slot: Slot,
        admit: () -> Boolean = { true },
        action: suspend (Long) -> Unit,
    ) {
        val epoch =
            synchronized(admission) {
                if (closed || stopped.get() || !admit()) return
                slot.epoch.incrementAndGet()
            }
        scope.launch {
            try {
                slot.transition.withLock { if (isCurrent(slot, epoch)) action(epoch) }
            } catch (error: CancellationException) {
                throw error
            } catch (error: Throwable) {
                // A superseded request's failure no longer describes any screen.
                if (isCurrent(slot, epoch) && currentCoroutineContext().isActive) onError(error)
            }
        }
    }

    /**
     * Requires the slot's transition. Stops early once a newer request exists.
     * [onEnded] runs if delivery fails or ends before the lease is released.
     */
    private suspend fun acquire(
        slot: Slot,
        epoch: Long,
        specs: List<SubscriptionSpec>,
        driveSaf: Boolean = false,
        onEnded: () -> Unit = {},
        reduce: (ProductState, ViewUpdate) -> ProductState = ProductStateReducer::reduce,
    ) {
        try {
            for (spec in specs) {
                // Teardown or an earlier member may have outlasted the request.
                if (!isCurrent(slot, epoch)) return
                val subscription = client.subscribe(spec)
                if (!isCurrent(slot, epoch)) {
                    subscription.close()
                    return
                }
                slot.leases += collect(spec, subscription, driveSaf, onEnded, reduce)
            }
        } catch (error: Throwable) {
            // Keep each acquisition owned immediately, including when a later
            // acquisition fails or is cancelled before the group is complete.
            withContext(NonCancellable) {
                try {
                    slot.release()
                } catch (cleanup: Throwable) {
                    error.addSuppressed(cleanup)
                }
            }
            throw error
        }
    }

    private fun requestDiagnostics() {
        // Applied by start() when the client is not available yet.
        if (::client.isInitialized) request(diagnostics, action = ::applyDiagnostics)
    }

    /** Converges the lease on the desired values, keeping a lease that already matches. */
    private suspend fun applyDiagnostics(epoch: Long) {
        val desired =
            synchronized(admission) {
                if (diagnosticsAlwaysActive || diagnosticsActive) diagnosticsSpec() else null
            }
        val current = diagnostics.leases.singleOrNull()
        if (current != null && current.spec == desired && current.job.isActive) return
        diagnostics.release()
        if (desired != null) acquire(diagnostics, epoch, listOf(desired))
    }

    private suspend fun releasePendingSelection(next: String?) {
        pendingSelection.release()
        state.update { current ->
            // The detail screen's own torrent keeps its page.
            val dropped =
                (current.pendingSelectionFiles.keys + listOfNotNull(next)) -
                    listOfNotNull(detailTorrent).toSet()
            current.copy(files = current.files - dropped, pendingSelectionFiles = emptyMap())
        }
    }

    /** Reduces a pending selection's catalog against its own page, never the detail's. */
    private fun reducePendingSelection(
        current: ProductState,
        update: ViewUpdate,
    ): ProductState {
        val reduced =
            ProductStateReducer.reduce(
                current.copy(files = current.pendingSelectionFiles),
                update,
            )
        return reduced
            .copy(files = current.files, pendingSelectionFiles = reduced.files)
            .withPendingSelectionMirror()
    }

    private fun ProductState.withPendingSelectionMirror(): ProductState {
        val owner = detailFilesTorrent
        val mirrored = pendingSelectionFiles.filterKeys { it != owner }
        return if (mirrored.all { (torrentId, page) -> files[torrentId] === page }) {
            this
        } else {
            copy(files = files + mirrored)
        }
    }

    private fun ProductState.retainingDetail(torrentId: String): ProductState =
        copy(
            pieces = pieces.retaining(torrentId),
            files = files.retaining(torrentId),
            trackers = trackers.retaining(torrentId),
            peers = peers.retaining(torrentId),
            swarms = swarms.retaining(torrentId),
        )

    private fun <V> Map<String, V>.retaining(torrentId: String): Map<String, V> =
        if (keys.all { it == torrentId }) this else filterKeys { it == torrentId }

    private fun collect(
        spec: SubscriptionSpec,
        subscription: AndroidViewSubscription,
        driveSaf: Boolean,
        onEnded: () -> Unit,
        reduce: (ProductState, ViewUpdate) -> ProductState,
    ): OwnedSubscription {
        val job =
            scope.launch {
                var streamId: String? = null
                try {
                    while (true) {
                        val update = subscription.nextUpdate() ?: break
                        streamId = update.streamId
                        try {
                            var reduced: ProductState? = null
                            state.update { current ->
                                reduce(current, update).also { reduced = it }
                            }
                            val product = requireNotNull(reduced)
                            if (driveSaf) onTorrentListUpdate(update, product)
                            onUpdate(update, product, driveSaf)
                        } catch (_: ViewResetRequiredException) {
                            if (driveSaf) onTorrentListReset()
                            state.update { it.copy(diagnosticResets = it.diagnosticResets + 1UL) }
                            subscription.resync()
                        } catch (_: ViewContinuityException) {
                            if (driveSaf) onTorrentListReset()
                            state.update { it.copy(diagnosticResets = it.diagnosticResets + 1UL) }
                            subscription.resync()
                        }
                    }
                    onEnded()
                } catch (error: Throwable) {
                    if (
                        !stopped.get() &&
                            currentCoroutineContext().isActive &&
                            error !is CancellationException
                    ) {
                        onEnded()
                        onError(error)
                    }
                } finally {
                    subscription.close()
                    // No later update can continue a closed stream.
                    streamId?.let { closed ->
                        state.update { ProductStateReducer.retireStream(it, closed) }
                    }
                }
            }
        return OwnedSubscription(spec, subscription, job)
    }

    private fun torrentListSpec() =
        SubscriptionSpec(
            ViewSelector.TorrentList,
            ViewProjection.SUMMARY,
            DeliveryPolicy(250U, LARGE_VIEW_QUEUE_BYTES),
            null,
            null,
        )

    /** Requires [admission]. */
    private fun diagnosticsSpec() =
        SubscriptionSpec(
            selectedTorrent
                ?.takeIf { diagnosticTorrentOnly }
                ?.let(ViewSelector::Torrent)
                ?: ViewSelector.TorrentList,
            ViewProjection.DIAGNOSTICS,
            // Retention is bounded to 2 MiB plus the snapshot envelope. Use
            // the subscription ceiling so resync can restore the full
            // retained history after queue overflow.
            DeliveryPolicy(100U, LARGE_VIEW_QUEUE_BYTES),
            diagnosticFilter,
            null,
        )

    private fun torrentSpecs(
        torrentId: String,
        presentation: TorrentPresentation,
    ): List<SubscriptionSpec> =
        when (presentation) {
            TorrentPresentation.SUMMARY -> emptyList()
            TorrentPresentation.FILES ->
                listOf(catalogSpec(torrentId, ViewProjection.FILES, 0U))
            TorrentPresentation.TRACKERS ->
                listOf(catalogSpec(torrentId, ViewProjection.TRACKERS, 0U))
            TorrentPresentation.PEERS ->
                listOf(
                    torrentSpec(torrentId, ViewProjection.PEERS, 250U),
                    torrentSpec(torrentId, ViewProjection.SWARM, 500U),
                )
            TorrentPresentation.PIECES ->
                listOf(
                    torrentSpec(torrentId, ViewProjection.PIECE_ACTIVITY, 100U),
                    SubscriptionSpec(
                        ViewSelector.TorrentList,
                        ViewProjection.DISK,
                        DeliveryPolicy(250U, SMALL_VIEW_QUEUE_BYTES),
                        null,
                        null,
                    ),
                )
        }

    private fun torrentSpec(
        torrentId: String,
        projection: ViewProjection,
        interval: UInt,
    ) = SubscriptionSpec(
        ViewSelector.Torrent(torrentId),
        projection,
        DeliveryPolicy(interval, LARGE_VIEW_QUEUE_BYTES),
        null,
        null,
    )

    private fun catalogSpec(
        torrentId: String,
        projection: ViewProjection,
        offset: UInt,
    ) = SubscriptionSpec(
        ViewSelector.Torrent(torrentId),
        projection,
        DeliveryPolicy(250U, LARGE_VIEW_QUEUE_BYTES),
        null,
        CatalogPageRequest(offset, FILE_CATALOG_PAGE_ROWS),
    )

    private fun libraryMediaSpec(request: LibraryMediaRequest) =
        SubscriptionSpec(
            ViewSelector.Library(request.query),
            ViewProjection.LIBRARY_MEDIA,
            DeliveryPolicy(250U, LARGE_VIEW_QUEUE_BYTES),
            null,
            CatalogPageRequest(request.offset, request.limit),
        )

    private val speedMetrics =
        listOf(
            SpeedMetric.PAYLOAD_RECEIVED,
            SpeedMetric.PAYLOAD_UPLOADED,
            SpeedMetric.STAGED_WRITE,
            SpeedMetric.PAYLOAD_VERIFIED,
            SpeedMetric.PEER_WIRE_RECEIVED,
            SpeedMetric.PEER_WIRE_SENT,
        )

    private fun currentRatesSpec() =
        SubscriptionSpec(
            ViewSelector.SessionCurrentRates(speedMetrics),
            ViewProjection.CURRENT_RATES,
            DeliveryPolicy(500U, SMALL_VIEW_QUEUE_BYTES),
            null,
            null,
        )

    private fun speedHistorySpec(range: SpeedRange) =
        SubscriptionSpec(
            ViewSelector.SessionSpeedHistory(range, speedMetrics),
            ViewProjection.SPEED_HISTORY,
            DeliveryPolicy(500U, SMALL_VIEW_QUEUE_BYTES),
            null,
            null,
        )

    private fun dhtSpec() =
        SubscriptionSpec(
            ViewSelector.SessionDht,
            ViewProjection.DHT,
            DeliveryPolicy(500U, SMALL_VIEW_QUEUE_BYTES),
            null,
            null,
        )

    private class OwnedSubscription(
        val spec: SubscriptionSpec,
        val subscription: AndroidViewSubscription,
        val job: Job,
    ) {
        /** Ends delivery; the caller joins [job] for termination. */
        fun stop() {
            job.cancel()
            subscription.close()
        }
    }
}

package org.rstorrent.bootstrap

import androidx.lifecycle.ViewModel
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import org.rstorrent.bootstrap.ui.TorrentAction
import org.rstorrent.bootstrap.ui.TorrentFilter
import org.rstorrent.bootstrap.ui.TorrentSort
import org.rstorrent.bootstrap.ui.filteredAndSortedTorrents
import org.rstorrent.bootstrap.ui.presentedFiles
import org.rstorrent.bootstrap.ui.targetsFor
import org.rstorrent.bootstrap.ui.waitingForUnmeteredNetwork
import org.rstorrent.session.uniffi.ApplicationNetworkRuntimeState
import org.rstorrent.session.uniffi.ClientSettings
import org.rstorrent.session.uniffi.ClientSettingsRuntimeView
import org.rstorrent.session.uniffi.DhtInspectionView
import org.rstorrent.session.uniffi.DiagnosticEvent
import org.rstorrent.session.uniffi.FileView
import org.rstorrent.session.uniffi.PeerView
import org.rstorrent.session.uniffi.ProductSummary
import org.rstorrent.session.uniffi.SessionCurrentRatesView
import org.rstorrent.session.uniffi.SpeedHistoryView
import org.rstorrent.session.uniffi.SpeedMetric
import org.rstorrent.session.uniffi.StorageRootSnapshot
import org.rstorrent.session.uniffi.StorageSettingsSnapshot
import org.rstorrent.session.uniffi.TorrentView

/** The state the UI presents and where it stands against its source. */
internal data class ProductUiInput(
    val state: ProductState = ProductState(),
    /** A service is bound. */
    val connected: Boolean = false,
    /**
     * [state] was delivered by the source now followed. False while the state
     * is one kept from an earlier source: none is followed, or the new one has
     * not loaded yet.
     */
    val current: Boolean = false,
    /** The source is a fixed state that no service stands behind, as in a test. */
    val fixed: Boolean = false,
) {
    /**
     * [state] has its torrent list, so a torrent missing from it is gone and
     * not merely unloaded. A fixed state is whole as soon as it is ready.
     */
    val torrentsLoaded: Boolean
        get() = if (fixed) state.ready else state.torrentListLoaded

    /** The torrent list shown is the loaded one of the source now followed. */
    val sessionLoaded: Boolean
        get() = current && torrentsLoaded

    /** A command has somewhere to go: a bound service, or a fixed state's own callbacks. */
    val actionable: Boolean
        get() = connected || fixed
}

/**
 * One narrow view of the presented state. [current] is the value for a
 * screen's first frame. It is computed where it is read unless the slice gives
 * a cheaper [initial] value, as a list that would otherwise be sorted on the
 * main thread does. [updates] derives later values off the main thread and
 * drops the ones that do not change the slice, so a screen recomposes only for
 * the fields it shows.
 */
class ProductSlice<T> internal constructor(
    private val input: StateFlow<ProductUiInput>,
    derivation: CoroutineDispatcher,
    private val initial: ((ProductUiInput) -> T)? = null,
    private val selector: (ProductUiInput) -> T,
) {
    val current: T
        get() = (initial ?: selector)(input.value)

    val updates: Flow<T> =
        input.map(selector).distinctUntilChanged().let {
            // Unconfined derivation stays inline, so a fixed state is deterministic.
            if (derivation == Dispatchers.Unconfined) it else it.flowOn(derivation)
        }
}

/** The pending file selection shown first and how many wait behind it. */
data class ProductPendingSelection(
    val torrent: TorrentView,
    val queuedCount: Int,
)

/** What the app shell shows around the screens: dialogs, notices and gates. */
data class ProductShellSlice(
    val ready: Boolean = false,
    val connected: Boolean = false,
    val error: ProductError? = null,
    val storage: StorageSettingsSnapshot? = null,
    val storageRootReady: Boolean = false,
    val storageRootChecking: Boolean = true,
    val storageRootLabel: String? = null,
    val externalIntake: ExternalIntakePresentation? = null,
    val externalIntakeNotice: ExternalIntakeNotice? = null,
    val alreadyPresentNotice: AlreadyPresentNotice? = null,
    val torrentCommandFailure: TorrentCommandFailure? = null,
    val torrentListActivity: TorrentListActivity? = null,
    val torrentListNotice: TorrentListNotice? = null,
    val companionPairing: CompanionPairingState? = null,
    val dataReset: ProductDataResetState? = null,
    val productSummary: ProductSummary? = null,
    val lifecycle: ProductLifecycleState = ProductLifecycleState(),
    val pendingSelection: ProductPendingSelection? = null,
    val quickAddsInFlight: Int = 0,
    val waitingForUnmeteredNetwork: Boolean = false,
    val presentationGeneration: Long = 0L,
)

/**
 * The status line under the app name. [idleMessage] is set only while the
 * session moves no payload and still has work to describe, and is derived
 * once per torrent list rather than on every rate tick.
 */
internal data class ProductStatusSlice(
    val ready: Boolean = false,
    val checkingStorage: Boolean = true,
    val waitingForUnmeteredNetwork: Boolean = false,
    val downloadRate: String? = null,
    val uploadRate: String? = null,
    val idleMessage: ProductOngoingNotificationMessage? = null,
) {
    val idle: Boolean
        get() = downloadRate.isZeroRate() && uploadRate.isZeroRate()
}

private fun String?.isZeroRate(): Boolean = (this?.toULongOrNull() ?: 0UL) == 0UL

/** The Torrents screen apart from its rows. */
data class ProductTorrentsChromeSlice(
    val ready: Boolean = false,
    val error: ProductError? = null,
    val checkingStorage: Boolean = true,
    val storageRootReady: Boolean = false,
    val storageRootLabel: String? = null,
    val defaultRoot: String? = null,
    val legacyChromeOsMigration: Boolean = false,
    val companionConnections: Int = 0,
    val effectiveBackgroundDownloads: Boolean = false,
    val lifecyclePreferenceError: ProductError? = null,
    val waitingForUnmeteredNetwork: Boolean = false,
    val networkDegraded: Boolean = false,
    /** The system lets the background notification show. */
    val backgroundNotificationsAllowed: Boolean = false,
)

/** The rows of one Torrents tab, filtered and sorted off the main thread. */
data class ProductTorrentListSlice(
    val rows: List<TorrentView> = emptyList(),
    /** Torrents in the session, across every tab. */
    val total: Int = 0,
    /** Some torrent would show in the All tab. */
    val anyUnarchived: Boolean = false,
    /**
     * These rows are a placeholder while the current list is being derived:
     * the rows this tab last showed, or none. An empty placeholder does not
     * mean the tab is empty.
     */
    val pending: Boolean = false,
)

/** One torrent's detail screen header. */
data class ProductTorrentSlice(
    /** With unsaved per-torrent settings applied. */
    val torrent: TorrentView? = null,
    /** The loaded session no longer has this torrent. */
    val gone: Boolean = false,
)

/** The values the Details tab shows beside the torrent itself. */
data class ProductTorrentDetailsSlice(
    val globalSettings: ClientSettings? = null,
    val storageRoots: List<StorageRootSnapshot> = emptyList(),
)

/** A file catalog page with its rows already in torrent order. */
data class ProductFilesSlice(
    val catalog: FileCatalogViewState? = null,
    val files: List<FileView> = emptyList(),
    val mediaLaunchPending: Boolean = false,
)

data class ProductPeersSlice(
    val peers: Map<String, PeerView>? = null,
    val swarm: SwarmViewState? = null,
)

data class ProductLibrarySlice(
    val ready: Boolean = false,
    val libraryMedia: LibraryMediaViewState? = null,
    val mediaLaunchPending: Boolean = false,
)

data class ProductSpeedSlice(
    val speed: SpeedHistoryView? = null,
    val currentRates: SessionCurrentRatesView? = null,
)

data class ProductLogsSlice(
    /** Newest first, bounded to [MAX_PRESENTED_LOG_EVENTS]. */
    val events: List<DiagnosticEvent> = emptyList(),
    val sourceEvicted: String = "0",
    val localEvicted: ULong = 0UL,
    val resets: ULong = 0UL,
    val selectedTorrent: String? = null,
)

data class ProductSettingsSlice(
    val connected: Boolean = false,
    val storage: StorageSettingsSnapshot? = null,
    val storageRootReady: Boolean = false,
    /** With unsaved settings applied. */
    val clientSettings: ClientSettingsRuntimeView? = null,
    val network: ProductNetworkState = ProductNetworkState(),
    val notifications: ProductNotificationState = ProductNotificationState(),
    val lifecycle: ProductLifecycleState = ProductLifecycleState(),
    val preventSleepDuringActiveDownloads: Boolean = true,
    val sharePeerHintChoice: SharePeerHintChoice = SharePeerHintChoice.ASK,
    val productSummary: ProductSummary? = null,
    val torrentListActivity: TorrentListActivity? = null,
    val error: ProductError? = null,
)

/** Torrents kept in one download folder, for the folder's removal dialog. */
data class ProductStorageRootUsage(
    val torrents: Int = 0,
    val archived: Int = 0,
)

/** Log rows the Logs screen presents; the newest are kept. */
internal const val MAX_PRESENTED_LOG_EVENTS = 200

/**
 * Remembers the last result for one input, compared by identity. The reducer
 * keeps unchanged maps and lists, so a derived value is rebuilt only when its
 * source really changed. A racing reader at worst computes the value twice.
 */
private class Memo<K, V>(private val compute: (K) -> V) {
    private class Entry<K, V>(val key: K, val value: V)

    @Volatile private var last: Entry<K, V>? = null

    operator fun invoke(key: K): V {
        last?.let { if (it.key === key) return it.value }
        return compute(key).also { last = Entry(key, it) }
    }

    /** The result for [key] when it is the one remembered; never computes. */
    fun remembered(key: K): V? = last?.let { if (it.key === key) it.value else null }

    /** The last result, for whatever input it was. */
    fun latest(): V? = last?.value
}

/**
 * The activity's view of the product state (Tactical 406).
 *
 * The activity unbinds its service whenever it stops, and may return to a
 * service that is still starting. This model outlives both: it keeps the last
 * presented state while no service is bound, and while a newly bound service
 * has not loaded its torrent list, so returning to the app does not blank the
 * screen or lose a scroll position. [ProductShellSlice.connected] reports
 * whether a service is bound, and [sessionLoaded] whether the list shown is
 * the bound service's own. A command sent while none is bound is dropped and
 * [act] says so.
 *
 * Screens read [ProductSlice]s instead of the whole state, so an engine tick
 * recomposes only the screens that show what changed.
 */
class ProductUiModel internal constructor(
    private val derivation: CoroutineDispatcher,
) : ViewModel() {
    constructor() : this(Dispatchers.Default)

    private val scope = CoroutineScope(SupervisorJob() + derivation)
    private val ownership = Any()
    private val input = MutableStateFlow(ProductUiInput())
    private val boundService = MutableStateFlow<ProductEngineService?>(null)
    private var following: Job? = null
    private var attachment = 0

    /** A state from an earlier source has been presented as loaded. */
    private var presentedLoaded = false

    /** The attached source has not yet replaced what an earlier one left. */
    private var holdingEarlierState = false

    /** The bound service; null while the activity is stopped or reconnecting. */
    val service: StateFlow<ProductEngineService?> = boundService.asStateFlow()

    /** The presented state, for reads at the time of a user action. */
    val state: ProductState
        get() = input.value.state

    /** Follows [service], or keeps the last state when it is null. */
    fun attach(service: ProductEngineService?) {
        boundService.value = service
        follow(service?.state, connected = service != null)
    }

    /**
     * Follows a fixed state that no service stands behind, as a test or a
     * preview gives. It is whole once ready, and its commands go to the
     * callbacks the caller supplied.
     */
    internal fun followFixed(source: StateFlow<ProductState>) {
        follow(source, connected = false, fixed = true)
    }

    /** Follows [source] as the presented state; [connected] says a service is bound. */
    internal fun follow(
        source: StateFlow<ProductState>?,
        connected: Boolean,
        fixed: Boolean = false,
    ) {
        val token =
            synchronized(ownership) {
                following?.cancel()
                following = null
                attachment += 1
                holdingEarlierState = source != null && presentedLoaded
                input.update { it.copy(connected = connected, current = false, fixed = fixed) }
                attachment
            }
        if (source == null) return
        // The current value is presented before this returns, so the caller's
        // next frame already shows it.
        present(token, source.value)
        val job = scope.launch { source.collect { present(token, it) } }
        synchronized(ownership) {
            if (attachment == token) following = job else job.cancel()
        }
    }

    private fun present(
        token: Int,
        fresh: ProductState,
    ) {
        synchronized(ownership) {
            if (token != attachment) return
            // A stopped service has nothing more to say; the activity rebinds.
            if (fresh.serviceStopped) return
            val loaded = if (input.value.fixed) fresh.ready else fresh.torrentListLoaded
            if (holdingEarlierState && !loaded && fresh.hasNothingToReport) return
            holdingEarlierState = false
            if (loaded) presentedLoaded = true
            input.update { it.copy(state = fresh, current = true) }
        }
    }

    /**
     * Runs [action] on the bound service. Returns false when none is bound
     * and the command was dropped, so the caller must not present it as done.
     */
    inline fun act(action: ProductEngineService.() -> Unit): Boolean {
        val bound = service.value ?: return false
        bound.action()
        return true
    }

    /** The presented state is a fixed one; see [followFixed]. */
    internal val presentsFixedState: Boolean
        get() = input.value.fixed

    /** Torrents in the session that allow [action], at the time of the call. */
    internal fun targetsFor(action: TorrentAction): List<String> = state.torrents.values.targetsFor(action)

    /** Stops following and deriving. */
    internal fun close() {
        scope.cancel()
    }

    override fun onCleared() {
        close()
    }

    private fun <T> slice(selector: (ProductState) -> T): ProductSlice<T> =
        ProductSlice(input, derivation) { selector(it.state) }

    private fun <T> connectedSlice(selector: (ProductState, Boolean) -> T): ProductSlice<T> =
        ProductSlice(input, derivation) { selector(it.state, it.connected) }

    private fun <T> inputSlice(selector: (ProductUiInput) -> T): ProductSlice<T> =
        ProductSlice(input, derivation, selector = selector)

    /**
     * Advances when a data reset replaces the presentation repository, whose
     * leases do not survive it.
     */
    val presentationGeneration: ProductSlice<Long> = slice { it.presentationGeneration }

    val ready: ProductSlice<Boolean> = slice { it.ready }

    /** A service is bound; false while the activity is stopped or reconnecting. */
    val connected: ProductSlice<Boolean> = connectedSlice { _, connected -> connected }

    /**
     * The torrent list shown is the loaded one of the bound service, not one
     * kept from before a rebind. Navigation that looks a torrent up waits for
     * this, so a target is never judged missing against a retained list.
     */
    val sessionLoaded: ProductSlice<Boolean> = inputSlice { it.sessionLoaded }

    /**
     * A command can be carried out now. False while no service is bound, when
     * [act] would drop it; the screens disable what they could not do.
     */
    val actionable: ProductSlice<Boolean> = inputSlice { it.actionable }

    /** The add from another app that is waiting for an answer, if any. */
    val externalIntakeId: ProductSlice<Long?> = slice { it.externalIntake?.intakeId }

    private val pendingSelection =
        Memo<Map<String, TorrentView>, ProductPendingSelection?> { torrents ->
            var first: TorrentView? = null
            var count = 0
            for (torrent in torrents.values) {
                if (!torrent.awaitingFileSelection) continue
                count += 1
                val shown = first
                if (shown == null || torrent.pendingPosition < shown.pendingPosition) first = torrent
            }
            first?.let { ProductPendingSelection(it, count - 1) }
        }

    val shell: ProductSlice<ProductShellSlice> =
        connectedSlice { state, connected ->
            ProductShellSlice(
                ready = state.ready,
                connected = connected,
                error = state.error,
                storage = state.storage,
                storageRootReady = state.storageRootReady,
                storageRootChecking = state.storageRootChecking,
                storageRootLabel = state.storageRootLabel,
                externalIntake = state.externalIntake,
                externalIntakeNotice = state.externalIntakeNotice,
                alreadyPresentNotice = state.alreadyPresentNotice,
                torrentCommandFailure = state.torrentCommandFailure,
                torrentListActivity = state.torrentListActivity,
                torrentListNotice = state.torrentListNotice,
                companionPairing = state.companionPairing,
                dataReset = state.dataReset,
                productSummary = state.productSummary,
                lifecycle = state.lifecycle,
                pendingSelection = pendingSelection(state.torrents),
                quickAddsInFlight = state.quickAddsInFlight,
                waitingForUnmeteredNetwork = state.waitingForUnmeteredNetwork,
                presentationGeneration = state.presentationGeneration,
            )
        }

    private val sessionHasWork =
        Memo<Map<String, TorrentView>, Boolean> { torrents ->
            !classifyProductLifetimeTorrentViews(torrents.values).isEmpty
        }

    private class IdleMessage(
        val source: ProductState,
        val message: ProductOngoingNotificationMessage,
    )

    @Volatile private var lastIdleMessage: IdleMessage? = null

    /** The idle summary reads only these fields, so it is kept while they hold. */
    private fun idleMessage(state: ProductState): ProductOngoingNotificationMessage {
        lastIdleMessage?.let { last ->
            val source = last.source
            if (
                source.torrents === state.torrents &&
                source.dataReset == state.dataReset &&
                source.ready == state.ready &&
                source.error == state.error &&
                source.lifecycle.reason == state.lifecycle.reason &&
                source.clientSettings?.applicationNetwork == state.clientSettings?.applicationNetwork &&
                source.companionPort == state.companionPort
            ) {
                return last.message
            }
        }
        return productOngoingNotificationMessage(state).also { lastIdleMessage = IdleMessage(state, it) }
    }

    internal val status: ProductSlice<ProductStatusSlice> =
        slice { state ->
            var download: String? = null
            var upload: String? = null
            state.currentRates?.rates?.forEach { rate ->
                when (rate.metric) {
                    SpeedMetric.PAYLOAD_RECEIVED -> download = rate.bytes
                    SpeedMetric.PAYLOAD_UPLOADED -> upload = rate.bytes
                    else -> Unit
                }
            }
            val idle = download.isZeroRate() && upload.isZeroRate()
            ProductStatusSlice(
                ready = state.ready,
                checkingStorage = state.checkingStorage,
                waitingForUnmeteredNetwork = state.waitingForUnmeteredNetwork,
                downloadRate = download,
                uploadRate = upload,
                idleMessage = if (idle && sessionHasWork(state.torrents)) idleMessage(state) else null,
            )
        }

    val torrentsChrome: ProductSlice<ProductTorrentsChromeSlice> =
        slice { state ->
            ProductTorrentsChromeSlice(
                ready = state.ready,
                error = state.error,
                checkingStorage = state.checkingStorage,
                storageRootReady = state.storageRootReady,
                storageRootLabel = state.storageRootLabel,
                defaultRoot = state.storage?.defaultRoot,
                legacyChromeOsMigration = state.legacyChromeOsMigration,
                companionConnections = state.lifecycle.companionConnections,
                effectiveBackgroundDownloads = state.lifecycle.effectiveBackgroundDownloads,
                lifecyclePreferenceError = state.lifecycle.preferenceError,
                waitingForUnmeteredNetwork = state.waitingForUnmeteredNetwork,
                networkDegraded =
                    state.clientSettings?.applicationNetwork?.state ==
                        ApplicationNetworkRuntimeState.DEGRADED,
                backgroundNotificationsAllowed =
                    state.notifications.appNotificationsEnabled &&
                        state.notifications.backgroundChannelEnabled,
            )
        }

    private val torrentLists = HashMap<Pair<TorrentFilter, TorrentSort>, ProductSlice<ProductTorrentListSlice>>()

    /**
     * The rows of one tab in one order. Each list is derived once per torrent
     * list update and kept, so returning to a tab does not sort again.
     *
     * Filtering and sorting never run where the slice is read. When the tab's
     * list is not the remembered one, the first frame gets a
     * [pending][ProductTorrentListSlice.pending] placeholder and the list
     * follows from the derivation thread. Inline derivation, as a fixed state
     * uses, has no other thread and derives in place.
     */
    fun torrentList(
        filter: TorrentFilter,
        sort: TorrentSort,
    ): ProductSlice<ProductTorrentListSlice> =
        synchronized(torrentLists) {
            torrentLists.getOrPut(filter to sort) {
                val rows =
                    Memo<Map<String, TorrentView>, ProductTorrentListSlice> { torrents ->
                        ProductTorrentListSlice(
                            rows = filteredAndSortedTorrents(torrents.values, filter, sort),
                            total = torrents.size,
                            anyUnarchived = torrents.values.any { !it.archived },
                        )
                    }
                val placeholder: ((ProductUiInput) -> ProductTorrentListSlice)? =
                    if (derivation == Dispatchers.Unconfined) {
                        null
                    } else {
                        { input ->
                            val torrents = input.state.torrents
                            rows.remembered(torrents)
                                ?: rows.latest()?.copy(total = torrents.size, pending = true)
                                ?: ProductTorrentListSlice(total = torrents.size, pending = true)
                        }
                    }
                ProductSlice(input, derivation, placeholder) { rows(it.state.torrents) }
            }
        }

    fun torrent(torrentId: String): ProductSlice<ProductTorrentSlice> =
        inputSlice { input ->
            val state = input.state
            ProductTorrentSlice(
                torrent = state.presentedTorrent(state.torrents[torrentId]),
                // Only a loaded list can say so: rates can make a session
                // ready before its torrents arrive.
                gone = input.torrentsLoaded && torrentId !in state.torrents,
            )
        }

    private class PresentedSettings(
        val runtime: ClientSettingsRuntimeView?,
        val draft: SettingsDraftState<ClientSettingsField>,
        val presented: ClientSettingsRuntimeView?,
    )

    @Volatile private var lastPresentedSettings: PresentedSettings? = null

    private fun presentedSettings(state: ProductState): ClientSettingsRuntimeView? {
        lastPresentedSettings?.let {
            if (it.runtime === state.clientSettings && it.draft === state.clientSettingsDraft) {
                return it.presented
            }
        }
        return state.presentedClientSettings().also {
            lastPresentedSettings = PresentedSettings(state.clientSettings, state.clientSettingsDraft, it)
        }
    }

    val torrentDetails: ProductSlice<ProductTorrentDetailsSlice> =
        slice { state ->
            ProductTorrentDetailsSlice(
                globalSettings = presentedSettings(state)?.configured,
                storageRoots = state.storage?.roots.orEmpty(),
            )
        }

    fun files(torrentId: String): ProductSlice<ProductFilesSlice> {
        val presented = Memo<FileCatalogViewState?, List<FileView>>(::presentedFiles)
        return slice { state ->
            val catalog = state.files[torrentId]
            ProductFilesSlice(catalog, presented(catalog), state.mediaLaunchPending)
        }
    }

    /** The pending selection's own page, which a Files tab cannot move. */
    fun pendingSelectionFiles(torrentId: String): ProductSlice<FileCatalogViewState?> =
        slice { it.pendingSelectionFiles[torrentId] }

    fun trackers(torrentId: String): ProductSlice<TrackerCatalogViewState?> = slice { it.trackers[torrentId] }

    fun peers(torrentId: String): ProductSlice<ProductPeersSlice> =
        slice { ProductPeersSlice(it.peers[torrentId], it.swarms[torrentId]) }

    fun pieces(torrentId: String): ProductSlice<PieceActivityState?> = slice { it.pieces[torrentId] }

    val disk: ProductSlice<DiskViewState?> = slice { it.disk }

    val library: ProductSlice<ProductLibrarySlice> =
        slice { ProductLibrarySlice(it.ready, it.libraryMedia, it.mediaLaunchPending) }

    val speed: ProductSlice<ProductSpeedSlice> = slice { ProductSpeedSlice(it.speed, it.currentRates) }

    val dht: ProductSlice<DhtInspectionView?> = slice { it.dht }

    private val presentedLogs =
        Memo<List<DiagnosticEvent>, List<DiagnosticEvent>> { events ->
            // Newest first: the latest event is visible without scrolling. Rows
            // are keyed by sequence, so a repeated one is presented once.
            val presented = ArrayList<DiagnosticEvent>(minOf(events.size, MAX_PRESENTED_LOG_EVENTS))
            val sequences = HashSet<String>()
            var index = events.lastIndex
            while (index >= 0 && presented.size < MAX_PRESENTED_LOG_EVENTS) {
                val event = events[index--]
                if (sequences.add(event.sequence)) presented += event
            }
            presented
        }

    val logs: ProductSlice<ProductLogsSlice> =
        slice { state ->
            ProductLogsSlice(
                events = presentedLogs(state.diagnostics),
                sourceEvicted = state.diagnosticSourceEvicted,
                localEvicted = state.diagnosticLocalEvicted,
                resets = state.diagnosticResets,
                selectedTorrent = state.selectedTorrent,
            )
        }

    val settings: ProductSlice<ProductSettingsSlice> =
        connectedSlice { state, connected ->
            ProductSettingsSlice(
                connected = connected,
                storage = state.storage,
                storageRootReady = state.storageRootReady,
                clientSettings = presentedSettings(state),
                network = state.network,
                notifications = state.notifications,
                lifecycle = state.lifecycle,
                preventSleepDuringActiveDownloads = state.preventSleepDuringActiveDownloads,
                sharePeerHintChoice = state.sharePeerHintChoice,
                productSummary = state.productSummary,
                torrentListActivity = state.torrentListActivity,
                error = state.error,
            )
        }

    val notifications: ProductSlice<ProductNotificationState> = slice { it.notifications }

    fun storageRootUsage(rootId: String): ProductSlice<ProductStorageRootUsage> {
        val usage =
            Memo<Map<String, TorrentView>, ProductStorageRootUsage> { torrents ->
                var using = 0
                var archived = 0
                for (torrent in torrents.values) {
                    if (torrent.storageRoot != rootId) continue
                    using += 1
                    if (torrent.archived) archived += 1
                }
                ProductStorageRootUsage(using, archived)
            }
        return slice { usage(it.torrents) }
    }
}

private val TorrentView.pendingPosition: UInt
    get() = pendingFileSelectionPosition ?: UInt.MAX_VALUE

/** No failure, recovery or reset that must be shown ahead of a loaded list. */
private val ProductState.hasNothingToReport: Boolean
    get() = error == null && catalogRecovery == null && dataReset == null

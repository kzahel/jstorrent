package org.rstorrent.bootstrap

import java.util.Locale
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import kotlin.random.Random
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.asCoroutineDispatcher
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test
import org.rstorrent.bootstrap.ui.TorrentFilter
import org.rstorrent.bootstrap.ui.TorrentSort
import org.rstorrent.bootstrap.ui.filteredAndSortedTorrents
import org.rstorrent.bootstrap.ui.torrentPresentationName
import org.rstorrent.session.uniffi.ActivePiece
import org.rstorrent.session.uniffi.ActivePieceStageView
import org.rstorrent.session.uniffi.CatalogPageView
import org.rstorrent.session.uniffi.DiagnosticCategory
import org.rstorrent.session.uniffi.DiagnosticEvent
import org.rstorrent.session.uniffi.DiagnosticSeverity
import org.rstorrent.session.uniffi.FileCatalogState
import org.rstorrent.session.uniffi.IndexRange
import org.rstorrent.session.uniffi.ProgressAssessment
import org.rstorrent.session.uniffi.ProgressDisposition
import org.rstorrent.session.uniffi.ProgressPhase
import org.rstorrent.session.uniffi.ProgressReason
import org.rstorrent.session.uniffi.SeedAdmissionView
import org.rstorrent.session.uniffi.SessionCurrentRatesView
import org.rstorrent.session.uniffi.SpeedCurrentRate
import org.rstorrent.session.uniffi.SpeedMetric
import org.rstorrent.session.uniffi.StorageState
import org.rstorrent.session.uniffi.TorrentEtaView
import org.rstorrent.session.uniffi.TorrentLifetimeView
import org.rstorrent.session.uniffi.TorrentOperationalState
import org.rstorrent.session.uniffi.TorrentProtocolIdentities
import org.rstorrent.session.uniffi.TorrentSeedingView
import org.rstorrent.session.uniffi.TorrentState
import org.rstorrent.session.uniffi.TorrentTransferLimits
import org.rstorrent.session.uniffi.TorrentView
import org.rstorrent.session.uniffi.TransferRateLimit

class ProductUiModelTest {
    // Unconfined derivation makes every slice update inline with its cause.
    private val model = ProductUiModel(Dispatchers.Unconfined)
    private val collectors = CoroutineScope(Dispatchers.Unconfined)

    @After
    fun close() {
        collectors.cancel()
        model.close()
    }

    @Test
    fun ratesDiagnosticsAndPieceUpdatesLeaveTheTorrentAndSettingsSlicesAlone() {
        val source = MutableStateFlow(loaded(listOf(torrent("a"), torrent("b"))))
        model.follow(source, connected = true)
        val rows = record(model.torrentList(TorrentFilter.ALL, TorrentSort.STABLE))
        val chrome = record(model.torrentsChrome)
        val settings = record(model.settings)
        val shell = record(model.shell)
        val header = record(model.torrent("a"))
        val files = record(model.files("a"))
        val status = record(model.status)
        val logs = record(model.logs)
        val pieces = record(model.pieces("a"))

        source.update { it.copy(currentRates = rates("4096", "0")) }
        source.update { it.copy(diagnostics = listOf(diagnostic(1), diagnostic(2))) }
        source.update {
            it.copy(pieces = mapOf("a" to PieceActivityState("a", 10U, emptyList(), listOf(activePiece(3)))))
        }
        source.update { it.copy(currentRates = rates("8192", "512")) }

        // The screens that show none of this were told nothing.
        assertEquals(1, rows.size)
        assertEquals(1, chrome.size)
        assertEquals(1, settings.size)
        assertEquals(1, shell.size)
        assertEquals(1, header.size)
        assertEquals(1, files.size)
        // The screens that show it followed every change.
        assertEquals(listOf(null, "4096", "8192"), status.map { it.downloadRate })
        assertEquals(listOf(0, 2), logs.map { it.events.size })
        assertEquals(listOf(null, 3U), pieces.map { it?.active?.singleOrNull()?.pieceIndex })
    }

    @Test
    fun aTorrentUpdateReachesTheListAndOnlyThatTorrentsHeader() {
        val source = MutableStateFlow(loaded(listOf(torrent("a"), torrent("b"))))
        model.follow(source, connected = true)
        val rows = record(model.torrentList(TorrentFilter.ALL, TorrentSort.STABLE))
        val first = record(model.torrent("a"))
        val second = record(model.torrent("b"))
        val settings = record(model.settings)

        source.update { state ->
            state.copy(torrents = state.torrents + ("a" to torrent("a", downloadRate = "100")))
        }

        assertEquals(2, rows.size)
        assertEquals(2, first.size)
        assertEquals("100", first.last().torrent?.payloadDownloadRateBytes)
        assertEquals(1, second.size)
        assertEquals(1, settings.size)
    }

    @Test
    fun theSortedListIsKeptUntilTheTorrentsChange() {
        val source = MutableStateFlow(loaded(List(50) { torrent("t$it") }))
        model.follow(source, connected = true)
        val slice = model.torrentList(TorrentFilter.ALL, TorrentSort.NAME)
        val sorted = slice.current.rows

        source.update { it.copy(currentRates = rates("1", "1"), diagnostics = listOf(diagnostic(1))) }

        // The same list object: nothing was filtered or sorted again.
        assertSame(sorted, slice.current.rows)
        assertSame(slice, model.torrentList(TorrentFilter.ALL, TorrentSort.NAME))

        source.update { it.copy(torrents = it.torrents + ("new" to torrent("new"))) }
        assertEquals(51, slice.current.rows.size)
        assertEquals(51, slice.current.total)
    }

    @Test
    fun theLastStateIsRetainedAcrossAnUnbindAndRebind() {
        val service = MutableStateFlow(loaded(listOf(torrent("a"), torrent("b"))))
        model.follow(service, connected = true)
        val rows = record(model.torrentList(TorrentFilter.ALL, TorrentSort.STABLE))
        val shell = record(model.shell)
        assertTrue(model.shell.current.connected)

        // The activity stops and unbinds.
        model.follow(null, connected = false)
        assertFalse(model.shell.current.connected)
        assertTrue(model.shell.current.ready)
        assertEquals(listOf("a", "b"), model.torrentList(TorrentFilter.ALL, TorrentSort.STABLE).current.ids())

        // It returns to the same running service.
        model.follow(service, connected = true)
        assertTrue(model.shell.current.connected)
        assertEquals(1, rows.size)
        assertEquals(listOf(true, false, true), shell.map { it.connected })
        assertTrue(shell.all { it.ready })
    }

    @Test
    fun aRestartedServiceDoesNotBlankTheScreenWhileItStarts() {
        val stopped = MutableStateFlow(loaded(listOf(torrent("a"), torrent("b"))))
        model.follow(stopped, connected = true)
        val rows = record(model.torrentList(TorrentFilter.ALL, TorrentSort.STABLE))
        val shell = record(model.shell)
        model.follow(null, connected = false)

        // A new service is bound before it has opened the profile.
        val restarted = MutableStateFlow(ProductState())
        model.follow(restarted, connected = true)
        assertTrue(model.shell.current.connected)
        assertTrue(model.shell.current.ready)
        assertEquals(listOf("a", "b"), rows.last().ids())
        restarted.update { it.copy(storageRootChecking = false) }
        assertEquals(1, rows.size)

        // Once it has loaded, its own state replaces the retained one.
        restarted.value = loaded(listOf(torrent("b"), torrent("c")))
        assertEquals(listOf("b", "c"), rows.last().ids())
        assertEquals(2, rows.size)
        assertTrue(shell.all { it.ready })

        // After that the service is followed exactly, also when it stops being ready.
        restarted.update { it.copy(ready = false) }
        assertFalse(model.shell.current.ready)
    }

    @Test
    fun aRestartedServicesRatesDoNotUnmaskTheRetainedTorrents() {
        model.follow(MutableStateFlow(loaded(listOf(torrent("a"), torrent("b")))), connected = true)
        val rows = record(model.torrentList(TorrentFilter.ALL, TorrentSort.STABLE))
        val detail = record(model.torrent("a"))
        model.follow(null, connected = false)

        // The restarted service's rate stream answers before its torrent
        // list: the state is ready and has no torrents yet.
        val restarted = MutableStateFlow(ProductState())
        model.follow(restarted, connected = true)
        restarted.update { it.copy(ready = true, currentRates = rates("4096", "0")) }

        assertEquals(listOf("a", "b"), rows.last().ids())
        assertEquals(1, rows.size)
        assertFalse(detail.last().gone)
        assertEquals("a", detail.last().torrent?.torrentId)
        assertNull(model.status.current.downloadRate)
        assertFalse(model.sessionLoaded.current)

        // Its list arrives without "a": only now is that torrent gone.
        restarted.update {
            it.copy(torrents = mapOf("b" to torrent("b")), torrentListLoaded = true)
        }
        assertEquals(listOf("b"), rows.last().ids())
        assertTrue(detail.last().gone)
        assertEquals("4096", model.status.current.downloadRate)
        assertTrue(model.sessionLoaded.current)
    }

    @Test
    fun aTorrentIsNotGoneBeforeTheTorrentListHasLoaded() {
        // A first service is ready as soon as any stream answers.
        val starting = MutableStateFlow(ProductState(ready = true, currentRates = rates("1", "1")))
        model.follow(starting, connected = true)
        val detail = model.torrent("a")
        assertTrue(model.ready.current)
        assertFalse(detail.current.gone)
        assertFalse(model.sessionLoaded.current)

        starting.update { it.copy(torrentListLoaded = true) }
        assertTrue(detail.current.gone)
        assertTrue(model.sessionLoaded.current)
    }

    @Test
    fun aFixedStateIsLoadedAsSoonAsItIsReady() {
        // A test builds its state directly and never sets the loaded flag.
        val fixed = MutableStateFlow(ProductState(ready = true, torrents = mapOf("a" to torrent("a"))))
        model.followFixed(fixed)

        assertTrue(model.sessionLoaded.current)
        assertFalse(model.torrent("a").current.gone)
        assertTrue(model.torrent("missing").current.gone)
        assertFalse(model.connected.current)

        fixed.update { it.copy(ready = false) }
        assertFalse(model.sessionLoaded.current)
        assertFalse(model.torrent("missing").current.gone)
    }

    @Test
    fun theSessionIsLoadedOnlyFromTheSourceNowFollowed() {
        val service = MutableStateFlow(loaded(listOf(torrent("a"))))
        model.follow(service, connected = true)
        val sessionLoaded = record(model.sessionLoaded)
        assertTrue(model.sessionLoaded.current)

        // Unbound: the list shown is a kept one, whatever it holds.
        model.follow(null, connected = false)
        assertFalse(model.sessionLoaded.current)
        assertTrue(model.state.torrentListLoaded)

        // Bound to a restarted service that has not loaded: still the kept list.
        val restarted = MutableStateFlow(ProductState())
        model.follow(restarted, connected = true)
        assertTrue(model.connected.current)
        assertFalse(model.sessionLoaded.current)
        assertEquals(setOf("a"), model.state.torrents.keys)

        restarted.value = loaded(listOf(torrent("b")))
        assertTrue(model.sessionLoaded.current)
        assertEquals(setOf("b"), model.state.torrents.keys)

        // Returning to a service that is still running is loaded at once.
        model.follow(null, connected = false)
        model.follow(restarted, connected = true)
        assertTrue(model.sessionLoaded.current)
        assertEquals(listOf(true, false, true, false, true), sessionLoaded)
    }

    @Test
    fun aCommandWithNoBoundServiceIsDroppedAndSaysSo() {
        model.follow(MutableStateFlow(loaded(listOf(torrent("a")))), connected = true)
        val actionable = record(model.actionable)
        assertTrue(model.actionable.current)

        // The activity stopped: the screen keeps its rows and has no service.
        model.attach(null)
        var ran = false
        val sent = model.act { ran = true }

        assertFalse(sent)
        assertFalse(ran)
        assertFalse(model.actionable.current)
        assertFalse(model.presentsFixedState)
        assertEquals(listOf("a"), model.torrentList(TorrentFilter.ALL, TorrentSort.STABLE).current.ids())
        assertEquals(listOf(true, false), actionable)
    }

    @Test
    fun aFixedStateOffersItsCommandsThoughNoServiceTakesThem() {
        model.followFixed(MutableStateFlow(loaded(listOf(torrent("a")))))

        // The caller's own callbacks carry the command, so it is offered.
        assertTrue(model.actionable.current)
        assertTrue(model.presentsFixedState)
        assertFalse(model.act { error("no service is bound") })
    }

    @Test
    fun aTabNotYetDerivedIsNeverSortedWhereItIsRead() {
        val busy = CountDownLatch(1)
        val executor = Executors.newSingleThreadExecutor()
        val background = ProductUiModel(executor.asCoroutineDispatcher())
        try {
            val torrents = List(500) { torrent("t$it", name = "Torrent ${(it * 7919) % 500}") }
            val source = MutableStateFlow(loaded(torrents))
            background.follow(source, connected = true)
            // Hold the derivation thread so only this thread could derive.
            executor.execute { busy.await() }

            val byName = background.torrentList(TorrentFilter.ALL, TorrentSort.NAME)
            val first = byName.current
            assertTrue(first.pending)
            assertTrue(first.rows.isEmpty())
            assertEquals(500, first.total)

            busy.countDown()
            val derived = runBlocking { withTimeout(10_000) { byName.updates.first() } }
            assertFalse(derived.pending)
            assertEquals(referenceOrder(torrents, TorrentFilter.ALL, TorrentSort.NAME), derived.ids())

            // Derived once, the tab is read from the cache and is not pending.
            assertSame(derived, byName.current)

            // After the torrents change the tab shows its last rows, marked
            // pending, until the derivation thread has the new ones.
            source.update { it.copy(torrents = it.torrents + ("new" to torrent("new", name = "A"))) }
            // Nothing collects the tab now, so nothing derives the new rows.
            val deadline = System.nanoTime() + 10_000_000_000L
            while (background.state.torrents.size != 501) {
                assertTrue(System.nanoTime() < deadline)
                Thread.sleep(1)
            }
            val stale = byName.current
            assertTrue(stale.pending)
            assertSame(derived.rows, stale.rows)
            assertEquals(501, stale.total)
            val next = runBlocking { withTimeout(10_000) { byName.updates.first() } }
            assertFalse(next.pending)
            assertEquals("new", next.rows.first().torrentId)
            assertEquals(501, next.rows.size)
        } finally {
            busy.countDown()
            background.close()
            executor.shutdownNow()
        }
    }

    @Test
    fun inlineDerivationSortsWhereItIsReadSoAFixedStateIsWholeAtOnce() {
        val torrents = listOf(torrent("b", name = "beta"), torrent("a", name = "alpha"))
        model.followFixed(MutableStateFlow(loaded(torrents)))

        val first = model.torrentList(TorrentFilter.ALL, TorrentSort.NAME).current

        assertFalse(first.pending)
        assertEquals(listOf("a", "b"), first.ids())
    }

    @Test
    fun aRestartedServiceThatFailsIsPresentedAtOnce() {
        model.follow(MutableStateFlow(loaded(listOf(torrent("a")))), connected = true)
        model.follow(null, connected = false)

        val failed = MutableStateFlow(ProductState())
        model.follow(failed, connected = true)
        assertTrue(model.shell.current.ready)
        failed.value = ProductState(error = ProductError.Technical("profile did not open"))

        assertFalse(model.shell.current.ready)
        assertEquals(ProductError.Technical("profile did not open"), model.shell.current.error)
        assertEquals(0, model.torrentList(TorrentFilter.ALL, TorrentSort.STABLE).current.total)
    }

    @Test
    fun aStoppedServicesLastWordIsNotPresented() {
        val service = MutableStateFlow(loaded(listOf(torrent("a"))))
        model.follow(service, connected = true)

        service.update { it.copy(ready = false, serviceStopped = true) }

        assertTrue(model.state.ready)
        assertFalse(model.state.serviceStopped)
    }

    @Test
    fun theFirstServiceIsPresentedWhileItStarts() {
        val starting = MutableStateFlow(ProductState(storageRootChecking = true))
        model.follow(starting, connected = true)
        assertFalse(model.shell.current.ready)

        starting.update { it.copy(preventSleepDuringActiveDownloads = false) }

        assertFalse(model.settings.current.preventSleepDuringActiveDownloads)
    }

    @Test
    fun anEarlierSourceCannotPresentAfterAnotherIsFollowed() {
        val earlier = MutableStateFlow(loaded(listOf(torrent("a"))))
        val later = MutableStateFlow(loaded(listOf(torrent("b"))))
        model.follow(earlier, connected = true)
        model.follow(later, connected = true)

        earlier.value = loaded(listOf(torrent("stale")))

        assertEquals(listOf("b"), model.torrentList(TorrentFilter.ALL, TorrentSort.STABLE).current.ids())
    }

    @Test
    fun aSliceIsReadOnTheCallerAndFollowedOnTheDerivationThread() {
        // Threads are compared by identity: coroutine debugging renames them.
        var derivationThread: Thread? = null
        val executor =
            Executors.newSingleThreadExecutor { work -> Thread(work).also { derivationThread = it } }
        val derivation = executor.asCoroutineDispatcher()
        try {
            val input = MutableStateFlow(ProductUiInput())
            val slice = ProductSlice(input, derivation) { Thread.currentThread() }

            assertSame(Thread.currentThread(), slice.current)
            val followed = runBlocking { withTimeout(5_000) { slice.updates.first() } }
            assertSame(derivationThread, followed)
            assertNotEquals(Thread.currentThread(), followed)
        } finally {
            derivation.close()
        }
    }

    @Test
    fun aLargeListIsFilteredAndSortedOffTheCallingThread() {
        val background = ProductUiModel(Dispatchers.Default)
        try {
            val torrents = List(2_000) { torrent("t$it", name = "Torrent ${(it * 7919) % 2_000}") }
            val source = MutableStateFlow(ProductState())
            background.follow(source, connected = true)
            val slice = background.torrentList(TorrentFilter.ALL, TorrentSort.NAME)

            source.value = loaded(torrents)
            val derived =
                runBlocking { withTimeout(10_000) { slice.updates.first { it.total == 2_000 } } }

            assertEquals(referenceOrder(torrents, TorrentFilter.ALL, TorrentSort.NAME), derived.ids())
            assertTrue(derived.anyUnarchived)
        } finally {
            background.close()
        }
    }

    @Test
    fun filteringAndSortingMatchTheReferenceOrderForEveryTabAndSort() {
        val random = Random(406)
        val names = listOf("alpha", "Alpha", "ALPHA", "beta", "Beta", "gamma", null)
        val rateChoices = listOf("0", "0", "512", "512", "4096", "not a number")
        val torrents =
            List(600) { index ->
                torrent(
                    id = "id-${random.nextInt(10_000)}-$index",
                    name = names.random(random),
                    sourceName = if (random.nextBoolean()) "source ${random.nextInt(4)}" else null,
                    state = TorrentState.entries.random(random),
                    operational = TorrentOperationalState.entries.random(random),
                    queue = if (random.nextInt(3) == 0) null else random.nextInt(40).toUInt(),
                    archived = random.nextInt(5) == 0,
                    downloadRate = rateChoices.random(random),
                )
            }.shuffled(random)

        for (filter in TorrentFilter.entries) {
            for (sort in TorrentSort.entries) {
                assertEquals(
                    "$filter $sort",
                    referenceOrder(torrents, filter, sort),
                    filteredAndSortedTorrents(torrents, filter, sort).map(TorrentView::torrentId),
                )
            }
        }
    }

    @Test
    fun thePendingSelectionShownIsTheFirstQueuedOne() {
        val source =
            MutableStateFlow(
                loaded(
                    listOf(
                        torrent("plain"),
                        torrent("second", awaitingSelection = true, pendingPosition = 2U),
                        torrent("first", awaitingSelection = true, pendingPosition = 1U),
                        torrent("unplaced", awaitingSelection = true),
                    ),
                ),
            )
        model.follow(source, connected = false)

        val pending = model.shell.current.pendingSelection
        assertEquals("first", pending?.torrent?.torrentId)
        assertEquals(2, pending?.queuedCount)

        source.update { it.copy(torrents = it.torrents.filterValues { torrent -> !torrent.awaitingFileSelection }) }
        assertNull(model.shell.current.pendingSelection)
    }

    @Test
    fun thePendingSelectionReadsItsOwnPageAndNotTheFilesTabs() {
        val tabPage = filePage(offset = 1_024U)
        val selectionPage = filePage(offset = 0U)
        val source =
            MutableStateFlow(
                loaded(listOf(torrent("a", awaitingSelection = true))).copy(
                    files = mapOf("a" to tabPage),
                    pendingSelectionFiles = mapOf("a" to selectionPage),
                ),
            )
        model.follow(source, connected = false)

        assertSame(selectionPage, model.pendingSelectionFiles("a").current)
        assertSame(tabPage, model.files("a").current.catalog)
        assertNotEquals(model.pendingSelectionFiles("a").current, model.files("a").current.catalog)
    }

    @Test
    fun logsAreNewestFirstBoundedAndKeyedOnce() {
        val events = List(MAX_PRESENTED_LOG_EVENTS + 50) { diagnostic(it + 1) } + diagnostic(1)
        model.follow(MutableStateFlow(ProductState(diagnostics = events)), connected = false)

        val presented = model.logs.current.events.map { it.sequence }

        assertEquals(MAX_PRESENTED_LOG_EVENTS, presented.size)
        assertEquals(presented.size, presented.toSet().size)
        assertEquals("1", presented.first())
        assertEquals("${MAX_PRESENTED_LOG_EVENTS + 50}", presented[1])
    }

    @Test
    fun theStatusLineSummarizesWorkOnlyWhileIdle() {
        val seeding =
            torrent(
                "seed",
                state = TorrentState.COMPLETE,
                operational = TorrentOperationalState.SEEDING,
            )
        val source = MutableStateFlow(loaded(listOf(seeding)))
        model.follow(source, connected = true)

        val idle = model.status.current
        assertTrue(idle.idle)
        assertEquals(
            ProductOngoingNotificationMessage(ProductOngoingNotificationMessage.Kind.SEEDING, 1),
            idle.idleMessage,
        )

        source.update { it.copy(currentRates = rates("0", "2048")) }
        assertFalse(model.status.current.idle)
        assertNull(model.status.current.idleMessage)

        source.update { it.copy(torrents = emptyMap(), currentRates = rates("0", "0")) }
        assertTrue(model.status.current.idle)
        assertNull(model.status.current.idleMessage)
    }

    @Test
    fun storageRootUsageCountsTheTorrentsKeptThere() {
        val source =
            MutableStateFlow(
                loaded(
                    listOf(
                        torrent("a", storageRoot = "one"),
                        torrent("b", storageRoot = "one", archived = true),
                        torrent("c", storageRoot = "two"),
                    ),
                ),
            )
        model.follow(source, connected = false)

        assertEquals(ProductStorageRootUsage(torrents = 2, archived = 1), model.storageRootUsage("one").current)
        assertEquals(ProductStorageRootUsage(), model.storageRootUsage("missing").current)
    }

    private fun <T> record(slice: ProductSlice<T>): List<T> {
        val values = mutableListOf<T>()
        collectors.launch { slice.updates.collect { values += it } }
        return values
    }

    private fun ProductTorrentListSlice.ids(): List<String> = rows.map(TorrentView::torrentId)

    /** What a service presents once its torrent list snapshot has arrived. */
    private fun loaded(torrents: List<TorrentView>) =
        ProductState(
            ready = true,
            storageRootReady = true,
            storageRootChecking = false,
            torrents = torrents.associateBy(TorrentView::torrentId),
            torrentListLoaded = true,
        )

    /** The order the screen has always shown, written the plain way. */
    private fun referenceOrder(
        torrents: Collection<TorrentView>,
        filter: TorrentFilter,
        sort: TorrentSort,
    ): List<String> {
        val active =
            setOf(
                TorrentOperationalState.STARTING,
                TorrentOperationalState.DOWNLOADING,
                TorrentOperationalState.CHECKING,
                TorrentOperationalState.STOPPING,
                TorrentOperationalState.SEEDING,
            )
        val matching =
            torrents.filter { torrent ->
                when (filter) {
                    TorrentFilter.ARCHIVED -> torrent.archived
                    TorrentFilter.ALL -> !torrent.archived
                    TorrentFilter.ACTIVE -> !torrent.archived && torrent.operationalState in active
                    TorrentFilter.QUEUED ->
                        !torrent.archived && torrent.operationalState == TorrentOperationalState.QUEUED
                    TorrentFilter.FINISHED -> !torrent.archived && torrent.state == TorrentState.COMPLETE
                }
            }
        val comparator =
            when (sort) {
                TorrentSort.STABLE ->
                    compareBy<TorrentView> { it.downloadQueuePosition ?: UInt.MAX_VALUE }
                        .thenBy(TorrentView::torrentId)
                TorrentSort.NAME ->
                    compareBy<TorrentView> { torrentPresentationName(it).lowercase(Locale.ROOT) }
                        .thenBy(TorrentView::torrentId)
                TorrentSort.DOWNLOAD_SPEED ->
                    compareByDescending<TorrentView> {
                        it.payloadDownloadRateBytes.toULongOrNull() ?: 0UL
                    }.thenBy(::torrentPresentationName)
            }
        return matching.sortedWith(comparator).map(TorrentView::torrentId)
    }

    private fun rates(
        download: String?,
        upload: String?,
    ) = SessionCurrentRatesView(
        capturedMillis = "0",
        rates =
            listOf(
                SpeedCurrentRate(SpeedMetric.PAYLOAD_RECEIVED, download),
                SpeedCurrentRate(SpeedMetric.PAYLOAD_UPLOADED, upload),
            ),
    )

    private fun diagnostic(sequence: Int) =
        DiagnosticEvent(
            "$sequence",
            "1000",
            DiagnosticSeverity.INFO,
            DiagnosticCategory("discovery.peer"),
            "code",
            null,
            "message",
            emptyList(),
            emptyList(),
        )

    private fun activePiece(index: Int) =
        ActivePiece(
            "$index:1",
            index.toUInt(),
            1U,
            16_384U,
            ActivePieceStageView.REQUESTED,
            listOf(IndexRange(0U, 1U)),
            emptyList(),
            emptyList(),
            "0",
            null,
        )

    private fun filePage(offset: UInt) =
        FileCatalogViewState(
            FileCatalogState.AVAILABLE,
            null,
            CatalogPageView(offset, 1_024U, 4_096U, null),
            emptyMap(),
        )

    private fun torrent(
        id: String,
        name: String? = id,
        sourceName: String? = null,
        state: TorrentState = TorrentState.DOWNLOADING,
        operational: TorrentOperationalState = TorrentOperationalState.DOWNLOADING,
        queue: UInt? = null,
        archived: Boolean = false,
        awaitingSelection: Boolean = false,
        pendingPosition: UInt? = null,
        downloadRate: String = "0",
        storageRoot: String = "downloads",
    ): TorrentView =
        TorrentView(
            safetySummary = null,
            torrentId = id,
            protocolIdentities = TorrentProtocolIdentities(v1 = null, v2 = null),
            displayName = name,
            sourceDisplayName = sourceName,
            sourceSizeBytes = null,
            state = state,
            operationalState = operational,
            downloadQueuePosition = queue,
            transferLimits =
                TorrentTransferLimits(TransferRateLimit.Unlimited, TransferRateLimit.Unlimited),
            storageState = StorageState.AVAILABLE,
            storageRoot = storageRoot,
            metadataAvailable = true,
            privateTorrent = false,
            awaitingFileSelection = awaitingSelection,
            pendingFileSelectionPosition = pendingPosition,
            fileCatalogId = null,
            selectableFileCount = 0U,
            selectedFileCount = 0U,
            selectableFileBytes = "0",
            selectedFileBytes = "0",
            pieceCount = 10U,
            totalSizeBytes = "100",
            verifiedPieceCount = 0U,
            requestedBytes = "0",
            receivedBytes = "0",
            storedBytes = "0",
            activePeerConnections = 0U,
            configuredTrackerCount = 1U,
            payloadDownloadRateBytes = downloadRate,
            requiredPayloadBytes = "100",
            remainingPayloadBytes = "100",
            etaPayloadDownloadRateBytes = "0",
            eta = TorrentEtaView.Unavailable,
            lifetime = TorrentLifetimeView("0", "0", "0", "0", "0", "0"),
            seeding = TorrentSeedingView(SeedAdmissionView.INELIGIBLE, null, null),
            progress =
                ProgressAssessment(
                    ProgressDisposition.ACTIVE,
                    ProgressPhase.TRANSFER,
                    ProgressReason.TRANSFERRING_PIECES,
                    emptyList(),
                ),
            checking = null,
            archived = archived,
            removalState = null,
            deleteDataSupported = true,
            forceRecheckAvailable = true,
            error = null,
        )
}

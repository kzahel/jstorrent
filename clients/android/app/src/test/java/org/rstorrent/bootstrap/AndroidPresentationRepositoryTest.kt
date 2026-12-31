package org.rstorrent.bootstrap

import java.util.ArrayDeque
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread
import kotlin.coroutines.CoroutineContext
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineExceptionHandler
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.yield
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.rstorrent.bootstrap.uniffi.AndroidApplicationClient
import org.rstorrent.bootstrap.uniffi.AndroidClientException
import org.rstorrent.bootstrap.uniffi.AndroidViewSubscription
import org.rstorrent.bootstrap.uniffi.NoHandle
import org.rstorrent.session.uniffi.CatalogPageRequest
import org.rstorrent.session.uniffi.CatalogPageView
import org.rstorrent.session.uniffi.DiagnosticProfile
import org.rstorrent.session.uniffi.DiagnosticSeverity
import org.rstorrent.session.uniffi.FileCatalogState
import org.rstorrent.session.uniffi.FileFieldUpdate
import org.rstorrent.session.uniffi.FileRowUpdate
import org.rstorrent.session.uniffi.FileSelectionView
import org.rstorrent.session.uniffi.FileView
import org.rstorrent.session.uniffi.LibraryArchivedFilter
import org.rstorrent.session.uniffi.LibraryAvailabilityFilter
import org.rstorrent.session.uniffi.LibraryFacetsView
import org.rstorrent.session.uniffi.LibraryGrouping
import org.rstorrent.session.uniffi.LibraryMediaItemView
import org.rstorrent.session.uniffi.LibraryMediaQuery
import org.rstorrent.session.uniffi.LibraryMediaSort
import org.rstorrent.session.uniffi.MediaFileAvailability
import org.rstorrent.session.uniffi.SpeedRange
import org.rstorrent.session.uniffi.SubscriptionSpec
import org.rstorrent.session.uniffi.ViewPatch
import org.rstorrent.session.uniffi.ViewProjection
import org.rstorrent.session.uniffi.ViewSelector
import org.rstorrent.session.uniffi.ViewSnapshot
import org.rstorrent.session.uniffi.ViewUpdate
import org.rstorrent.session.uniffi.ViewUpdatePayload

class AndroidPresentationRepositoryTest {
    @Test
    fun requestsHeldBeforeStartupReplayOnlyTheirLatestIntent() = withFixture { fixture ->
        val requests = PresentationRequests()
        requests.clearPendingFileSelection()
        requests.presentPendingFileSelection("restored", 0U)
        requests.presentLibrary(libraryRequest("first"))
        requests.presentLibrary(libraryRequest("second"))
        requests.presentTorrent("left", TorrentPresentation.PEERS)
        requests.clearTorrent("left")
        assertEquals(3, fixture.client.calls)

        requests.attach(fixture.repository)
        assertEquals(
            listOf(
                ViewSelector.Torrent("restored"),
                ViewSelector.Library(libraryRequest("second").query),
            ),
            fixture.client.specs.drop(3).map { it.selector },
        )
        assertTrue(fixture.client.subscriptions.none { it.closed })
        assertTrue(fixture.errors.isEmpty())
    }

    @Test
    fun dismissedSelectionCannotBeReopenedAtStartup() = withFixture { fixture ->
        val requests = PresentationRequests()
        requests.presentPendingFileSelection("dismissed", 0U)
        requests.clearPendingFileSelection()
        requests.attach(fixture.repository)
        assertEquals(3, fixture.client.calls)
        assertTrue(fixture.errors.isEmpty())
    }

    @Test
    fun anObsoleteClearCannotDropANewerHeldDetailRequest() = withFixture { fixture ->
        val requests = PresentationRequests()
        requests.presentTorrent("a", TorrentPresentation.FILES)
        requests.presentTorrent("b", TorrentPresentation.FILES)
        requests.clearTorrent("a")
        requests.attach(fixture.repository)
        assertEquals(ViewSelector.Torrent("b"), fixture.client.specs.last().selector)
        assertEquals("b", fixture.state.value.selectedTorrent)
    }

    @Test
    fun aHeldRequestIsClearedOnlyByTheScreenThatMadeIt() = withFixture { fixture ->
        val requests = PresentationRequests()
        requests.presentTorrent("a", TorrentPresentation.FILES, "entry-1")
        requests.presentTorrent("a", TorrentPresentation.FILES, "entry-2")
        requests.clearTorrent("a", "entry-1")
        requests.attach(fixture.repository)
        assertEquals(4, fixture.client.calls)
        // The replayed request keeps its owner.
        requests.clearTorrent("a", "entry-1")
        assertFalse(fixture.client.subscriptions.last().closed)
        requests.clearTorrent("a", "entry-2")
        assertTrue(fixture.client.subscriptions.last().closed)

        val dismissed = PresentationRequests()
        dismissed.presentCatalogPage("a", TorrentPresentation.FILES, 0U, "entry-3")
        dismissed.clearTorrent("a", "entry-3")
        dismissed.attach(fixture.repository)
        assertEquals(4, fixture.client.calls)
    }

    @Test
    fun requestsDuringADataResetReachTheReplacementRepository() = withFixture { fixture ->
        val requests = PresentationRequests()
        assertFalse(requests.attach(fixture.repository))
        requests.presentGlobal(GlobalPresentation.SPEED, SpeedRange.MINUTES2)
        requests.detach()
        fixture.closeRepository()
        requests.presentGlobal(GlobalPresentation.DHT, SpeedRange.MINUTES2)
        assertEquals(4, fixture.client.calls)

        withFixture { replacement ->
            // Reported as a replacement, so screens request their leases again.
            assertTrue(requests.attach(replacement.repository))
            assertEquals(ViewSelector.SessionDht, replacement.client.specs.last().selector)
            requests.presentTorrent("fresh", TorrentPresentation.FILES)
            assertEquals(ViewSelector.Torrent("fresh"), replacement.client.specs.last().selector)
            assertTrue(replacement.errors.isEmpty())
        }
        assertEquals(4, fixture.client.calls)
        assertTrue(fixture.errors.isEmpty())
    }

    @Test
    fun generatedDestroyedClientGuardMatchesProductionException() = withFixture { fixture ->
        val client = AndroidApplicationClient(NoHandle)
        client.close()
        val error = assertThrows(IllegalStateException::class.java) {
            runBlocking { client.subscribe(fixture.client.specs.first()) }
        }
        assertEquals("AndroidApplicationClient object has already been destroyed", error.message)
    }

    @Test
    fun requestsAfterCloseCannotReachDestroyedGeneratedClient() = withFixture { fixture ->
        fixture.closeRepository()
        fixture.client.close()
        fixture.repository.presentTorrent("torrent", TorrentPresentation.PEERS)
        assertEquals(3, fixture.client.calls)
        assertTrue(fixture.uncaught.isEmpty())
        assertTrue(fixture.errors.isEmpty())
    }

    @Test
    fun everyPresentationRouteIsTerminalAfterClose() = withFixture { fixture ->
        fixture.closeRepository()
        fixture.repository.selectTorrent("torrent")
        fixture.repository.presentTorrent("torrent", TorrentPresentation.PEERS)
        fixture.repository.clearTorrent("torrent")
        fixture.repository.presentCatalogPage("torrent", TorrentPresentation.FILES, 0U)
        fixture.repository.presentPendingFileSelection("torrent", 0U)
        fixture.repository.clearPendingFileSelection()
        fixture.repository.presentGlobal(GlobalPresentation.SPEED)
        fixture.repository.presentLibrary(libraryRequest("show"))
        fixture.repository.configureDiagnostics(
            DiagnosticProfile.NORMAL, DiagnosticSeverity.INFO, emptyList(), true,
        )
        assertEquals(3, fixture.client.calls)
        assertTrue(fixture.client.subscriptions.all { it.closed })
        assertTrue(fixture.uncaught.isEmpty())
    }

    @Test
    fun queuedRequestIsInvalidatedByClose() {
        val dispatcher = QueuedDispatcher()
        withFixture(dispatcher) { fixture ->
            fixture.repository.presentTorrent("torrent", TorrentPresentation.PEERS)
            fixture.closeRepository()
            fixture.client.close()
            dispatcher.runAll()
            assertEquals(3, fixture.client.calls)
            assertTrue(fixture.uncaught.isEmpty())
        }
    }

    @Test
    fun requestQueuedAfterCloseCannotReopenTheRepository() {
        val dispatcher = QueuedDispatcher()
        withFixture(dispatcher) { fixture ->
            fixture.closeRepository()
            fixture.client.close()
            fixture.repository.presentTorrent("torrent", TorrentPresentation.PEERS)
            dispatcher.runAll()
            assertEquals(3, fixture.client.calls)
            assertTrue(fixture.uncaught.isEmpty())
        }
    }

    @Test
    fun serviceStopFencesRequestsBeforeRepositoryClose() = withFixture { fixture ->
        fixture.stopped.set(true)
        fixture.repository.presentTorrent("torrent", TorrentPresentation.PEERS)
        fixture.repository.presentGlobal(GlobalPresentation.SPEED)
        assertEquals(3, fixture.client.calls)
        assertTrue(fixture.uncaught.isEmpty())
    }

    @Test
    fun activeAcquisitionFailureIsReportedAndRetryRemainsUsable() = withFixture { fixture ->
        val failure = AndroidClientException.Failure("subscription rejected")
        fixture.client.acquire = { throw failure }
        fixture.repository.presentTorrent("torrent", TorrentPresentation.FILES)
        assertEquals(1, fixture.errors.size)
        assertSame(failure, fixture.errors.single())
        assertTrue(fixture.uncaught.isEmpty())
        fixture.client.acquire = { FakeSubscription() }
        fixture.repository.presentTorrent("torrent", TorrentPresentation.FILES)
        assertFalse(fixture.client.subscriptions.last().closed)
    }

    @Test
    fun partialGroupFailureReleasesAlreadyAcquiredSubscription() = withFixture { fixture ->
        val failure = AndroidClientException.Failure("second subscription rejected")
        fixture.client.acquire = {
            if (fixture.client.calls == 5) throw failure
            FakeSubscription()
        }
        fixture.repository.presentTorrent("torrent", TorrentPresentation.PIECES)
        assertTrue(fixture.client.subscriptions.last().closed)
        assertSame(failure, fixture.errors.single())
        assertTrue(fixture.uncaught.isEmpty())
    }

    @Test
    fun partialGroupCancellationReleasesItsOwnerWithoutReportingFailure() = withFixture { fixture ->
        fixture.client.acquire = {
            if (fixture.client.calls == 5) throw CancellationException("cancel second acquisition")
            FakeSubscription()
        }
        fixture.repository.presentTorrent("torrent", TorrentPresentation.PEERS)
        assertTrue(fixture.client.subscriptions.last().closed)
        assertTrue(fixture.errors.isEmpty())
        assertTrue(fixture.uncaught.isEmpty())
    }

    @Test
    fun unexpectedSetupFailureIsReportedWithoutEscapingTheChildCoroutine() = withFixture { fixture ->
        val failure = IllegalStateException("adapter failure")
        fixture.client.acquire = { throw failure }
        fixture.repository.presentTorrent("torrent", TorrentPresentation.FILES)
        assertSame(failure, fixture.errors.single())
        assertTrue(fixture.uncaught.isEmpty())
    }

    @Test
    fun ordinaryReselectionReleasesThePreviousGroup() = withFixture { fixture ->
        fixture.repository.presentTorrent("first", TorrentPresentation.PEERS)
        val previous = fixture.client.subscriptions.takeLast(2)
        fixture.repository.presentTorrent("second", TorrentPresentation.FILES)
        assertTrue(previous.all { it.closed })
        assertFalse(fixture.client.subscriptions.last().closed)
        assertEquals(6, fixture.client.calls)
        assertTrue(fixture.errors.isEmpty())
        assertTrue(fixture.uncaught.isEmpty())
    }

    @Test
    fun cancellationIsNotReportedAsAnApplicationFailure() = withFixture { fixture ->
        fixture.client.acquire = { throw CancellationException("cancel acquisition") }
        fixture.repository.presentTorrent("torrent", TorrentPresentation.FILES)
        assertTrue(fixture.errors.isEmpty())
        assertTrue(fixture.uncaught.isEmpty())
    }

    @Test
    fun libraryLeaseStampsItsPagesAndNeverShowsAnotherRequestsPage() = withFixture { fixture ->
        val first = libraryRequest("show")
        fixture.repository.presentLibrary(first)
        val spec = fixture.client.specs.last()
        assertEquals(ViewSelector.Library(first.query), spec.selector)
        assertEquals(ViewProjection.LIBRARY_MEDIA, spec.projection)
        assertEquals(CatalogPageRequest(0U, 100U), spec.catalogPage)
        val firstLease = fixture.client.subscriptions.last()
        firstLease.updates.trySend(libraryPage("stream-a", libraryMediaItem(0U)))
        assertEquals(first, fixture.state.value.libraryMedia?.request)
        assertEquals(1, fixture.state.value.libraryMedia?.items?.size)

        // The previous page never answers the new request.
        val second = libraryRequest("movie")
        fixture.repository.presentLibrary(second)
        assertTrue(firstLease.closed)
        assertNull(fixture.state.value.libraryMedia)
        fixture.client.subscriptions.last().updates.trySend(
            libraryPage("stream-b", libraryMediaItem(0U), libraryMediaItem(1U)),
        )
        assertEquals(second, fixture.state.value.libraryMedia?.request)
        assertEquals(2, fixture.state.value.libraryMedia?.items?.size)

        val calls = fixture.client.calls
        fixture.repository.presentLibrary(null)
        assertTrue(fixture.client.subscriptions.last().closed)
        // The page outlives its lease, still stamped with its own request.
        assertEquals(second, fixture.state.value.libraryMedia?.request)
        assertEquals(calls, fixture.client.calls)
        assertTrue(fixture.errors.isEmpty())
        assertTrue(fixture.uncaught.isEmpty())
    }

    @Test
    fun closeReleasesTheLibraryLease() = withFixture { fixture ->
        fixture.repository.presentLibrary(libraryRequest("show"))
        val lease = fixture.client.subscriptions.last()
        fixture.closeRepository()
        assertTrue(lease.closed)
        assertTrue(fixture.uncaught.isEmpty())
    }

    @Test
    fun returningToTheLibraryKeepsItsPageUntilTheLeaseRefreshes() = withFixture { fixture ->
        val request = libraryRequest("show")
        fixture.repository.presentLibrary(request)
        fixture.client.subscriptions.last().updates.trySend(
            libraryPage("stream-a", libraryMediaItem(0U)),
        )
        val seen = mutableListOf<LibraryMediaViewState?>()
        val watcher = fixture.scope.launch { fixture.state.collect { seen += it.libraryMedia } }

        fixture.repository.presentLibrary(null)
        fixture.repository.presentLibrary(libraryRequest("show"))
        assertFalse(fixture.client.subscriptions.last().closed)
        fixture.client.subscriptions.last().updates.trySend(
            libraryPage("stream-b", libraryMediaItem(0U), libraryMediaItem(1U)),
        )
        watcher.cancel()

        assertTrue(seen.all { it?.request == request })
        assertEquals(2, fixture.state.value.libraryMedia?.items?.size)
    }

    @Test
    fun recentLibraryPagesReturnByRequestWithinTheirBound() = withFixture { fixture ->
        val requests = List(6) { libraryRequest("query-$it") }
        requests.forEachIndexed { index, request ->
            fixture.repository.presentLibrary(request)
            assertNull(fixture.state.value.libraryMedia)
            fixture.client.subscriptions.last().updates.trySend(
                libraryPage("stream-$index", libraryMediaItem(index.toUInt())),
            )
        }
        fixture.repository.presentLibrary(requests[4])
        assertEquals(requests[4], fixture.state.value.libraryMedia?.request)
        assertEquals(
            libraryMediaItem(4U).itemId,
            fixture.state.value.libraryMedia?.items?.single()?.itemId,
        )
        // Evicted, so it waits for its snapshot instead of showing another page.
        fixture.repository.presentLibrary(requests[0])
        assertNull(fixture.state.value.libraryMedia)
    }

    @Test
    fun aFailedLibraryRefreshDropsItsCachedPage() = withFixture { fixture ->
        val request = libraryRequest("show")
        fun cachePage(stream: String) {
            fixture.client.acquire = { FakeSubscription() }
            fixture.repository.presentLibrary(request)
            fixture.client.subscriptions.last().updates.trySend(
                libraryPage(stream, libraryMediaItem(0U)),
            )
            fixture.repository.presentLibrary(null)
            assertEquals(request, fixture.state.value.libraryMedia?.request)
        }
        val failure = AndroidClientException.Failure("refresh failed")

        // The acquisition is rejected.
        cachePage("stream-a")
        fixture.client.acquire = { throw failure }
        fixture.repository.presentLibrary(request)
        assertNull(fixture.state.value.libraryMedia)

        // Delivery fails before the first snapshot.
        cachePage("stream-b")
        fixture.repository.presentLibrary(request)
        assertEquals(request, fixture.state.value.libraryMedia?.request)
        fixture.client.subscriptions.last().updates.close(failure)
        assertNull(fixture.state.value.libraryMedia)
        assertEquals(listOf<Throwable>(failure, failure), fixture.errors)

        // The stream ends without an error.
        cachePage("stream-c")
        fixture.client.acquire = { FakeSubscription(CompletableDeferred(Unit)) }
        fixture.repository.presentLibrary(request)
        assertNull(fixture.state.value.libraryMedia)

        // It left the cache too: another query and back shows no old rows.
        fixture.client.acquire = { FakeSubscription() }
        fixture.repository.presentLibrary(libraryRequest("other"))
        fixture.repository.presentLibrary(request)
        assertNull(fixture.state.value.libraryMedia)
        assertEquals(2, fixture.errors.size)
    }

    @Test
    fun aSupersededLibraryFailureKeepsTheCachedPage() = withFixture { fixture ->
        val request = libraryRequest("show")
        fixture.repository.presentLibrary(request)
        fixture.client.subscriptions.last().updates.trySend(
            libraryPage("stream-a", libraryMediaItem(0U)),
        )
        val release = CompletableDeferred<Unit>()
        fixture.client.acquire = {
            release.await()
            throw AndroidClientException.Failure("no longer wanted")
        }
        fixture.repository.presentLibrary(request)
        fixture.repository.presentLibrary(null)
        release.complete(Unit)
        assertEquals(request, fixture.state.value.libraryMedia?.request)
        assertTrue(fixture.errors.isEmpty())
    }

    @Test
    fun clearingALeftTorrentKeepsTheNewerOnePresented() = withFixture { fixture ->
        fixture.repository.presentTorrent("a", TorrentPresentation.FILES)
        val left = fixture.client.subscriptions.last()
        fixture.repository.presentTorrent("b", TorrentPresentation.FILES)
        fixture.repository.clearTorrent("a")
        val current = fixture.client.subscriptions.last()
        assertTrue(left.closed)
        assertFalse(current.closed)
        assertEquals("b", fixture.state.value.selectedTorrent)

        // A selection change alone does not move detail ownership.
        fixture.repository.selectTorrent("c")
        fixture.repository.clearTorrent("b")
        assertTrue(current.closed)
        assertEquals("c", fixture.state.value.selectedTorrent)
    }

    @Test
    fun aLeavingScreenCannotClearANewerScreenOfTheSameTorrent() = withFixture { fixture ->
        fixture.repository.presentTorrent("a", TorrentPresentation.FILES, "entry-1")
        fixture.repository.presentTorrent("a", TorrentPresentation.FILES, "entry-2")
        fixture.repository.clearTorrent("a", "entry-1")
        assertFalse(fixture.client.subscriptions.last().closed)

        // Paging keeps the lease with the screen that asked.
        fixture.repository.presentCatalogPage("a", TorrentPresentation.FILES, 1_024U, "entry-2")
        fixture.repository.clearTorrent("a", "entry-1")
        fixture.repository.clearTorrent("b", "entry-2")
        assertFalse(fixture.client.subscriptions.last().closed)
        fixture.repository.clearTorrent("a", "entry-2")
        assertTrue(fixture.client.subscriptions.last().closed)

        // A caller without a token still clears by torrent.
        fixture.repository.presentTorrent("a", TorrentPresentation.FILES, "entry-3")
        fixture.repository.clearTorrent("a")
        assertTrue(fixture.client.subscriptions.last().closed)
        assertTrue(fixture.errors.isEmpty())
    }

    @Test
    fun aRequestSupersededDuringTeardownNeverSubscribes() = withFixture { fixture ->
        val teardown = CompletableDeferred<Unit>()
        fixture.client.acquire = { FakeSubscription(teardown) }
        fixture.repository.presentGlobal(GlobalPresentation.DHT)
        fixture.client.acquire = { FakeSubscription() }
        fixture.repository.presentGlobal(GlobalPresentation.SPEED)
        fixture.repository.presentGlobal(GlobalPresentation.NONE)
        teardown.complete(Unit)
        assertEquals(4, fixture.client.calls)
        assertTrue(fixture.client.subscriptions.last().closed)
        assertTrue(fixture.errors.isEmpty())
    }

    @Test
    fun closureDuringStartupSubscribesToNothingFurther() = withFixture { fixture ->
        val release = CompletableDeferred<Unit>()
        val client = FakeClient()
        client.acquire = {
            release.await()
            FakeSubscription()
        }
        val repository =
            AndroidPresentationRepository(
                fixture.scope, MutableStateFlow(ProductState()), AtomicBoolean(),
                onUpdate = { _, _, _ -> }, onError = { fixture.errors += it },
                diagnosticsAlwaysActive = true,
            )
        runBlocking {
            val starting = async(start = CoroutineStart.UNDISPATCHED) { repository.start(client) }
            val closing = async(start = CoroutineStart.UNDISPATCHED) { repository.close() }
            release.complete(Unit)
            starting.await()
            closing.await()
        }
        assertEquals(1, client.calls)
        assertTrue(client.subscriptions.single().closed)
        assertTrue(fixture.errors.isEmpty())
        client.close()
    }

    @Test
    fun anObsoleteClearCannotCancelAnAcquisitionInFlight() = withFixture { fixture ->
        val release = CompletableDeferred<Unit>()
        fixture.client.acquire = {
            release.await()
            FakeSubscription()
        }
        fixture.repository.presentTorrent("a", TorrentPresentation.FILES)
        fixture.repository.presentTorrent("b", TorrentPresentation.FILES)
        fixture.repository.clearTorrent("a")
        release.complete(Unit)
        val (superseded, current) = fixture.client.subscriptions.takeLast(2)
        assertTrue(superseded.closed)
        assertFalse(current.closed)
        assertEquals(ViewSelector.Torrent("b"), fixture.client.specs.last().selector)
        assertTrue(fixture.errors.isEmpty())
    }

    @Test
    fun rapidSwitchesDiscardTheSupersededAcquisitionAndSkipTheRest() = withFixture { fixture ->
        val release = CompletableDeferred<Unit>()
        fixture.client.acquire = {
            release.await()
            FakeSubscription()
        }
        repeat(50) { index ->
            fixture.repository.presentTorrent("torrent-$index", TorrentPresentation.FILES)
            fixture.repository.presentGlobal(
                if (index % 2 == 0) GlobalPresentation.SPEED else GlobalPresentation.DHT,
            )
            fixture.repository.presentLibrary(libraryRequest("query-$index"))
            fixture.repository.presentPendingFileSelection("pending-$index", 0U)
        }
        // One acquisition in flight for each of the four slots.
        assertEquals(7, fixture.client.calls)
        release.complete(Unit)

        assertEquals(11, fixture.client.calls)
        val live = fixture.client.subscriptions.drop(3).filterNot { it.closed }
        assertEquals(4, live.size)
        assertEquals(
            setOf(
                ViewSelector.Torrent("torrent-49"),
                ViewSelector.SessionDht,
                ViewSelector.Library(libraryRequest("query-49").query),
                ViewSelector.Torrent("pending-49"),
            ),
            fixture.client.specs.takeLast(4).map { it.selector }.toSet(),
        )
        assertTrue(fixture.errors.isEmpty())
    }

    @Test
    fun aSupersededAcquisitionFailureIsNotReported() = withFixture { fixture ->
        val release = CompletableDeferred<Unit>()
        fixture.client.acquire = {
            release.await()
            throw AndroidClientException.Failure("no longer wanted")
        }
        fixture.repository.presentTorrent("a", TorrentPresentation.FILES)
        fixture.repository.clearTorrent("a")
        release.complete(Unit)
        assertTrue(fixture.errors.isEmpty())
        assertTrue(fixture.uncaught.isEmpty())
    }

    @Test
    fun aSlowAcquisitionOrTeardownDelaysOnlyItsOwnSlot() = withFixture { fixture ->
        val acquisition = CompletableDeferred<Unit>()
        val teardown = CompletableDeferred<Unit>()
        fixture.client.acquire = {
            when (fixture.client.specs.last().projection) {
                ViewProjection.FILES -> {
                    acquisition.await()
                    FakeSubscription()
                }
                ViewProjection.DHT -> FakeSubscription(teardown)
                else -> FakeSubscription()
            }
        }
        fixture.repository.presentTorrent("slow", TorrentPresentation.FILES)
        fixture.repository.presentGlobal(GlobalPresentation.DHT)
        fixture.repository.presentGlobal(GlobalPresentation.SPEED)
        val calls = fixture.client.calls
        assertEquals(5, calls)

        fixture.repository.presentLibrary(libraryRequest("show"))
        assertEquals(ViewProjection.LIBRARY_MEDIA, fixture.client.specs.last().projection)
        fixture.client.subscriptions.last().updates.trySend(
            libraryPage("stream-a", libraryMediaItem(0U)),
        )
        assertEquals(1, fixture.state.value.libraryMedia?.items?.size)

        teardown.complete(Unit)
        assertEquals(ViewProjection.SPEED_HISTORY, fixture.client.specs.last().projection)
        acquisition.complete(Unit)
        assertFalse(fixture.client.subscriptions.last().closed)
        assertTrue(fixture.errors.isEmpty())
    }

    @Test
    fun closeIsTerminalForEverySlotWhileOneAcquisitionIsSlow() = withFixture { fixture ->
        val release = CompletableDeferred<Unit>()
        fixture.repository.presentGlobal(GlobalPresentation.SPEED)
        fixture.repository.presentLibrary(libraryRequest("show"))
        fixture.client.acquire = {
            release.await()
            FakeSubscription()
        }
        fixture.repository.presentTorrent("slow", TorrentPresentation.PEERS)
        runBlocking {
            val closing = async(start = CoroutineStart.UNDISPATCHED) { fixture.repository.close() }
            yield()
            assertFalse(closing.isCompleted)
            assertEquals(5, fixture.client.subscriptions.count { it.closed })
            fixture.repository.presentGlobal(GlobalPresentation.DHT)
            fixture.repository.setDiagnosticsActive(true)
            fixture.repository.selectTorrent("late")
            release.complete(Unit)
            closing.await()
        }
        // The group stopped after its first member instead of acquiring both.
        assertEquals(6, fixture.client.calls)
        assertTrue(fixture.client.subscriptions.all { it.closed })
        assertEquals("slow", fixture.state.value.selectedTorrent)
        assertTrue(fixture.state.value.streams.isEmpty())
        assertTrue(fixture.uncaught.isEmpty())
    }

    @Test
    fun pendingSelectionAndDetailKeepSeparatePagesOfOneTorrent() = withFixture { fixture ->
        fixture.repository.presentTorrent("t", TorrentPresentation.FILES)
        val detail = fixture.client.subscriptions.last()
        detail.updates.trySend(filePage("detail", "t", 0U, "d0"))
        fixture.repository.presentPendingFileSelection("t", 1_024U)
        val pending = fixture.client.subscriptions.last()
        pending.updates.trySend(filePage("pending", "t", 1_024U, "p0"))

        assertEquals(setOf("d0"), fixture.detailFiles("t"))
        assertEquals(setOf("p0"), fixture.pendingFiles("t"))
        // Each stream still patches its own page.
        detail.updates.trySend(filePatch("detail", "t", "d0"))
        pending.updates.trySend(filePatch("pending", "t", "p0"))
        assertFalse(detail.resynced)
        assertFalse(pending.resynced)
        assertEquals(
            "512",
            fixture.state.value.pendingSelectionFiles.getValue("t").files.getValue("p0").doneBytes,
        )

        fixture.repository.clearPendingFileSelection()
        assertEquals(setOf("d0"), fixture.detailFiles("t"))
        assertNull(fixture.pendingFiles("t"))
        assertFalse(detail.closed)
        assertTrue(fixture.errors.isEmpty())
    }

    @Test
    fun pendingSelectionIsMirroredWhereNoDetailLeasesFiles() = withFixture { fixture ->
        fixture.repository.presentPendingFileSelection("pending", 0U)
        fixture.client.subscriptions.last().updates.trySend(
            filePage("pending", "pending", 0U, "p0"),
        )
        assertEquals(setOf("p0"), fixture.detailFiles("pending"))

        // Opening another torrent prunes detail pages, not the open selection.
        fixture.repository.presentTorrent("other", TorrentPresentation.FILES)
        assertEquals(setOf("p0"), fixture.detailFiles("pending"))
        fixture.client.subscriptions.last().updates.trySend(filePage("detail", "other", 0U, "d0"))
        fixture.repository.clearPendingFileSelection()
        assertNull(fixture.detailFiles("pending"))
        assertEquals(setOf("d0"), fixture.detailFiles("other"))

        // Leaving a detail of the pending torrent hands the page back.
        fixture.repository.presentTorrent("pending", TorrentPresentation.FILES)
        fixture.client.subscriptions.last().updates.trySend(filePage("detail-2", "pending", 0U, "d1"))
        fixture.repository.presentPendingFileSelection("pending", 0U)
        fixture.client.subscriptions.last().updates.trySend(
            filePage("pending-2", "pending", 0U, "p1"),
        )
        assertEquals(setOf("d1"), fixture.detailFiles("pending"))
        fixture.repository.clearTorrent("pending")
        assertEquals(setOf("p1"), fixture.detailFiles("pending"))
        assertTrue(fixture.errors.isEmpty())
    }

    @Test
    fun diagnosticsAreLeasedOnlyWhileActiveOutsideDebugEvidence() =
        withFixture(diagnosticsAlwaysActive = false) { fixture ->
            assertEquals(2, fixture.client.calls)
            fixture.repository.configureDiagnostics(
                DiagnosticProfile.DETAILED, DiagnosticSeverity.WARNING, emptyList(), true,
            )
            fixture.repository.selectTorrent("a")
            assertEquals(2, fixture.client.calls)

            fixture.repository.setDiagnosticsActive(true)
            val spec = fixture.client.specs.last()
            assertEquals(ViewProjection.DIAGNOSTICS, spec.projection)
            assertEquals(ViewSelector.Torrent("a"), spec.selector)
            assertEquals(DiagnosticProfile.DETAILED, spec.diagnostics?.profile)
            val first = fixture.client.subscriptions.last()

            // An unchanged request keeps its lease; a changed one replaces it.
            fixture.repository.setDiagnosticsActive(true)
            assertEquals(3, fixture.client.calls)
            fixture.repository.selectTorrent("b")
            assertTrue(first.closed)
            assertEquals(ViewSelector.Torrent("b"), fixture.client.specs.last().selector)

            fixture.repository.setDiagnosticsActive(false)
            assertTrue(fixture.client.subscriptions.last().closed)
            assertEquals(4, fixture.client.calls)
        }

    @Test
    fun debugEvidenceKeepsDiagnosticsLeasedWhenLogsCloses() = withFixture { fixture ->
        val lease = fixture.client.subscriptions.last()
        assertEquals(ViewProjection.DIAGNOSTICS, fixture.client.specs.last().projection)
        fixture.repository.setDiagnosticsActive(true)
        fixture.repository.setDiagnosticsActive(false)
        assertFalse(lease.closed)
        assertEquals(3, fixture.client.calls)
    }

    @Test
    fun closedLeasesLeaveNoStreamPositions() = withFixture { fixture ->
        repeat(20) { index ->
            fixture.repository.presentTorrent("t", TorrentPresentation.FILES)
            fixture.client.subscriptions.last().updates.trySend(
                filePage("stream-$index", "t", 0U, "d0"),
            )
        }
        assertEquals(setOf("stream-19"), fixture.state.value.streams.keys)
        fixture.repository.clearTorrent("t")
        assertTrue(fixture.state.value.streams.isEmpty())
    }

    @Test
    fun parallelCallersConvergeOnOneLeasePerSlotAndCloseReleasesAll() =
        withFixture(Dispatchers.Default) { fixture ->
            fixture.client.acquire = {
                delay(1)
                FakeSubscription()
            }
            val callers =
                List(4) { caller ->
                    thread {
                        repeat(250) { index ->
                            val torrent = "torrent-$caller-$index"
                            fixture.repository.presentTorrent(torrent, TorrentPresentation.PEERS)
                            fixture.repository.clearTorrent("torrent-$caller-${index - 1}")
                            fixture.repository.presentPendingFileSelection(torrent, 0U)
                            fixture.repository.presentGlobal(GlobalPresentation.SPEED)
                            fixture.repository.presentLibrary(libraryRequest(torrent))
                        }
                    }
                }
            callers.forEach(Thread::join)
            // Any later request outranks every earlier one in its slot.
            fixture.repository.presentTorrent("final", TorrentPresentation.PEERS)
            fixture.repository.presentPendingFileSelection("final", 0U)
            fixture.repository.presentGlobal(GlobalPresentation.DHT)
            fixture.repository.presentLibrary(libraryRequest("final"))
            val settled =
                setOf(
                    ViewProjection.SUMMARY,
                    ViewProjection.CURRENT_RATES,
                    ViewProjection.DIAGNOSTICS,
                    ViewProjection.PEERS,
                    ViewProjection.SWARM,
                    ViewProjection.FILES,
                    ViewProjection.DHT,
                    ViewProjection.LIBRARY_MEDIA,
                )
            runBlocking {
                withTimeout(30_000) {
                    while (fixture.client.liveProjections().sorted() != settled.sorted()) delay(5)
                }
            }
            assertEquals("final", fixture.state.value.selectedTorrent)
            fixture.closeRepository()
            assertTrue(fixture.client.liveProjections().isEmpty())
            assertTrue(fixture.errors.isEmpty())
            assertTrue(fixture.uncaught.isEmpty())
        }

    @Test
    fun largeViewsUseTheContractQueueCeiling() = withFixture { fixture ->
        TorrentPresentation.entries.forEach { fixture.repository.presentTorrent("t", it) }
        fixture.repository.presentGlobal(GlobalPresentation.SPEED)
        fixture.repository.presentGlobal(GlobalPresentation.DHT)
        fixture.repository.presentLibrary(libraryRequest("show"))
        val ceiling = 4U * 1024U * 1024U
        val large =
            setOf(
                ViewProjection.SUMMARY,
                ViewProjection.FILES,
                ViewProjection.TRACKERS,
                ViewProjection.PEERS,
                ViewProjection.SWARM,
                ViewProjection.PIECE_ACTIVITY,
                ViewProjection.LIBRARY_MEDIA,
                ViewProjection.DIAGNOSTICS,
            )
        assertTrue(fixture.client.specs.map { it.projection }.containsAll(large))
        fixture.client.specs.forEach { spec ->
            val expected = if (spec.projection in large) ceiling else 512U * 1024U
            assertEquals(spec.projection.name, expected, spec.delivery.maxQueueBytes)
        }
    }

    @Test
    fun closeWaitsForAcquisitionThenReleasesItsOwner() = withFixture { fixture ->
        val started = CompletableDeferred<Unit>()
        val release = CompletableDeferred<Unit>()
        fixture.client.acquire = {
            started.complete(Unit)
            release.await()
            FakeSubscription()
        }
        fixture.repository.presentTorrent("torrent", TorrentPresentation.FILES)
        assertTrue(started.isCompleted)
        runBlocking {
            val closing = async(start = CoroutineStart.UNDISPATCHED) { fixture.repository.close() }
            assertFalse(closing.isCompleted)
            release.complete(Unit)
            closing.await()
        }
        assertTrue(fixture.client.subscriptions.all { it.closed })
        assertTrue(fixture.uncaught.isEmpty())
    }

    private fun libraryRequest(text: String) =
        LibraryMediaRequest(
            LibraryMediaQuery(
                text = text,
                kinds = emptyList(),
                roles = emptyList(),
                availability = LibraryAvailabilityFilter.ANY,
                archived = LibraryArchivedFilter.EXCLUDE,
                torrentId = null,
                groupId = null,
                grouping = LibraryGrouping.UNGROUPED,
                sort = LibraryMediaSort.TITLE,
                descending = false,
            ),
            0U,
            100U,
        )

    private fun libraryPage(
        stream: String,
        vararg items: LibraryMediaItemView,
    ) = ViewUpdate(
        2U.toUShort(),
        stream,
        "epoch-1",
        "1",
        "0",
        "1",
        ViewUpdatePayload.Snapshot(
            ViewSnapshot.LibraryMedia(
                CatalogPageView(0U, 100U, items.size.toUInt(), null),
                LibraryFacetsView(
                    items = items.size.toUInt(), video = items.size.toUInt(), audio = 0U,
                    episodes = items.size.toUInt(), movies = 0U, otherVideos = 0U, tracks = 0U,
                    offline = 0U, incomplete = items.size.toUInt(), series = 1U, albums = 0U,
                    torrents = 1U, metadataPending = 0U,
                ),
                items.toList(),
                emptyList(),
            ),
        ),
    )

    private fun filePage(
        stream: String,
        torrentId: String,
        offset: UInt,
        vararg ids: String,
    ) = ViewUpdate(
        2U.toUShort(),
        stream,
        "epoch-1",
        "1",
        "0",
        "1",
        ViewUpdatePayload.Snapshot(
            ViewSnapshot.Files(
                torrentId,
                FileCatalogState.AVAILABLE,
                null,
                CatalogPageView(offset, 1_024U, 2_048U, null),
                ids.mapIndexed { index, id -> file(id, offset + index.toUInt()) },
            ),
        ),
    )

    private fun filePatch(
        stream: String,
        torrentId: String,
        id: String,
    ) = ViewUpdate(
        2U.toUShort(),
        stream,
        "epoch-1",
        "2",
        "1",
        "2",
        ViewUpdatePayload.Patch(
            ViewPatch.Files(
                torrentId,
                emptyList(),
                listOf(FileRowUpdate(id, listOf(FileFieldUpdate.DoneBytes("512")))),
                emptyList(),
            ),
        ),
    )

    private fun file(
        id: String,
        index: UInt,
    ) = FileView(
        safety = null,
        fileId = id,
        fileIndex = index,
        path = listOf("$id.bin"),
        lengthBytes = "1024",
        torrentOffsetBytes = "0",
        firstPiece = 0U,
        lastPiece = 0U,
        selection = FileSelectionView.NORMAL,
        padding = false,
        doneBytes = "0",
        verifiedBytes = "0",
        mediaAvailability = MediaFileAvailability.UNVERIFIED,
    )

    private fun Fixture.detailFiles(torrentId: String) =
        state.value.files[torrentId]?.files?.keys

    private fun Fixture.pendingFiles(torrentId: String) =
        state.value.pendingSelectionFiles[torrentId]?.files?.keys

    private fun withFixture(
        dispatcher: CoroutineDispatcher = Dispatchers.Unconfined,
        diagnosticsAlwaysActive: Boolean = true,
        block: (Fixture) -> Unit,
    ) {
        val fixture = Fixture(dispatcher, diagnosticsAlwaysActive)
        try {
            block(fixture)
        } finally {
            fixture.closeRepository()
            fixture.scope.cancel()
            (dispatcher as? QueuedDispatcher)?.runAll()
            fixture.client.close()
        }
    }

    private class Fixture(
        private val dispatcher: CoroutineDispatcher,
        diagnosticsAlwaysActive: Boolean,
    ) {
        val stopped = AtomicBoolean()
        val uncaught = mutableListOf<Throwable>()
        val errors = mutableListOf<Throwable>()
        val scope = CoroutineScope(
            SupervisorJob() + dispatcher + CoroutineExceptionHandler { _, error -> uncaught += error },
        )
        val client = FakeClient()
        val state = MutableStateFlow(ProductState())
        val repository = AndroidPresentationRepository(
            scope, state, stopped,
            onUpdate = { _, _, _ -> }, onError = { errors += it },
            diagnosticsAlwaysActive = diagnosticsAlwaysActive,
        )

        init {
            runBlocking { repository.start(client) }
        }

        fun closeRepository() = runBlocking {
            val closing = async(start = CoroutineStart.UNDISPATCHED) { repository.close() }
            if (dispatcher is QueuedDispatcher) {
                repeat(100) {
                    dispatcher.runAll()
                    yield()
                    if (closing.isCompleted) return@runBlocking closing.await()
                }
                error("repository closure did not settle")
            }
            closing.await()
        }
    }

    private class FakeClient : AndroidApplicationClient(NoHandle) {
        var calls = 0
        var released = false
        val subscriptions = mutableListOf<FakeSubscription>()
        val specs = mutableListOf<SubscriptionSpec>()
        private val acquired = mutableListOf<Pair<ViewProjection, FakeSubscription>>()
        var acquire: suspend () -> FakeSubscription = { FakeSubscription() }

        override suspend fun subscribe(spec: SubscriptionSpec): AndroidViewSubscription {
            if (released) return super.subscribe(spec)
            synchronized(this) {
                calls++
                specs += spec
            }
            return acquire().also {
                synchronized(this) {
                    subscriptions += it
                    acquired += spec.projection to it
                }
            }
        }

        fun liveProjections(): List<ViewProjection> =
            synchronized(this) { acquired.filterNot { it.second.closed }.map { it.first } }

        override fun close() {
            super.close()
            released = true
        }
    }

    private class FakeSubscription(
        private val teardown: CompletableDeferred<Unit>? = null,
    ) : AndroidViewSubscription(NoHandle) {
        @Volatile var closed = false
        var resynced = false
        val updates = Channel<ViewUpdate>(Channel.UNLIMITED)

        override suspend fun nextUpdate(): ViewUpdate? =
            if (teardown == null) {
                updates.receive()
            } else {
                // Ignores cancellation, like a collector busy in a callback.
                withContext(NonCancellable) { teardown.await() }
                null
            }

        override fun resync() {
            resynced = true
        }

        override fun close() {
            closed = true
            super.close()
        }
    }

    private class QueuedDispatcher : CoroutineDispatcher() {
        private val queue = ArrayDeque<Runnable>()

        override fun dispatch(context: CoroutineContext, block: Runnable) {
            queue.addLast(block)
        }

        fun runAll() {
            while (queue.isNotEmpty()) queue.removeFirst().run()
        }
    }
}

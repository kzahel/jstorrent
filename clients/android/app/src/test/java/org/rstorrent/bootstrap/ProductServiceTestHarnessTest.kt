package org.rstorrent.bootstrap

import java.util.ArrayDeque
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.coroutines.CoroutineContext
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.rstorrent.bootstrap.uniffi.AndroidViewSubscription
import org.rstorrent.bootstrap.uniffi.NoHandle
import org.rstorrent.session.uniffi.CatalogPageView
import org.rstorrent.session.uniffi.SubscriptionSpec
import org.rstorrent.session.uniffi.TrackerCatalogState
import org.rstorrent.session.uniffi.TrackerSecurityView
import org.rstorrent.session.uniffi.TrackerSourceView
import org.rstorrent.session.uniffi.TrackerStatusView
import org.rstorrent.session.uniffi.TrackerTransportView
import org.rstorrent.session.uniffi.TrackerView
import org.rstorrent.session.uniffi.ViewSelector
import org.rstorrent.session.uniffi.ViewSnapshot
import org.rstorrent.session.uniffi.ViewUpdate
import org.rstorrent.session.uniffi.ViewUpdatePayload

class ProductServiceTestHarnessTest {
    @Test
    fun subscribeWaitsForClientReadyOnColdBindBeforeOpeningStream() = runBlocking {
        val dispatcher = QueuedDispatcher()
        val scope = CoroutineScope(SupervisorJob() + dispatcher)
        val clientReady = CompletableDeferred<Unit>()
        val clientOpen = AtomicBoolean(false)
        val stopped = AtomicBoolean(false)
        val subscribedSpecs = mutableListOf<SubscriptionSpec>()
        val subscription = FakeTrackerSubscription()
        val logged = mutableListOf<Pair<String, String>>()
        val errors = mutableListOf<Throwable>()
        val session =
            TrackerEvidenceSession(
                scope = scope,
                clientReady = clientReady,
                clientOpen = clientOpen::get,
                stopped = stopped::get,
                subscribe = { spec ->
                    check(clientOpen.get()) { "subscribe called before client opened" }
                    subscribedSpecs += spec
                    subscription
                },
                reportError = { errors += it },
                logTracker = { torrentId, tracker -> logged += torrentId to tracker.trackerId },
            )
        try {
            session.subscribe("t1-cold")
            dispatcher.runAll()
            assertTrue(subscribedSpecs.isEmpty())
            assertTrue(errors.isEmpty())

            clientOpen.set(true)
            clientReady.complete(Unit)
            dispatcher.runAll()

            assertEquals(listOf(ViewSelector.Torrent("t1-cold")), subscribedSpecs.map { it.selector })
            subscription.updates.trySend(trackerSnapshotUpdate("t1-cold", "trk-1"))
            dispatcher.runAll()
            assertEquals(listOf("t1-cold" to "trk-1"), logged)

            val closing = async(start = CoroutineStart.UNDISPATCHED) { session.close() }
            dispatcher.runAll()
            closing.await()
            assertTrue(subscription.closed)
            assertTrue(errors.isEmpty())
        } finally {
            scope.cancel()
        }
    }

    @Test
    fun closeBeforeClientReadyCancelsWithoutTouchingClientOrReportingError() = runBlocking {
        val dispatcher = QueuedDispatcher()
        val scope = CoroutineScope(SupervisorJob() + dispatcher)
        val clientReady = CompletableDeferred<Unit>()
        var subscribeCalls = 0
        val errors = mutableListOf<Throwable>()
        val session =
            TrackerEvidenceSession(
                scope = scope,
                clientReady = clientReady,
                clientOpen = { false },
                stopped = { false },
                subscribe = {
                    subscribeCalls++
                    FakeTrackerSubscription()
                },
                reportError = { errors += it },
                logTracker = { _, _ -> },
            )
        try {
            session.subscribe("t1-cold")
            dispatcher.runAll()

            val closing = async(start = CoroutineStart.UNDISPATCHED) { session.close() }
            dispatcher.runAll()
            closing.await()

            clientReady.complete(Unit)
            dispatcher.runAll()
            assertEquals(0, subscribeCalls)
            assertTrue(errors.isEmpty())
        } finally {
            scope.cancel()
        }
    }

    @Test
    fun closeWhileSubscribeInFlightClosesLateSubscriptionAndJoins() = runBlocking {
        val dispatcher = QueuedDispatcher()
        val scope = CoroutineScope(SupervisorJob() + dispatcher)
        val clientReady = CompletableDeferred(Unit)
        val gate = CompletableDeferred<FakeTrackerSubscription>()
        val lateSubscription = FakeTrackerSubscription()
        val errors = mutableListOf<Throwable>()
        val session =
            TrackerEvidenceSession(
                scope = scope,
                clientReady = clientReady,
                clientOpen = { true },
                stopped = { false },
                subscribe = { withContext(NonCancellable) { gate.await() } },
                reportError = { errors += it },
                logTracker = { _, _ -> },
            )
        try {
            session.subscribe("t1-inflight")
            dispatcher.runAll()

            val closing = async(start = CoroutineStart.UNDISPATCHED) { session.close() }
            dispatcher.runAll()
            assertFalse(closing.isCompleted)

            gate.complete(lateSubscription)
            dispatcher.runAll()
            closing.await()

            assertTrue(lateSubscription.closed)
            assertTrue(errors.isEmpty())
        } finally {
            scope.cancel()
        }
    }

    @Test
    fun supersededInFlightSubscribeIsClosedAndJoinedOnClose() = runBlocking {
        val dispatcher = QueuedDispatcher()
        val scope = CoroutineScope(SupervisorJob() + dispatcher)
        val clientReady = CompletableDeferred(Unit)
        val firstGate = CompletableDeferred<FakeTrackerSubscription>()
        val firstSubscription = FakeTrackerSubscription()
        val secondSubscription = FakeTrackerSubscription()
        var calls = 0
        val session =
            TrackerEvidenceSession(
                scope = scope,
                clientReady = clientReady,
                clientOpen = { true },
                stopped = { false },
                subscribe = {
                    if (calls++ == 0) withContext(NonCancellable) { firstGate.await() }
                    else secondSubscription
                },
                reportError = { throw AssertionError("unexpected error", it) },
                logTracker = { _, _ -> },
            )
        try {
            session.subscribe("t1-first")
            dispatcher.runAll()
            session.subscribe("t1-second")
            dispatcher.runAll()

            val closing = async(start = CoroutineStart.UNDISPATCHED) { session.close() }
            dispatcher.runAll()
            assertFalse(closing.isCompleted)

            firstGate.complete(firstSubscription)
            dispatcher.runAll()
            closing.await()

            assertTrue(firstSubscription.closed)
            assertTrue(secondSubscription.closed)
        } finally {
            scope.cancel()
        }
    }

    @Test
    fun subscribeSkipsClosedClientOrStoppedService() = runBlocking {
        val dispatcher = QueuedDispatcher()
        val scope = CoroutineScope(SupervisorJob() + dispatcher)
        val clientReady = CompletableDeferred(Unit)
        val clientOpen = AtomicBoolean(false)
        val stopped = AtomicBoolean(false)
        var calls = 0
        val session =
            TrackerEvidenceSession(
                scope = scope,
                clientReady = clientReady,
                clientOpen = clientOpen::get,
                stopped = stopped::get,
                subscribe = {
                    calls++
                    FakeTrackerSubscription()
                },
                reportError = { throw AssertionError("unexpected error", it) },
                logTracker = { _, _ -> },
            )
        try {
            session.subscribe("t1-closed-client")
            dispatcher.runAll()
            assertEquals(0, calls)

            clientOpen.set(true)
            stopped.set(true)
            session.subscribe("t1-stopped")
            dispatcher.runAll()
            assertEquals(0, calls)
        } finally {
            scope.cancel()
        }
    }

    private fun trackerSnapshotUpdate(
        torrentId: String,
        trackerId: String,
    ): ViewUpdate =
        ViewUpdate(
            contractVersion = 1U.toUShort(),
            streamId = "stream-1",
            epoch = "1",
            sequence = "1",
            baseRevision = "0",
            revision = "1",
            payload =
                ViewUpdatePayload.Snapshot(
                    ViewSnapshot.Trackers(
                        torrentId = torrentId,
                        state = TrackerCatalogState.AVAILABLE,
                        page = CatalogPageView(0U, 10U, 1U, null),
                        trackers =
                            listOf(
                                TrackerView(
                                    trackerId = trackerId,
                                    url = "https://tracker.example/announce",
                                    transport = TrackerTransportView.HTTPS,
                                    security = TrackerSecurityView.ENCRYPTED_SYSTEM_TRUST,
                                    source = TrackerSourceView.METAINFO,
                                    tier = 0U,
                                    status = TrackerStatusView.ANNOUNCING,
                                    announceEvent = null,
                                    totalAttempts = 1U,
                                    consecutiveFailures = 0U,
                                    lastConnectionFamily = null,
                                    lastPeerCount = null,
                                    seeders = null,
                                    leechers = null,
                                    intervalSeconds = null,
                                    nextAction = null,
                                    nextActionAtMillis = null,
                                    lastSuccessAtMillis = null,
                                    lastFailureAtMillis = null,
                                    lastError = null,
                                ),
                            ),
                    ),
                ),
        )

    private class FakeTrackerSubscription : AndroidViewSubscription(NoHandle) {
        @Volatile var closed = false
        val updates = Channel<ViewUpdate>(Channel.UNLIMITED)

        override suspend fun nextUpdate(): ViewUpdate? = updates.receive()

        override fun close() {
            closed = true
            updates.close()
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

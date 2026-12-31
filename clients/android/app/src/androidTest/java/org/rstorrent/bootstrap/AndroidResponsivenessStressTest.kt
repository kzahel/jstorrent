package org.rstorrent.bootstrap

import android.app.Activity
import android.content.ContextWrapper
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import android.view.FrameMetrics
import android.view.KeyEvent
import android.view.Window
import androidx.annotation.PluralsRes
import androidx.annotation.StringRes
import androidx.compose.runtime.SideEffect
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.SemanticsNodeInteraction
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.click
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasContentDescription
import androidx.compose.ui.test.hasScrollToIndexAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isDisplayed
import androidx.compose.ui.test.isSelectable
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onAllNodesWithTag
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performScrollToKey
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.swipeUp
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.util.Locale
import kotlin.math.ceil
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.rstorrent.bootstrap.ui.ProductApp
import org.rstorrent.bootstrap.ui.ProductThemeMode
import org.rstorrent.bootstrap.ui.TorrentDetailTab
import org.rstorrent.bootstrap.ui.TorrentFilter
import org.rstorrent.bootstrap.ui.TorrentSort
import org.rstorrent.session.uniffi.PeerView
import org.rstorrent.session.uniffi.TrackerView

@RunWith(AndroidJUnit4::class)
class AndroidResponsivenessStressTest {
    @get:Rule val compose = createComposeRule()

    private lateinit var window: Window

    @Test
    fun instantNavigationAndImmediateInputUnderExtremeLoad() = withProduct {
        val timings = Timings()
        withManualFrames {
            val torrents = torrentRow(initial)
            val library = libraryRow(initial)
            val back = control(R.string.action_back)
            val details = text(R.string.detail_info_hash)
            fun go(
                label: String,
                from: SemanticsNodeInteraction,
                to: SemanticsNodeInteraction,
                outgoing: SemanticsNodeInteraction? = null,
            ) = transition(timings, label, from, to, outgoing)

            go("library", button(R.string.nav_library), library, outgoing = torrents)
            go("torrents_from_library", button(R.string.nav_torrents), torrents, outgoing = library)
            go("detail", torrents, details, outgoing = torrents)

            revealDetailTab(TorrentDetailTab.PIECES)
            go("pieces", tab(TorrentDetailTab.PIECES.labelRes), verifiedSummary())
            revealDetailTab(TorrentDetailTab.FILES)
            go("files", tab(TorrentDetailTab.FILES.labelRes), fileSummary())
            revealDetailTab(TorrentDetailTab.PEERS)
            go("peers", tab(TorrentDetailTab.PEERS.labelRes), connectedSummary())
            revealDetailTab(TorrentDetailTab.TRACKERS)
            go("trackers", tab(TorrentDetailTab.TRACKERS.labelRes), trackerSummary())
            revealDetailTab(TorrentDetailTab.DETAILS)
            go("details", tab(TorrentDetailTab.DETAILS.labelRes), details)
            go("torrents_from_detail", back, torrents, outgoing = details)

            val settings = button(R.string.settings_storage)
            go("settings", openOverflow(R.string.settings_title), settings, outgoing = torrents)
            val advanced = button(R.string.settings_advanced)
            if (!advanced.isDisplayed()) {
                compose.onNode(verticalScroll).performTouchInput { swipeUp() }
                withinFrames("reveal Advanced", advanced)
            }
            val appearance = text(R.string.settings_section_appearance)
            go("advanced", advanced, appearance, outgoing = settings)
            go("settings_from_advanced", back, settings, outgoing = appearance)
            go("torrents_from_settings", back, torrents, outgoing = settings)

            val logsHealth = text(R.string.logs_delivery_health)
            go("logs", openOverflow(R.string.logs_title), logsHealth, outgoing = torrents)
            go("torrents_from_logs", back, torrents, outgoing = logsHealth)
            val speedChart = text(R.string.speed_ago, string(R.string.speed_range_2m_long))
            go("speed", openOverflow(R.string.library_menu_speed), speedChart, outgoing = torrents)
            go("torrents_from_speed", back, torrents, outgoing = speedChart)
            val dht = dhtSummary()
            go("dht", openOverflow(R.string.library_menu_dht), dht, outgoing = torrents)
            go("torrents_from_dht", back, torrents, outgoing = dht)
            // A final real touch in the popped destination also needs to land.
            go("add_dialog", control(R.string.a11y_add_torrent), text(R.string.action_browse_torrent))
        }
        Log.i(TAG, "T406_STRESS_NAV ${timings.fields()}")
    }

    @Test
    fun extremeListsScrollAndFilterResponsivelyUnderLiveChurn() = withProduct {
        val timings = Timings()
        val lead = torrentRow(initial)
        timings.measure("torrents") {
            for ((filter, firstIndex) in listOf(
                TorrentFilter.ACTIVE to 0,
                TorrentFilter.QUEUED to 2,
                TorrentFilter.FINISHED to 1,
                TorrentFilter.ARCHIVED to 4,
                TorrentFilter.ALL to 0,
            )) {
                val filterTab = tab(filter.labelRes)
                filterTab.performScrollTo()
                compose.waitForIdle()
                filterTab.tap()
                compose.waitForIdle()
                filterTab.assertIsSelected()
                assertFirstTorrent(initial, firstIndex)
            }
            for ((sort, firstIndex) in listOf(
                TorrentSort.NAME to SyntheticScaleFixtures.FIRST_BY_NAME,
                TorrentSort.DOWNLOAD_SPEED to SyntheticScaleFixtures.FASTEST_TORRENT,
                TorrentSort.STABLE to 0,
            )) {
                control(R.string.a11y_sort_torrents).tap()
                val sortOption = button(sort.labelRes)
                awaitDisplayed(sortOption)
                sortOption.tap()
                assertFirstTorrent(initial, firstIndex)
            }
            val deepTorrent = SyntheticScaleFixtures.torrentId(1_251)
            assertTrue("Expected a torrent beyond the first thousand rows", indexForKey(deepTorrent) >= 1_000)
            lazyList().performScrollToKey(deepTorrent)
            torrentRow(initial, deepTorrent).assertIsDisplayed()
            swipeListAndAssertMovement()
            lazyList().performScrollToIndex(0)
            compose.waitForIdle()
            lead.tap()
            awaitDisplayed(text(R.string.detail_info_hash))
        }

        timings.measure("files") {
            val filesTab = tab(TorrentDetailTab.FILES.labelRes)
            filesTab.performScrollTo()
            compose.waitForIdle()
            filesTab.tap()
            compose.waitForIdle()
            awaitDisplayed(fileSummary())
            text(R.string.catalog_page_range, 1, SyntheticScaleFixtures.FILE_PAGE_SIZE).assertIsDisplayed()
            lazyList().performScrollToIndex(880)
            swipeListAndAssertMovement()
            val deepFile = SyntheticScaleFixtures.fileId(900)
            lazyList().performScrollToIndex(901) // One summary item precedes the file rows.
            val row = compose.onNodeWithTag("file-$deepFile")
            row.tap()
            awaitDisplayed(compose.onNodeWithTag("priority-high"))
            dismissSheetWithBack()
            row.assertIsDisplayed()
        }

        timings.measure("peers") {
            val peersTab = tab(TorrentDetailTab.PEERS.labelRes)
            peersTab.performScrollTo()
            compose.waitForIdle()
            peersTab.tap()
            compose.waitForIdle()
            awaitDisplayed(connectedSummary())
            text(
                R.string.swarm_summary,
                SyntheticScaleFixtures.SWARM_PEER_COUNT,
                "active",
                SyntheticScaleFixtures.SWARM_PEER_COUNT,
            ).assertIsDisplayed()
            val expected = initial.peers.getValue(SyntheticScaleFixtures.leadTorrentId).values
                .sortedBy(PeerView::remoteEndpoint)[350]
            lazyList().performScrollToIndex(351)
            text(
                R.string.peer_summary,
                expected.remoteEndpoint,
                expected.direction.name.lowercase(),
                expected.lifecycle.name.lowercase(),
            ).assertIsDisplayed()
            swipeListAndAssertMovement()
        }

        timings.measure("trackers") {
            val trackersTab = tab(TorrentDetailTab.TRACKERS.labelRes)
            trackersTab.performScrollTo()
            compose.waitForIdle()
            trackersTab.tap()
            compose.waitForIdle()
            awaitDisplayed(trackerSummary())
            val expected = initial.trackers.getValue(SyntheticScaleFixtures.leadTorrentId).trackers.values
                .sortedWith(compareBy(TrackerView::tier, TrackerView::url))[170]
            lazyList().performScrollToIndex(171)
            compose.onNodeWithText(expected.url).assertIsDisplayed()
            swipeListAndAssertMovement()
        }

        timings.measure("pieces_and_back") {
            val pieces = tab(TorrentDetailTab.PIECES.labelRes)
            pieces.performScrollTo()
            compose.waitForIdle()
            withManualFrames {
                transition(timings, "pieces_tab", pieces, verifiedSummary())
                transition(timings, "back_from_pieces", control(R.string.action_back), lead, outgoing = verifiedSummary())
            }
        }

        timings.measure("logs") {
            control(R.string.a11y_more_options).tap()
            val logsItem = button(R.string.logs_title)
            awaitDisplayed(logsItem)
            logsItem.tap()
            text(R.string.logs_delivery_health).assertIsDisplayed()

            // Use one stable diagnostic generation for the exact ordering assertion.
            // The piece, transfer and rate producers keep running.
            diagnosticsGate.withLock {
                val history = source.value.diagnostics
                val latest = history.last()
                val latestRow = compose.onNodeWithText(latest.message)
                awaitDisplayed(latestRow)
                assertEquals("The newest event follows the two header items", 2, indexForKey(latest.sequence))
                val older = history[history.lastIndex - 60]
                lazyList().performScrollToKey(older.sequence)
                compose.onNodeWithText(older.message).assertIsDisplayed()
            }
            swipeListAndAssertMovement()
            withManualFrames {
                transition(
                    timings,
                    "back_from_scrolled_logs",
                    control(R.string.action_back),
                    lead,
                    outgoing = control(R.string.action_back),
                )
                // Exercise the popped screen while its former overlay could still intercept input.
                transition(
                    timings,
                    "add_after_logs",
                    control(R.string.a11y_add_torrent),
                    text(R.string.action_browse_torrent),
                )
            }
        }
        Log.i(TAG, "T406_STRESS_LISTS ${timings.fields()}")
    }

    @Test
    fun unrelatedTicksDoNotRecomposeTorrentsOrSettings() = withProduct(churn = false) {
        val list = model.torrentList(TorrentFilter.ALL, TorrentSort.STABLE)
        val files = model.files(SyntheticScaleFixtures.leadTorrentId)
        val pieces = model.pieces(SyntheticScaleFixtures.leadTorrentId)
        val rows = withTimeout(STARTUP_TIMEOUT_MS) { list.updates.first() }
        assertEquals(SyntheticScaleFixtures.TORRENT_COUNT, rows.total)
        val chromeBefore = model.torrentsChrome.current
        val shellBefore = model.shell.current
        val settingsBefore = model.settings.current
        val filesBefore = files.current
        val relatedSlices = combine(model.speed.updates, model.logs.updates, pieces.updates, ::Triple)

        suspend fun assertIsolatedTicks(firstTick: Int) {
            repeat(20) { offset ->
                val tick = firstTick + offset
                val next = SyntheticScaleFixtures.rateTick(
                    SyntheticScaleFixtures.pieceTick(SyntheticScaleFixtures.diagnosticTick(source.value), tick),
                    tick,
                )
                source.value = next
                // Observe every update through the background-derived slices before checking
                // those the visible screen collects. This prevents conflation from passing the test.
                withTimeout(STARTUP_TIMEOUT_MS) {
                    relatedSlices.first { (speed, logs, pieceActivity) ->
                        speed.currentRates == next.currentRates &&
                            logs.events.firstOrNull() == next.diagnostics.last() &&
                            pieceActivity == next.pieces.getValue(SyntheticScaleFixtures.leadTorrentId)
                    }
                }
                assertEquals("Torrent content changed on tick $tick", rows, list.current)
                assertSame("Torrent rows were derived again on tick $tick", rows.rows, list.current.rows)
                assertEquals(chromeBefore, model.torrentsChrome.current)
                assertEquals(shellBefore, model.shell.current)
                assertEquals(settingsBefore, model.settings.current)
                assertEquals(filesBefore, files.current)
                assertSame(filesBefore.files, files.current.files)
            }
        }

        assertIsolatedTicks(firstTick = 1)
        torrentRow(initial).tap()
        val filesTab = tab(TorrentDetailTab.FILES.labelRes)
        filesTab.performScrollTo()
        compose.waitForIdle()
        filesTab.tap()
        compose.waitForIdle()
        awaitDisplayed(fileSummary())
        assertIsolatedTicks(firstTick = 21)
        compose.onNodeWithTag("file-${SyntheticScaleFixtures.fileId(0)}").tap()
        awaitDisplayed(compose.onNodeWithTag("priority-high"))
        dismissSheetWithBack()
        control(R.string.action_back).tap()
        awaitDisplayed(torrentRow(initial))

        control(R.string.a11y_more_options).tap()
        val settingsItem = button(R.string.settings_title)
        awaitDisplayed(settingsItem)
        settingsItem.tap()
        button(R.string.settings_advanced).performScrollTo().tap()
        text(R.string.settings_section_appearance).assertIsDisplayed()
        assertIsolatedTicks(firstTick = 41)
        withManualFrames {
            val timings = Timings()
            val appearance = text(R.string.settings_section_appearance)
            val settingsTitle = text(R.string.settings_title)
            transition(timings, "advanced_to_settings", control(R.string.action_back), settingsTitle, outgoing = appearance)
            transition(timings, "settings_to_torrents", control(R.string.action_back), torrentRow(initial), outgoing = settingsTitle)
            transition(timings, "add_after_settings", control(R.string.a11y_add_torrent), text(R.string.action_browse_torrent))
        }
    }

    @Test
    fun rapidTabSwitchingMeasuresFrameAndSwitchLatency() = withProduct {
        val timings = Timings()
        val frameNanos = mutableListOf<Long>()
        var framesWithDeadline = 0
        var janky = 0
        var droppedReports = 0
        // Window metrics track actual rendered frames during the switch loop.
        val listener = Window.OnFrameMetricsAvailableListener { _, metrics, dropped ->
            val duration = metrics.getMetric(FrameMetrics.TOTAL_DURATION)
            if (duration > 0) {
                frameNanos += duration
                if (Build.VERSION.SDK_INT >= 31) {
                    val deadline = metrics.getMetric(FrameMetrics.DEADLINE)
                    if (deadline > 0) {
                        framesWithDeadline += 1
                        if (duration > deadline) janky += 1
                    }
                }
            }
            droppedReports += dropped
        }
        compose.runOnUiThread {
            window.addOnFrameMetricsAvailableListener(listener, Handler(Looper.getMainLooper()))
        }
        val total = try {
            withManualFrames {
                val start = SystemClock.elapsedRealtimeNanos()
                val library = libraryRow(initial)
                val torrents = torrentRow(initial)
                repeat(20) { index ->
                    val toLibrary = index % 2 == 0
                    val label = if (toLibrary) R.string.nav_library else R.string.nav_torrents
                    val content = if (toLibrary) library else torrents
                    val outgoing = if (toLibrary) torrents else library
                    transition(timings, "switch_${index + 1}", button(label), content, outgoing)
                    button(label).assertIsSelected()
                }
                SystemClock.elapsedRealtimeNanos() - start
            }
        } finally {
            compose.runOnUiThread { window.removeOnFrameMetricsAvailableListener(listener) }
        }

        val (sorted, jankyPercent, dropped) = compose.runOnUiThread {
            val percent = if (framesWithDeadline > 0) {
                String.format(Locale.ROOT, "%.2f", 100.0 * janky / framesWithDeadline)
            } else {
                "unavailable"
            }
            Triple(frameNanos.sorted(), percent, droppedReports)
        }
        assertTrue("No rendered frames reported during the 20 switches", sorted.isNotEmpty())
        fun percentile(fraction: Double) = ms(sorted[ceil(sorted.size * fraction).toInt() - 1])
        Log.i(
            TAG,
            "T406_STRESS_TABS switches=20 total_ms=${ms(total)} avg_ms=${ms(timings.average())} " +
                "max_ms=${ms(timings.maximum())} frames=${sorted.size} frame_p50_ms=${percentile(0.50)} " +
                "frame_p90_ms=${percentile(0.90)} frame_p95_ms=${percentile(0.95)} " +
                "frame_p99_ms=${percentile(0.99)} janky_pct=$jankyPercent dropped_reports=$dropped",
        )
    }

    private fun withProduct(churn: Boolean = true, test: suspend MountedProduct.() -> Unit) = runBlocking {
        val initial = SyntheticScaleFixtures.create()
        val source = MutableStateFlow(initial)
        val diagnosticsGate = Mutex()
        val model = ProductUiModel()
        // The fixed source is a stand-in for the service stream. The model still follows
        // the live flow and derives the same slices on Dispatchers.Default.
        model.followFixed(source)
        val ticker = if (churn) SyntheticScaleFixtures.startChurn(this, source, diagnosticsGate) else null
        try {
            compose.setContent {
                val activity = generateSequence(LocalContext.current) { (it as? ContextWrapper)?.baseContext }
                    .filterIsInstance<Activity>().first()
                SideEffect { window = activity.window }
                ProductApp(
                    service = null,
                    onSelectStorage = {},
                    onBrowseTorrent = {},
                    notificationsGranted = true,
                    onRequestNotifications = {},
                    onOpenNotificationSettings = {},
                    themeMode = ProductThemeMode.LIGHT,
                    dynamicColor = false,
                    onThemeMode = {},
                    onDynamicColor = {},
                    model = model,
                )
            }
            awaitDisplayed(torrentRow(initial))
            if (churn) {
                compose.waitUntil(STARTUP_TIMEOUT_MS) {
                    val current = model.state
                    current.currentRates !== initial.currentRates &&
                        current.diagnostics !== initial.diagnostics &&
                        current.pieces !== initial.pieces &&
                        current.files !== initial.files &&
                        current.peers !== initial.peers &&
                        current.torrents !== initial.torrents
                }
            }
            MountedProduct(initial, source, model, diagnosticsGate).test()
        } finally {
            withContext(NonCancellable) {
                ticker?.cancelAndJoin()
                model.close()
            }
        }
    }

    private fun <T> withManualFrames(block: () -> T): T {
        compose.waitForIdle()
        val autoAdvance = compose.mainClock.autoAdvance
        compose.mainClock.autoAdvance = false
        return try {
            block()
        } finally {
            compose.mainClock.autoAdvance = autoAdvance
        }
    }

    private fun transition(
        timings: Timings,
        label: String,
        control: SemanticsNodeInteraction,
        destination: SemanticsNodeInteraction,
        outgoing: SemanticsNodeInteraction? = null,
    ) = timings.measure(label) {
        val start = SystemClock.elapsedRealtimeNanos()
        control.tap()
        withinFrames(label, destination, outgoing)
        val elapsed = SystemClock.elapsedRealtimeNanos() - start
        assertTrue(
            "$label took ${ms(elapsed)} ms (limit=${TRANSITION_LIMIT_MS} ms)",
            elapsed < TRANSITION_LIMIT_MS * 1_000_000,
        )
    }

    private fun withinFrames(
        label: String,
        node: SemanticsNodeInteraction,
        outgoing: SemanticsNodeInteraction? = null,
    ) {
        // Auto-advancing to idle would finish the old 700 ms pop animation
        // before the next touch. Keep mainClock bounded to <= 6 frames (~96 ms,
        // far below the old 700 ms / 44-frame fade) while flushing main-thread
        // touch dispatch and composition after each frame.
        repeat(6) {
            compose.mainClock.advanceTimeByFrame()
            compose.waitForIdle()
            if (node.isDisplayed() && outgoing?.isDisplayed() != true) return
        }
        throw AssertionError(
            "$label did not present within six Compose frames " +
                "(destDisplayed=${node.isDisplayed()}, outgoingDisplayed=${outgoing?.isDisplayed()})",
        )
    }

    private fun openOverflow(@StringRes item: Int): SemanticsNodeInteraction {
        val entry = button(item)
        control(R.string.a11y_more_options).tap()
        withinFrames("open overflow", entry)
        return entry
    }

    private fun revealDetailTab(tab: TorrentDetailTab) {
        val target = tab(tab.labelRes)
        // Settle any ScrollableTabRow selection scroll and bring the target tab
        // into view without leaving a fling running that would absorb the tap.
        val previous = compose.mainClock.autoAdvance
        compose.mainClock.autoAdvance = true
        try {
            compose.waitForIdle()
            target.performScrollTo()
            compose.waitForIdle()
        } finally {
            compose.mainClock.autoAdvance = previous
        }
    }

    private fun assertFirstTorrent(initial: ProductState, index: Int) {
        val id = SyntheticScaleFixtures.torrentId(index)
        compose.waitUntil(STARTUP_TIMEOUT_MS) { indexForKey(id) == 0 }
        lazyList().performScrollToIndex(0)
        torrentRow(initial, id).assertIsDisplayed()
    }

    private fun swipeListAndAssertMovement() {
        val list = lazyList()
        val position = list.fetchSemanticsNode().config[SemanticsProperties.VerticalScrollAxisRange]
        val before = compose.runOnUiThread { position.value() }
        list.performTouchInput { swipeUp() }
        compose.waitForIdle()
        val after = compose.runOnUiThread { position.value() }
        assertTrue("The swipe did not advance the list (before=$before, after=$after)", after > before)
    }

    private fun lazyList() = compose.onNode(hasScrollToIndexAction() and verticalScroll)

    private fun indexForKey(key: String) =
        lazyList().fetchSemanticsNode().config[SemanticsProperties.IndexForKey](key)

    private fun torrentRow(initial: ProductState, id: String = SyntheticScaleFixtures.leadTorrentId) =
        compose.onNode(hasText(requireNotNull(initial.torrents.getValue(id).displayName)) and hasClickAction())

    private fun libraryRow(initial: ProductState) =
        compose.onNodeWithTag("library-item-${requireNotNull(initial.libraryMedia).items.first().itemId}")

    private fun verifiedSummary() = text(
        R.string.pieces_verified,
        SyntheticScaleFixtures.VERIFIED_PIECE_COUNT,
        SyntheticScaleFixtures.PIECE_COUNT,
    )

    private fun fileSummary() = count(R.plurals.file_count, SyntheticScaleFixtures.FILE_COUNT)

    private fun connectedSummary() = count(R.plurals.connected_peer_count, SyntheticScaleFixtures.CONNECTED_PEER_COUNT)

    private fun trackerSummary() = count(R.plurals.tracker_count, SyntheticScaleFixtures.TRACKER_COUNT)

    private fun dhtSummary() = text(R.string.dht_summary, 12, 3, 340)

    private fun count(@PluralsRes id: Int, count: Int) =
        compose.onNodeWithText(window.context.resources.getQuantityString(id, count, count))

    private fun text(@StringRes id: Int, vararg args: Any) = compose.onNodeWithText(string(id, *args))

    private fun button(@StringRes id: Int) = compose.onNode(hasText(string(id)) and hasClickAction())

    private fun control(@StringRes id: Int) =
        compose.onNode(hasContentDescription(string(id)) and hasClickAction())

    private fun tab(@StringRes id: Int) = compose.onNode(hasText(string(id)) and isSelectable())

    private fun string(@StringRes id: Int, vararg args: Any) = window.context.getString(id, *args)

    private fun dismissSheetWithBack() {
        InstrumentationRegistry.getInstrumentation().sendKeyDownUpSync(KeyEvent.KEYCODE_BACK)
        compose.waitUntil(STARTUP_TIMEOUT_MS) {
            compose.onAllNodesWithTag("priority-high").fetchSemanticsNodes().isEmpty()
        }
        compose.waitForIdle()
    }

    private fun awaitDisplayed(node: SemanticsNodeInteraction) {
        compose.waitUntil(STARTUP_TIMEOUT_MS) { node.isDisplayed() }
        node.assertIsDisplayed()
    }

    private fun SemanticsNodeInteraction.tap(): SemanticsNodeInteraction =
        assertIsDisplayed().performTouchInput { click() }

    private data class MountedProduct(
        val initial: ProductState,
        val source: MutableStateFlow<ProductState>,
        val model: ProductUiModel,
        val diagnosticsGate: Mutex,
    )

    private class Timings {
        private val entries = linkedMapOf<String, Long>()

        inline fun measure(label: String, action: () -> Unit) {
            val start = SystemClock.elapsedRealtimeNanos()
            action()
            entries[label] = SystemClock.elapsedRealtimeNanos() - start
        }

        fun fields() = entries.entries.joinToString(" ") { "${it.key}_ms=${ms(it.value)}" }

        fun average() = entries.values.average().toLong()

        fun maximum() = entries.values.max()
    }

    private companion object {
        const val TAG = "T406Stress"
        const val STARTUP_TIMEOUT_MS = 5_000L
        // Debug ART cold first-composition on mid-range hardware can exceed 650 ms
        // once per screen; instant transitions are enforced by the <= 6-frame
        // mainClock bound (<= 96 ms vs the old 700 ms / 44-frame fade).
        const val TRANSITION_LIMIT_MS = 1_500L

        val verticalScroll = SemanticsMatcher.keyIsDefined(SemanticsProperties.VerticalScrollAxisRange)

        fun ms(nanos: Long): String = String.format(Locale.ROOT, "%.2f", nanos / 1_000_000.0)
    }
}

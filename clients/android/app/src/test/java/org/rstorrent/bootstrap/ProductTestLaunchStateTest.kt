package org.rstorrent.bootstrap

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.rstorrent.session.uniffi.FileIndexRange
import org.rstorrent.session.uniffi.FileSelectionIntent

class ProductTestLaunchStateTest {
    @Test
    fun aMagnetIsTakenWithItsOptionsOnlyOnce() {
        val arguments =
            FakeLaunchArguments(
                "product_magnet" to MAGNET,
                "product_start_content" to false,
                "product_await_file_selection" to true,
                "product_skip_files" to "0,,2",
                "unrelated" to "kept",
            )

        assertEquals(
            ProductMagnetLaunch(
                magnet = MAGNET,
                startContent = false,
                awaitFileSelection = true,
                skipFiles = listOf(0U, 2U),
            ),
            takeMagnetLaunch(arguments),
        )
        assertEquals(setOf("unrelated"), arguments.names)
        assertNull(takeMagnetLaunch(arguments))
    }

    @Test
    fun aMagnetWithoutOptionsStartsAllFiles() {
        assertEquals(
            ProductMagnetLaunch(
                magnet = MAGNET,
                startContent = true,
                awaitFileSelection = false,
                skipFiles = emptyList(),
            ),
            takeMagnetLaunch(FakeLaunchArguments("product_magnet" to MAGNET)),
        )
    }

    @Test
    fun aBlankMagnetLeavesTheOptionsForAnotherReader() {
        val arguments =
            FakeLaunchArguments("product_magnet" to " ", "product_start_content" to false)

        assertNull(takeMagnetLaunch(arguments))
        assertEquals(setOf("product_magnet", "product_start_content"), arguments.names)
    }

    @Test
    fun torrentBytesTakeTheOptionsBeforeAMagnetInTheSameIntent() {
        val arguments =
            FakeLaunchArguments(
                "product_torrent_base64" to "ZGU=",
                "product_magnet" to MAGNET,
                "product_start_content" to false,
                "product_wanted_file_ranges" to "0:2,5:6",
            )

        assertEquals(
            ProductTorrentBytesLaunch(
                base64 = "ZGU=",
                startContent = false,
                awaitFileSelection = false,
                selection =
                    FileSelectionIntent.WantedRanges(
                        listOf(FileIndexRange(0U, 2U), FileIndexRange(5U, 6U)),
                    ),
            ),
            takeTorrentBytesLaunch(arguments),
        )
        assertEquals(true, takeMagnetLaunch(arguments)?.startContent)
        assertTrue(arguments.names.isEmpty())
    }

    @Test
    fun torrentBytesWithoutRangesWantEveryFile() {
        val launch = takeTorrentBytesLaunch(FakeLaunchArguments("product_torrent_base64" to "ZGU="))

        assertEquals(FileSelectionIntent.All, launch?.selection)
        assertEquals(true, launch?.startContent)
    }

    @Test
    fun everyTestCommandExtraIsReadInIntentOrder() {
        val arguments =
            FakeLaunchArguments(
                "product_data_reset" to "keep",
                "product_torrent_action" to "pause",
                "product_torrent_id" to "torrent",
                "product_lifecycle_evidence" to "observe",
                "product_unmetered_network_policy" to "network",
                "product_ipv6_policy" to "ipv6",
                "product_bandwidth_policy" to "bandwidth",
                "product_seed_admission_evidence" to "seed",
                "product_download_admission_evidence" to "download",
                "product_mse_evidence" to true,
                "product_tracker_evidence_torrent" to "tracked",
                "product_quota_restart_evidence" to true,
            )

        assertEquals(
            listOf(
                ProductTestCommand.QuotaRestartEvidence,
                ProductTestCommand.TrackerEvidence("tracked"),
                ProductTestCommand.MseEvidence,
                ProductTestCommand.DownloadAdmissionEvidence("download"),
                ProductTestCommand.SeedAdmissionEvidence("seed"),
                ProductTestCommand.BandwidthPolicy("bandwidth"),
                ProductTestCommand.Ipv6Policy("ipv6"),
                ProductTestCommand.UnmeteredNetworkPolicy("network"),
                ProductTestCommand.LifecycleEvidence("observe"),
                ProductTestCommand.TorrentAction("torrent", "pause"),
                ProductTestCommand.DataReset(deleteData = false, killAfterTorrents = null),
            ),
            commands(arguments),
        )
        assertTrue(arguments.names.isEmpty())
        assertTrue(commands(arguments).isEmpty())
    }

    @Test
    fun dataResetModesAreExact() {
        assertEquals(
            listOf(ProductTestCommand.DataReset(deleteData = true, killAfterTorrents = null)),
            commands(FakeLaunchArguments("product_data_reset" to "delete")),
        )
        assertEquals(
            listOf(ProductTestCommand.DataReset(deleteData = true, killAfterTorrents = 1)),
            commands(FakeLaunchArguments("product_data_reset" to "delete-kill-after-first")),
        )
        assertThrows(IllegalStateException::class.java) {
            commands(FakeLaunchArguments("product_data_reset" to "everything"))
        }
    }

    @Test
    fun aTorrentActionNeedsATorrent() {
        assertThrows(IllegalArgumentException::class.java) {
            commands(FakeLaunchArguments("product_torrent_action" to "pause"))
        }
    }

    @Test
    fun heldCommandsKeepTheLatestOfEachKindInDeliveryOrder() {
        val state = ProductTestLaunchState(ProductPendingRequests())
        state.hold(ProductTestCommand.TorrentAction("torrent", "pause"))
        state.hold(ProductTestCommand.QuotaRestartEvidence)
        state.hold(ProductTestCommand.LifecycleEvidence("observe"))
        state.hold(ProductTestCommand.TorrentAction("torrent", "resume"))
        state.hold(ProductTestCommand.TrackerEvidence("torrent"))

        assertEquals(
            listOf(
                ProductTestCommand.TrackerEvidence("torrent"),
                ProductTestCommand.LifecycleEvidence("observe"),
                ProductTestCommand.QuotaRestartEvidence,
                ProductTestCommand.TorrentAction("torrent", "resume"),
            ),
            state.takeHeldCommands(),
        )
        assertTrue(state.takeHeldCommands().isEmpty())
    }

    @Test
    fun aMagnetPolicyWaitsForOneMagnetAndTheTrackerPolicyWins() {
        val state = ProductTestLaunchState(ProductPendingRequests())
        assertNull(state.takeMagnetPolicy())

        state.acceptMagnetPolicies(FakeLaunchArguments("product_encryption_policy" to "required"))
        state.acceptMagnetPolicies(FakeLaunchArguments())
        assertEquals(ProductMagnetPolicy.Encryption("required"), state.takeMagnetPolicy())
        assertNull(state.takeMagnetPolicy())

        state.acceptMagnetPolicies(
            FakeLaunchArguments(
                "product_encryption_policy" to "required",
                "product_tracker_https_policy" to "strict",
            ),
        )
        assertEquals(ProductMagnetPolicy.Tracker("strict"), state.takeMagnetPolicy())
        assertNull(state.takeMagnetPolicy())
    }

    private fun commands(arguments: LaunchArguments): List<ProductTestCommand> =
        buildList { takeProductTestCommands(arguments, ::add) }

    private class FakeLaunchArguments(vararg extras: Pair<String, Any>) : LaunchArguments {
        private val values = mutableMapOf(*extras)
        val names: Set<String>
            get() = values.keys

        override fun text(name: String): String? = values[name] as? String

        override fun flag(name: String, default: Boolean): Boolean =
            values[name] as? Boolean ?: default

        override fun remove(name: String) {
            values.remove(name)
        }
    }

    private companion object {
        const val MAGNET = "magnet:?xt=urn:btih:1111111111111111111111111111111111111111"
    }
}

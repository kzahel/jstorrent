package org.rstorrent.bootstrap

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class MainActivityIntentRouterTest {
    @Test
    fun aTorrentNotificationNeedsAWellFormedTorrentId() {
        assertEquals(
            ProductNotificationNavigation.Torrent(3L, TORRENT_ID),
            destination(route = "torrent", torrentId = TORRENT_ID),
        )
        listOf(null, "", "t1-", TORRENT_ID.uppercase(), "$TORRENT_ID\n", "${TORRENT_ID}0").forEach {
            assertNull(destination(route = "torrent", torrentId = it))
        }
    }

    @Test
    fun aStorageNotificationOpensRepairEvenWithoutAUsableRoot() {
        assertEquals(
            ProductNotificationNavigation.StorageRepair(3L, "r".repeat(128)),
            destination(route = "storage_repair", storageRootId = "r".repeat(128)),
        )
        listOf(null, " ", "r".repeat(129)).forEach {
            assertEquals(
                ProductNotificationNavigation.StorageRepair(3L, null),
                destination(route = "storage_repair", storageRootId = it),
            )
        }
    }

    @Test
    fun anUnknownRouteLeadsNowhere() {
        listOf(null, "", "settings", "TORRENT").forEach {
            assertNull(destination(route = it, torrentId = TORRENT_ID, storageRootId = "root"))
        }
    }

    @Test
    fun onlyBootstrapCommandsUseTheDiagnosticSurface() {
        listOf("START", "CANCEL", "OBSERVE", "VERIFY").forEach {
            assertTrue(isDiagnosticAction("org.rstorrent.bootstrap.$it"))
        }
        listOf(null, "", "org.rstorrent.bootstrap.STOP", "android.intent.action.MAIN").forEach {
            assertFalse(isDiagnosticAction(it))
        }
    }

    private fun destination(
        route: String?,
        torrentId: String? = null,
        storageRootId: String? = null,
    ) = notificationDestination(3L, route, torrentId, storageRootId)

    private companion object {
        val TORRENT_ID = "t1-" + "0123456789abcdef".repeat(2)
    }
}

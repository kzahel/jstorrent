package org.rstorrent.bootstrap

import android.net.Uri
import android.os.Bundle
import android.util.Base64
import org.rstorrent.session.uniffi.FileSelectionIntent

/**
 * User requests that outlive the screen that started them: a picker or the
 * notification settings can return before a service is bound, or to a new
 * activity instance. Documents are held as strings, as the saved state is.
 */
internal class ProductPendingRequests {
    var torrentUri: String? = null
    var torrentUris: List<String>? = null
    var torrentListExportUri: String? = null
    var torrentListImportUri: String? = null
    var torrentAwaitFileSelection = false
    var repairRootId: String? = null
    var companionRootRequestId: String? = null
    var companionCancelledRequestId: String? = null

    /** Background downloads were asked for and wait for notification access. */
    var backgroundEnable = false

    /** Notification settings are open. A new activity instance does not wait for them. */
    var notificationSettingsReturn = false

    private var torrentBase64: String? = null
    private var torrentSelection: FileSelectionIntent = FileSelectionIntent.All
    private var torrentStartContent = true

    fun restore(state: Bundle?) {
        torrentUri = state?.getString(STATE_TORRENT_URI)
        torrentUris = state?.getStringArrayList(STATE_TORRENT_URIS)
        torrentListExportUri = state?.getString(STATE_TORRENT_LIST_EXPORT)
        torrentListImportUri = state?.getString(STATE_TORRENT_LIST_IMPORT)
        companionRootRequestId = state?.getString(STATE_COMPANION_ROOT_REQUEST)
        repairRootId = state?.getString(STATE_COMPANION_REPAIR_ROOT)
        companionCancelledRequestId = state?.getString(STATE_COMPANION_ROOT_CANCELLED)
        torrentStartContent = state?.getBoolean(STATE_TORRENT_START, true) ?: true
        torrentAwaitFileSelection = state?.getBoolean(STATE_TORRENT_FILE_SELECTION, false) ?: false
        backgroundEnable = state?.getBoolean(STATE_BACKGROUND_ENABLE, false) ?: false
    }

    fun save(outState: Bundle) {
        torrentUri?.let { outState.putString(STATE_TORRENT_URI, it) }
        torrentUris?.let { outState.putStringArrayList(STATE_TORRENT_URIS, ArrayList(it)) }
        torrentListExportUri?.let { outState.putString(STATE_TORRENT_LIST_EXPORT, it) }
        torrentListImportUri?.let { outState.putString(STATE_TORRENT_LIST_IMPORT, it) }
        companionRootRequestId?.let { outState.putString(STATE_COMPANION_ROOT_REQUEST, it) }
        repairRootId?.let { outState.putString(STATE_COMPANION_REPAIR_ROOT, it) }
        companionCancelledRequestId?.let { outState.putString(STATE_COMPANION_ROOT_CANCELLED, it) }
        outState.putBoolean(STATE_TORRENT_START, torrentStartContent)
        outState.putBoolean(STATE_TORRENT_FILE_SELECTION, torrentAwaitFileSelection)
        outState.putBoolean(STATE_BACKGROUND_ENABLE, backgroundEnable)
    }

    fun holdTorrentBytes(launch: ProductTorrentBytesLaunch) {
        torrentBase64 = launch.base64
        torrentStartContent = launch.startContent
        torrentAwaitFileSelection = launch.awaitFileSelection
        torrentSelection = launch.selection
    }

    /** Hands everything picked while no service was bound to [service]. */
    fun deliverDocuments(service: ProductEngineService) {
        torrentUri?.let { encoded ->
            torrentUri = null
            service.addTorrentFile(
                Uri.parse(encoded),
                startContent = true,
                awaitFileSelection = torrentAwaitFileSelection,
            )
            torrentFileSubmitted()
        }
        torrentUris?.let { encoded ->
            torrentUris = null
            service.addTorrentFiles(
                encoded.map(Uri::parse),
                awaitFileSelection = torrentAwaitFileSelection,
            )
            torrentAwaitFileSelection = false
        }
        torrentListExportUri?.let { encoded ->
            torrentListExportUri = null
            service.exportTorrentList(Uri.parse(encoded))
        }
        torrentListImportUri?.let { encoded ->
            torrentListImportUri = null
            service.importTorrentList(Uri.parse(encoded))
        }
        torrentBase64?.let { encoded ->
            torrentBase64 = null
            service.addTorrentBytes(
                Base64.decode(encoded, Base64.DEFAULT),
                torrentStartContent,
                torrentSelection,
                torrentAwaitFileSelection,
            )
            torrentFileSubmitted()
            torrentSelection = FileSelectionIntent.All
        }
    }

    /** The options of one torrent add do not carry over to the next. */
    fun torrentFileSubmitted() {
        torrentStartContent = true
        torrentAwaitFileSelection = false
    }

    private companion object {
        const val STATE_TORRENT_URI = "pending_torrent_uri"
        const val STATE_TORRENT_URIS = "pending_torrent_uris"
        const val STATE_TORRENT_LIST_EXPORT = "pending_torrent_list_export"
        const val STATE_TORRENT_LIST_IMPORT = "pending_torrent_list_import"
        const val STATE_TORRENT_START = "pending_torrent_start"
        const val STATE_TORRENT_FILE_SELECTION = "pending_torrent_file_selection"
        const val STATE_BACKGROUND_ENABLE = "pending_background_enable"
        const val STATE_COMPANION_ROOT_REQUEST = "pending_companion_root_request"
        const val STATE_COMPANION_REPAIR_ROOT = "pending_companion_repair_root"
        const val STATE_COMPANION_ROOT_CANCELLED = "pending_companion_root_cancelled"
    }
}

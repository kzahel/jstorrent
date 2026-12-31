package org.rstorrent.bootstrap

import org.rstorrent.session.uniffi.DiagnosticCategory
import org.rstorrent.session.uniffi.DiagnosticProfile
import org.rstorrent.session.uniffi.DiagnosticSeverity
import org.rstorrent.session.uniffi.SpeedRange

/**
 * The service's synchronous entry point for presentation requests.
 *
 * A request reaches the live repository before [submit] returns, so request
 * order is caller order and no dispatch can reorder it. While no repository is
 * attached (startup, or a data reset replacing the application) only the
 * latest request of each kind is held, and [attach] replays those in order.
 */
internal class PresentationRequests {
    private enum class Kind {
        SELECTION,
        DETAIL,
        PENDING_SELECTION,
        GLOBAL,
        LIBRARY,
        DIAGNOSTIC_FILTER,
        DIAGNOSTIC_LEASE,
    }

    private val ownership = Any()
    private var repository: AndroidPresentationRepository? = null
    private val held = LinkedHashMap<Kind, (AndroidPresentationRepository) -> Unit>()
    private var heldDetailTorrent: String? = null

    fun attach(repository: AndroidPresentationRepository) {
        synchronized(ownership) {
            this.repository = repository
            val requests = held.values.toList()
            held.clear()
            heldDetailTorrent = null
            requests.forEach { it(repository) }
        }
    }

    /** Holds later requests for the next repository. */
    fun detach() {
        synchronized(ownership) { repository = null }
    }

    fun selectTorrent(torrentId: String) = submit(Kind.SELECTION) { it.selectTorrent(torrentId) }

    fun presentTorrent(
        torrentId: String,
        presentation: TorrentPresentation,
    ) = submit(Kind.DETAIL, torrentId) { it.presentTorrent(torrentId, presentation) }

    fun presentCatalogPage(
        torrentId: String,
        presentation: TorrentPresentation,
        offset: UInt,
    ) = submit(Kind.DETAIL, torrentId) { it.presentCatalogPage(torrentId, presentation, offset) }

    fun clearTorrent(torrentId: String) {
        synchronized(ownership) {
            val current = repository
            if (current != null) {
                current.clearTorrent(torrentId)
            } else if (heldDetailTorrent == torrentId) {
                held.remove(Kind.DETAIL)
                heldDetailTorrent = null
            }
        }
    }

    fun presentPendingFileSelection(
        torrentId: String,
        offset: UInt,
    ) = submit(Kind.PENDING_SELECTION) { it.presentPendingFileSelection(torrentId, offset) }

    fun clearPendingFileSelection() =
        submit(Kind.PENDING_SELECTION, action = AndroidPresentationRepository::clearPendingFileSelection)

    fun presentGlobal(
        presentation: GlobalPresentation,
        speedRange: SpeedRange,
    ) = submit(Kind.GLOBAL) { it.presentGlobal(presentation, speedRange) }

    fun presentLibrary(request: LibraryMediaRequest?) =
        submit(Kind.LIBRARY) { it.presentLibrary(request) }

    fun configureDiagnostics(
        profile: DiagnosticProfile,
        severity: DiagnosticSeverity,
        categories: List<DiagnosticCategory>,
        torrentOnly: Boolean,
    ) = submit(Kind.DIAGNOSTIC_FILTER) {
        it.configureDiagnostics(profile, severity, categories, torrentOnly)
    }

    fun setDiagnosticsActive(active: Boolean) =
        submit(Kind.DIAGNOSTIC_LEASE) { it.setDiagnosticsActive(active) }

    private fun submit(
        kind: Kind,
        detailTorrent: String? = null,
        action: (AndroidPresentationRepository) -> Unit,
    ) {
        synchronized(ownership) {
            val current = repository
            if (current != null) {
                action(current)
                return
            }
            // Re-inserting keeps replay order equal to the latest request order.
            held.remove(kind)
            held[kind] = action
            if (kind == Kind.DETAIL) heldDetailTorrent = detailTorrent
        }
    }
}

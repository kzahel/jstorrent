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
    private var heldDetailOwner: Any? = null
    private var attachedBefore = false

    /**
     * Replays the held requests on [repository]. True when it replaces an
     * earlier one, whose leases are gone and must be requested again.
     */
    fun attach(repository: AndroidPresentationRepository): Boolean =
        synchronized(ownership) {
            this.repository = repository
            val requests = held.values.toList()
            held.clear()
            heldDetailTorrent = null
            heldDetailOwner = null
            requests.forEach { it(repository) }
            attachedBefore.also { attachedBefore = true }
        }

    /** Holds later requests for the next repository. */
    fun detach() {
        synchronized(ownership) { repository = null }
    }

    fun selectTorrent(torrentId: String) = submit(Kind.SELECTION) { it.selectTorrent(torrentId) }

    fun presentTorrent(
        torrentId: String,
        presentation: TorrentPresentation,
        ownerToken: Any? = null,
    ) = submit(Kind.DETAIL, torrentId, ownerToken) {
        it.presentTorrent(torrentId, presentation, ownerToken)
    }

    fun presentCatalogPage(
        torrentId: String,
        presentation: TorrentPresentation,
        offset: UInt,
        ownerToken: Any? = null,
    ) = submit(Kind.DETAIL, torrentId, ownerToken) {
        it.presentCatalogPage(torrentId, presentation, offset, ownerToken)
    }

    /** Matches held requests as [AndroidPresentationRepository.clearTorrent] matches live ones. */
    fun clearTorrent(
        torrentId: String,
        ownerToken: Any? = null,
    ) {
        synchronized(ownership) {
            val current = repository
            if (current != null) {
                current.clearTorrent(torrentId, ownerToken)
            } else if (
                heldDetailTorrent == torrentId &&
                (ownerToken == null || ownerToken == heldDetailOwner)
            ) {
                held.remove(Kind.DETAIL)
                heldDetailTorrent = null
                heldDetailOwner = null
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
        detailOwner: Any? = null,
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
            if (kind == Kind.DETAIL) {
                heldDetailTorrent = detailTorrent
                heldDetailOwner = detailOwner
            }
        }
    }
}

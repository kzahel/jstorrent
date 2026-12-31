package org.rstorrent.bootstrap

import org.rstorrent.session.uniffi.DiagnosticValue
import org.rstorrent.session.uniffi.IndexRange
import org.rstorrent.session.uniffi.ViewPatch
import org.rstorrent.session.uniffi.ViewSnapshot
import org.rstorrent.session.uniffi.ViewUpdate
import org.rstorrent.session.uniffi.ViewUpdatePayload

private val TRACE_WHITESPACE = Regex("\\s+")

/**
 * The debug-only `view_update` evidence line that runners parse from logcat, or
 * null for updates that describe no torrent.
 */
internal fun productViewTrace(
    update: ViewUpdate,
    product: ProductState,
): String? {
    // Session rates arrive every 500 ms for the library header; tracing
    // them would flood the log without describing any torrent.
    val payload = update.payload
    if (
        (payload is ViewUpdatePayload.Snapshot && payload.snapshot is ViewSnapshot.SessionCurrentRates) ||
        (payload is ViewUpdatePayload.Patch && payload.patch is ViewPatch.SessionCurrentRates)
    ) {
        return null
    }
    val kind =
        when (update.payload) {
            is ViewUpdatePayload.Snapshot -> "snapshot"
            is ViewUpdatePayload.Patch -> "patch"
            is ViewUpdatePayload.ResetRequired -> "reset"
        }
    val torrent =
        product.selectedTorrent?.let(product.torrents::get)
            ?: product.torrents.values.firstOrNull()
    val active = product.selectedTorrent?.let(product.pieces::get)?.active?.firstOrNull()
    val diagnostic = product.diagnostics.lastOrNull()
    val diagnosticDetail =
        diagnostic
            ?.fields
            ?.firstOrNull { it.key == "detail" }
            ?.value
            ?.let { it as? DiagnosticValue.Text }
            ?.value
            ?.replace(TRACE_WHITESPACE, "_")
            ?: "none"
    return "view_update stream=${update.streamId} sequence=${update.sequence} " +
        "torrent=${torrent?.torrentId ?: "none"} " +
        "v1=${torrent?.protocolIdentities?.v1 ?: "none"} " +
        "v2=${torrent?.protocolIdentities?.v2 ?: "none"} " +
        "kind=$kind state=${torrent?.state?.name ?: "none"} " +
        "storage=${torrent?.storageState?.name ?: "none"} " +
        "metadata=${torrent?.metadataAvailable ?: false} " +
        "awaiting_selection=${torrent?.awaitingFileSelection ?: false} " +
        "catalog=${torrent?.fileCatalogId ?: "none"} " +
        "selected_files=${torrent?.selectedFileCount ?: 0U}/" +
        "${torrent?.selectableFileCount ?: 0U} " +
        "progress=${torrent?.progress?.disposition?.name ?: "none"} " +
        "reason=${torrent?.progress?.reason?.name ?: "none"} " +
        "diagnostic=${diagnostic?.code ?: "none"} " +
        "diagnostic_detail=$diagnosticDetail " +
        "verified=${torrent?.verifiedPieceCount ?: 0U} " +
        "check=${torrent?.checking?.let { progress ->
            "${progress.piecesMatched},${progress.piecesAbsent},${progress.piecesMismatched}"
        } ?: "none"} " +
        "piece=${active?.pieceIndex?.toString() ?: "none"} " +
        "requested=${active?.requested?.sumOf(::rangeBytes) ?: 0UL} " +
        "received=${active?.received?.sumOf(::rangeBytes) ?: 0UL} " +
        "stored=${active?.stored?.sumOf(::rangeBytes) ?: 0UL}"
}

private fun rangeBytes(range: IndexRange): ULong =
    (range.endExclusive - range.start).toULong()

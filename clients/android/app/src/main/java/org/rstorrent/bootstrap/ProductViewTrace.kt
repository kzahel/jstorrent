package org.rstorrent.bootstrap

import org.rstorrent.session.uniffi.DiagnosticEvent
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
): String? = productViewTraces(update, product).lastOrNull()

/**
 * Debug-only `view_update` evidence lines for an update.
 *
 * Bounded coalescing on the diagnostics stream can deliver multiple new
 * diagnostic events inside one [ViewPatch.Diagnostics] batch; emit one trace
 * line per event in arrival order so logcat assertions see every event.
 */
internal fun productViewTraces(
    update: ViewUpdate,
    product: ProductState,
): List<String> {
    // Session rates arrive every 500 ms for the library header; tracing
    // them would flood the log without describing any torrent.
    val payload = update.payload
    if (
        (payload is ViewUpdatePayload.Snapshot && payload.snapshot is ViewSnapshot.SessionCurrentRates) ||
        (payload is ViewUpdatePayload.Patch && payload.patch is ViewPatch.SessionCurrentRates)
    ) {
        return emptyList()
    }
    if (
        payload is ViewUpdatePayload.Patch &&
        payload.patch is ViewPatch.Diagnostics &&
        payload.patch.events.isNotEmpty()
    ) {
        return payload.patch.events.map { event ->
            formatProductViewTrace(update, product, event)
        }
    }
    return listOf(formatProductViewTrace(update, product, product.diagnostics.lastOrNull()))
}

private fun formatProductViewTrace(
    update: ViewUpdate,
    product: ProductState,
    diagnostic: DiagnosticEvent?,
): String {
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

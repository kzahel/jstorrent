package org.rstorrent.bootstrap

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import org.rstorrent.session.uniffi.DiagnosticCategory
import org.rstorrent.session.uniffi.DiagnosticEvent
import org.rstorrent.session.uniffi.DiagnosticField
import org.rstorrent.session.uniffi.DiagnosticRetention
import org.rstorrent.session.uniffi.DiagnosticSeverity
import org.rstorrent.session.uniffi.DiagnosticValue
import org.rstorrent.session.uniffi.SessionCurrentRatesView
import org.rstorrent.session.uniffi.ViewPatch
import org.rstorrent.session.uniffi.ViewSnapshot
import org.rstorrent.session.uniffi.ViewUpdate
import org.rstorrent.session.uniffi.ViewUpdatePayload

class ProductViewTraceTest {
    @Test
    fun traceKeepsEveryFieldInTheOrderEvidenceRunnersParse() {
        val product =
            ProductState(
                diagnostics =
                    listOf(
                        diagnostic("older", emptyList()),
                        diagnostic(
                            "tracker_failed",
                            listOf(DiagnosticField("detail", DiagnosticValue.Text("timed  out\nagain"))),
                        ),
                    ),
            )

        assertEquals(
            "view_update stream=stream-1 sequence=7 torrent=none v1=none v2=none " +
                "kind=snapshot state=none storage=none metadata=false " +
                "awaiting_selection=false catalog=none selected_files=0/0 " +
                "progress=none reason=none diagnostic=tracker_failed " +
                "diagnostic_detail=timed_out_again verified=0 check=none " +
                "piece=none requested=0 received=0 stored=0",
            productViewTrace(
                update(
                    ViewUpdatePayload.Snapshot(
                        ViewSnapshot.Diagnostics(emptyList(), DiagnosticRetention("0", "0")),
                    ),
                ),
                product,
            ),
        )
    }

    @Test
    fun coalescedDiagnosticsPatchTracesEveryEventInOrder() {
        val first = diagnostic("pending_add_cancelled", emptyList())
        val second =
            diagnostic(
                "torrent_removal_completed",
                listOf(DiagnosticField("detail", DiagnosticValue.Text("removed"))),
            )
        val product = ProductState(diagnostics = listOf(first, second))

        val lines =
            productViewTraces(
                update(
                    ViewUpdatePayload.Patch(
                        ViewPatch.Diagnostics(
                            listOf(first, second),
                            DiagnosticRetention("0", "0"),
                        ),
                    ),
                ),
                product,
            )

        assertEquals(2, lines.size)
        assertEquals(
            "view_update stream=stream-1 sequence=7 torrent=none v1=none v2=none " +
                "kind=patch state=none storage=none metadata=false " +
                "awaiting_selection=false catalog=none selected_files=0/0 " +
                "progress=none reason=none diagnostic=pending_add_cancelled " +
                "diagnostic_detail=none verified=0 check=none " +
                "piece=none requested=0 received=0 stored=0",
            lines[0],
        )
        assertEquals(
            "view_update stream=stream-1 sequence=7 torrent=none v1=none v2=none " +
                "kind=patch state=none storage=none metadata=false " +
                "awaiting_selection=false catalog=none selected_files=0/0 " +
                "progress=none reason=none diagnostic=torrent_removal_completed " +
                "diagnostic_detail=removed verified=0 check=none " +
                "piece=none requested=0 received=0 stored=0",
            lines[1],
        )
    }

    @Test
    fun sessionRatesAreNotTraced() {
        val rates = SessionCurrentRatesView("1000", emptyList())
        for (
            payload in
            listOf(
                ViewUpdatePayload.Snapshot(ViewSnapshot.SessionCurrentRates(rates)),
                ViewUpdatePayload.Patch(ViewPatch.SessionCurrentRates(rates)),
            )
        ) {
            assertNull(productViewTrace(update(payload), ProductState()))
        }
    }

    private fun update(payload: ViewUpdatePayload) =
        ViewUpdate(1U.toUShort(), "stream-1", "epoch", "7", "0", "1", payload)

    private fun diagnostic(
        code: String,
        fields: List<DiagnosticField>,
    ) = DiagnosticEvent(
        "1",
        "1000",
        DiagnosticSeverity.INFO,
        DiagnosticCategory("discovery.tracker"),
        code,
        null,
        "message",
        emptyList(),
        fields,
    )
}

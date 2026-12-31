package org.rstorrent.bootstrap.ui

import kotlin.random.Random
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Test
import org.rstorrent.session.uniffi.ActivePiece
import org.rstorrent.session.uniffi.ActivePieceStageView
import org.rstorrent.session.uniffi.IndexRange

class PieceMapTest {
    @Test
    fun aMapWithOneCellPerPieceShowsEachPiecesState() {
        val cells =
            pieceMapCells(
                pieces = 6U,
                cells = 6,
                verified = listOf(IndexRange(0U, 2U), IndexRange(4U, 5U)),
                active =
                    listOf(
                        active(1, requested = true, received = true),
                        active(2, requested = true),
                        active(3),
                    ),
            )

        assertArrayEquals(
            byteArrayOf(
                PIECE_CELL_VERIFIED,
                // Activity outranks a verified piece in the same cell.
                PIECE_CELL_RESPONDED,
                PIECE_CELL_REQUESTED,
                PIECE_CELL_PARTIAL,
                PIECE_CELL_VERIFIED,
                PIECE_CELL_EMPTY,
            ),
            cells,
        )
    }

    @Test
    fun theFirstActivePieceListedForACellDecidesIt() {
        // Ten pieces to a cell: both pieces fall in the first one.
        val cells =
            pieceMapCells(
                pieces = 40U,
                cells = 4,
                verified = emptyList(),
                active = listOf(active(7), active(2, requested = true, received = true)),
            )

        assertArrayEquals(
            byteArrayOf(PIECE_CELL_PARTIAL, PIECE_CELL_EMPTY, PIECE_CELL_EMPTY, PIECE_CELL_EMPTY),
            cells,
        )
    }

    @Test
    fun piecesOutsideTheTorrentAndEmptyMapsAreIgnored() {
        assertEquals(0, pieceMapCells(0U, 0, emptyList(), listOf(active(0))).size)
        assertArrayEquals(
            byteArrayOf(PIECE_CELL_EMPTY, PIECE_CELL_EMPTY),
            pieceMapCells(2U, 2, emptyList(), listOf(active(2), active(9_999))),
        )
    }

    @Test
    fun bucketingMatchesAScanOfEveryCellAgainstEveryActivePiece() {
        val random = Random(406)
        val sizes = listOf(1, 2, 7, 10, 3_999, 4_000, 4_001, 9_973, 10_000, 250_000)
        for (pieces in sizes) {
            repeat(6) {
                val cells = minOf(pieces, 4_000)
                val verified = randomRanges(random, pieces)
                val active =
                    List(random.nextInt(0, 400)) {
                        active(
                            // Some indexes repeat and a few lie past the end.
                            random.nextInt(0, pieces + 3),
                            requested = random.nextBoolean(),
                            received = random.nextInt(3) == 0,
                        )
                    }

                assertArrayEquals(
                    "pieces=$pieces",
                    scannedCells(pieces.toUInt(), cells, verified, active),
                    pieceMapCells(pieces.toUInt(), cells, verified, active),
                )
            }
        }
    }

    @Test
    fun tenThousandFragmentedPiecesAreBucketedInOnePass() {
        val pieces = 10_000
        // Every other piece verified and every third one active.
        val verified = List(pieces / 2) { IndexRange((it * 2).toUInt(), (it * 2 + 1).toUInt()) }
        val active = List(pieces / 3) { active(it * 3, requested = true) }

        val cells = pieceMapCells(pieces.toUInt(), 4_000, verified, active)

        assertArrayEquals(scannedCells(pieces.toUInt(), 4_000, verified, active), cells)
        assertEquals(4_000, cells.size)
    }

    /** The drawing loop this replaced: each cell scans the whole active list. */
    private fun scannedCells(
        pieces: UInt,
        cells: Int,
        verified: List<IndexRange>,
        active: List<ActivePiece>,
    ): ByteArray {
        val states = ByteArray(cells)
        var verifiedIndex = 0
        for (cell in 0 until cells) {
            val start = pieces.toULong() * cell.toULong() / cells.toULong()
            val end = pieces.toULong() * (cell + 1).toULong() / cells.toULong()
            while (
                verifiedIndex < verified.size &&
                verified[verifiedIndex].endExclusive.toULong() <= start
            ) {
                verifiedIndex += 1
            }
            val range = verified.getOrNull(verifiedIndex)
            val hasVerified =
                range != null &&
                    range.start.toULong() < end &&
                    range.endExclusive.toULong() > start
            val activeInBucket =
                active.firstOrNull {
                    it.pieceIndex.toULong() >= start && it.pieceIndex.toULong() < end
                }
            states[cell] =
                when {
                    activeInBucket == null ->
                        if (hasVerified) PIECE_CELL_VERIFIED else PIECE_CELL_EMPTY
                    activeInBucket.received.isNotEmpty() -> PIECE_CELL_RESPONDED
                    activeInBucket.requested.isNotEmpty() -> PIECE_CELL_REQUESTED
                    else -> PIECE_CELL_PARTIAL
                }
        }
        return states
    }

    /** Ascending ranges that do not overlap, as the engine reports them. */
    private fun randomRanges(
        random: Random,
        pieces: Int,
    ): List<IndexRange> {
        val ranges = mutableListOf<IndexRange>()
        var next = 0
        while (next < pieces) {
            val start = next + random.nextInt(0, maxOf(2, pieces / 50))
            if (start >= pieces) break
            val end = minOf(pieces, start + random.nextInt(1, maxOf(2, pieces / 40)))
            ranges += IndexRange(start.toUInt(), end.toUInt())
            next = end + 1
        }
        return ranges
    }

    private fun active(
        index: Int,
        requested: Boolean = false,
        received: Boolean = false,
    ) = ActivePiece(
        "$index:1",
        index.toUInt(),
        1U,
        16_384U,
        ActivePieceStageView.REQUESTED,
        if (requested) listOf(IndexRange(0U, 1U)) else emptyList(),
        if (received) listOf(IndexRange(0U, 1U)) else emptyList(),
        emptyList(),
        "0",
        null,
    )
}

/*
 * Adapted from the author's earlier JSTorrent PieceMap.kt at commit
 * 0cad4dacf540f5be42ee53c4f1e1da27aa1b3685.
 */
package org.rstorrent.bootstrap.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp
import kotlin.math.ceil
import kotlin.math.min
import org.rstorrent.session.uniffi.ActivePiece
import org.rstorrent.session.uniffi.IndexRange

@Composable
fun PieceMap(
    piecesTotal: UInt,
    verified: List<IndexRange>,
    active: List<ActivePiece>,
    modifier: Modifier = Modifier,
) {
    val verifiedColor = MaterialTheme.colorScheme.primary
    val emptyColor = MaterialTheme.colorScheme.surfaceVariant
    val partialColor = Color(0xFFFF9800)
    val requestedColor = Color(0xFF00BCD4)
    val respondedColor = Color(0xFF4CAF50)
    val geometry =
        remember(piecesTotal) {
            val total = piecesTotal.toULong()
            val cells = min(total, MAX_RENDERED_CELLS.toULong()).toInt()
            val columns =
                when {
                    cells <= 10 -> cells
                    cells <= 50 -> min(cells, 25)
                    cells <= 200 -> min(cells, 40)
                    cells <= 1_000 -> 50
                    else -> 80
                }
            val rows = if (columns == 0) 0 else ceil(cells.toDouble() / columns).toInt()
            RenderGeometry(cells, columns, rows)
        }
    val height = (geometry.rows * 6 + 8).dp
    // Piece activity arrives several times a second. The cells are bucketed
    // once per update, not once per cell and active piece on every draw.
    val cells =
        remember(piecesTotal, verified, active) {
            pieceMapCells(piecesTotal, geometry.cells, verified, active)
        }

    Canvas(
        modifier =
            modifier
                .fillMaxWidth()
                .height(height)
                .padding(4.dp),
    ) {
        if (geometry.cells == 0 || geometry.columns == 0) return@Canvas
        val cellWidth = size.width / geometry.columns
        val cellHeight = min(cellWidth, 6.dp.toPx())
        val cellSize = Size((cellWidth - 2f).coerceAtLeast(1f), (cellHeight - 2f).coerceAtLeast(1f))
        for (cell in cells.indices) {
            val color =
                when (cells[cell]) {
                    PIECE_CELL_RESPONDED -> respondedColor
                    PIECE_CELL_REQUESTED -> requestedColor
                    PIECE_CELL_PARTIAL -> partialColor
                    PIECE_CELL_VERIFIED -> verifiedColor
                    else -> emptyColor
                }
            val column = cell % geometry.columns
            val row = cell / geometry.columns
            drawRect(
                color = color,
                topLeft = Offset(column * cellWidth + 1f, row * cellHeight + 1f),
                size = cellSize,
            )
        }
    }
}

internal const val PIECE_CELL_EMPTY: Byte = 0
internal const val PIECE_CELL_VERIFIED: Byte = 1
internal const val PIECE_CELL_PARTIAL: Byte = 2
internal const val PIECE_CELL_REQUESTED: Byte = 3
internal const val PIECE_CELL_RESPONDED: Byte = 4

/**
 * The state of each of [cells] map cells, where cell `i` covers the pieces
 * from `pieces * i / cells` up to the next cell's start. [verified] is in
 * ascending order. An active piece outranks verified pieces in its cell, and
 * the first active piece listed for a cell decides its state.
 */
internal fun pieceMapCells(
    pieces: UInt,
    cells: Int,
    verified: List<IndexRange>,
    active: List<ActivePiece>,
): ByteArray {
    val states = ByteArray(cells)
    if (cells == 0) return states
    var verifiedIndex = 0
    for (cell in 0 until cells) {
        val start = bucketStart(cell, cells, pieces)
        val end = bucketStart(cell + 1, cells, pieces)
        while (
            verifiedIndex < verified.size &&
            verified[verifiedIndex].endExclusive.toULong() <= start
        ) {
            verifiedIndex += 1
        }
        val range = verified.getOrNull(verifiedIndex)
        if (
            range != null &&
            range.start.toULong() < end &&
            range.endExclusive.toULong() > start
        ) {
            states[cell] = PIECE_CELL_VERIFIED
        }
    }
    val activeCells = BooleanArray(cells)
    for (piece in active) {
        val index = piece.pieceIndex.toULong()
        if (index >= pieces.toULong()) continue
        // There are never more cells than pieces, so one cell holds the piece.
        var cell = (index * cells.toULong() / pieces.toULong()).toInt()
        while (cell + 1 < cells && bucketStart(cell + 1, cells, pieces) <= index) cell += 1
        if (activeCells[cell]) continue
        activeCells[cell] = true
        states[cell] =
            when {
                piece.received.isNotEmpty() -> PIECE_CELL_RESPONDED
                piece.requested.isNotEmpty() -> PIECE_CELL_REQUESTED
                else -> PIECE_CELL_PARTIAL
            }
    }
    return states
}

private data class RenderGeometry(
    val cells: Int,
    val columns: Int,
    val rows: Int,
)

private fun bucketStart(
    cell: Int,
    cells: Int,
    pieces: UInt,
): ULong {
    if (cells == 0) return 0UL
    return pieces.toULong() * cell.toULong() / cells.toULong()
}

private const val MAX_RENDERED_CELLS = 4_000

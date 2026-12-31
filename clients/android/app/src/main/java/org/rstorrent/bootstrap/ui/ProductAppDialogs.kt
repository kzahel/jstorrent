@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package org.rstorrent.bootstrap.ui

import androidx.annotation.StringRes
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Snackbar
import androidx.compose.material3.SnackbarData
import androidx.compose.material3.SwipeToDismissBox
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberSwipeToDismissBoxState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.navigation.NavHostController
import androidx.navigation.compose.NavHost
import org.rstorrent.bootstrap.ProductDataResetPhase
import org.rstorrent.bootstrap.ProductDataResetState
import org.rstorrent.bootstrap.R
import org.rstorrent.bootstrap.ProductUiModel
import org.rstorrent.bootstrap.ExternalIntakeNoticeKind
import org.rstorrent.bootstrap.ExternalIntakePhase
import org.rstorrent.bootstrap.ExternalIntakePresentation
import org.rstorrent.session.uniffi.RemovalDataPolicy

@Composable
internal fun ProductDataResetDialog(
    reset: ProductDataResetState,
    onRetry: () -> Unit,
    onFinishKeepingFiles: () -> Unit,
    onDone: () -> Unit,
) {
    var confirmKeepRemaining by remember(reset.operationId) { mutableStateOf(false) }
    val failure = reset.failure
    val canKeepRemaining =
        failure != null &&
            reset.phase == ProductDataResetPhase.REMOVING_TORRENTS &&
            reset.deleteDataRequested &&
            !reset.downgradedToKeep
    AlertDialog(
        onDismissRequest = {},
        title = {
            Text(
                stringResource(
                    when {
                        reset.complete -> R.string.data_reset_complete_title
                        failure != null -> R.string.data_reset_failed_title
                        else -> R.string.data_reset_progress_title
                    },
                ),
            )
        },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                when {
                    reset.complete ->
                        Text(
                            stringResource(
                                when {
                                    reset.downgradedToKeep ->
                                        R.string.data_reset_complete_downgraded
                                    reset.deleteDataRequested ->
                                        R.string.data_reset_complete_deleted
                                    else -> R.string.data_reset_complete_kept
                                },
                            ),
                        )
                    failure != null -> {
                        Text(
                            if (reset.phase == null) {
                                stringResource(R.string.data_reset_invalid_journal)
                            } else {
                                stringResource(R.string.data_reset_failure_detail, failure.detail)
                            },
                        )
                        failure.torrentId?.let {
                            Text(
                                stringResource(R.string.data_reset_failure_torrent, it),
                                style = MaterialTheme.typography.bodySmall,
                                fontFamily = FontFamily.Monospace,
                            )
                        }
                        if (canKeepRemaining) {
                            Text(stringResource(R.string.data_reset_failure_keep_available))
                        }
                    }
                    else -> {
                        Text(dataResetPhaseText(reset.phase))
                        Text(
                            stringResource(
                                R.string.data_reset_progress_count,
                                reset.completedTorrents,
                                reset.totalTorrents,
                            ),
                        )
                    }
                }
            }
        },
        confirmButton = {
            when {
                reset.complete ->
                    TextButton(onClick = onDone) {
                        Text(stringResource(R.string.action_done))
                    }
                failure != null && reset.phase != null ->
                    TextButton(onClick = onRetry) {
                        Text(stringResource(R.string.action_retry))
                    }
            }
        },
        dismissButton = {
            if (canKeepRemaining) {
                TextButton(onClick = { confirmKeepRemaining = true }) {
                    Text(stringResource(R.string.action_finish_keep_remaining))
                }
            }
        },
    )
    if (confirmKeepRemaining) {
        AlertDialog(
            onDismissRequest = { confirmKeepRemaining = false },
            title = { Text(stringResource(R.string.data_reset_keep_remaining_title)) },
            text = { Text(stringResource(R.string.data_reset_keep_remaining_detail)) },
            confirmButton = {
                TextButton(
                    onClick = {
                        confirmKeepRemaining = false
                        onFinishKeepingFiles()
                    },
                ) {
                    Text(stringResource(R.string.action_finish_keep_remaining))
                }
            },
            dismissButton = {
                TextButton(onClick = { confirmKeepRemaining = false }) {
                    Text(stringResource(R.string.action_cancel))
                }
            },
        )
    }
}

@Composable
private fun dataResetPhaseText(phase: ProductDataResetPhase?): String =
    stringResource(
        when (phase) {
            ProductDataResetPhase.REMOVING_TORRENTS -> R.string.data_reset_phase_torrents
            null -> R.string.data_reset_phase_starting
            else -> R.string.data_reset_phase_finishing
        },
    )

@Composable
internal fun ExternalTorrentIntakeDialog(
    intake: ExternalIntakePresentation,
    storageRootReady: Boolean,
    repairRootId: String?,
    onSelectStorage: () -> Unit,
    onRepairStorage: (String) -> Unit,
    onConfirm: (Long) -> Unit,
    onRetry: (Long) -> Unit,
    onCancel: (Long) -> Unit,
    rootLabel: String,
    onChooseFiles: (Long) -> Unit,
) {
    AlertDialog(
        onDismissRequest = { onCancel(intake.intakeId) },
        title = { Text(stringResource(R.string.add_torrent_title)) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                intake.displayLabel?.let { Text(it) }
                if (storageRootReady) {
                    Text(
                        stringResource(R.string.file_selection_folder, rootLabel),
                        style = MaterialTheme.typography.bodySmall,
                    )
                } else {
                    Text(
                        stringResource(
                            if (repairRootId == null) {
                                R.string.intake_folder_required
                            } else {
                                R.string.intake_folder_repair_required
                            },
                        ),
                    )
                }
                when (intake.phase) {
                    ExternalIntakePhase.AWAITING_ROOT -> Unit
                    ExternalIntakePhase.SUBMITTING -> Text(stringResource(R.string.intake_adding))
                    ExternalIntakePhase.RETRYABLE_FAILURE ->
                        Text(stringResource(R.string.intake_retryable_failure))
                    else -> Unit
                }
            }
        },
        confirmButton = {
            if (!storageRootReady) {
                TextButton(
                    onClick = {
                        if (repairRootId == null) onSelectStorage()
                        else onRepairStorage(repairRootId)
                    },
                ) {
                    Text(
                        stringResource(
                            if (repairRootId == null) {
                                R.string.action_select_folder
                            } else {
                                R.string.action_repair_folder
                            },
                        ),
                    )
                }
            } else {
                TextButton(
                    onClick = {
                        if (intake.phase == ExternalIntakePhase.RETRYABLE_FAILURE) {
                            onRetry(intake.intakeId)
                        } else {
                            onConfirm(intake.intakeId)
                        }
                    },
                    enabled =
                        intake.phase in
                            setOf(
                                ExternalIntakePhase.PRESENTED,
                                ExternalIntakePhase.RETRYABLE_FAILURE,
                            ),
                ) {
                    Text(
                        if (intake.phase == ExternalIntakePhase.RETRYABLE_FAILURE) {
                            stringResource(R.string.action_retry)
                        } else {
                            stringResource(R.string.action_download_all)
                        },
                    )
                }
            }
        },
        dismissButton = {
            Row {
                TextButton(onClick = { onCancel(intake.intakeId) }) {
                    Text(stringResource(R.string.action_cancel))
                }
                if (intake.phase == ExternalIntakePhase.PRESENTED && storageRootReady) {
                    TextButton(onClick = { onChooseFiles(intake.intakeId) }) {
                        Text(stringResource(R.string.action_choose_files))
                    }
                }
            }
        },
    )
}

@Composable
internal fun externalIntakeNoticeText(kind: ExternalIntakeNoticeKind): String =
    when (kind) {
        ExternalIntakeNoticeKind.REJECTED -> stringResource(R.string.intake_rejected)
        ExternalIntakeNoticeKind.QUEUE_FULL -> stringResource(R.string.intake_queue_full)
        ExternalIntakeNoticeKind.ADDED -> stringResource(R.string.intake_added)
        ExternalIntakeNoticeKind.ALREADY_PRESENT -> stringResource(R.string.intake_already_present)
        ExternalIntakeNoticeKind.SELECTION_EXPANDED -> stringResource(R.string.intake_selection_updated)
        ExternalIntakeNoticeKind.TERMINAL_FAILURE -> stringResource(R.string.intake_terminal_failure)
    }

@Composable
internal fun RemoveTorrentsDialog(
    navController: NavHostController,
    model: ProductUiModel,
    host: ProductAppHost,
) {
    val targets = host.removeTargets
    if (targets.isEmpty()) return
    val actionable by model.actionable.collect()
    val remove = { policy: RemovalDataPolicy ->
        // A removal that was not sent keeps its dialog and its detail screen.
        if (model.performed { targets.forEach { removeTorrent(it, policy) } }) {
            // Deleting data can keep the torrent listed for a while, so leave
            // its detail now; the library shows the removal and any failure.
            val shown = navController.currentBackStackEntry?.arguments?.getString("torrentId")
            if (shown in targets) navController.popBackStack()
            host.removeTargets = emptySet()
        }
    }
    RemoveDialog(
        count = targets.size,
        enabled = actionable,
        onDismiss = { host.removeTargets = emptySet() },
        onKeep = { remove(RemovalDataPolicy.KEEP) },
        onDelete = { remove(RemovalDataPolicy.DELETE_DATA) },
    )
}

@Composable
internal fun CenterMessage(message: String) {
    Box(Modifier.fillMaxSize().padding(24.dp), contentAlignment = Alignment.Center) {
        Text(message, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@Composable
private fun RemoveDialog(
    count: Int,
    /** False while the removal has nowhere to go. */
    enabled: Boolean,
    onDismiss: () -> Unit,
    onKeep: () -> Unit,
    onDelete: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(pluralStringResource(R.plurals.remove_torrent_title, count, count)) },
        text = { Text(stringResource(R.string.remove_torrent_detail)) },
        confirmButton = {
            TextButton(enabled = enabled, onClick = onDelete) {
                Text(stringResource(R.string.action_delete_data))
            }
        },
        dismissButton = {
            Row {
                TextButton(onClick = onDismiss) { Text(stringResource(R.string.action_cancel)) }
                TextButton(enabled = enabled, onClick = onKeep) {
                    Text(stringResource(R.string.action_keep_data))
                }
            }
        },
    )
}

/**
 * Material snackbars cannot be swiped away on their own. A sideways swipe
 * dismisses this one, which also declines its action, and lets the next
 * queued message show at once.
 */
@Composable
internal fun SwipeableSnackbar(data: SnackbarData) {
    key(data) {
        SwipeToDismissBox(
            state = rememberSwipeToDismissBoxState(),
            backgroundContent = {},
            onDismiss = { data.dismiss() },
        ) {
            Snackbar(data)
        }
    }
}

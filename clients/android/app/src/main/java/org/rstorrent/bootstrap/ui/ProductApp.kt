@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package org.rstorrent.bootstrap.ui

import android.os.Build
import androidx.activity.compose.BackHandler
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.annotation.StringRes
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.clickable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.pager.HorizontalPager
import androidx.compose.foundation.pager.rememberPagerState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.ArrowBack
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Star
import androidx.compose.material.icons.outlined.Add
import androidx.compose.material.icons.outlined.Archive
import androidx.compose.material.icons.outlined.BatterySaver
import androidx.compose.material.icons.outlined.BugReport
import androidx.compose.material.icons.outlined.Folder
import androidx.compose.material.icons.outlined.History
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material.icons.outlined.Language
import androidx.compose.material.icons.outlined.MoreVert
import androidx.compose.material.icons.outlined.NetworkCheck
import androidx.compose.material.icons.outlined.Notifications
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material.icons.outlined.Speed
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.Checkbox
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SecondaryScrollableTabRow
import androidx.compose.material3.Snackbar
import androidx.compose.material3.SnackbarData
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.SnackbarResult
import androidx.compose.material3.SwipeToDismissBox
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Tab
import androidx.compose.material3.TabRowDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.rememberSwipeToDismissBoxState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.navigation.NavGraphBuilder
import androidx.navigation.NavHostController
import androidx.navigation.NavType
import androidx.navigation.compose.NavHost
import androidx.navigation.navArgument
import androidx.navigation.compose.currentBackStackEntryAsState
import androidx.navigation.compose.composable
import androidx.navigation.compose.rememberNavController
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch
import org.rstorrent.bootstrap.FILE_CATALOG_PAGE_ROWS
import org.rstorrent.bootstrap.ProductEngineService
import org.rstorrent.bootstrap.ProductDataResetPhase
import org.rstorrent.bootstrap.ProductDataResetState
import org.rstorrent.bootstrap.BuildConfig
import org.rstorrent.bootstrap.R
import org.rstorrent.bootstrap.ProductNotificationNavigation
import org.rstorrent.bootstrap.ProductNotificationPreference
import org.rstorrent.bootstrap.ProductFilesSlice
import org.rstorrent.bootstrap.ProductState
import org.rstorrent.bootstrap.ProductUiModel
import org.rstorrent.bootstrap.ShareLinkRequest
import org.rstorrent.bootstrap.ExternalIntakeNoticeKind
import org.rstorrent.bootstrap.ExternalIntakePhase
import org.rstorrent.bootstrap.ExternalIntakePresentation
import org.rstorrent.bootstrap.GlobalPresentation
import org.rstorrent.bootstrap.TorrentListNotice
import org.rstorrent.bootstrap.TorrentPresentation
import org.rstorrent.bootstrap.splitMagnetLinks
import org.rstorrent.bootstrap.fileShareRequest
import org.rstorrent.bootstrap.clientSettingsPatch
import org.rstorrent.bootstrap.seedStopLimits
import org.rstorrent.bootstrap.torrentSettingsPatch
import org.rstorrent.session.uniffi.DiagnosticCategory
import org.rstorrent.session.uniffi.DiagnosticProfile
import org.rstorrent.session.uniffi.DiagnosticSeverity
import org.rstorrent.session.uniffi.ClientSettings
import org.rstorrent.session.uniffi.ClientSettingsPatch
import org.rstorrent.session.uniffi.FilePriority
import org.rstorrent.session.uniffi.ProductFeedbackPreview
import org.rstorrent.session.uniffi.RemovalDataPolicy
import org.rstorrent.session.uniffi.SpeedRange
import org.rstorrent.session.uniffi.StorageRootAvailability
import org.rstorrent.session.uniffi.StorageSettingsSnapshot
import org.rstorrent.session.uniffi.TorrentOperationalState
import org.rstorrent.session.uniffi.TorrentSettingsPatch
import org.rstorrent.session.uniffi.TorrentView
import org.rstorrent.bootstrap.ProductAppLanguage
import java.util.Locale

/**
 * The product UI.
 *
 * [model] is the activity's state holder, with the service already attached
 * to it. Without one, a model scoped to this composition follows [service],
 * or presents [stateOverride] as a fixed state through the same slices.
 */
@Composable
fun ProductApp(
    service: ProductEngineService?,
    onSelectStorage: () -> Unit,
    onBrowseTorrent: (Boolean) -> Unit,
    notificationsGranted: Boolean,
    onRequestNotifications: () -> Unit,
    onOpenNotificationSettings: () -> Unit,
    onExportTorrentList: (() -> Unit)? = null,
    onImportTorrentList: (() -> Unit)? = null,
    onOpenFeedback: (Boolean, String) -> Unit = { _, _ -> },
    onPreviewFeedback: (suspend (Boolean) -> ProductFeedbackPreview?)? = null,
    onOpenPrivacy: () -> Unit = {},
    onConnectChromeExtension: (() -> Unit)? = null,
    onShutdown: (() -> Unit)? = null,
    themeMode: ProductThemeMode,
    dynamicColor: Boolean,
    onThemeMode: (ProductThemeMode) -> Unit,
    onDynamicColor: (Boolean) -> Unit,
    stateOverride: ProductState? = null,
    notificationNavigation: ProductNotificationNavigation? = null,
    onNotificationNavigationConsumed: (Long) -> Unit = {},
    onUpdateNotificationPreference: ((ProductNotificationPreference, Boolean) -> Unit)? = null,
    onBackgroundDownloads: ((Boolean) -> Unit)? = null,
    onKeepSeedingInBackground: ((Boolean) -> Unit)? = null,
    onUnmeteredNetworksOnly: ((Boolean) -> Unit)? = null,
    onUpdateClientSettings: ((ClientSettingsPatch) -> Unit)? = null,
    onUpdateTorrentSettings: ((String, TorrentSettingsPatch) -> Unit)? = null,
    onRepairStorage: (String) -> Unit = {},
    onConfirmExternalIntake: ((Long) -> Unit)? = null,
    onChooseExternalFiles: ((Long) -> Unit)? = null,
    onRetryExternalIntake: ((Long) -> Unit)? = null,
    onCancelExternalIntake: ((Long) -> Unit)? = null,
    onResetClientSettings: (() -> Unit)? = null,
    onClearAllData: ((Boolean) -> Unit)? = null,
    onRetryDataReset: (() -> Unit)? = null,
    onFinishDataResetKeepingFiles: (() -> Unit)? = null,
    onDismissCompletedDataReset: (() -> Unit)? = null,
    startDestination: PrimaryDestination = PrimaryDestination.TORRENTS,
    onPrimaryDestination: (PrimaryDestination) -> Unit = {},
    model: ProductUiModel? = null,
) {
    RstorrentTheme(mode = themeMode, dynamicColor = dynamicColor) {
        val ui = model ?: rememberProductUiModel(service, stateOverride)
        // Only the shell's own fields recompose this function; engine ticks
        // reach the screens through their own slices (Tactical 406).
        val state by ui.shell.collect()
        val snackbar = remember { SnackbarHostState() }
        val notificationScope = rememberCoroutineScope()
        val torrentSelection = rememberSaveable { mutableStateOf(emptySet<String>()) }
        val host = remember { ProductAppHost(torrentSelection) }
        // The navigation graph keeps this one host, so replace what it reads.
        host.onSelectStorage = onSelectStorage
        host.onRepairStorage = onRepairStorage
        host.onBrowseTorrent = onBrowseTorrent
        host.onOpenNotificationSettings = onOpenNotificationSettings
        host.onExportTorrentList = onExportTorrentList
        host.onImportTorrentList = onImportTorrentList
        host.onOpenFeedback = onOpenFeedback
        host.onPreviewFeedback = onPreviewFeedback
        host.onOpenPrivacy = onOpenPrivacy
        host.onConnectChromeExtension = onConnectChromeExtension
        host.onShutdown = onShutdown ?: { ui.act { shutdownFromUi() } }
        host.onNotificationNavigationConsumed = onNotificationNavigationConsumed
        host.onUpdateNotificationPreference =
            onUpdateNotificationPreference ?: { preference, enabled ->
                ui.act { setNotificationPreference(preference, enabled) }
            }
        host.onBackgroundDownloads =
            onBackgroundDownloads ?: { ui.act { setBackgroundDownloadsEnabled(it) } }
        host.onKeepSeedingInBackground =
            onKeepSeedingInBackground ?: { ui.act { setKeepSeedingInBackground(it) } }
        host.onUnmeteredNetworksOnly =
            onUnmeteredNetworksOnly ?: { ui.act { setUnmeteredNetworksOnly(it) } }
        host.onThemeMode = onThemeMode
        host.onDynamicColor = onDynamicColor
        host.onUpdateClientSettings =
            onUpdateClientSettings ?: { ui.act { updateClientSettings(it) } }
        host.onUpdateTorrentSettings =
            onUpdateTorrentSettings ?: { torrentId, patch ->
                ui.act { updateTorrentSettings(torrentId, patch) }
            }
        host.onResetClientSettings = onResetClientSettings ?: { ui.act { resetClientSettings() } }
        host.onClearAllData = onClearAllData ?: { ui.act { clearAllData(it) } }
        host.onMessage = { message ->
            notificationScope.launch {
                snackbar.currentSnackbarData?.dismiss()
                snackbar.showSnackbar(
                    message,
                    withDismissAction = true,
                    duration = SnackbarDuration.Long,
                )
            }
        }
        host.onNotice = { message -> notificationScope.launch { snackbar.showSnackbar(message) } }
        host.onUndoableAction = { message, undoLabel, undo ->
            notificationScope.launch {
                snackbar.currentSnackbarData?.dismiss()
                val result =
                    snackbar.showSnackbar(
                        message,
                        actionLabel = undoLabel,
                        duration = SnackbarDuration.Long,
                    )
                if (result == SnackbarResult.ActionPerformed) undo()
            }
        }
        host.notificationsGranted = notificationsGranted
        host.themeMode = themeMode
        host.dynamicColor = dynamicColor
        host.notificationNavigation = notificationNavigation
        host.canExportTorrentList = onExportTorrentList != null
        host.canImportTorrentList = onImportTorrentList != null
        host.canConnectChromeExtension = onConnectChromeExtension != null
        host.lifecycleControlsProvided =
            onBackgroundDownloads != null || onKeepSeedingInBackground != null
        host.dataManagementProvided = onResetClientSettings != null || onClearAllData != null

        val pendingSelection = state.pendingSelection?.torrent
        val externalIntakeNotice =
            state.externalIntakeNotice?.let { externalIntakeNoticeText(it.kind) }
        PresentationLease(
            model = ui,
            request = pendingSelection?.torrentId,
            present = { leased, torrentId ->
                if (torrentId == null) {
                    leased.clearPendingFileSelection()
                } else {
                    leased.presentPendingFileSelection(torrentId, 0U)
                }
            },
            release = { it.clearPendingFileSelection() },
        )
        LaunchedEffect(state.externalIntakeNotice?.sequence, externalIntakeNotice) {
            externalIntakeNotice?.let { snackbar.showSnackbar(it) }
        }
        val resources = LocalResources.current
        val restoreLabel = stringResource(R.string.action_restore)
        LaunchedEffect(state.alreadyPresentNotice?.sequence) {
            val notice = state.alreadyPresentNotice ?: return@LaunchedEffect
            // Consume the notice so a recreated UI does not show it again.
            ui.act { clearAlreadyPresentNotice(notice.sequence) }
            notificationScope.launch {
                snackbar.currentSnackbarData?.dismiss()
                val archived = notice.archivedTorrentIds
                if (archived.isEmpty()) {
                    snackbar.showSnackbar(
                        resources.getQuantityString(
                            R.plurals.add_already_present_count,
                            notice.count,
                            notice.count,
                        ),
                    )
                    return@launch
                }
                val result =
                    snackbar.showSnackbar(
                        resources.getQuantityString(
                            R.plurals.add_already_archived_count,
                            archived.size,
                            archived.size,
                        ),
                        actionLabel = restoreLabel,
                        duration = SnackbarDuration.Long,
                    )
                if (result == SnackbarResult.ActionPerformed) {
                    // The service bound when Restore is tapped, not when the notice came.
                    ui.act {
                        restoreArchive(
                            archived,
                            resume = if (notice.resumeOnRestore) archived else emptyList(),
                        )
                    }
                }
            }
        }
        val torrentListNotice = state.torrentListNotice
        val torrentListMessage = torrentListNotice?.let { torrentListNoticeText(it) }
        LaunchedEffect(torrentListNotice?.sequence, torrentListMessage) {
            // Summaries stay until their dialog is dismissed; messages show once.
            val message = torrentListMessage ?: return@LaunchedEffect
            torrentListNotice?.sequence?.let { sequence -> ui.act { clearTorrentListNotice(sequence) } }
            notificationScope.launch {
                snackbar.currentSnackbarData?.dismiss()
                snackbar.showSnackbar(
                    message,
                    withDismissAction = true,
                    duration = SnackbarDuration.Long,
                )
            }
        }
        LaunchedEffect(state.torrentCommandFailure?.sequence) {
            val failure = state.torrentCommandFailure ?: return@LaunchedEffect
            // Consume the failure so a recreated UI does not show it again.
            ui.act { clearTorrentCommandFailure(failure.sequence) }
            notificationScope.launch {
                // Replace a shown failure instead of queueing behind it.
                snackbar.currentSnackbarData?.dismiss()
                snackbar.showSnackbar(
                    failure.detail,
                    withDismissAction = true,
                    duration = SnackbarDuration.Long,
                )
            }
        }
        val navController = rememberNavController()
        // Torrents is always the graph's start; a remembered Library opens
        // once at launch, not again when the activity is recreated.
        var initialDestinationShown by rememberSaveable { mutableStateOf(false) }
        LaunchedEffect(Unit) {
            if (initialDestinationShown) return@LaunchedEffect
            initialDestinationShown = true
            if (startDestination != PrimaryDestination.TORRENTS) {
                navController.showPrimary(startDestination)
            }
        }
        ProductScreens(navController, ui, host, snackbar, onPrimaryDestination)
        state.productSummary
            ?.takeIf { it.disclosureVersion < 1U }
            ?.let {
                var statisticsEnabled by rememberSaveable { mutableStateOf(true) }
                AlertDialog(
                    onDismissRequest = {},
                    title = { Text(stringResource(R.string.product_statistics_disclosure_title)) },
                    text = {
                        Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                            Text(stringResource(R.string.product_statistics_disclosure_detail))
                            Row(
                                verticalAlignment = Alignment.CenterVertically,
                                modifier =
                                    Modifier.fillMaxWidth()
                                        .clickable { statisticsEnabled = !statisticsEnabled }
                                        .semantics(mergeDescendants = true) { role = Role.Checkbox },
                            ) {
                                Checkbox(
                                    checked = statisticsEnabled,
                                    onCheckedChange = { statisticsEnabled = it },
                                )
                                Text(stringResource(R.string.product_statistics_first_use_include))
                            }
                        }
                    },
                    confirmButton = {
                        TextButton(
                            enabled = state.connected,
                            onClick = { ui.act { acknowledgeProductDisclosure(statisticsEnabled) } },
                        ) {
                            Text(stringResource(R.string.action_save_continue))
                        }
                    },
                    dismissButton = {
                        TextButton(onClick = onOpenPrivacy) {
                            Text(stringResource(R.string.action_privacy_policy))
                        }
                    },
                )
            }
        state.externalIntake
            ?.takeIf { pendingSelection == null && state.dataReset == null }
            ?.let { intake ->
            // The dialog follows the intake's own state, so a command that
            // found no service leaves it as it was.
            val confirm: (Long) -> Unit =
                onConfirmExternalIntake ?: {
                    ui.act { confirmExternalIntake(it, awaitFileSelection = false) }
                }
            val chooseFiles: (Long) -> Unit =
                onChooseExternalFiles ?: {
                    ui.act { confirmExternalIntake(it, awaitFileSelection = true) }
                }
            val retry: (Long) -> Unit =
                onRetryExternalIntake ?: { ui.act { retryExternalIntake(it) } }
            val cancel: (Long) -> Unit =
                onCancelExternalIntake ?: { ui.act { cancelExternalIntake(it) } }
            ExternalTorrentIntakeDialog(
                intake = intake,
                storageRootReady = state.storageRootReady,
                repairRootId = state.storage?.defaultRoot,
                onSelectStorage = onSelectStorage,
                onRepairStorage = onRepairStorage,
                onConfirm = confirm,
                rootLabel = state.storageRootLabel ?: stringResource(R.string.download_folder),
                onChooseFiles = chooseFiles,
                onRetry = retry,
                onCancel = cancel,
            )
        }
        state.pendingSelection?.takeIf {
            state.dataReset == null && state.quickAddsInFlight == 0 &&
                state.externalIntake?.phase != ExternalIntakePhase.SUBMITTING
        }?.let { pending ->
            val torrent = pending.torrent
            val root = state.storage?.roots?.singleOrNull { it.rootId == torrent.storageRoot }
            val rootReady =
                root?.availability == StorageRootAvailability.AVAILABLE &&
                    (root.rootId != state.storage?.defaultRoot || state.storageRootReady)
            // The selection's own page: an open Files tab holds another lease
            // on the same torrent and may be at a different page.
            val files by
                remember(ui, torrent.torrentId) { ui.pendingSelectionFiles(torrent.torrentId) }
                    .collect()
            PendingFileSelectionDialog(
                torrent = torrent,
                files = files,
                rootLabel = root?.label ?: state.storageRootLabel ?: stringResource(R.string.download_folder),
                rootReady = rootReady,
                queuedCount = pending.queuedCount,
                error = state.error?.let { productErrorText(it) },
                onPage = { offset -> ui.act { presentPendingFileSelection(torrent.torrentId, offset) } },
                onRepairRoot = {
                    if (root == null) onSelectStorage() else onRepairStorage(root.rootId)
                },
                onConfirm = { draft, disableFuture ->
                    torrent.fileCatalogId?.let { catalogId ->
                        ui.act {
                            confirmPendingFileSelection(
                                torrent.torrentId,
                                catalogId,
                                draft.base,
                                draft.compactOverrides(),
                                disableFuture,
                            )
                        }
                    }
                },
                onDownloadAll = { disableFuture ->
                    ui.act { downloadAllPendingAdd(torrent.torrentId, disableFuture) }
                },
                onCancel = { ui.act { cancelPendingAdd(torrent.torrentId) } },
            )
        }
        // Shown after any file choices the added torrents asked for.
        (torrentListNotice as? TorrentListNotice.Summary)
            ?.takeIf {
                pendingSelection == null && state.dataReset == null && state.externalIntake == null
            }?.let { notice ->
                TorrentAddSummaryDialog(
                    summary = notice.summary,
                    onDismiss = { ui.act { clearTorrentListNotice(notice.sequence) } },
                )
            }
        state.companionPairing?.takeIf { state.dataReset == null }?.let { pairing ->
            AlertDialog(
                onDismissRequest = {},
                title = { Text(stringResource(R.string.pairing_title)) },
                text = {
                    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text(pairing.extensionName)
                        Text(
                            stringResource(
                                R.string.pairing_identifiers,
                                pairing.extensionId,
                                pairing.installationId,
                            ),
                            style = MaterialTheme.typography.bodySmall,
                            fontFamily = FontFamily.Monospace,
                        )
                    }
                },
                confirmButton = {
                    TextButton(
                        onClick = { ui.act { approveCompanionPairing(pairing.requestId) } },
                    ) {
                        Text(stringResource(R.string.action_approve))
                    }
                },
                dismissButton = {
                    TextButton(
                        onClick = { ui.act { rejectCompanionPairing(pairing.requestId) } },
                    ) {
                        Text(stringResource(R.string.action_reject))
                    }
                },
            )
        }
        state.dataReset?.let { reset ->
            val retry: () -> Unit = onRetryDataReset ?: { ui.act { retryDataReset() } }
            val finishKeepingFiles: () -> Unit =
                onFinishDataResetKeepingFiles ?: {
                    ui.act { finishDataResetKeepingRemainingFiles() }
                }
            val done: () -> Unit =
                onDismissCompletedDataReset ?: { ui.act { dismissCompletedDataReset() } }
            ProductDataResetDialog(
                reset = reset,
                onRetry = retry,
                onFinishKeepingFiles = finishKeepingFiles,
                onDone = done,
            )
        }
    }
}

/**
 * A model for a composition that was given none. A fixed state is derived
 * inline so that a change is presented without waiting on another thread.
 */
@Composable
private fun rememberProductUiModel(
    service: ProductEngineService?,
    stateOverride: ProductState?,
): ProductUiModel {
    val fixed = stateOverride != null
    val model =
        remember(fixed) {
            ProductUiModel(if (fixed) Dispatchers.Unconfined else Dispatchers.Default)
        }
    DisposableEffect(model) { onDispose { model.close() } }
    if (stateOverride != null) {
        val source =
            remember(model) {
                MutableStateFlow(stateOverride).also(model::followFixed)
            }
        SideEffect { source.value = stateOverride }
    } else {
        // The activity attaches its own model before composing; this one
        // follows the service from the first applied frame.
        DisposableEffect(model, service) {
            model.attach(service)
            onDispose {}
        }
    }
    return model
}

/**
 * What the screens need from the activity. One instance lives as long as the
 * app content, so the navigation graph captures it and is built once
 * (Tactical 406). Callbacks are replaced in place and the latest is the one
 * invoked; values that change what a screen shows are snapshot state.
 */
@Stable
internal class ProductAppHost(
    torrentSelection: MutableState<Set<String>>,
) {
    var onSelectStorage: () -> Unit = {}
    var onRepairStorage: (String) -> Unit = {}
    var onBrowseTorrent: (Boolean) -> Unit = {}
    var onOpenNotificationSettings: () -> Unit = {}
    var onExportTorrentList: (() -> Unit)? = null
    var onImportTorrentList: (() -> Unit)? = null
    var onOpenFeedback: (Boolean, String) -> Unit = { _, _ -> }
    var onPreviewFeedback: (suspend (Boolean) -> ProductFeedbackPreview?)? = null
    var onOpenPrivacy: () -> Unit = {}
    var onConnectChromeExtension: (() -> Unit)? = null
    var onShutdown: () -> Unit = {}
    var onNotificationNavigationConsumed: (Long) -> Unit = {}
    var onUpdateNotificationPreference: (ProductNotificationPreference, Boolean) -> Unit = { _, _ -> }
    var onBackgroundDownloads: (Boolean) -> Unit = {}
    var onKeepSeedingInBackground: (Boolean) -> Unit = {}
    var onUnmeteredNetworksOnly: (Boolean) -> Unit = {}
    var onThemeMode: (ProductThemeMode) -> Unit = {}
    var onDynamicColor: (Boolean) -> Unit = {}
    var onUpdateClientSettings: (ClientSettingsPatch) -> Unit = {}
    var onUpdateTorrentSettings: (String, TorrentSettingsPatch) -> Unit = { _, _ -> }
    var onResetClientSettings: () -> Unit = {}
    var onClearAllData: (Boolean) -> Unit = {}

    /** Replaces a shown message; the user can dismiss it. */
    var onMessage: (String) -> Unit = {}

    /** Queues behind a shown message. */
    var onNotice: (String) -> Unit = {}
    var onUndoableAction: (message: String, undoLabel: String, undo: () -> Unit) -> Unit = { _, _, _ -> }

    var notificationsGranted by mutableStateOf(false)
    var themeMode by mutableStateOf(ProductThemeMode.SYSTEM)
    var dynamicColor by mutableStateOf(true)
    var notificationNavigation by mutableStateOf<ProductNotificationNavigation?>(null)
    var canExportTorrentList by mutableStateOf(false)
    var canImportTorrentList by mutableStateOf(false)
    var canConnectChromeExtension by mutableStateOf(false)

    /** The activity handles these itself, so they work without a bound service. */
    var lifecycleControlsProvided by mutableStateOf(false)
    var dataManagementProvided by mutableStateOf(false)

    /**
     * The Torrents selection. The primary navigation reads it too, so the
     * selection bar and the navigation swap in the same frame.
     */
    var torrentSelection by torrentSelection

    /** Torrents whose removal is being confirmed. */
    var removeTargets by mutableStateOf(emptySet<String>())
}

/** The screens inside the primary navigation, with the snackbar above the bar. */
@Composable
private fun ProductScreens(
    navController: NavHostController,
    model: ProductUiModel,
    host: ProductAppHost,
    snackbar: SnackbarHostState,
    onPrimaryDestination: (PrimaryDestination) -> Unit,
) {
    val entry by navController.currentBackStackEntryAsState()
    val primary = PrimaryDestination.forRoute(entry?.destination?.route)
    val currentOnPrimaryDestination by rememberUpdatedState(onPrimaryDestination)
    LaunchedEffect(primary) { primary?.let(currentOnPrimaryDestination) }
    // The selection bar replaces the primary navigation while it is shown.
    val navigation =
        primary?.takeUnless {
            it == PrimaryDestination.TORRENTS && host.torrentSelection.isNotEmpty()
        }
    PrimaryNavigationScaffold(navigation, onSelect = { navController.showPrimary(it) }) {
        Surface(modifier = Modifier.fillMaxSize()) {
            ProductNavHost(navController, model, host)
        }
        SnackbarHost(
            hostState = snackbar,
            modifier = Modifier.align(Alignment.BottomCenter),
        ) { data -> SwipeableSnackbar(data) }
    }
}

@Composable
private fun ProductDataResetDialog(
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
private fun ExternalTorrentIntakeDialog(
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
private fun externalIntakeNoticeText(kind: ExternalIntakeNoticeKind): String =
    when (kind) {
        ExternalIntakeNoticeKind.REJECTED -> stringResource(R.string.intake_rejected)
        ExternalIntakeNoticeKind.QUEUE_FULL -> stringResource(R.string.intake_queue_full)
        ExternalIntakeNoticeKind.ADDED -> stringResource(R.string.intake_added)
        ExternalIntakeNoticeKind.ALREADY_PRESENT -> stringResource(R.string.intake_already_present)
        ExternalIntakeNoticeKind.SELECTION_EXPANDED -> stringResource(R.string.intake_selection_updated)
        ExternalIntakeNoticeKind.TERMINAL_FAILURE -> stringResource(R.string.intake_terminal_failure)
    }

@Composable
private fun ProductNavHost(
    navController: NavHostController,
    model: ProductUiModel,
    host: ProductAppHost,
) {
    // The graph captures only these three stable objects, so it is built once
    // and no engine tick rebuilds it; each route reads its own slices.
    val graph: NavGraphBuilder.() -> Unit =
        remember(navController, model, host) { { productGraph(navController, model, host) } }
    // Screens change at once: the default 700 ms fade also left the leaving
    // screen on top to take the touches meant for the one below.
    NavHost(
        navController = navController,
        startDestination = ProductRoutes.TORRENTS,
        modifier = Modifier.fillMaxSize(),
        enterTransition = { EnterTransition.None },
        exitTransition = { ExitTransition.None },
        popEnterTransition = { EnterTransition.None },
        popExitTransition = { ExitTransition.None },
        builder = graph,
    )
    ProductNavigationEffects(navController, model, host)
    RemoveTorrentsDialog(navController, model, host)
}

private fun NavGraphBuilder.productGraph(
    navController: NavHostController,
    model: ProductUiModel,
    host: ProductAppHost,
) {
    composable(ProductRoutes.MEDIA_LIBRARY) { LibraryRoute(navController, model, host) }
    composable(ProductRoutes.TORRENTS) { TorrentsRoute(navController, model, host) }
    composable(
        ProductRoutes.DETAIL,
        arguments =
            listOf(
                navArgument("file") {
                    type = NavType.StringType
                    nullable = true
                    defaultValue = null
                },
            ),
    ) { entry ->
        val torrentId = requireNotNull(entry.arguments?.getString("torrentId"))
        val focusFile = entry.arguments?.getString("file")?.toUIntOrNull()
        // A notification can swap the torrent under the same entry.
        key(torrentId) {
            TorrentDetailRoute(torrentId, focusFile, entry.id, navController, model, host)
        }
    }
    composable(ProductRoutes.SPEED) { SpeedRoute(navController, model) }
    composable(ProductRoutes.DHT) { DhtRoute(navController, model) }
    composable(ProductRoutes.LOGS) { LogsShell(model, navController::popBackStack) }
    composable(ProductRoutes.SETTINGS) { SettingsHub(navController) }
    composable(ProductRoutes.SETTINGS_STORAGE) { StorageSettingsRoute(navController, model, host) }
    composable(ProductRoutes.SETTINGS_SPEED) { SpeedLimitSettingsRoute(navController, model, host) }
    composable(ProductRoutes.SETTINGS_NOTIFICATIONS) {
        NotificationSettingsRoute(navController, model, host)
    }
    composable(ProductRoutes.SETTINGS_NETWORK) { NetworkSettingsRoute(navController, model, host) }
    composable(ProductRoutes.SETTINGS_POWER) { PowerSettingsRoute(navController, model, host) }
    composable(ProductRoutes.SETTINGS_LANGUAGE) { LanguageSettingsRoute(navController) }
    composable(ProductRoutes.SETTINGS_ADVANCED) { AdvancedSettingsRoute(navController, model, host) }
}

/** Navigation that the state asks for: a tapped notification, an add from another app. */
@Composable
private fun ProductNavigationEffects(
    navController: NavHostController,
    model: ProductUiModel,
    host: ProductAppHost,
) {
    // A notification can open the app before its service is bound again.
    // Until the bound service's own torrent list has loaded, the state shown
    // is one kept from before, and a target judged against it could be
    // reported missing while it exists. Keyed on this, the effect runs again
    // once the live list is in.
    val sessionLoaded by model.sessionLoaded.collect()
    val externalIntakeId by model.externalIntakeId.collect()
    val notificationNavigation = host.notificationNavigation
    val torrentMissingMessage = stringResource(R.string.notification_torrent_missing)
    val folderMissingMessage = stringResource(R.string.notification_folder_missing)
    LaunchedEffect(
        notificationNavigation?.sequence,
        sessionLoaded,
        torrentMissingMessage,
        folderMissingMessage,
    ) {
        val target = notificationNavigation ?: return@LaunchedEffect
        if (!sessionLoaded) return@LaunchedEffect
        val state = model.state
        when (target) {
            is ProductNotificationNavigation.Torrent -> {
                if (target.torrentId in state.torrents) {
                    navController.navigate(ProductRoutes.detail(target.torrentId)) {
                        launchSingleTop = true
                    }
                } else {
                    navController.showPrimary(PrimaryDestination.TORRENTS, restoreState = false)
                    host.onNotice(torrentMissingMessage)
                }
            }
            is ProductNotificationNavigation.StorageRepair -> {
                navController.navigate(ProductRoutes.SETTINGS_STORAGE) { launchSingleTop = true }
                if (
                    target.rootId != null &&
                    state.storage?.roots?.none { it.rootId == target.rootId } == true
                ) {
                    host.onNotice(folderMissingMessage)
                }
            }
        }
        host.onNotificationNavigationConsumed(target.sequence)
    }
    LaunchedEffect(externalIntakeId) {
        if (externalIntakeId != null) {
            navController.showPrimary(PrimaryDestination.TORRENTS, restoreState = false)
        }
    }
}

@Composable
private fun RemoveTorrentsDialog(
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

/**
 * Sends a command whose caller then presents it as done: closes a dialog,
 * leaves a screen, offers an undo. False when no service took it. A fixed
 * state has no service to refuse, so its command counts as sent.
 */
private inline fun ProductUiModel.performed(action: ProductEngineService.() -> Unit): Boolean =
    act(action) || presentsFixedState

/** Returns whether the add was sent. */
private fun addMagnet(
    model: ProductUiModel,
    text: String,
    chooseFiles: Boolean,
): Boolean {
    val magnets = splitMagnetLinks(text)
    return model.performed {
        if (magnets.size <= 1) {
            addMagnet(
                text,
                startContent = true,
                awaitFileSelection = chooseFiles,
                downloadAll = !chooseFiles,
            )
        } else {
            addMagnets(
                magnets,
                startContent = true,
                awaitFileSelection = chooseFiles,
                downloadAll = !chooseFiles,
                summarize = true,
            )
        }
    }
}

private fun browseTorrent(
    model: ProductUiModel,
    host: ProductAppHost,
) {
    host.onBrowseTorrent(model.state.storage?.showFileSelection ?: true)
}

/** Debug builds only: public sample torrents for manual testing. */
private fun testTorrentAdder(model: ProductUiModel): ((List<TestTorrent>) -> Unit)? =
    if (BuildConfig.DEBUG) {
        { torrents ->
            // Follow the file selection setting like any other add.
            val chooseFiles = model.state.storage?.showFileSelection ?: true
            model.act {
                addMagnets(
                    torrents.map { it.magnet },
                    awaitFileSelection = chooseFiles,
                    downloadAll = !chooseFiles,
                )
            }
        }
    } else {
        null
    }

private fun shareTorrent(
    model: ProductUiModel,
    share: (ShareLinkRequest, ShareMode) -> Unit,
    torrentId: String,
    mode: ShareMode,
) {
    model.state.torrents[torrentId]?.let { share(torrentShareRequest(it), mode) }
}

/**
 * Android confirms clipboard writes itself; a copy for one private torrent
 * also says the link only works for members of its tracker.
 */
private fun privateCopyNotice(
    model: ProductUiModel,
    host: ProductAppHost,
    torrentIds: List<String>,
    message: String,
): (() -> Unit)? =
    torrentIds.singleOrNull()
        ?.let { model.state.torrents[it] }
        ?.takeIf(TorrentView::privateTorrent)
        ?.let { { host.onMessage(message) } }

@Composable
private fun LibraryRoute(
    navController: NavHostController,
    model: ProductUiModel,
    host: ProductAppHost,
) {
    var addOpen by rememberSaveable { mutableStateOf(false) }
    MediaLibraryScreen(
        model = model,
        onOpenTorrent = { navController.navigate(ProductRoutes.detail(it)) },
        onShowInTorrent = {
            navController.navigate(ProductRoutes.detail(it.torrentId, it.fileIndex))
        },
        onPlay = { model.act { playLibraryMedia(it) } },
        onOpenWith = { model.act { openLibraryMedia(it) } },
        onOpenFolder = { model.act { openLibraryFolder(it) } },
        onAdd = { addOpen = true },
        onPause = { model.act { pause(it) } },
        onResume = { model.act { resume(it) } },
        onSelectStorage = { host.onSelectStorage() },
        onAddTestTorrents = remember(model) { testTorrentAdder(model) },
        onSpeed = { navController.navigate(ProductRoutes.SPEED) },
        onDht = { navController.navigate(ProductRoutes.DHT) },
        onLogs = { navController.navigate(ProductRoutes.LOGS) },
        onSettings = { navController.navigate(ProductRoutes.SETTINGS) },
        onShutdown = { host.onShutdown() },
    )
    if (addOpen) {
        val ready by model.ready.collect()
        val actionable by model.actionable.collect()
        AddTorrentDialog(
            enabled = ready && actionable,
            onDismiss = { addOpen = false },
            onAddMagnet = { magnet, chooseFiles ->
                if (addMagnet(model, magnet, chooseFiles)) addOpen = false
            },
            onBrowse = {
                addOpen = false
                browseTorrent(model, host)
            },
        )
    }
}

@Composable
private fun TorrentsRoute(
    navController: NavHostController,
    model: ProductUiModel,
    host: ProductAppHost,
) {
    val resources = LocalResources.current
    val undoLabel = stringResource(R.string.action_undo)
    val privateMagnetCopied = stringResource(R.string.copied_private_magnet)
    val share = rememberShareFlow(model) { host.onMessage(it) }
    TorrentsScreen(
        model = model,
        selection = host.torrentSelection,
        onSelectionChange = { host.torrentSelection = it },
        notificationsGranted = host.notificationsGranted,
        onEnableBackgroundDownloads = { host.onBackgroundDownloads(true) },
        backgroundControlsEnabled = lifecycleControlsEnabled(model, host),
        onSelectStorage = { host.onSelectStorage() },
        onRepairStorage = { host.onRepairStorage(it) },
        onOpenTorrent = { navController.navigate(ProductRoutes.detail(it)) },
        onAddMagnet = { text, chooseFiles -> addMagnet(model, text, chooseFiles) },
        onBrowseTorrent = { browseTorrent(model, host) },
        onAddTestTorrents = remember(model) { testTorrentAdder(model) },
        onPause = { model.act { pause(it) } },
        onResume = { model.act { resume(it) } },
        onMoveTop = { model.act { moveDownloadsToTop(it) } },
        onMoveBottom = { model.act { moveDownloadsToBottom(it) } },
        onForceRecheck = { model.act { forceRecheck(it) } },
        onCopyMagnets = { ids ->
            model.act { copyMagnets(ids, privateCopyNotice(model, host, ids, privateMagnetCopied)) }
        },
        onCopyShareLink = { shareTorrent(model, share, it, ShareMode.COPY) },
        onShareLink = { shareTorrent(model, share, it, ShareMode.SEND) },
        onShowQrCode = { shareTorrent(model, share, it, ShareMode.PANEL) },
        onArchive = { ids ->
            // Archiving pauses; undo resumes the torrents that were running.
            val torrents = model.state.torrents
            val wasRunning = ids.filter { torrents[it]?.runningBeforeArchive() == true }
            // Only a command that was sent is announced and can be undone.
            val sent = model.performed { archive(ids) }
            if (sent) {
                // Undo reaches the service bound when it is tapped.
                host.onUndoableAction(
                    resources.getQuantityString(R.plurals.library_archived_count, ids.size, ids.size),
                    undoLabel,
                ) { model.act { restoreArchive(ids, resume = wasRunning) } }
            }
            sent
        },
        onRestore = { ids ->
            val sent = model.performed { restoreArchive(ids) }
            if (sent) {
                host.onUndoableAction(
                    resources.getQuantityString(R.plurals.library_restored_count, ids.size, ids.size),
                    undoLabel,
                ) { model.act { archive(ids) } }
            }
            sent
        },
        onRemove = { host.removeTargets = it },
        onSpeed = { navController.navigate(ProductRoutes.SPEED) },
        onDht = { navController.navigate(ProductRoutes.DHT) },
        onLogs = { navController.navigate(ProductRoutes.LOGS) },
        onSettings = { navController.navigate(ProductRoutes.SETTINGS) },
        onShutdown = { host.onShutdown() },
    )
}

/** Background controls work through a bound service or the activity's own handlers. */
@Composable
private fun lifecycleControlsEnabled(
    model: ProductUiModel,
    host: ProductAppHost,
): Boolean {
    val connected by model.connected.collect()
    return connected || host.lifecycleControlsProvided
}

@Composable
private fun TorrentDetailRoute(
    torrentId: String,
    focusFile: UInt?,
    ownerToken: String,
    navController: NavHostController,
    model: ProductUiModel,
    host: ProductAppHost,
) {
    val detail by remember(model, torrentId) { model.torrent(torrentId) }.collect()
    val torrent = detail.torrent
    // The service is replaced when the activity returns after a lifecycle
    // stop; select on each one.
    val service by model.service.collectAsState()
    LaunchedEffect(torrentId, service) { service?.selectTorrent(torrentId) }
    // Leave once the loaded library no longer has this torrent, however
    // it was removed. Skip while not loaded so a reconnect stays here.
    LaunchedEffect(detail.gone) {
        if (detail.gone) navController.popBackStack(ProductRoutes.DETAIL, inclusive = true)
    }
    val privateMagnetCopied = stringResource(R.string.copied_private_magnet)
    val share = rememberShareFlow(model) { host.onMessage(it) }
    TorrentDetailScreen(
        model = model,
        torrentId = torrentId,
        ownerToken = ownerToken,
        focusFile = focusFile,
        torrent = torrent,
        onBack = navController::popBackStack,
        onPause = { model.act { pause(torrentId) } },
        onResume = { model.act { resume(torrentId) } },
        onForceRecheck = { model.act { forceRecheck(torrentId) } },
        onMoveTop = { model.act { moveDownloadToTop(torrentId) } },
        onMoveBottom = { model.act { moveDownloadToBottom(torrentId) } },
        onArchive = { model.act { archive(listOf(torrentId)) } },
        onRestore = { model.act { restoreArchive(listOf(torrentId)) } },
        onRemove = { host.removeTargets = setOf(torrentId) },
        onCopyMagnet = {
            model.act {
                copyMagnets(
                    listOf(torrentId),
                    privateCopyNotice(model, host, listOf(torrentId), privateMagnetCopied),
                )
            }
        },
        onCopyShareLink = { shareTorrent(model, share, torrentId, ShareMode.COPY) },
        onShareLink = { shareTorrent(model, share, torrentId, ShareMode.SEND) },
        onShowQrCode = { shareTorrent(model, share, torrentId, ShareMode.PANEL) },
        onShareFiles = { files ->
            torrent?.let {
                fileShareRequest(
                    torrentId,
                    torrentPresentationName(it),
                    it.privateTorrent,
                    files,
                )
            }?.let { share(it, ShareMode.PANEL) }
        },
        onTransferLimits = { host.onUpdateTorrentSettings(torrentId, it) },
        onSpeed = { navController.navigate(ProductRoutes.SPEED) },
        onDht = { navController.navigate(ProductRoutes.DHT) },
        onLogs = { navController.navigate(ProductRoutes.LOGS) },
        onSettings = { navController.navigate(ProductRoutes.SETTINGS) },
        onFileSafetyOverride = { file, allowed ->
            model.act { setFileSafetyOverride(torrentId, listOf(file.fileIndex), allowed) }
        },
        onSetFilePriority = { files, priority ->
            model.act { setFilePriority(torrentId, files.map { it.fileIndex }, priority) }
        },
        onDownloadFile = { files ->
            model.act { downloadFilesNow(torrentId, files.map { it.fileIndex }) }
        },
        onPlayFile = { file -> model.act { playMedia(torrentId, file) } },
        onOpenFile = { file ->
            torrent?.displayName?.let { name ->
                model.act { openCompletedFile(torrent.storageRoot, name, file) }
            }
        },
    )
}

@Composable
private fun SpeedRoute(
    navController: NavHostController,
    model: ProductUiModel,
) {
    var speedRange by rememberSaveable { mutableStateOf(SpeedRange.MINUTES2) }
    PresentationLease(
        model = model,
        request = speedRange,
        present = { service, range -> service.presentGlobal(GlobalPresentation.SPEED, range) },
        release = { it.presentGlobal(GlobalPresentation.NONE) },
    )
    val speed by model.speed.collect()
    SpeedScreen(
        speed.speed,
        speed.currentRates,
        speedRange,
        { speedRange = it },
        navController::popBackStack,
    )
}

@Composable
private fun DhtRoute(
    navController: NavHostController,
    model: ProductUiModel,
) {
    PresentationLease(
        model = model,
        request = Unit,
        present = { service, _ -> service.presentGlobal(GlobalPresentation.DHT) },
        release = { it.presentGlobal(GlobalPresentation.NONE) },
    )
    val dht by model.dht.collect()
    DhtScreen(dht, navController::popBackStack)
}

@Composable
private fun StorageSettingsRoute(
    navController: NavHostController,
    model: ProductUiModel,
    host: ProductAppHost,
) {
    val state by model.settings.collect()
    var removeStorageRoot by remember { mutableStateOf<String?>(null) }
    SettingsPage(stringResource(R.string.settings_storage), navController::popBackStack) {
        SettingsSection(stringResource(R.string.settings_section_download_folders))
        Text(
            stringResource(R.string.storage_explanation),
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(horizontal = 16.dp, vertical = 4.dp),
        )
        state.storage?.roots.orEmpty().forEach { root ->
            StorageRootRow(
                label = root.label,
                path = root.displayPath,
                isDefault = root.rootId == state.storage?.defaultRoot,
                available = root.availability != StorageRootAvailability.UNAVAILABLE,
                onRepair = { host.onRepairStorage(root.rootId) },
                onMakeDefault = { model.act { makeSafRootCurrent(root.rootId) } },
                onRemove = { removeStorageRoot = root.rootId },
            )
        }
        ListItem(
            headlineContent = { Text(stringResource(R.string.storage_add_folder)) },
            leadingContent = { Icon(Icons.Outlined.Add, contentDescription = null) },
            modifier =
                Modifier.clickable { host.onSelectStorage() }
                    .semantics(mergeDescendants = true) { role = Role.Button },
        )
        HorizontalDivider()
        SettingsSection(stringResource(R.string.settings_section_adding))
        NotificationToggleSetting(
            title = stringResource(R.string.storage_show_file_selection),
            detail = stringResource(R.string.storage_show_file_selection_detail),
            checked = state.storage?.showFileSelection ?: true,
            onChecked = { model.act { setShowFileSelection(it) } },
        )
        state.clientSettings?.configured?.fileSafety?.let { safety ->
            DownloadSafetySettings(safety) { changed -> model.act { updateFileSafety(changed, safety) } }
        }
        if (host.canExportTorrentList || host.canImportTorrentList) {
            val idle = state.connected && state.torrentListActivity == null
            SettingsSection(stringResource(R.string.settings_section_torrent_list))
            if (host.canExportTorrentList) {
                SettingAction(
                    title = stringResource(R.string.torrent_list_export),
                    detail = stringResource(R.string.torrent_list_export_detail),
                    onClick = { host.onExportTorrentList?.invoke() },
                    action = stringResource(R.string.action_export),
                    enabled = idle,
                )
            }
            if (host.canImportTorrentList) {
                SettingAction(
                    title = stringResource(R.string.torrent_list_import),
                    detail =
                        stringResource(
                            if (state.storageRootReady) {
                                R.string.torrent_list_import_detail
                            } else {
                                R.string.torrent_list_import_needs_folder
                            },
                        ),
                    onClick = { host.onImportTorrentList?.invoke() },
                    action = stringResource(R.string.action_import),
                    enabled = idle && state.storageRootReady,
                )
            }
            state.torrentListActivity?.let {
                Text(
                    torrentListActivityText(it),
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp),
                )
            }
        }
    }
    removeStorageRoot?.let { rootId ->
        RemoveStorageRootDialog(
            rootId = rootId,
            storage = state.storage,
            model = model,
            onDismiss = { removeStorageRoot = null },
        )
    }
}

@Composable
private fun RemoveStorageRootDialog(
    rootId: String,
    storage: StorageSettingsSnapshot?,
    model: ProductUiModel,
    onDismiss: () -> Unit,
) {
    var deleteFolderData by remember { mutableStateOf(false) }
    val usage by remember(model, rootId) { model.storageRootUsage(rootId) }.collect()
    val actionable by model.actionable.collect()
    val roots = storage?.roots.orEmpty()
    val label = roots.singleOrNull { it.rootId == rootId }?.label ?: rootId
    val using = usage.torrents
    val archived = usage.archived
    val isCurrent = storage?.defaultRoot == rootId
    // The engine makes the first other available folder current.
    val replacement =
        roots
            .filter { it.rootId != rootId && it.availability == StorageRootAvailability.AVAILABLE }
            .minByOrNull { it.rootId }
            ?.takeIf { isCurrent }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(stringResource(R.string.remove_folder_title, label)) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                if (using > 0) {
                    Text(pluralStringResource(R.plurals.remove_folder_torrents, using, using))
                    if (!deleteFolderData) {
                        Text(stringResource(R.string.remove_folder_torrents_wait))
                    }
                    if (archived > 0) {
                        Text(
                            pluralStringResource(R.plurals.remove_folder_archived, archived, archived),
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                }
                if (isCurrent) {
                    Text(
                        if (replacement != null) {
                            stringResource(R.string.remove_folder_next_current, replacement.label)
                        } else {
                            stringResource(R.string.remove_folder_no_current)
                        },
                    )
                }
                Text(
                    stringResource(
                        if (deleteFolderData) {
                            R.string.remove_folder_delete_scope
                        } else {
                            R.string.remove_folder_detail
                        },
                    ),
                )
                if (using > 0) {
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        modifier =
                            Modifier.fillMaxWidth()
                                .clickable { deleteFolderData = !deleteFolderData }
                                .semantics(mergeDescendants = true) { role = Role.Checkbox },
                    ) {
                        Checkbox(
                            checked = deleteFolderData,
                            onCheckedChange = { deleteFolderData = it },
                        )
                        Text(stringResource(R.string.remove_folder_delete_files))
                    }
                }
            }
        },
        confirmButton = {
            TextButton(
                enabled = actionable,
                onClick = {
                    val sent =
                        model.performed {
                            removeSafRoot(rootId, deleteData = deleteFolderData && using > 0)
                        }
                    if (sent) onDismiss()
                },
            ) {
                Text(stringResource(R.string.action_remove))
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text(stringResource(R.string.action_cancel))
            }
        },
    )
}

@Composable
private fun SpeedLimitSettingsRoute(
    navController: NavHostController,
    model: ProductUiModel,
    host: ProductAppHost,
) {
    val state by model.settings.collect()
    SettingsPage(stringResource(R.string.settings_speed_limits), navController::popBackStack) {
        val settings = state.clientSettings
        if (settings == null) {
            Text(stringResource(R.string.settings_loading), modifier = Modifier.padding(16.dp))
        } else {
            ConnectionLimitsSettings(
                settings,
                onPeerConnections = { value ->
                    host.onUpdateClientSettings(clientSettingsPatch(peerConnectionLimit = value))
                },
                onUploadSlots = { value ->
                    host.onUpdateClientSettings(clientSettingsPatch(uploadSlots = value))
                },
                onActiveDownloads = { value ->
                    host.onUpdateClientSettings(clientSettingsPatch(activeDownloads = value))
                },
                onActiveSeeds = { value ->
                    host.onUpdateClientSettings(clientSettingsPatch(activeSeeds = value))
                },
                onUploadRateLimit = { value ->
                    host.onUpdateClientSettings(clientSettingsPatch(uploadRateLimit = value))
                },
                onDownloadRateLimit = { value ->
                    host.onUpdateClientSettings(clientSettingsPatch(downloadRateLimit = value))
                },
                onSeedStopRatio = { value ->
                    host.onUpdateClientSettings(clientSettingsPatch(seedStopRatioPercent = value))
                },
                onSeedStopTime = { value ->
                    host.onUpdateClientSettings(clientSettingsPatch(seedStopTimeSeconds = value))
                },
            )
        }
    }
}

@Composable
private fun NotificationSettingsRoute(
    navController: NavHostController,
    model: ProductUiModel,
    host: ProductAppHost,
) {
    val state by model.settings.collect()
    val notificationsGranted = host.notificationsGranted
    SettingsPage(stringResource(R.string.settings_notifications), navController::popBackStack) {
        val notificationState = state.notifications
        SettingsSection(stringResource(R.string.settings_section_permission))
        SettingAction(
            title =
                when {
                    !notificationsGranted -> stringResource(R.string.notifications_disabled)
                    !notificationState.appNotificationsEnabled -> stringResource(R.string.notifications_blocked)
                    !notificationState.backgroundChannelEnabled ->
                        stringResource(R.string.notifications_background_blocked)
                    else -> stringResource(R.string.notifications_enabled)
                },
            detail = stringResource(R.string.notifications_required_for_background),
            onClick = { host.onOpenNotificationSettings() },
            action =
                stringResource(
                    if (notificationsGranted) R.string.action_manage else R.string.action_enable,
                ),
        )
        SettingsSection(stringResource(R.string.settings_section_alerts))
        NotificationToggleSetting(
            title = stringResource(R.string.notifications_download_completed),
            detail =
                if (notificationState.completionChannelEnabled) {
                    stringResource(R.string.notifications_download_completed_detail)
                } else {
                    stringResource(R.string.notifications_system_blocked)
                },
            checked = notificationState.preferences.downloadComplete,
            onChecked = {
                host.onUpdateNotificationPreference(
                    ProductNotificationPreference.DOWNLOAD_COMPLETE,
                    it,
                )
            },
        )
        NotificationToggleSetting(
            title = stringResource(R.string.notifications_needs_attention),
            detail =
                if (notificationState.attentionChannelEnabled) {
                    stringResource(R.string.notifications_needs_attention_detail)
                } else {
                    stringResource(R.string.notifications_system_blocked)
                },
            checked = notificationState.preferences.needsAttention,
            onChecked = {
                host.onUpdateNotificationPreference(
                    ProductNotificationPreference.NEEDS_ATTENTION,
                    it,
                )
            },
        )
        notificationState.preferenceError?.let {
            ReadOnlySetting(stringResource(R.string.setting_not_saved), productErrorText(it))
        }
    }
}

@Composable
private fun NetworkSettingsRoute(
    navController: NavHostController,
    model: ProductUiModel,
    host: ProductAppHost,
) {
    val state by model.settings.collect()
    SettingsPage(stringResource(R.string.settings_network_privacy), navController::popBackStack) {
        state.clientSettings?.let { settings ->
            NetworkSettings(
                settings,
                network = state.network,
                onUnmeteredNetworksOnly = { host.onUnmeteredNetworksOnly(it) },
                onListener = { enabled ->
                    host.onUpdateClientSettings(
                        clientSettingsPatch(
                            listener =
                                if (enabled) {
                                    org.rstorrent.session.uniffi.ListenerPolicy.AutomaticLocalNetwork
                                } else {
                                    org.rstorrent.session.uniffi.ListenerPolicy.Disabled
                                },
                        ),
                    )
                },
                onPortMapping = { enabled ->
                    host.onUpdateClientSettings(
                        clientSettingsPatch(
                            portMapping =
                                if (enabled) {
                                    org.rstorrent.session.uniffi.PortMappingPolicy.UPNP
                                } else {
                                    org.rstorrent.session.uniffi.PortMappingPolicy.DISABLED
                                },
                        ),
                    )
                },
                onIpv6 = { enabled ->
                    host.onUpdateClientSettings(clientSettingsPatch(ipv6Enabled = enabled))
                },
                onDht = { enabled ->
                    host.onUpdateClientSettings(clientSettingsPatch(dhtEnabled = enabled))
                },
                onPeerExchange = { enabled ->
                    host.onUpdateClientSettings(clientSettingsPatch(peerExchangeEnabled = enabled))
                },
                onEncryption = { policy ->
                    host.onUpdateClientSettings(clientSettingsPatch(encryption = policy))
                },
            )
        } ?: Text(stringResource(R.string.settings_loading), modifier = Modifier.padding(16.dp))
        ShareLinkSettings(
            choice = state.sharePeerHintChoice,
            saveFailed = state.error == org.rstorrent.bootstrap.ProductError.Code.SHARE_SETTING_SAVE_FAILED,
            onChoice = { model.act { setSharePeerHintChoice(it) } },
        )
    }
}

@Composable
private fun PowerSettingsRoute(
    navController: NavHostController,
    model: ProductUiModel,
    host: ProductAppHost,
) {
    val state by model.settings.collect()
    var confirmKeepSeeding by remember { mutableStateOf(false) }
    val lifecycleControlsEnabled = state.connected || host.lifecycleControlsProvided
    val backgroundDownloadsDescription =
        stringResource(R.string.a11y_continue_background_downloads)
    val keepSeedingDescription = stringResource(R.string.a11y_keep_seeding_background)
    SettingsPage(stringResource(R.string.settings_power_management), navController::popBackStack) {
        val lifecycle = state.lifecycle
        SettingsSection(stringResource(R.string.settings_section_background))
        ListItem(
            headlineContent = { Text(stringResource(R.string.power_continue_background)) },
            supportingContent = {
                Text(
                    if (lifecycle.backgroundDownloadsEnabled && !lifecycle.effectiveBackgroundDownloads) {
                        stringResource(R.string.power_continue_blocked)
                    } else {
                        stringResource(R.string.power_continue_detail)
                    },
                )
            },
            trailingContent = {
                Switch(
                    checked = lifecycle.backgroundDownloadsEnabled,
                    onCheckedChange = { host.onBackgroundDownloads(it) },
                    enabled = lifecycleControlsEnabled,
                    modifier =
                        Modifier.semantics {
                            contentDescription = backgroundDownloadsDescription
                        },
                )
            },
        )
        HorizontalDivider()
        ListItem(
            headlineContent = { Text(stringResource(R.string.power_keep_seeding_background)) },
            supportingContent = {
                Text(
                    if (lifecycle.backgroundDownloadsEnabled) {
                        stringResource(R.string.power_keep_seeding_detail_enabled)
                    } else {
                        stringResource(R.string.error_background_downloads_required)
                    },
                )
            },
            trailingContent = {
                Switch(
                    checked = lifecycle.keepSeedingEnabled,
                    onCheckedChange = { enabled ->
                        if (enabled) confirmKeepSeeding = true
                        else host.onKeepSeedingInBackground(false)
                    },
                    enabled =
                        lifecycleControlsEnabled &&
                            lifecycle.backgroundDownloadsEnabled,
                    modifier =
                        Modifier.semantics {
                            contentDescription = keepSeedingDescription
                        },
                )
            },
        )
        HorizontalDivider()
        ListItem(
            headlineContent = {
                Text(stringResource(R.string.power_prevent_sleep))
            },
            supportingContent = {
                Text(
                    stringResource(R.string.power_prevent_sleep_detail),
                )
            },
            trailingContent = {
                Switch(
                    checked = state.preventSleepDuringActiveDownloads,
                    onCheckedChange = { model.act { setPreventSleepDuringActiveDownloads(it) } },
                    enabled = state.connected,
                )
            },
        )
        HorizontalDivider()
        lifecycle.preferenceError?.let {
            ReadOnlySetting(stringResource(R.string.setting_not_saved), productErrorText(it))
        }
        Text(
            stringResource(R.string.power_background_limits_detail),
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(16.dp),
        )
    }
    if (confirmKeepSeeding) {
        AlertDialog(
            onDismissRequest = { confirmKeepSeeding = false },
            title = { Text(stringResource(R.string.power_keep_seeding_title)) },
            text = {
                Text(
                    stringResource(R.string.power_keep_seeding_detail),
                )
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        confirmKeepSeeding = false
                        host.onKeepSeedingInBackground(true)
                    },
                ) {
                    Text(stringResource(R.string.action_keep_seeding))
                }
            },
            dismissButton = {
                TextButton(onClick = { confirmKeepSeeding = false }) {
                    Text(stringResource(R.string.action_cancel))
                }
            },
        )
    }
}

@Composable
private fun LanguageSettingsRoute(navController: NavHostController) {
    val context = LocalContext.current
    val systemLanguage = stringResource(R.string.settings_language_system)
    var language by remember { mutableStateOf(ProductAppLanguage.selected(context)) }
    SettingsPage(stringResource(R.string.settings_language), navController::popBackStack) {
        ChoiceSetting(
            title = stringResource(R.string.settings_language),
            selected = language,
            values = ProductAppLanguage.available(context),
            label = { tag ->
                if (tag.isEmpty()) systemLanguage else {
                    val locale = Locale.forLanguageTag(tag)
                    locale.getDisplayName(locale)
                }
            },
            onSelected = { tag ->
                if (ProductAppLanguage.set(context, tag)) language = tag
                else android.widget.Toast.makeText(context, R.string.setting_not_saved, android.widget.Toast.LENGTH_LONG).show()
            },
        )
    }
}

@Composable
private fun AdvancedSettingsRoute(
    navController: NavHostController,
    model: ProductUiModel,
    host: ProductAppHost,
) {
    val state by model.settings.collect()
    val connected = state.connected
    val dataManagementEnabled = connected || host.dataManagementProvided
    var confirmResetEngine by remember { mutableStateOf(false) }
    var confirmClearAllData by remember { mutableStateOf(false) }
    var deleteDownloadedFiles by remember { mutableStateOf(false) }
    var confirmResetStatistics by remember { mutableStateOf(false) }
    var feedbackPreview by remember { mutableStateOf<ProductFeedbackPreview?>(null) }
    var feedbackIncludeStatistics by remember { mutableStateOf(false) }
    var feedbackBusy by remember { mutableStateOf(false) }
    var feedbackError by remember { mutableStateOf<String?>(null) }
    val productPrivacyScope = rememberCoroutineScope()
    val feedbackPreviewFailedMessage = stringResource(R.string.feedback_preview_failed)
    suspend fun previewFeedback(include: Boolean): ProductFeedbackPreview? =
        host.onPreviewFeedback?.invoke(include)
            ?: model.service.value?.productFeedbackPreview(include)
    SettingsPage(stringResource(R.string.settings_advanced), navController::popBackStack) {
        SettingsSection(stringResource(R.string.settings_section_appearance))
        ChoiceSetting(
            title = stringResource(R.string.settings_theme),
            selected = host.themeMode,
            values = ProductThemeMode.entries,
            label = { productThemeModeLabel(it) },
            onSelected = { host.onThemeMode(it) },
        )
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            NotificationToggleSetting(
                title = stringResource(R.string.theme_use_system_colors),
                detail = null,
                checked = host.dynamicColor,
                onChecked = { host.onDynamicColor(it) },
            )
        }
        if (host.canConnectChromeExtension) {
            SettingsSection(stringResource(R.string.settings_section_chrome))
            SettingAction(
                title = stringResource(R.string.chrome_extension_setup_action),
                detail = stringResource(R.string.chrome_extension_setup_settings_detail),
                onClick = { host.onConnectChromeExtension?.invoke() },
                action = stringResource(R.string.action_open),
                enabled = connected,
            )
        }
        SettingsSection(stringResource(R.string.settings_section_privacy))
        state.productSummary?.let { summary ->
            ListItem(
                headlineContent = { Text(stringResource(R.string.product_statistics_include)) },
                supportingContent = { Text(stringResource(R.string.product_statistics_preference_detail)) },
                trailingContent = {
                    Switch(
                        checked = summary.statisticsEnabled,
                        onCheckedChange = { model.act { setProductStatisticsEnabled(it) } },
                        enabled = connected,
                    )
                },
            )
            HorizontalDivider()
            SettingAction(
                title = stringResource(R.string.product_statistics_reset),
                detail = null,
                onClick = { confirmResetStatistics = true },
                action = stringResource(R.string.action_reset),
                enabled = connected,
            )
        }
        SettingAction(
            title = stringResource(R.string.action_privacy_policy),
            detail = null,
            onClick = { host.onOpenPrivacy() },
            action = stringResource(R.string.action_open),
        )
        SettingsSection(stringResource(R.string.settings_section_support))
        FeedbackSetting {
            val include = state.productSummary?.statisticsEnabled == true
            feedbackIncludeStatistics = include
            feedbackBusy = true
            feedbackError = null
            productPrivacyScope.launch {
                runCatching { previewFeedback(include) }
                    .onSuccess { feedbackPreview = it }
                    .onFailure { feedbackError = it.message ?: feedbackPreviewFailedMessage }
                feedbackBusy = false
            }
        }
        if (feedbackBusy) {
            ReadOnlySetting(
                stringResource(R.string.feedback_preview_title),
                stringResource(R.string.feedback_preview_loading),
            )
        }
        feedbackError?.let {
            ReadOnlySetting(
                stringResource(R.string.feedback_preview_failed),
                it,
            )
        }
        SettingsSection(stringResource(R.string.settings_section_reset))
        SettingAction(
            title = stringResource(R.string.settings_reset_engine),
            detail = stringResource(R.string.settings_reset_engine_detail),
            onClick = { confirmResetEngine = true },
            action = stringResource(R.string.action_reset),
            enabled = dataManagementEnabled,
        )
        SettingAction(
            title = stringResource(R.string.settings_clear_all_data),
            detail = stringResource(R.string.settings_clear_all_data_detail),
            onClick = {
                deleteDownloadedFiles = false
                confirmClearAllData = true
            },
            action = stringResource(R.string.action_clear),
            enabled = dataManagementEnabled,
        )
    }
    if (confirmResetStatistics) {
        AlertDialog(
            onDismissRequest = { confirmResetStatistics = false },
            title = { Text(stringResource(R.string.product_statistics_reset_title)) },
            text = { Text(stringResource(R.string.product_statistics_reset_warning)) },
            confirmButton = {
                TextButton(
                    enabled = connected,
                    onClick = {
                        confirmResetStatistics = false
                        model.act { resetProductStatistics() }
                    },
                ) {
                    Text(stringResource(R.string.action_reset))
                }
            },
            dismissButton = {
                TextButton(onClick = { confirmResetStatistics = false }) {
                    Text(stringResource(R.string.action_cancel))
                }
            },
        )
    }
    feedbackPreview?.let { preview ->
        AlertDialog(
            onDismissRequest = { if (!feedbackBusy) feedbackPreview = null },
            title = { Text(stringResource(R.string.feedback_preview_title)) },
            text = {
                Column(
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                    modifier = Modifier.verticalScroll(rememberScrollState()),
                ) {
                    Text(
                        stringResource(R.string.feedback_preview_destination, preview.destination),
                    )
                    Text(
                        stringResource(R.string.feedback_recipient_warning),
                        style = MaterialTheme.typography.bodySmall,
                    )
                    preview.fields.forEach { field ->
                        Text(
                            "${field.name}: ${field.value}",
                            fontFamily = FontFamily.Monospace,
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        modifier =
                            Modifier.fillMaxWidth()
                                .toggleable(
                                    value = feedbackIncludeStatistics && preview.statisticsAvailable,
                                    enabled = preview.statisticsAvailable && !feedbackBusy,
                                    role = Role.Checkbox,
                                ) { include ->
                                    val previousInclude = feedbackIncludeStatistics
                                    feedbackIncludeStatistics = include
                                    feedbackBusy = true
                                    feedbackError = null
                                    productPrivacyScope.launch {
                                        runCatching { previewFeedback(include) }
                                            .onSuccess { feedbackPreview = it }
                                            .onFailure {
                                                feedbackIncludeStatistics = previousInclude
                                                feedbackError = it.message ?: feedbackPreviewFailedMessage
                                            }
                                        feedbackBusy = false
                                    }
                                },
                    ) {
                        Checkbox(
                            checked = feedbackIncludeStatistics && preview.statisticsAvailable,
                            onCheckedChange = null,
                            enabled = preview.statisticsAvailable && !feedbackBusy,
                        )
                        Text(stringResource(R.string.feedback_include_statistics_once))
                    }
                    if (!preview.hostedContextReady) {
                        Text(
                            stringResource(R.string.feedback_hosted_context_pending),
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                    feedbackError?.let {
                        Text(it, color = MaterialTheme.colorScheme.error)
                    }
                }
            },
            confirmButton = {
                TextButton(
                    enabled = !feedbackBusy,
                    onClick = {
                        host.onOpenFeedback(feedbackIncludeStatistics, preview.url)
                        feedbackPreview = null
                    },
                ) {
                    Text(stringResource(R.string.feedback_open_page))
                }
            },
            dismissButton = {
                Row {
                    TextButton(onClick = { host.onOpenPrivacy() }) {
                        Text(stringResource(R.string.action_privacy_policy))
                    }
                    TextButton(onClick = { feedbackPreview = null }) {
                        Text(stringResource(R.string.action_cancel))
                    }
                }
            },
        )
    }
    if (confirmResetEngine) {
        AlertDialog(
            onDismissRequest = { confirmResetEngine = false },
            title = { Text(stringResource(R.string.reset_engine_title)) },
            text = { Text(stringResource(R.string.reset_engine_detail)) },
            confirmButton = {
                TextButton(
                    onClick = {
                        confirmResetEngine = false
                        host.onResetClientSettings()
                    },
                ) {
                    Text(stringResource(R.string.action_reset))
                }
            },
            dismissButton = {
                TextButton(onClick = { confirmResetEngine = false }) {
                    Text(stringResource(R.string.action_cancel))
                }
            },
        )
    }
    if (confirmClearAllData) {
        AlertDialog(
            onDismissRequest = { confirmClearAllData = false },
            title = { Text(stringResource(R.string.clear_all_data_title)) },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(stringResource(R.string.clear_all_data_detail))
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        modifier =
                            Modifier.fillMaxWidth()
                                .clickable { deleteDownloadedFiles = !deleteDownloadedFiles }
                                .semantics(mergeDescendants = true) { role = Role.Checkbox },
                    ) {
                        Checkbox(
                            checked = deleteDownloadedFiles,
                            onCheckedChange = { deleteDownloadedFiles = it },
                        )
                        Text(stringResource(R.string.clear_all_data_delete_files))
                    }
                    if (deleteDownloadedFiles) {
                        Text(
                            stringResource(R.string.clear_all_data_delete_scope),
                            style = MaterialTheme.typography.bodySmall,
                        )
                    }
                }
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        val delete = deleteDownloadedFiles
                        confirmClearAllData = false
                        deleteDownloadedFiles = false
                        host.onClearAllData(delete)
                    },
                ) {
                    Text(stringResource(R.string.action_clear_all_data))
                }
            },
            dismissButton = {
                TextButton(
                    onClick = {
                        confirmClearAllData = false
                        deleteDownloadedFiles = false
                    },
                ) {
                    Text(stringResource(R.string.action_cancel))
                }
            },
        )
    }
}

/** What one detail tab leases: its presentation and, for a paged catalog, the page. */
private data class DetailPresentationRequest(
    val presentation: TorrentPresentation,
    val offset: UInt = 0U,
)

@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun TorrentDetailScreen(
    model: ProductUiModel,
    torrentId: String,
    /** Tells this screen's lease from another screen of the same torrent. */
    ownerToken: Any,
    focusFile: UInt?,
    torrent: TorrentView?,
    onBack: () -> Unit,
    onPause: () -> Unit,
    onResume: () -> Unit,
    onForceRecheck: () -> Unit,
    onMoveTop: () -> Unit,
    onMoveBottom: () -> Unit,
    onArchive: () -> Unit,
    onRestore: () -> Unit,
    onRemove: () -> Unit,
    onCopyMagnet: () -> Unit,
    onCopyShareLink: () -> Unit,
    onShareLink: () -> Unit,
    onShowQrCode: () -> Unit,
    onShareFiles: (List<org.rstorrent.session.uniffi.FileView>) -> Unit,
    onTransferLimits: (TorrentSettingsPatch) -> Unit,
    onSpeed: () -> Unit,
    onDht: () -> Unit,
    onLogs: () -> Unit,
    onSettings: () -> Unit,
    onFileSafetyOverride: (org.rstorrent.session.uniffi.FileView, Boolean) -> Unit,
    onSetFilePriority: (List<org.rstorrent.session.uniffi.FileView>, FilePriority) -> Unit,
    onDownloadFile: (List<org.rstorrent.session.uniffi.FileView>) -> Unit,
    onPlayFile: (org.rstorrent.session.uniffi.FileView) -> Unit,
    onOpenFile: (org.rstorrent.session.uniffi.FileView) -> Unit,
) {
    var overflow by remember { mutableStateOf(false) }
    val pager =
        rememberPagerState(
            initialPage = if (focusFile == null) 0 else TorrentDetailTab.FILES.ordinal,
            pageCount = { TorrentDetailTab.entries.size },
        )
    // A file opened from the Library is presented once, on the page that holds it.
    var focusPending by rememberSaveable { mutableStateOf(focusFile != null) }
    // The catalog pages shown, kept so that returning to the app or to a tab
    // leases the same page again.
    var filePage by rememberSaveable {
        mutableIntStateOf(
            focusFile?.let { (it / FILE_CATALOG_PAGE_ROWS * FILE_CATALOG_PAGE_ROWS).toInt() } ?: 0,
        )
    }
    var trackerPage by rememberSaveable { mutableIntStateOf(0) }
    val scope = rememberCoroutineScope()
    // File selection lives here so its bars can replace this screen's app bar,
    // with the same mechanics as the Torrents selection.
    var fileSelection by rememberSaveable { mutableStateOf(emptySet<String>()) }
    // The rows are put in order once, off the main thread, and shared with the tab.
    val filesSlice by remember(model, torrentId) { model.files(torrentId) }.collect()
    val fileCatalog = filesSlice.catalog.takeIf { torrent != null }
    val files = if (fileCatalog == null) emptyList() else filesSlice.files
    val selectedFiles = remember(files, fileSelection) { files.filter { it.fileId in fileSelection } }
    LaunchedEffect(selectedFiles.size, fileSelection.size, fileCatalog != null) {
        // Skip while the catalog is not loaded so a reconnect keeps the selection.
        if (fileCatalog != null && selectedFiles.size != fileSelection.size) {
            fileSelection = selectedFiles.mapTo(mutableSetOf()) { it.fileId }
        }
    }
    LaunchedEffect(pager.currentPage) {
        if (TorrentDetailTab.entries[pager.currentPage] != TorrentDetailTab.FILES) {
            fileSelection = emptySet()
        }
    }
    BackHandler(enabled = fileSelection.isNotEmpty()) { fileSelection = emptySet() }
    // The lease follows the page the pager rests on, so a jump across tabs
    // subscribes once for its destination and never for the tabs in between.
    val request =
        when (TorrentDetailTab.entries[pager.settledPage]) {
            TorrentDetailTab.DETAILS,
            TorrentDetailTab.STATUS,
            -> DetailPresentationRequest(TorrentPresentation.SUMMARY)
            TorrentDetailTab.FILES ->
                DetailPresentationRequest(TorrentPresentation.FILES, filePage.toUInt())
            TorrentDetailTab.TRACKERS ->
                DetailPresentationRequest(TorrentPresentation.TRACKERS, trackerPage.toUInt())
            TorrentDetailTab.PEERS -> DetailPresentationRequest(TorrentPresentation.PEERS)
            TorrentDetailTab.PIECES -> DetailPresentationRequest(TorrentPresentation.PIECES)
        }
    PresentationLease(
        model = model,
        request = request,
        present = { service, leased ->
            when (leased.presentation) {
                TorrentPresentation.FILES,
                TorrentPresentation.TRACKERS,
                ->
                    service.presentCatalogPage(
                        torrentId,
                        leased.presentation,
                        leased.offset,
                        ownerToken,
                    )
                else -> service.presentTorrent(torrentId, leased.presentation, ownerToken)
            }
        },
        release = { it.clearTorrentPresentation(torrentId, ownerToken) },
    )
    Scaffold(
        topBar = {
            if (fileSelection.isNotEmpty()) {
                SelectionTopBar(
                    count = fileSelection.size,
                    allSelected = selectedFiles.size == files.size,
                    onClear = { fileSelection = emptySet() },
                    onSelectAll = { fileSelection = files.mapTo(mutableSetOf()) { it.fileId } },
                )
            } else {
                TopAppBar(
                    navigationIcon = {
                        IconButton(onClick = onBack) {
                            Icon(
                                Icons.AutoMirrored.Outlined.ArrowBack,
                                contentDescription = stringResource(R.string.action_back),
                            )
                        }
                    },
                    title = {
                        Text(
                            torrent?.let(::torrentPresentationName)
                                ?: stringResource(R.string.torrent_fallback_name),
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    },
                    actions = {
                        if (torrent != null && !torrent.archived) {
                            val paused = torrent.operationalState == TorrentOperationalState.PAUSED
                            IconButton(onClick = if (paused) onResume else onPause) {
                                Icon(
                                    if (paused) Icons.Default.PlayArrow else Icons.Default.Pause,
                                    contentDescription = stringResource(torrent.pauseResumeLabelRes()),
                                )
                            }
                        }
                        Box {
                            IconButton(onClick = { overflow = true }) {
                                Icon(
                                    Icons.Outlined.MoreVert,
                                    contentDescription = stringResource(R.string.a11y_more_options),
                                )
                            }
                            DropdownMenu(expanded = overflow, onDismissRequest = { overflow = false }) {
                                val dismiss = { overflow = false }
                                if (torrent?.allows(TorrentAction.START) == true) {
                                    TorrentMenuItem(torrent.pauseResumeLabelRes(), torrent, TorrentAction.START, dismiss, onResume)
                                } else if (torrent?.allows(TorrentAction.PAUSE) == true) {
                                    TorrentMenuItem(R.string.action_pause, torrent, TorrentAction.PAUSE, dismiss, onPause)
                                }
                                TorrentMenuItem(R.string.action_move_top, torrent, TorrentAction.MOVE_TOP, dismiss, onMoveTop)
                                TorrentMenuItem(R.string.action_move_bottom, torrent, TorrentAction.MOVE_BOTTOM, dismiss, onMoveBottom)
                                TorrentMenuItem(R.string.action_force_recheck, torrent, TorrentAction.FORCE_RECHECK, dismiss, onForceRecheck)
                                if (torrent?.archived == true) {
                                    TorrentMenuItem(R.string.action_restore, torrent, TorrentAction.RESTORE, dismiss, onRestore)
                                } else {
                                    TorrentMenuItem(R.string.action_archive, torrent, TorrentAction.ARCHIVE, dismiss, onArchive)
                                }
                                TorrentMenuItem(R.string.action_copy_magnet, torrent, TorrentAction.COPY_MAGNET, dismiss, onCopyMagnet)
                                TorrentMenuItem(
                                    R.string.action_copy_share_link,
                                    torrent,
                                    TorrentAction.COPY_SHARE_LINK,
                                    dismiss,
                                    onCopyShareLink,
                                )
                                TorrentMenuItem(R.string.action_share_link, torrent, TorrentAction.COPY_SHARE_LINK, dismiss, onShareLink)
                                TorrentMenuItem(R.string.action_show_qr_code, torrent, TorrentAction.COPY_SHARE_LINK, dismiss, onShowQrCode)
                                TorrentMenuItem(R.string.action_remove, torrent, TorrentAction.REMOVE, dismiss, onRemove)
                                HorizontalDivider()
                                DropdownMenuItem(text = { Text(stringResource(R.string.library_menu_speed)) }, onClick = { overflow = false; onSpeed() })
                                DropdownMenuItem(text = { Text(stringResource(R.string.library_menu_dht)) }, onClick = { overflow = false; onDht() })
                                DropdownMenuItem(text = { Text(stringResource(R.string.logs_title)) }, onClick = { overflow = false; onLogs() })
                                DropdownMenuItem(text = { Text(stringResource(R.string.settings_title)) }, onClick = { overflow = false; onSettings() })
                            }
                        }
                    },
                )
            }
        },
        bottomBar = {
            if (fileSelection.isNotEmpty()) {
                FileSelectionBottomBar(
                    selected = selectedFiles,
                    archived = torrent?.archived == true,
                onSetPriority = onSetFilePriority,
                    onDownloadNow = onDownloadFile,
                    onShare = onShareFiles,
                )
            }
        },
    ) { padding ->
        Column(Modifier.fillMaxSize().padding(padding)) {
            if (torrent?.archived == true) {
                ArchivedBanner(onRestore)
            }
            SecondaryScrollableTabRow(
                selectedTabIndex = pager.currentPage,
                contentColor = TabRowDefaults.primaryContentColor,
                edgePadding = 8.dp,
            ) {
                TorrentDetailTab.entries.forEachIndexed { index, tab ->
                    Tab(
                        selected = pager.currentPage == index,
                        // Jumps without animating through the tabs in between.
                        onClick = { scope.launch { pager.scrollToPage(index) } },
                        text = { Text(stringResource(tab.labelRes)) },
                    )
                }
            }
            // Pages start at the top; the pager would otherwise center short pages.
            HorizontalPager(
                state = pager,
                modifier = Modifier.fillMaxSize(),
                verticalAlignment = Alignment.Top,
            ) { page ->
                DetailTabContent(
                    tab = TorrentDetailTab.entries[page],
                    model = model,
                    torrent = torrent,
                    files = filesSlice,
                    focusFile = focusFile.takeIf { focusPending },
                    onFocusShown = { focusPending = false },
                    fileSelection = fileSelection,
                    onFileSelectionChange = { fileSelection = it },
                    onFileSafetyOverride = onFileSafetyOverride,
                    onSetFilePriority = onSetFilePriority,
                    onDownloadFile = onDownloadFile,
                    onShareFiles = onShareFiles,
                    onPlayFile = onPlayFile,
                    onOpenFile = onOpenFile,
                    onFilePage = { filePage = it.toInt() },
                    onTrackerPage = { trackerPage = it.toInt() },
                    onTransferLimits = onTransferLimits,
                )
            }
        }
    }
}

@Composable
private fun DetailTabContent(
    tab: TorrentDetailTab,
    model: ProductUiModel,
    torrent: TorrentView?,
    files: ProductFilesSlice,
    focusFile: UInt?,
    onFocusShown: () -> Unit,
    fileSelection: Set<String>,
    onFileSelectionChange: (Set<String>) -> Unit,
    onFileSafetyOverride: (org.rstorrent.session.uniffi.FileView, Boolean) -> Unit,
    onSetFilePriority: (List<org.rstorrent.session.uniffi.FileView>, FilePriority) -> Unit,
    onDownloadFile: (List<org.rstorrent.session.uniffi.FileView>) -> Unit,
    onShareFiles: (List<org.rstorrent.session.uniffi.FileView>) -> Unit,
    onPlayFile: (org.rstorrent.session.uniffi.FileView) -> Unit,
    onOpenFile: (org.rstorrent.session.uniffi.FileView) -> Unit,
    onFilePage: (UInt) -> Unit,
    onTrackerPage: (UInt) -> Unit,
    onTransferLimits: (TorrentSettingsPatch) -> Unit,
) {
    if (torrent == null) {
        CenterMessage(stringResource(R.string.torrent_unavailable))
        return
    }
    // Each tab follows only what it shows, so piece and peer updates never
    // recompose the other tabs or the screen around them.
    when (tab) {
        TorrentDetailTab.DETAILS -> {
            val details by model.torrentDetails.collect()
            TorrentDetails(
                torrent,
                details.globalSettings,
                onTransferLimits,
                *buildList {
                    val v1 = torrent.protocolIdentities.v1
                    val v2 = torrent.protocolIdentities.v2
                    if (v1 != null && v2 != null) {
                        add(stringResource(R.string.detail_info_hash_v1) to v1)
                        add(stringResource(R.string.detail_info_hash_v2) to v2)
                    } else {
                        add(stringResource(R.string.detail_info_hash) to (v1 ?: v2 ?: "—"))
                    }
                    if (torrent.privateTorrent) {
                        add(stringResource(R.string.detail_private_torrent) to stringResource(R.string.detail_private_torrent_hint))
                    }
                    add(stringResource(R.string.detail_size) to torrentSizeText(torrent))
                    details.storageRoots.firstOrNull { it.rootId == torrent.storageRoot }?.let {
                        add(stringResource(R.string.detail_save_location) to it.label)
                    }
                    add(stringResource(R.string.detail_downloaded) to formatBytes(torrent.lifetime.downloadedPayloadBytes))
                    add(stringResource(R.string.detail_uploaded) to formatBytes(torrent.lifetime.uploadedPayloadBytes))
                    add(stringResource(R.string.detail_share_ratio) to formatShareRatio(torrent.lifetime.shareRatioHundredths))
                    add(stringResource(R.string.detail_seeding_time) to formatDuration(torrent.lifetime.seedingSeconds))
                    seedStopProgress(torrent, details.globalSettings)?.let {
                        add(stringResource(R.string.detail_stop_seeding) to seedStopProgressText(it))
                    }
                }.toTypedArray(),
            )
        }
        TorrentDetailTab.STATUS ->
            DetailList(
                *buildList {
                    val state = torrentStatusLabel(torrent)
                    val activity = torrentActivityLabel(torrent)
                    add(stringResource(R.string.detail_state) to state)
                    if (activity != state) add(stringResource(R.string.detail_activity) to activity)
                    add(stringResource(R.string.detail_download) to formatRate(torrent.payloadDownloadRateBytes))
                    add(stringResource(R.string.detail_peers) to torrent.activePeerConnections.toString())
                    add(stringResource(R.string.detail_eta) to torrentEta(torrent))
                    torrent.error?.let { add(stringResource(R.string.detail_error) to it) }
                }.toTypedArray(),
            )
        TorrentDetailTab.PIECES -> PiecesTab(model, torrent.torrentId)
        TorrentDetailTab.FILES ->
            FilesScreen(
                catalog = files.catalog,
                archived = torrent.archived,
                selection = fileSelection,
                onSelectionChange = onFileSelectionChange,
                onSafetyOverride = onFileSafetyOverride,
                onSetPriority = onSetFilePriority,
                onDownloadNow = onDownloadFile,
                onShare = onShareFiles,
                onPlay = onPlayFile,
                onOpen = onOpenFile,
                mediaLaunchPending = files.mediaLaunchPending,
                onPage = onFilePage,
                focusFile = focusFile,
                onFocusShown = onFocusShown,
                presented = files.files,
            )
        TorrentDetailTab.TRACKERS -> {
            val trackers by
                remember(model, torrent.torrentId) { model.trackers(torrent.torrentId) }.collect()
            TrackersScreen(trackers, onTrackerPage)
        }
        TorrentDetailTab.PEERS -> {
            val peers by
                remember(model, torrent.torrentId) { model.peers(torrent.torrentId) }.collect()
            PeersScreen(peers.peers?.values, peers.swarm)
        }
    }
}

@Composable
private fun PiecesTab(
    model: ProductUiModel,
    torrentId: String,
) {
    val pieces by remember(model, torrentId) { model.pieces(torrentId) }.collect()
    val activity = pieces
    if (activity == null) {
        CenterMessage(stringResource(R.string.piece_activity_loading))
        return
    }
    val verifiedCount =
        remember(activity.verified) {
            activity.verified.sumOf { (it.endExclusive - it.start).toInt() }
        }
    Column(Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(16.dp)) {
        Text(
            stringResource(
                R.string.pieces_verified,
                verifiedCount,
                activity.pieceCount.toLong(),
            ),
        )
        Spacer(Modifier.height(12.dp))
        PieceMap(activity.pieceCount, activity.verified, activity.active)
        PieceDiskSummary(model, torrentId)
    }
}

/** The disk pipeline has its own update rate; only this card follows it. */
@Composable
private fun PieceDiskSummary(
    model: ProductUiModel,
    torrentId: String,
) {
    val disk by model.disk.collect()
    DiskSummary(disk, torrentId)
}

@Composable
private fun TorrentDetails(
    torrent: TorrentView,
    global: ClientSettings?,
    onTransferLimits: (TorrentSettingsPatch) -> Unit,
    vararg rows: Pair<String, String>,
) {
    LazyColumn(
        modifier = Modifier.testTag("torrent-details"),
        contentPadding = PaddingValues(vertical = 8.dp),
    ) {
        items(rows.toList()) { (label, value) -> ReadOnlySetting(label, value) }
        item("speed-limits") { SettingsSection(stringResource(R.string.settings_section_speed_limits)) }
        item("download-rate-limit") {
            RateLimitSetting(
                title = stringResource(R.string.torrent_download_limit),
                configured = torrent.transferLimits.download,
                onValue = { limit ->
                    onTransferLimits(torrentSettingsPatch(downloadRateLimit = limit))
                },
            )
        }
        item("upload-rate-limit") {
            RateLimitSetting(
                title = stringResource(R.string.torrent_upload_limit),
                configured = torrent.transferLimits.upload,
                onValue = { limit ->
                    onTransferLimits(torrentSettingsPatch(uploadRateLimit = limit))
                },
            )
        }
        item("stop-seeding") { SettingsSection(stringResource(R.string.settings_section_stop_seeding)) }
        val stop = torrent.seedStopLimits()
        item("seed-stop-ratio") {
            SeedStopRatioSetting(
                configured = stop.ratioPercent,
                global = global?.seedStopRatioPercent,
                perTorrent = true,
                onValue = { limit ->
                    onTransferLimits(torrentSettingsPatch(seedStopRatioPercent = limit))
                },
            )
        }
        item("seed-stop-time") {
            SeedStopTimeSetting(
                configured = stop.timeSeconds,
                global = global?.seedStopTimeSeconds,
                perTorrent = true,
                onValue = { limit ->
                    onTransferLimits(torrentSettingsPatch(seedStopTimeSeconds = limit))
                },
            )
        }
    }
}

@Composable
private fun DetailList(vararg rows: Pair<String, String>) {
    LazyColumn(contentPadding = PaddingValues(vertical = 8.dp)) {
        items(rows.toList()) { (label, value) -> ReadOnlySetting(label, value) }
    }
}

/** The diagnostic filter the Logs screen leases. */
private data class LogsRequest(
    val profile: DiagnosticProfile,
    val severity: DiagnosticSeverity,
    val category: String,
    val torrentOnly: Boolean,
    val selectedTorrent: String?,
)

@Composable
private fun LogsShell(
    model: ProductUiModel,
    onBack: () -> Unit,
) {
    val logs by model.logs.collect()
    val events = logs.events
    val selectedTorrent = logs.selectedTorrent
    var profileName by rememberSaveable { mutableStateOf(DiagnosticProfile.NORMAL.name) }
    var severityName by rememberSaveable { mutableStateOf(DiagnosticSeverity.INFO.name) }
    var category by rememberSaveable { mutableStateOf("") }
    var torrentOnly by rememberSaveable { mutableStateOf(false) }
    var profileMenu by remember { mutableStateOf(false) }
    var severityMenu by remember { mutableStateOf(false) }
    var categoryMenu by remember { mutableStateOf(false) }
    // Diagnostics are delivered only while this screen is started: a release
    // build leases them for the open Logs screen and stops when it closes or
    // the app goes to the background.
    PresentationLease(
        model = model,
        request =
            LogsRequest(
                DiagnosticProfile.valueOf(profileName),
                DiagnosticSeverity.valueOf(severityName),
                category,
                torrentOnly && selectedTorrent != null,
                selectedTorrent,
            ),
        present = { service, request ->
            service.configureDiagnostics(
                request.profile,
                request.severity,
                request.category.takeIf(String::isNotEmpty)?.let { listOf(DiagnosticCategory(it)) }.orEmpty(),
                request.torrentOnly,
            )
            service.setDiagnosticsActive(true)
        },
        release = { it.setDiagnosticsActive(false) },
    )
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(stringResource(R.string.logs_title)) },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(
                            Icons.AutoMirrored.Outlined.ArrowBack,
                            contentDescription = stringResource(R.string.action_back),
                        )
                    }
                },
            )
        },
    ) { padding ->
        // Only the rows on screen are composed; the controls scroll with them.
        LazyColumn(Modifier.fillMaxSize().padding(padding)) {
            item("filters", contentType = "controls") {
                Row(
                    Modifier.fillMaxWidth().padding(horizontal = 8.dp),
                    horizontalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Box {
                        TextButton(onClick = { profileMenu = true }) {
                            Text(stringResource(R.string.logs_profile, profileName.lowercase()))
                        }
                        DropdownMenu(profileMenu, onDismissRequest = { profileMenu = false }) {
                            DiagnosticProfile.entries.forEach { profile ->
                                DropdownMenuItem(
                                    text = { Text(profile.name.lowercase()) },
                                    onClick = { profileName = profile.name; profileMenu = false },
                                )
                            }
                        }
                    }
                    Box {
                        TextButton(onClick = { severityMenu = true }) {
                            Text(stringResource(R.string.logs_minimum, severityName.lowercase()))
                        }
                        DropdownMenu(severityMenu, onDismissRequest = { severityMenu = false }) {
                            DiagnosticSeverity.entries.forEach { severity ->
                                DropdownMenuItem(
                                    text = { Text(severity.name.lowercase()) },
                                    onClick = { severityName = severity.name; severityMenu = false },
                                )
                            }
                        }
                    }
                }
                Row(
                    Modifier.fillMaxWidth().padding(horizontal = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Box(Modifier.weight(1f)) {
                        TextButton(onClick = { categoryMenu = true }) {
                            Text(
                                stringResource(
                                    R.string.logs_category,
                                    category.ifEmpty { stringResource(R.string.logs_all) },
                                ),
                            )
                        }
                        DropdownMenu(categoryMenu, onDismissRequest = { categoryMenu = false }) {
                            LOG_CATEGORIES.forEach { option ->
                                DropdownMenuItem(
                                    text = {
                                        Text(option.ifEmpty { stringResource(R.string.logs_all) })
                                    },
                                    onClick = { category = option; categoryMenu = false },
                                )
                            }
                        }
                    }
                    Text(stringResource(R.string.logs_current_torrent))
                    Switch(
                        checked = torrentOnly && selectedTorrent != null,
                        onCheckedChange = { torrentOnly = it },
                        enabled = selectedTorrent != null,
                    )
                }
                HorizontalDivider()
            }
            item("delivery-health", contentType = "health") {
                ListItem(
                    headlineContent = { Text(stringResource(R.string.logs_delivery_health)) },
                    supportingContent = {
                        Text(
                            stringResource(
                                R.string.logs_delivery_summary,
                                logs.sourceEvicted,
                                logs.localEvicted.toLong(),
                                logs.resets.toLong(),
                            ),
                        )
                    },
                )
                HorizontalDivider()
            }
            if (events.isEmpty()) {
                item("empty", contentType = "empty") {
                    Text(
                        stringResource(R.string.logs_empty),
                        modifier = Modifier.padding(24.dp),
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            }
            // Newest first: the latest event is visible without scrolling.
            items(events, key = { it.sequence }, contentType = { "log" }) { event ->
                ListItem(
                    headlineContent = { Text(event.code, fontFamily = FontFamily.Monospace) },
                    supportingContent = {
                        Column {
                            Text(
                                "${event.severity.name.lowercase()} · ${event.category.value}",
                                fontFamily = FontFamily.Monospace,
                            )
                            Text(event.message)
                        }
                    },
                )
                HorizontalDivider()
            }
        }
    }
}

@Composable
private fun SettingsHub(navController: NavHostController) {
    SettingsPage(stringResource(R.string.settings_title), navController::popBackStack) {
        SettingsDestination(stringResource(R.string.settings_storage), stringResource(R.string.settings_storage_detail), Icons.Outlined.Folder) {
            navController.navigate(ProductRoutes.SETTINGS_STORAGE)
        }
        SettingsDestination(stringResource(R.string.settings_speed_limits), stringResource(R.string.settings_speed_limits_detail), Icons.Outlined.Speed) {
            navController.navigate(ProductRoutes.SETTINGS_SPEED)
        }
        SettingsDestination(stringResource(R.string.settings_notifications), stringResource(R.string.settings_notifications_detail), Icons.Outlined.Notifications) {
            navController.navigate(ProductRoutes.SETTINGS_NOTIFICATIONS)
        }
        SettingsDestination(stringResource(R.string.settings_network_privacy), stringResource(R.string.settings_network_privacy_detail), Icons.Outlined.NetworkCheck) {
            navController.navigate(ProductRoutes.SETTINGS_NETWORK)
        }
        SettingsDestination(stringResource(R.string.settings_power_management), stringResource(R.string.settings_power_management_detail), Icons.Outlined.BatterySaver) {
            navController.navigate(ProductRoutes.SETTINGS_POWER)
        }
        SettingsDestination(stringResource(R.string.settings_language), stringResource(R.string.settings_language_detail), Icons.Outlined.Language) {
            navController.navigate(ProductRoutes.SETTINGS_LANGUAGE)
        }
        SettingsDestination(stringResource(R.string.settings_advanced), stringResource(R.string.settings_advanced_detail), Icons.Outlined.Settings) {
            navController.navigate(ProductRoutes.SETTINGS_ADVANCED)
        }
    }
}

@Composable
private fun SettingsDestination(
    title: String,
    detail: String,
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    onClick: () -> Unit,
) {
    ListItem(
        headlineContent = { Text(title) },
        supportingContent = { Text(detail) },
        leadingContent = { Icon(icon, contentDescription = null) },
        trailingContent = { Text(stringResource(R.string.navigation_disclosure)) },
        modifier =
            Modifier.clickable(onClick = onClick)
                .semantics(mergeDescendants = true) { role = Role.Button },
    )
    HorizontalDivider()
}

@Composable
private fun SimpleRouteScreen(
    title: String,
    onBack: () -> Unit,
    description: String,
) {
    SettingsPage(title, onBack) {
        Column(
            modifier = Modifier.fillMaxWidth().padding(24.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Icon(Icons.Outlined.Info, contentDescription = null, modifier = Modifier.size(48.dp))
            Spacer(Modifier.height(12.dp))
            Text(description, color = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
}

@Composable
private fun SettingsPage(
    title: String,
    onBack: () -> Unit,
    content: @Composable ColumnScope.() -> Unit,
) {
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(title) },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(
                            Icons.AutoMirrored.Outlined.ArrowBack,
                            contentDescription = stringResource(R.string.action_back),
                        )
                    }
                },
            )
        },
    ) { padding ->
        Column(
            Modifier.fillMaxSize().padding(padding).verticalScroll(rememberScrollState()),
            content = content,
        )
    }
}

private val LOG_CATEGORIES =
    listOf(
        "",
        "lifecycle",
        "discovery",
        "tracker",
        "peer",
        "metadata",
        "scheduler",
        "piece",
        "storage",
        "integrity",
        "platform",
        "performance",
    )

@Composable
private fun productThemeModeLabel(mode: ProductThemeMode): String =
    stringResource(
        when (mode) {
            ProductThemeMode.SYSTEM -> R.string.theme_system
            ProductThemeMode.LIGHT -> R.string.theme_light
            ProductThemeMode.DARK -> R.string.theme_dark
        },
    )

@Composable
private fun ReadOnlySetting(
    title: String,
    detail: String,
) {
    ListItem(headlineContent = { Text(title) }, supportingContent = { Text(detail) })
    HorizontalDivider()
}

@Composable
internal fun NotificationToggleSetting(
    title: String,
    detail: String?,
    checked: Boolean,
    onChecked: (Boolean) -> Unit,
) {
    ListItem(
        headlineContent = { Text(title) },
        supportingContent = detail?.let { { Text(it) } },
        trailingContent = { Switch(checked = checked, onCheckedChange = null) },
        modifier =
            Modifier.clickable { onChecked(!checked) }
                .semantics(mergeDescendants = true) { role = Role.Switch },
    )
    HorizontalDivider()
}

@Composable
private fun FeedbackSetting(onClick: () -> Unit) {
    ListItem(
        headlineContent = { Text(stringResource(R.string.settings_report_bug)) },
        supportingContent = { Text(stringResource(R.string.settings_report_bug_detail)) },
        leadingContent = { Icon(Icons.Outlined.BugReport, contentDescription = null) },
        trailingContent = { Text(stringResource(R.string.navigation_disclosure)) },
        modifier =
            Modifier.clickable(onClick = onClick)
                .semantics(mergeDescendants = true) { role = Role.Button },
    )
    HorizontalDivider()
}

@Composable
private fun SettingAction(
    title: String,
    detail: String?,
    onClick: () -> Unit,
    action: String,
    enabled: Boolean = true,
) {
    ListItem(
        headlineContent = { Text(title) },
        supportingContent = detail?.let { { Text(it) } },
        trailingContent = { TextButton(onClick = onClick, enabled = enabled) { Text(action) } },
    )
    HorizontalDivider()
}

/** One download folder: a star marks the default; the menu holds the less common actions. */
@Composable
private fun StorageRootRow(
    label: String,
    path: String?,
    isDefault: Boolean,
    available: Boolean,
    onRepair: () -> Unit,
    onMakeDefault: () -> Unit,
    onRemove: () -> Unit,
) {
    var menu by remember { mutableStateOf(false) }
    val defaultDescription = stringResource(R.string.storage_default)
    val supporting = if (available) path else stringResource(R.string.storage_unavailable)
    ListItem(
        headlineContent = { Text(label) },
        supportingContent = supporting?.let { { Text(it) } },
        leadingContent = {
            if (isDefault) {
                Icon(Icons.Filled.Star, contentDescription = defaultDescription)
            } else {
                Icon(Icons.Outlined.Folder, contentDescription = null)
            }
        },
        trailingContent = {
            Row(verticalAlignment = Alignment.CenterVertically) {
                if (!available) {
                    TextButton(onClick = onRepair) { Text(stringResource(R.string.action_repair)) }
                }
                Box {
                    IconButton(onClick = { menu = true }) {
                        Icon(
                            Icons.Outlined.MoreVert,
                            contentDescription = stringResource(R.string.storage_folder_actions, label),
                        )
                    }
                    DropdownMenu(expanded = menu, onDismissRequest = { menu = false }) {
                        if (!isDefault && available) {
                            DropdownMenuItem(
                                text = { Text(stringResource(R.string.storage_set_default)) },
                                onClick = { menu = false; onMakeDefault() },
                            )
                        }
                        DropdownMenuItem(
                            text = { Text(stringResource(R.string.storage_remove_folder)) },
                            onClick = { menu = false; onRemove() },
                        )
                    }
                }
            }
        },
    )
    HorizontalDivider()
}

@Composable
private fun CenterMessage(message: String) {
    Box(Modifier.fillMaxSize().padding(24.dp), contentAlignment = Alignment.Center) {
        Text(message, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@Composable
private fun TorrentMenuItem(
    @StringRes label: Int,
    torrent: TorrentView?,
    action: TorrentAction,
    dismiss: () -> Unit,
    onClick: () -> Unit,
) {
    DropdownMenuItem(
        text = { Text(stringResource(label)) },
        enabled = torrent?.allows(action) == true,
        onClick = {
            dismiss()
            onClick()
        },
    )
}

@Composable
private fun ArchivedBanner(onRestore: () -> Unit) {
    Card(
        modifier = Modifier.fillMaxWidth().padding(horizontal = 12.dp, vertical = 8.dp),
        colors = CardDefaults.cardColors(MaterialTheme.colorScheme.secondaryContainer),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth().padding(start = 16.dp, end = 8.dp, top = 12.dp, bottom = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(
                Icons.Outlined.Archive,
                contentDescription = null,
                tint = MaterialTheme.colorScheme.onSecondaryContainer,
            )
            Column(Modifier.weight(1f).padding(horizontal = 12.dp)) {
                Text(
                    stringResource(R.string.detail_archived_title),
                    fontWeight = FontWeight.SemiBold,
                    color = MaterialTheme.colorScheme.onSecondaryContainer,
                )
                Text(
                    stringResource(R.string.detail_archived_detail),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSecondaryContainer,
                )
            }
            Button(onClick = onRestore) { Text(stringResource(R.string.action_restore)) }
        }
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
private fun SwipeableSnackbar(data: SnackbarData) {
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

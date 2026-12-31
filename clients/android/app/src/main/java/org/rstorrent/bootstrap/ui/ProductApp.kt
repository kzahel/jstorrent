@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package org.rstorrent.bootstrap.ui

import android.os.Build
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.outlined.Add
import androidx.compose.material.icons.outlined.Archive
import androidx.compose.material.icons.outlined.Folder
import androidx.compose.material.icons.outlined.Language
import androidx.compose.material.icons.outlined.Notifications
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material.icons.outlined.Speed
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Snackbar
import androidx.compose.material3.SnackbarData
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.SnackbarResult
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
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
import org.rstorrent.bootstrap.ProductEngineService
import org.rstorrent.bootstrap.BuildConfig
import org.rstorrent.bootstrap.R
import org.rstorrent.bootstrap.ProductNotificationNavigation
import org.rstorrent.bootstrap.ProductNotificationPreference
import org.rstorrent.bootstrap.ProductState
import org.rstorrent.bootstrap.ProductUiModel
import org.rstorrent.bootstrap.ShareLinkRequest
import org.rstorrent.bootstrap.ExternalIntakePhase
import org.rstorrent.bootstrap.GlobalPresentation
import org.rstorrent.bootstrap.TorrentListNotice
import org.rstorrent.bootstrap.splitMagnetLinks
import org.rstorrent.session.uniffi.ClientSettings
import org.rstorrent.session.uniffi.ClientSettingsPatch
import org.rstorrent.session.uniffi.ProductFeedbackPreview
import org.rstorrent.session.uniffi.SpeedRange
import org.rstorrent.session.uniffi.StorageRootAvailability
import org.rstorrent.session.uniffi.TorrentSettingsPatch
import org.rstorrent.session.uniffi.TorrentView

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

/**
 * Sends a command whose caller then presents it as done: closes a dialog,
 * leaves a screen, offers an undo. False when no service took it. A fixed
 * state has no service to refuse, so its command counts as sent.
 */
internal inline fun ProductUiModel.performed(action: ProductEngineService.() -> Unit): Boolean =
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

internal fun shareTorrent(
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
internal fun privateCopyNotice(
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
internal fun lifecycleControlsEnabled(
    model: ProductUiModel,
    host: ProductAppHost,
): Boolean {
    val connected by model.connected.collect()
    return connected || host.lifecycleControlsProvided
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

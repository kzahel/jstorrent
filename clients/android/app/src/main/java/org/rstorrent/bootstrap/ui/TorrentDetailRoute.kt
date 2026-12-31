@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package org.rstorrent.bootstrap.ui

import androidx.activity.compose.BackHandler
import androidx.annotation.StringRes
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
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
import androidx.compose.material.icons.outlined.Archive
import androidx.compose.material.icons.outlined.MoreVert
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material.icons.outlined.Speed
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SecondaryScrollableTabRow
import androidx.compose.material3.Tab
import androidx.compose.material3.TabRowDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.navigation.NavHostController
import androidx.navigation.compose.NavHost
import kotlinx.coroutines.launch
import org.rstorrent.bootstrap.FILE_CATALOG_PAGE_ROWS
import org.rstorrent.bootstrap.R
import org.rstorrent.bootstrap.ProductFilesSlice
import org.rstorrent.bootstrap.ProductUiModel
import org.rstorrent.bootstrap.TorrentPresentation
import org.rstorrent.bootstrap.fileShareRequest
import org.rstorrent.bootstrap.seedStopLimits
import org.rstorrent.bootstrap.torrentSettingsPatch
import org.rstorrent.session.uniffi.ClientSettings
import org.rstorrent.session.uniffi.FilePriority
import org.rstorrent.session.uniffi.TorrentOperationalState
import org.rstorrent.session.uniffi.TorrentSettingsPatch
import org.rstorrent.session.uniffi.TorrentView

@Composable
internal fun TorrentDetailRoute(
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

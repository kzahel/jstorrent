@file:OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)

package org.rstorrent.bootstrap.ui

import android.os.Build
import androidx.annotation.StringRes
import androidx.compose.foundation.clickable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.outlined.ArrowBack
import androidx.compose.material.icons.filled.Star
import androidx.compose.material.icons.outlined.Add
import androidx.compose.material.icons.outlined.BatterySaver
import androidx.compose.material.icons.outlined.BugReport
import androidx.compose.material.icons.outlined.Folder
import androidx.compose.material.icons.outlined.Info
import androidx.compose.material.icons.outlined.Language
import androidx.compose.material.icons.outlined.MoreVert
import androidx.compose.material.icons.outlined.NetworkCheck
import androidx.compose.material.icons.outlined.Notifications
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material.icons.outlined.Speed
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import androidx.navigation.NavHostController
import androidx.navigation.compose.NavHost
import kotlinx.coroutines.launch
import org.rstorrent.bootstrap.R
import org.rstorrent.bootstrap.ProductNotificationPreference
import org.rstorrent.bootstrap.ProductUiModel
import org.rstorrent.bootstrap.clientSettingsPatch
import org.rstorrent.session.uniffi.ClientSettings
import org.rstorrent.session.uniffi.ProductFeedbackPreview
import org.rstorrent.session.uniffi.StorageRootAvailability
import org.rstorrent.session.uniffi.StorageSettingsSnapshot
import org.rstorrent.bootstrap.ProductAppLanguage
import java.util.Locale

@Composable
internal fun StorageSettingsRoute(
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
internal fun SpeedLimitSettingsRoute(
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
internal fun NotificationSettingsRoute(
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
internal fun NetworkSettingsRoute(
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
internal fun PowerSettingsRoute(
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
internal fun LanguageSettingsRoute(navController: NavHostController) {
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
internal fun AdvancedSettingsRoute(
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

@Composable
internal fun SettingsHub(navController: NavHostController) {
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
internal fun SimpleRouteScreen(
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
internal fun ReadOnlySetting(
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

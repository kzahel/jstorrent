package org.rstorrent.bootstrap

import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import org.rstorrent.bootstrap.ui.CatalogRecoveryScreen
import org.rstorrent.bootstrap.ui.ChromeExtensionSetupDialog
import org.rstorrent.bootstrap.ui.ProductApp
import org.rstorrent.bootstrap.ui.RstorrentTheme
import org.rstorrent.bootstrap.ui.collect
import org.rstorrent.session.uniffi.CatalogRecoveryStatus

/** The product UI: catalog recovery, a failed service start, or the app itself. */
@Composable
internal fun ProductSurfaceContent(
    catalogRecovery: CatalogRecoveryModel,
    productUi: ProductUiModel,
    connector: ProductServiceConnector,
    router: MainActivityIntentRouter,
    pickers: MainActivityPickers,
    notifications: ProductNotificationAccess,
    launchers: MainActivityLaunchers,
    chromeExtensionSetup: ChromeExtensionSetup,
    appearance: ProductAppearance,
    onClose: () -> Unit,
    onShutdown: () -> Unit,
) {
    val recovery = catalogRecovery.status.collectAsStateWithLifecycle().value
    if (recovery != null) {
        RecoveryContent(recovery, catalogRecovery, pickers, launchers, appearance, onClose)
        return
    }
    if (connector.startFailed && connector.service == null) {
        StartFailedDialog(appearance, onRetry = connector::start, onClose = onClose)
        return
    }
    val chromeOs = LocalContext.current.isChromeOs()
    ProductApp(
        service = connector.service,
        onSelectStorage = { pickers.pickDownloadFolder() },
        onRepairStorage = { pickers.pickDownloadFolder(it) },
        onBrowseTorrent = pickers::pickTorrent,
        onExportTorrentList = pickers::exportTorrentList,
        onImportTorrentList = pickers::importTorrentList,
        notificationsGranted = notifications.granted,
        onRequestNotifications = notifications::requestPermission,
        onOpenNotificationSettings = notifications::openSettings,
        onOpenFeedback = launchers::openFeedback,
        onOpenPrivacy = launchers::openPrivacy,
        onConnectChromeExtension = if (chromeOs) chromeExtensionSetup::show else null,
        onShutdown = onShutdown,
        onBackgroundDownloads = notifications::setBackgroundDownloads,
        notificationNavigation = router.notificationNavigation,
        onNotificationNavigationConsumed = router::notificationNavigationConsumed,
        themeMode = appearance.themeMode,
        dynamicColor = appearance.dynamicColor,
        onThemeMode = appearance::setThemeMode,
        onDynamicColor = appearance::setDynamicColor,
        startDestination = appearance.startDestination,
        onPrimaryDestination = appearance::rememberDestination,
        model = productUi,
    )
    if (chromeExtensionSetup.visible) {
        // Only the notification state, not every engine update.
        val notificationState by productUi.notifications.collect()
        ChromeExtensionSetupDialog(
            ready = connector.service != null,
            busy = chromeExtensionSetup.busy,
            failed = chromeExtensionSetup.failed,
            onOpenChrome = chromeExtensionSetup::openChrome,
            notificationAction = ProductChromeExtensionSetup.notificationAction(notificationState),
            onAllowNotifications = notifications::requestPermission,
            onOpenNotificationSettings = notifications::openSettings,
            onDismiss = chromeExtensionSetup::dismiss,
        )
    }
}

@Composable
private fun RecoveryContent(
    status: CatalogRecoveryStatus,
    catalogRecovery: CatalogRecoveryModel,
    pickers: MainActivityPickers,
    launchers: MainActivityLaunchers,
    appearance: ProductAppearance,
    onClose: () -> Unit,
) {
    val exportState = catalogRecovery.export.collectAsStateWithLifecycle().value
    RstorrentTheme(mode = appearance.themeMode, dynamicColor = appearance.dynamicColor) {
        CatalogRecoveryScreen(
            status = status,
            exportState = exportState,
            onCheckForUpdates = launchers::openStoreListing,
            onExportTorrentList = pickers::exportFromCatalogRecovery,
            onCopyDetails = { launchers.copyCatalogRecoveryDetails(status.details) },
            onReportProblem = launchers::openRecoveryFeedback,
            onClose = onClose,
        )
    }
}

@Composable
private fun StartFailedDialog(
    appearance: ProductAppearance,
    onRetry: () -> Unit,
    onClose: () -> Unit,
) {
    RstorrentTheme(mode = appearance.themeMode, dynamicColor = appearance.dynamicColor) {
        AlertDialog(
            onDismissRequest = onClose,
            text = { Text(stringResource(R.string.error_operation_failed)) },
            confirmButton = {
                TextButton(onClick = onRetry) { Text(stringResource(R.string.action_retry)) }
            },
            dismissButton = {
                TextButton(onClick = onClose) { Text(stringResource(R.string.action_close)) }
            },
        )
    }
}

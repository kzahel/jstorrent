package org.rstorrent.bootstrap

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.runtime.mutableStateOf

/**
 * Notification permission and settings, and turning on background downloads,
 * which needs both. Create this with the activity, after its
 * [MainActivityPickers]: results are matched by registration order.
 */
internal class ProductNotificationAccess(
    private val activity: ComponentActivity,
    private val connector: ProductServiceConnector,
    private val requests: ProductPendingRequests,
) {
    private val grantedState = mutableStateOf(false)

    /** The app may post notifications. Compose observes it. */
    val granted: Boolean
        get() = grantedState.value

    private val permissionRequest =
        activity.registerForActivityResult(ActivityResultContracts.RequestPermission()) {
            refreshGranted()
            releaseLease(ProductEngineService.INTERACTION_NOTIFICATION_PERMISSION)
            connector.service?.refreshNotificationEligibility()
            if (granted) enableRequestedBackground() else requests.backgroundEnable = false
        }

    fun refreshGranted() {
        grantedState.value = activity.notificationPermissionGranted()
    }

    fun onResume() {
        refreshGranted()
        if (requests.notificationSettingsReturn) {
            requests.notificationSettingsReturn = false
            releaseLease(ProductEngineService.INTERACTION_NOTIFICATION_SETTINGS)
            enableRequestedBackground()
            // Still refused: the service was told above if it is bound, and
            // the request does not wait for another one.
            if (!granted) requests.backgroundEnable = false
        }
        connector.service?.refreshNotificationEligibility()
    }

    fun requestPermission() {
        if (activity.notificationPermissionGranted()) {
            grantedState.value = true
            connector.service?.refreshNotificationEligibility()
        } else {
            // Only Android 13 and newer can refuse it.
            withInteractionLease(ProductEngineService.INTERACTION_NOTIFICATION_PERMISSION) {
                permissionRequest.launch(Manifest.permission.POST_NOTIFICATIONS)
            }
        }
    }

    fun openSettings() {
        requests.notificationSettingsReturn = true
        runCatching {
            withInteractionLease(ProductEngineService.INTERACTION_NOTIFICATION_SETTINGS) {
                activity.startActivity(
                    Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                        .putExtra(Settings.EXTRA_APP_PACKAGE, activity.packageName),
                )
            }
        }.onFailure {
            requests.notificationSettingsReturn = false
            requests.backgroundEnable = false
        }
    }

    fun setBackgroundDownloads(enabled: Boolean) {
        val service = connector.service ?: return
        if (!enabled) {
            requests.backgroundEnable = false
            service.setBackgroundDownloadsEnabled(false)
            return
        }
        requests.backgroundEnable = true
        val notifications = service.state.value.notifications
        when {
            !activity.notificationPermissionGranted() -> requestPermission()
            !notifications.appNotificationsEnabled || !notifications.backgroundChannelEnabled ->
                openSettings()
            else -> enableRequestedBackground()
        }
    }

    /** Without a bound service the request waits for the next one. */
    private fun enableRequestedBackground() {
        if (!requests.backgroundEnable) return
        val service = connector.service ?: return
        requests.backgroundEnable = false
        service.setBackgroundDownloadsEnabled(true)
    }
}

internal fun Context.notificationPermissionGranted(): Boolean =
    Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
        checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) ==
        PackageManager.PERMISSION_GRANTED

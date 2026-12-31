package org.rstorrent.bootstrap

import android.app.Activity
import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import android.os.Bundle
import androidx.compose.runtime.mutableStateOf

/**
 * Turns the intents that reach the activity into product navigation and
 * external intakes. A consumed intent is replaced by a plain launcher intent,
 * so a recreated activity does not act on it again.
 */
internal class MainActivityIntentRouter(private val activity: Activity) {
    private val navigationState = mutableStateOf<ProductNotificationNavigation?>(null)
    private var navigationSequence = 0L

    /** Where a tapped notification leads, until the UI has gone there. */
    val notificationNavigation: ProductNotificationNavigation?
        get() = navigationState.value

    fun notificationNavigationConsumed(sequence: Long) {
        if (navigationState.value?.sequence == sequence) navigationState.value = null
    }

    fun restore(state: Bundle?) {
        navigationSequence = state?.getLong(STATE_SEQUENCE, 0L) ?: 0L
        navigationState.value =
            notificationDestination(
                sequence = navigationSequence,
                route = state?.getString(STATE_ROUTE),
                torrentId = state?.getString(STATE_TORRENT_ID),
                storageRootId = state?.getString(STATE_STORAGE_ROOT_ID),
            )
    }

    fun save(outState: Bundle) {
        val target = navigationState.value ?: return
        outState.putLong(STATE_SEQUENCE, target.sequence)
        when (target) {
            is ProductNotificationNavigation.Torrent -> {
                outState.putString(STATE_ROUTE, AndroidNotificationContract.ROUTE_TORRENT)
                outState.putString(STATE_TORRENT_ID, target.torrentId)
            }
            is ProductNotificationNavigation.StorageRepair -> {
                outState.putString(STATE_ROUTE, AndroidNotificationContract.ROUTE_STORAGE_REPAIR)
                target.rootId?.let { outState.putString(STATE_STORAGE_ROOT_ID, it) }
            }
        }
    }

    /** Returns the intent to continue with, or null when [command] is not a notification tap. */
    fun consumeNotificationRoute(command: Intent): Intent? {
        val action = command.action ?: return null
        val notification =
            AndroidNotificationContract.routedNotification(activity.packageName, action)
                ?: return null
        activity
            .getSystemService(NotificationManager::class.java)
            .cancel(notification.tag, notification.id)
        navigationSequence += 1
        notificationDestination(
            sequence = navigationSequence,
            route = command.getStringExtra(AndroidNotificationContract.EXTRA_ROUTE),
            torrentId = command.getStringExtra(AndroidNotificationContract.EXTRA_TORRENT_ID),
            storageRootId =
                command.getStringExtra(AndroidNotificationContract.EXTRA_STORAGE_ROOT_ID),
        )?.let { navigationState.value = it }
        return replaceWithLauncherIntent()
    }

    /**
     * Passes the service command for an external magnet or torrent to [admit].
     * Returns the intent to continue with, or null when [command] is not one.
     */
    fun consumeExternalView(command: Intent, admit: (Intent) -> Unit): Intent? {
        if (!isExternalViewAction(command.action) || command.isChromeOsCompanionLaunch()) {
            return null
        }
        val classification =
            ExternalIntentClassifier.classify(
                ExternalIntentInput(
                    action = command.action,
                    data = command.dataString,
                    scheme = command.scheme,
                    mimeType = command.type,
                    path = command.data?.path,
                    hasSelector = command.selector != null,
                    hasClipData = command.clipData != null,
                    packageOverride = command.`package`,
                    hasReadGrant =
                        command.flags and Intent.FLAG_GRANT_READ_URI_PERMISSION != 0,
                ),
            )
        if (classification == ExternalIntentClassification.NotExternalView) return null
        admit(externalIntakeCommand(command, classification))
        return replaceWithLauncherIntent()
    }

    private fun externalIntakeCommand(
        command: Intent,
        classification: ExternalIntentClassification,
    ): Intent =
        Intent(activity, ProductEngineService::class.java).apply {
            action = ProductEngineService.externalIntakeAction(activity.packageName)
            addFlags(command.flags and Intent.FLAG_GRANT_READ_URI_PERMISSION)
            when (classification) {
                ExternalIntentClassification.NotExternalView -> Unit
                is ExternalIntentClassification.Rejected ->
                    putExtra(MainActivity.EXTRA_EXTERNAL_REJECTION, classification.reason.name)
                is ExternalIntentClassification.Magnet ->
                    putExtra(MainActivity.EXTRA_EXTERNAL_SOURCE, classification.source.reveal())
                is ExternalIntentClassification.Content -> {
                    putExtra(MainActivity.EXTRA_EXTERNAL_SOURCE, classification.source.reveal())
                    putExtra(
                        MainActivity.EXTRA_EXTERNAL_MIME_TYPE,
                        classification.announcedMimeType,
                    )
                }
            }
        }

    private fun replaceWithLauncherIntent(): Intent =
        Intent(activity, MainActivity::class.java).apply {
            action = Intent.ACTION_MAIN
            addCategory(Intent.CATEGORY_LAUNCHER)
            activity.intent = this
        }

    private companion object {
        const val STATE_SEQUENCE = "notification_sequence"
        const val STATE_ROUTE = "notification_route"
        const val STATE_TORRENT_ID = "notification_torrent_id"
        const val STATE_STORAGE_ROOT_ID = "notification_storage_root_id"
    }
}

/**
 * The destination a notification names, or null when the route or its torrent
 * is not one of ours. An unusable storage root still leads to storage repair.
 */
internal fun notificationDestination(
    sequence: Long,
    route: String?,
    torrentId: String?,
    storageRootId: String?,
): ProductNotificationNavigation? =
    when (route) {
        AndroidNotificationContract.ROUTE_TORRENT ->
            torrentId
                ?.takeIf(TORRENT_ID_PATTERN::matches)
                ?.let { ProductNotificationNavigation.Torrent(sequence, it) }
        AndroidNotificationContract.ROUTE_STORAGE_REPAIR ->
            ProductNotificationNavigation.StorageRepair(
                sequence,
                storageRootId?.takeIf { it.isNotBlank() && it.length <= MAX_ROOT_ID_LENGTH },
            )
        else -> null
    }

/** Commands for the bootstrap engine, which run on the diagnostic surface. */
internal fun isDiagnosticAction(action: String?): Boolean =
    action == BootstrapContract.ACTION_START ||
        action == BootstrapContract.ACTION_CANCEL ||
        action == BootstrapContract.ACTION_OBSERVE ||
        action == BootstrapContract.ACTION_VERIFY

internal fun Intent.isChromeOsCompanionLaunch(): Boolean {
    val uri = data ?: return false
    return isExternalViewAction(action) &&
        ProductChromeExtensionSetup.acceptsLaunch(
            uri.scheme, uri.host, uri.path, uri.query, uri.fragment, uri.port, uri.userInfo,
        )
}

internal fun Context.isChromeOs(): Boolean =
    packageManager.hasSystemFeature("org.chromium.arc") ||
        packageManager.hasSystemFeature("org.chromium.arc.device_management")

private val TORRENT_ID_PATTERN = Regex("^t1-[0-9a-f]{32}$")
private const val MAX_ROOT_ID_LENGTH = 128

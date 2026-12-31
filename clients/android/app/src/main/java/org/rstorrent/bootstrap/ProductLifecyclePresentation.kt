package org.rstorrent.bootstrap

import android.content.Context

/** The bounded decision code published in state and recorded in the log. */
internal fun productLifecycleDecisionReason(decision: ProductLifetimeDecision): String =
    when (decision) {
        is ProductLifetimeDecision.Retain -> "retain_${decision.reason.name.lowercase()}"
        is ProductLifetimeDecision.Wait -> "wait_${decision.reason.name.lowercase()}"
        is ProductLifetimeDecision.Stop -> "stop_${decision.reason.name.lowercase()}"
    }

/** The ongoing notification's text for the reason the service is retained. */
internal fun Context.productLifecycleNotificationText(
    snapshot: ProductLifecycleCoordinatorSnapshot,
    product: ProductState,
): String =
    when ((snapshot.decision as? ProductLifetimeDecision.Retain)?.reason) {
        ProductLifetimeRetentionReason.ACTIVE_DOWNLOAD -> {
            val work = snapshot.work ?: ProductLifetimeWork()
            when {
                work.downloading > 0 ->
                    resources.getQuantityString(
                        R.plurals.notification_downloading_torrents,
                        work.downloading,
                        work.downloading,
                    )
                work.checking > 0 -> getString(R.string.notification_checking_downloads)
                else -> getString(R.string.notification_starting_downloads)
            }
        }
        ProductLifetimeRetentionReason.WAITING_FOR_UNMETERED_NETWORK ->
            getString(R.string.notification_waiting_unmetered)
        ProductLifetimeRetentionReason.BACKGROUND_SEEDING ->
            getString(R.string.notification_seeding_background)
        ProductLifetimeRetentionReason.CHROMEOS_COMPANION ->
            getString(R.string.notification_chrome_connected)
        ProductLifetimeRetentionReason.CHROMEOS_RECONNECT_GRACE ->
            getString(R.string.notification_chrome_reconnect)
        else -> productOngoingNotificationText(product)
    }

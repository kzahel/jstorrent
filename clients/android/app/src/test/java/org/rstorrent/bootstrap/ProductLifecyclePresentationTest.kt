package org.rstorrent.bootstrap

import org.junit.Assert.assertEquals
import org.junit.Test

class ProductLifecyclePresentationTest {
    @Test
    fun decisionReasonsKeepTheirLogcatCodes() {
        assertEquals(
            "retain_active_download",
            productLifecycleDecisionReason(
                ProductLifetimeDecision.Retain(
                    ProductLifetimeRetentionReason.ACTIVE_DOWNLOAD,
                    foregroundRequired = true,
                    stickyAllowed = true,
                ),
            ),
        )
        assertEquals(
            "wait_view_resync",
            productLifecycleDecisionReason(
                ProductLifetimeDecision.Wait(
                    ProductLifetimeWaitReason.VIEW_RESYNC,
                    deadlineMillis = 1,
                    foregroundRequired = true,
                ),
            ),
        )
        assertEquals(
            "stop_data_sync_timeout",
            productLifecycleDecisionReason(
                ProductLifetimeDecision.Stop(ProductLifetimeStopReason.DATA_SYNC_TIMEOUT),
            ),
        )
    }
}

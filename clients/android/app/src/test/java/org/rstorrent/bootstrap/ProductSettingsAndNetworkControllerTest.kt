package org.rstorrent.bootstrap

import org.junit.Assert.assertEquals
import org.junit.Test
import org.rstorrent.bootstrap.uniffi.AndroidApplicationNetworkPrerequisite.ALLOWED
import org.rstorrent.bootstrap.uniffi.AndroidApplicationNetworkPrerequisite.WAITING_FOR_UNMETERED_NETWORK

class ProductSettingsAndNetworkControllerTest {
    private fun network(unmeteredOnly: Boolean, notMetered: Boolean) =
        AndroidDefaultNetworkState(
            unmeteredNetworksOnly = unmeteredOnly,
            blockedFactRequired = false,
            currentNetworkToken = 1,
            capabilities =
                AndroidNetworkCapabilityFacts(
                    internet = true,
                    validated = true,
                    notMetered = notMetered,
                    notSuspended = true,
                ),
        )

    @Test
    fun meteredNetworkWaitsOnlyUnderTheUnmeteredPolicy() {
        val metered = network(unmeteredOnly = true, notMetered = false)
        assertEquals(WAITING_FOR_UNMETERED_NETWORK, desiredNetworkPrerequisite(metered, false))
        assertEquals(
            ALLOWED,
            desiredNetworkPrerequisite(metered.copy(unmeteredNetworksOnly = false), false),
        )
        assertEquals(
            ALLOWED,
            desiredNetworkPrerequisite(network(unmeteredOnly = true, notMetered = true), false),
        )
    }

    @Test
    fun unknownNetworkFailsClosedUnderTheUnmeteredPolicy() {
        val unobserved =
            AndroidDefaultNetworkState(unmeteredNetworksOnly = true, blockedFactRequired = true)
        assertEquals(WAITING_FOR_UNMETERED_NETWORK, desiredNetworkPrerequisite(unobserved, false))
    }

    @Test
    fun closedRecoveryGateOverridesAnUnrestrictedNetwork() {
        val unrestricted = network(unmeteredOnly = false, notMetered = true)
        assertEquals(WAITING_FOR_UNMETERED_NETWORK, desiredNetworkPrerequisite(unrestricted, true))
    }
}

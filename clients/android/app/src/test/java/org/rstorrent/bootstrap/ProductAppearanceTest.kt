package org.rstorrent.bootstrap

import org.junit.Assert.assertEquals
import org.junit.Test
import org.rstorrent.bootstrap.ui.ProductThemeMode

class ProductAppearanceTest {
    @Test
    fun aRememberedThemeIsRestoredAndAnythingElseFollowsTheSystem() {
        ProductThemeMode.entries.forEach { assertEquals(it, themeModeFromPreference(it.name)) }
        listOf(null, "", "dark", "SEPIA").forEach {
            assertEquals(ProductThemeMode.SYSTEM, themeModeFromPreference(it))
        }
    }
}

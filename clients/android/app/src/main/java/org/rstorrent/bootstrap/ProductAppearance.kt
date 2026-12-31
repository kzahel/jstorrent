package org.rstorrent.bootstrap

import android.content.Context
import android.content.SharedPreferences
import androidx.compose.runtime.mutableStateOf
import org.rstorrent.bootstrap.ui.PrimaryDestination
import org.rstorrent.bootstrap.ui.ProductThemeMode

/** Theme and last destination, kept in UI preferences. An unreadable value takes its default. */
internal class ProductAppearance(private val context: Context) {
    private val themeModeState = mutableStateOf(ProductThemeMode.SYSTEM)
    private val dynamicColorState = mutableStateOf(true)

    val themeMode: ProductThemeMode
        get() = themeModeState.value
    val dynamicColor: Boolean
        get() = dynamicColorState.value

    /** The destination the app opens on; later visits do not change it. */
    var startDestination = PrimaryDestination.TORRENTS
        private set

    /** Call once the activity has its context. */
    fun load() {
        val preferences = preferences()
        themeModeState.value =
            themeModeFromPreference(
                runCatching { preferences.getString(PREFERENCE_THEME_MODE, null) }.getOrNull(),
            )
        dynamicColorState.value = preferences.getBoolean(PREFERENCE_DYNAMIC_COLOR, true)
        startDestination = PrimaryDestination.fromPreference(storedDestination(preferences))
    }

    fun setThemeMode(mode: ProductThemeMode) {
        themeModeState.value = mode
        preferences().edit().putString(PREFERENCE_THEME_MODE, mode.name).apply()
    }

    fun setDynamicColor(enabled: Boolean) {
        dynamicColorState.value = enabled
        preferences().edit().putBoolean(PREFERENCE_DYNAMIC_COLOR, enabled).apply()
    }

    fun rememberDestination(destination: PrimaryDestination) {
        val preferences = preferences()
        if (storedDestination(preferences) == destination.name) return
        preferences.edit().putString(PREFERENCE_PRIMARY_DESTINATION, destination.name).apply()
    }

    private fun storedDestination(preferences: SharedPreferences): String? =
        runCatching { preferences.getString(PREFERENCE_PRIMARY_DESTINATION, null) }.getOrNull()

    private fun preferences(): SharedPreferences =
        context.getSharedPreferences(PRODUCT_PREFERENCES, Context.MODE_PRIVATE)

    private companion object {
        const val PRODUCT_PREFERENCES = "product_ui"
        const val PREFERENCE_THEME_MODE = "theme_mode"
        const val PREFERENCE_DYNAMIC_COLOR = "dynamic_color"
        const val PREFERENCE_PRIMARY_DESTINATION = "primary_destination"
    }
}

/** A remembered name that no longer exists follows the system. */
internal fun themeModeFromPreference(name: String?): ProductThemeMode =
    ProductThemeMode.entries.firstOrNull { it.name == name } ?: ProductThemeMode.SYSTEM

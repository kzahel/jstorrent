package org.rstorrent.bootstrap

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.net.Uri
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.compose.runtime.mutableStateOf
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch

/** Hands the user over to other apps: the browser, the store and the clipboard. */
internal class MainActivityLaunchers(
    private val activity: ComponentActivity,
    private val connector: ProductServiceConnector,
) {
    fun openStoreListing() {
        for (uri in catalogRecoveryStoreUris(activity.packageName)) {
            try {
                activity.startActivity(viewIntent(uri))
                return
            } catch (_: ActivityNotFoundException) {
                continue
            }
        }
        toast(R.string.catalog_recovery_store_unavailable)
    }

    fun copyCatalogRecoveryDetails(details: String) {
        activity
            .getSystemService(ClipboardManager::class.java)
            .setPrimaryClip(
                ClipData.newPlainText(
                    activity.getString(R.string.catalog_recovery_details_label),
                    details,
                ),
            )
    }

    /** The plain feedback page; recovery has no engine to prepare a reviewed URL. */
    fun openRecoveryFeedback() = launchFeedback(AndroidFeedbackUrl.BASE_URL)

    fun openFeedback(includeStatistics: Boolean, expectedUrl: String) {
        val service = connector.service ?: return
        activity.lifecycleScope.launch {
            runCatching {
                service.confirmProductFeedback(includeStatistics, expectedUrl)
            }.onSuccess(::launchFeedback)
                .onFailure { showFeedbackFailure() }
        }
    }

    fun openPrivacy() {
        runCatching { activity.startActivity(viewIntent(PRODUCT_PRIVACY_URL)) }
            .onFailure { showFeedbackFailure() }
    }

    private fun launchFeedback(url: String) {
        AndroidFeedbackLauncher.launchReviewed(
            url = url,
            startExternalActivity = activity::startActivity,
            onFailure = ::showFeedbackFailure,
        )
    }

    private fun showFeedbackFailure() = toast(R.string.feedback_open_failed)

    private fun toast(message: Int) =
        Toast.makeText(activity, message, Toast.LENGTH_LONG).show()

    private companion object {
        const val PRODUCT_PRIVACY_URL = "https://jstorrent.com/privacy.html"
    }
}

/** The ChromeOS dialog that prepares the companion and opens the extension's page. */
internal class ChromeExtensionSetup(
    private val activity: ComponentActivity,
    private val connector: ProductServiceConnector,
) {
    private val visibleState = mutableStateOf(false)
    private val busyState = mutableStateOf(false)
    private val failedState = mutableStateOf(false)
    private var job: Job? = null

    val visible: Boolean
        get() = visibleState.value
    val busy: Boolean
        get() = busyState.value
    val failed: Boolean
        get() = failedState.value

    /** The user asked for the dialog in the app. */
    fun show() {
        visibleState.value = true
    }

    /** Chrome opened the app to set up the companion. */
    fun showForCompanionLaunch() {
        visibleState.value = true
        failedState.value = false
    }

    fun dismiss() {
        job?.cancel()
        visibleState.value = false
    }

    fun openChrome() {
        if (!activity.isChromeOs() || busy) return
        val service = connector.service ?: return
        busyState.value = true
        failedState.value = false
        job =
            activity.lifecycleScope.launch {
                try {
                    service.prepareChromeExtensionSetup()
                    activity.startActivity(viewIntent(ProductChromeExtensionSetup.HANDOFF_URL))
                    visibleState.value = false
                } catch (canceled: CancellationException) {
                    throw canceled
                } catch (_: Exception) {
                    // No raw transport/platform error or URL authority enters UI.
                    failedState.value = true
                } finally {
                    busyState.value = false
                }
            }
    }
}

private fun viewIntent(uri: String): Intent = Intent(Intent.ACTION_VIEW, Uri.parse(uri))

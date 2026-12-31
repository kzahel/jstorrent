package org.rstorrent.bootstrap

import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.util.Log
import android.widget.TextView
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.viewModels

/**
 * The app's launcher activity. It routes intents to the product UI or to the
 * diagnostic surface and passes lifecycle events to the collaborators, which
 * own the service binding, the pickers and the notification permission.
 */
class MainActivity : ComponentActivity() {
    private val catalogRecovery: CatalogRecoveryModel by viewModels()

    /**
     * Outlives the binding: it keeps presenting the last state while the
     * activity is stopped and unbound, so returning does not blank the UI.
     */
    private val productUi: ProductUiModel by viewModels()
    private val router = MainActivityIntentRouter(this)
    private val requests = ProductPendingRequests()
    private val testLaunch = ProductTestLaunchState(requests)
    private val connector = ProductServiceConnector(this, requests, testLaunch)

    // Both register for activity results, which are matched by creation order.
    private val pickers = MainActivityPickers(this, connector, requests)
    private val notifications = ProductNotificationAccess(this, connector, requests)

    private val launchers = MainActivityLaunchers(this, connector)
    private val chromeExtensionSetup = ChromeExtensionSetup(this, connector)
    private val appearance = ProductAppearance(this)

    /** The product UI is the content, rather than the diagnostic surface. */
    private var productMode = false

    /** The diagnostic command waiting for a folder. */
    private var pendingDiagnostic: Intent? = null

    override fun attachBaseContext(newBase: Context) {
        super.attachBaseContext(ProductAppLanguage.wrap(newBase))
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        notifications.refreshGranted()
        appearance.load()
        requests.restore(savedInstanceState)
        router.restore(savedInstanceState)
        route(intent)
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        requests.save(outState)
        router.save(outState)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        route(intent)
    }

    override fun onStart() {
        super.onStart()
        ProductInteractionRegistry.setActivityVisible(this, true)
        ProductAppLanguage.onActivityStarted()
    }

    override fun onResume() {
        super.onResume()
        if (productMode) connector.start()
        notifications.onResume()
        // Android settings can revoke a folder grant while the app is away.
        // After a stop no service is bound yet; the connector rechecks then.
        connector.service?.refreshSafStorageState()
    }

    override fun onStop() {
        ProductInteractionRegistry.setActivityVisible(this, false)
        connector.onStop()
        super.onStop()
    }

    override fun onDestroy() {
        if (isFinishing) ProductForegroundSessionEpoch.hideProductSurface()
        super.onDestroy()
    }

    private fun route(command: Intent) {
        val routed = router.consumeNotificationRoute(command) ?: command
        if (isDiagnosticAction(routed.action)) {
            showDiagnosticSurface()
            handleDiagnostic(routed)
        } else {
            showProductSurface(
                router.consumeExternalView(routed, connector::queueExternalIntake) ?: routed,
            )
        }
    }

    private fun showProductSurface(command: Intent) {
        val companionLaunch = command.isChromeOsCompanionLaunch()
        val debuggable = ProductSafDocuments.isDebuggable(this)
        val arguments = IntentLaunchArguments(command)
        if (companionLaunch && isChromeOs()) chromeExtensionSetup.showForCompanionLaunch()
        ProductForegroundSessionEpoch.showProductSurface()
        connector.recordForegroundIfPending()
        if (!ProductDataSyncQuotaFence.clearForUserVisibleStart(this)) {
            Log.w("RSTorrentProduct", "product_quota_fence clear_failed=true")
        }
        if (debuggable) releaseFolderGrantsForTest(arguments)
        if (!productMode) {
            productMode = true
            setProductContent()
        }
        if (debuggable) testLaunch.acceptDebug(arguments, connector.service)
        testLaunch.acceptMagnet(arguments, connector.service)
        if (companionLaunch) connector.enableChromeOsCompanion()
        arguments.takeText(EXTRA_COMPANION_ROOT_REQUEST)?.let { requestId ->
            requests.companionRootRequestId = requestId
            pickers.pickDownloadFolder(arguments.takeText(EXTRA_COMPANION_REPAIR_ROOT))
        }
        if (debuggable && arguments.takeFlag(EXTRA_PRODUCT_SELECT_SAF)) {
            pickers.pickDownloadFolder()
        }
        connector.startIfResumed()
    }

    private fun releaseFolderGrantsForTest(arguments: LaunchArguments) {
        if (arguments.takeFlag(EXTRA_PRODUCT_RELEASE_SAF_GRANT)) {
            ProductSafDocuments.releaseSelectedTreeForTest(this)
        }
        arguments.takeText(EXTRA_PRODUCT_RELEASE_SAF_ROOT)?.let { rootId ->
            ProductSafDocuments.releaseTreeForTest(this, rootId)
        }
    }

    private fun setProductContent() {
        setContent {
            ProductSurfaceContent(
                catalogRecovery = catalogRecovery,
                productUi = productUi,
                connector = connector,
                router = router,
                pickers = pickers,
                notifications = notifications,
                launchers = launchers,
                chromeExtensionSetup = chromeExtensionSetup,
                appearance = appearance,
                onClose = ::finish,
                onShutdown = {
                    connector.service?.shutdownFromUi()
                    finishAndRemoveTask()
                },
            )
        }
    }

    private fun showDiagnosticSurface() {
        ProductForegroundSessionEpoch.hideProductSurface()
        if (productMode) {
            productMode = false
            connector.abandon()
        }
        setContentView(
            TextView(this).apply {
                text = getString(R.string.engine_bootstrap_name)
                textSize = 18f
                setPadding(32, 32, 32, 32)
            },
        )
    }

    private fun handleDiagnostic(command: Intent) {
        val storage = command.getStringExtra("storage") ?: "private"
        if (
            command.action == BootstrapContract.ACTION_START &&
            storage.startsWith("saf-") &&
            command.getStringExtra("tree_uri") == null
        ) {
            pendingDiagnostic = Intent(command)
            val initial =
                command.getStringExtra("tree_initial_uri")
                    ?: MainActivityPickers.DOWNLOAD_FOLDER_URI
            startActivityForResult(documentTreeIntent(initial), TREE_REQUEST)
            return
        }
        dispatchDiagnostic(command)
        finishIfRequested(command)
    }

    @SuppressLint("WrongConstant")
    override fun onActivityResult(
        requestCode: Int,
        resultCode: Int,
        data: Intent?,
    ) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != TREE_REQUEST) return
        val command = pendingDiagnostic ?: error("SAF command was not retained")
        val treeUri = data?.data
        if (resultCode != RESULT_OK || treeUri == null) {
            finish()
            return
        }
        val flags =
            data.flags and (
                Intent.FLAG_GRANT_READ_URI_PERMISSION or
                    Intent.FLAG_GRANT_WRITE_URI_PERMISSION
            )
        contentResolver.takePersistableUriPermission(treeUri, flags)
        command.putExtra("tree_uri", treeUri.toString())
        dispatchDiagnostic(command)
        pendingDiagnostic = null
        finishIfRequested(command)
    }

    private fun dispatchDiagnostic(command: Intent) {
        val serviceIntent =
            Intent(this, EngineService::class.java).apply {
                action = command.action ?: BootstrapContract.ACTION_START
                replaceExtras(command.extras ?: Bundle())
            }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            startForegroundService(serviceIntent)
        } else {
            startService(serviceIntent)
        }
    }

    private fun finishIfRequested(command: Intent) {
        if (command.getBooleanExtra("finish_activity", false)) finish()
    }

    companion object {
        private const val TREE_REQUEST = 51
        const val EXTRA_PRODUCT_MAGNET = "product_magnet"
        const val EXTRA_PRODUCT_TRACKER_HTTPS_POLICY = "product_tracker_https_policy"
        const val EXTRA_PRODUCT_ENCRYPTION_POLICY = "product_encryption_policy"
        const val EXTRA_PRODUCT_MSE_EVIDENCE = "product_mse_evidence"
        const val EXTRA_PRODUCT_DOWNLOAD_ADMISSION_EVIDENCE =
            "product_download_admission_evidence"
        const val EXTRA_PRODUCT_SEED_ADMISSION_EVIDENCE =
            "product_seed_admission_evidence"
        const val EXTRA_PRODUCT_BANDWIDTH_POLICY = "product_bandwidth_policy"
        const val EXTRA_PRODUCT_IPV6_POLICY = "product_ipv6_policy"
        const val EXTRA_PRODUCT_UNMETERED_NETWORK_POLICY =
            "product_unmetered_network_policy"
        const val EXTRA_PRODUCT_LIFECYCLE_EVIDENCE = "product_lifecycle_evidence"
        const val EXTRA_PRODUCT_QUOTA_RESTART_EVIDENCE =
            "product_quota_restart_evidence"
        const val EXTRA_PRODUCT_TORRENT_ACTION = "product_torrent_action"
        const val EXTRA_PRODUCT_TORRENT_ID = "product_torrent_id"
        const val EXTRA_PRODUCT_DATA_RESET = "product_data_reset"
        const val EXTRA_PRODUCT_TORRENT_BASE64 = "product_torrent_base64"
        const val EXTRA_PRODUCT_WANTED_FILE_RANGES = "product_wanted_file_ranges"
        const val EXTRA_PRODUCT_START_CONTENT = "product_start_content"
        const val EXTRA_PRODUCT_AWAIT_FILE_SELECTION = "product_await_file_selection"
        const val EXTRA_PRODUCT_SKIP_FILES = "product_skip_files"
        const val EXTRA_PRODUCT_TRACKER_EVIDENCE_TORRENT = "product_tracker_evidence_torrent"
        const val EXTRA_PRODUCT_SELECT_SAF = "product_select_saf"
        const val EXTRA_PRODUCT_RELEASE_SAF_GRANT = "product_release_saf_grant"
        const val EXTRA_PRODUCT_RELEASE_SAF_ROOT = "product_release_saf_root"
        const val EXTRA_COMPANION_ROOT_REQUEST = "companion_root_request"
        const val EXTRA_COMPANION_REPAIR_ROOT = "companion_repair_root"
        const val EXTRA_EXTERNAL_SOURCE = "external_intake_source"
        const val EXTRA_EXTERNAL_MIME_TYPE = "external_intake_mime_type"
        const val EXTRA_EXTERNAL_REJECTION = "external_intake_rejection"
    }
}

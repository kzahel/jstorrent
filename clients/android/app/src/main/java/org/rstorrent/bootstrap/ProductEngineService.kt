package org.rstorrent.bootstrap

import android.app.Service
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Binder
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import java.io.File
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.rstorrent.bootstrap.ui.productFailureDetail
import org.rstorrent.bootstrap.uniffi.AndroidApplicationClient
import org.rstorrent.bootstrap.uniffi.AndroidApplicationConfig
import org.rstorrent.bootstrap.uniffi.AndroidApplicationNetworkPrerequisite
import org.rstorrent.bootstrap.uniffi.AndroidNetworkPolicy
import org.rstorrent.bootstrap.uniffi.AndroidPlatformStorageRoot
import org.rstorrent.bootstrap.uniffi.diagnoseCatalog
import org.rstorrent.session.uniffi.CatalogRecoveryStatus
import org.rstorrent.session.uniffi.ClientSettingsPatch
import org.rstorrent.session.uniffi.Command
import org.rstorrent.session.uniffi.DiagnosticCategory
import org.rstorrent.session.uniffi.DiagnosticProfile
import org.rstorrent.session.uniffi.DiagnosticSeverity
import org.rstorrent.session.uniffi.FilePriority
import org.rstorrent.session.uniffi.FileSafetySettings
import org.rstorrent.session.uniffi.FileSelectionIntent
import org.rstorrent.session.uniffi.FileSelectionOverride
import org.rstorrent.session.uniffi.FileView
import org.rstorrent.session.uniffi.LibraryMediaItemView
import org.rstorrent.session.uniffi.PendingFileSelectionBase
import org.rstorrent.session.uniffi.ProductSummary
import org.rstorrent.session.uniffi.RemovalDataPolicy
import org.rstorrent.session.uniffi.RequestEnvelope
import org.rstorrent.session.uniffi.ResponseEnvelope
import org.rstorrent.session.uniffi.ResponseOutcome
import org.rstorrent.session.uniffi.SpeedRange
import org.rstorrent.session.uniffi.TorrentSettingsPatch

class ProductEngineService : Service() {
    override fun attachBaseContext(newBase: Context) {
        super.attachBaseContext(ProductAppLanguage.wrap(newBase))
    }

    inner class LocalBinder : Binder() {
        val service: ProductEngineService
            get() = this@ProductEngineService
    }

    private val binder = LocalBinder()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private val requestPrefix = UUID.randomUUID().toString()
    private val requestIds = AtomicLong(1)
    private val stopped = AtomicBoolean(false)
    private val stopRequested = AtomicBoolean(false)
    private val latestStartId = AtomicInteger(0)
    @Volatile private var startCommandReceived = false
    private val firstStartCommand = CompletableDeferred<Boolean>()
    private val foreground = AtomicBoolean(false)
    private val foregroundOwnership = Any()
    @Volatile private var dataSyncQuotaTimedOut = false
    private val backgroundAdmitted = AtomicBoolean(false)
    private val recoveryNetworkGateClosed = AtomicBoolean(false)
    private enum class StartupRejection { QUOTA_EXHAUSTED, FOREGROUND_DENIED }

    private var startupRejection: StartupRejection? = null
    private val shutdownComplete = CompletableDeferred<Unit>()
    private val clientReady = CompletableDeferred<Unit>()
    private val presentationRequests = PresentationRequests()
    private val mutableState = MutableStateFlow(ProductState())
    val state: StateFlow<ProductState> = mutableState.asStateFlow()

    internal data class ResourceSnapshot(
        val shutdownComplete: Boolean,
        val interactionLeases: Int,
        val notificationReceiverRegistered: Boolean,
        val wakeLockHeld: Boolean,
        val networkCallbackRegistered: Boolean,
        val foreground: Boolean,
        val backgroundAdmitted: Boolean,
        val lifecycleRevision: Long,
        val lifecycleDeadlineScheduled: Boolean,
        val companionConnections: Int,
    )

    @Volatile private lateinit var client: AndroidApplicationClient
    @Volatile private var clientOpen = false
    private lateinit var presentationRepository: AndroidPresentationRepository
    private var initializationJob: Job? = null
    private var powerNotificationJob: Job? = null
    private lateinit var notificationCoordinator: AndroidNotificationCoordinator
    private lateinit var lifecycleCoordinator: ProductLifecycleCoordinator
    private val interactionLeases = ConcurrentHashMap.newKeySet<String>()
    private var powerLock: PowerManager.WakeLock? = null
    private val productPrivacyMutation = Mutex()
    private val productCommandMutation = Mutex()
    private val diagnostics by lazy {
        ProductEngineDiagnostics(
            context = this,
            scope = scope,
            clientReady = clientReady,
            currentClient = { client },
            state = state,
            dispatchAwait = host::dispatchAwait,
            setUnmeteredNetworksOnly = settings::setUnmeteredNetworksOnly,
            reportError = ::reportError,
        )
    }

    /** Lends the owners above to the domain controllers below. */
    private val host =
        object : ProductServiceHost {
            override val context: Context get() = this@ProductEngineService
            override val scope get() = this@ProductEngineService.scope
            override val mutableState get() = this@ProductEngineService.mutableState
            override val client get() = this@ProductEngineService.client
            override val clientOpen get() = this@ProductEngineService.clientOpen
            override val clientReady get() = this@ProductEngineService.clientReady
            override val stopped get() = this@ProductEngineService.stopped.get()
            override val dataResetActive get() = dataReset.isActive
            override val notifications get() = notificationCoordinator
            override val lifecycle get() = lifecycleCoordinator
            override val interactionLeaseCount get() = interactionLeases.size

            override fun rejectMutationDuringDataReset(): Boolean =
                this@ProductEngineService.rejectMutationDuringDataReset()

            override fun reportError(error: Throwable) = this@ProductEngineService.reportError(error)

            override fun nextRequestId(): String =
                "android-$requestPrefix-${requestIds.getAndIncrement()}"

            override fun currentSafRootForAdd(): String? = saf.currentSafRootForAdd()

            override fun dispatch(command: Command) {
                scope.launch {
                    try {
                        clientReady.await()
                        dispatchAwait(command)
                    } catch (error: Throwable) {
                        reportError(error)
                    }
                }
            }

            override suspend fun dispatchAwait(command: Command) {
                dispatchForResponse(command)
            }

            override suspend fun dispatchForResponse(
                command: Command,
                expectedRevision: String?,
                dataResetOwner: Boolean,
            ): ResponseEnvelope {
                if (dataResetActive && !dataResetOwner) {
                    throw ProductDataResetInProgressException()
                }
                val request =
                    RequestEnvelope(1U.toUShort(), nextRequestId(), expectedRevision, command)
                val response =
                    if (dataResetOwner) {
                        client.dispatch(request)
                    } else {
                        withProductCommand { client.dispatch(request) }
                    }
                val outcome = response.outcome
                if (outcome is ResponseOutcome.Error) error(outcome.error.message)
                return response
            }

            override suspend fun <T> withProductCommand(mutation: suspend () -> T): T =
                productCommandMutation.withLock {
                    if (dataResetActive) throw ProductDataResetInProgressException()
                    mutation()
                }

            override suspend fun awaitProductCommands() = productCommandMutation.withLock { }
        }
    private val transfers: ProductTorrentTransferController =
        ProductTorrentTransferController(host) { kind, values, awaitFileSelection ->
            externalIntake.holdForStorageRoot(kind, values, awaitFileSelection)
        }
    private val externalIntake: ProductExternalIntakeManager =
        ProductExternalIntakeManager(host, transfers)
    private val saf: ProductSafStorageController =
        ProductSafStorageController(host, transfers, externalIntake::rootAvailabilityChanged)
    private val settings: ProductSettingsAndNetworkController =
        ProductSettingsAndNetworkController(host, recoveryNetworkGateClosed) { requestStop(it) }
    private val companion: ProductCompanionController =
        ProductCompanionController(host, saf, settings)
    private val media: ProductMediaAndShareController =
        ProductMediaAndShareController(host, transfers)
    private val dataReset: ProductDataResetController =
        ProductDataResetController(
            host,
            saf,
            companion,
            settings,
            refreshLifecycleInteractions = ::refreshLifecycleInteractions,
            reopenProductApplication = {
                openProductApplication(
                    ProductSafRootRegistry.load(this),
                    settings.networkState(),
                    startCompanion = false,
                )
            },
            closeProductApplication = ::closeProductApplication,
        )
    private val testHarness: ProductServiceTestHarness =
        ProductServiceTestHarness(
            host,
            transfers,
            media,
            settings,
            diagnostics = { diagnostics },
            captureResources = ::captureResources,
        )

    override fun onCreate() {
        super.onCreate()
        val recoveredDataReset = dataReset.recoverJournal()
        val recoveredJournal = recoveredDataReset.getOrNull()
        if (ProductDataSyncQuotaFence.isExhausted(this) && !dataReset.isActive) {
            startupRejection = StartupRejection.QUOTA_EXHAUSTED
            Log.w(TAG, "product_quota_restart blocked=true")
            return
        }
        notificationCoordinator = AndroidNotificationCoordinator(this, mutableState)
        notificationCoordinator.initialize(interactionLeases.size)
        if (
            !startInitialForeground(
                notificationCoordinator,
                R.string.notification_opening_profile,
                "service_create",
            )
        ) {
            // Android rejected the promotion before we created any engine owners.
            startupRejection = StartupRejection.FOREGROUND_DENIED
            stopSelf()
            return
        }
        foreground.set(true)
        val initialPreferences = settings.loadLifecyclePreferences()
        val initialNotificationEligibility =
            mutableState.value.notifications.eligibility.backgroundNotificationVisible
        lifecycleCoordinator =
            ProductLifecycleCoordinator(
                scope = scope,
                clockMillis = SystemClock::elapsedRealtime,
                initialPreferences = initialPreferences,
                initialNotificationEligible = initialNotificationEligibility,
                onDecision = ::applyLifecycleDecision,
            )
        settings.publishLifecyclePreferences(initialNotificationEligibility)
        ProductInteractionRegistry.attach { leases ->
            interactionLeases.clear()
            interactionLeases.addAll(leases)
            refreshLifecycleInteractions()
            if (startCommandReceived) settings.refreshNotificationEligibility("interaction")
        }
        settings.registerNotificationBlockReceiver()
        lifecycleCoordinator.start()
        initializationJob = scope.launch {
            try {
                val stickyRecovery =
                    withTimeout(PRODUCT_LIFETIME_STARTUP_MILLIS) {
                        firstStartCommand.await()
                    }
                recoveryNetworkGateClosed.set(stickyRecovery)
                ProductLegacyAndroidMigration.run(this@ProductEngineService)
                ensureActive()
                mutableState.update {
                    it.copy(legacyChromeOsMigration = companion.isChromeOs() && ProductLegacyAndroidMigration.hasMigratedSource(this@ProductEngineService))
                }
                lifecycleCoordinator.updatePreferences(settings.loadLifecyclePreferences())
                settings.publishLifecyclePreferences(initialNotificationEligibility)
                if (stickyRecovery && !stickyRecoveryAllowed()) {
                    Log.i(TAG, "lifecycle_recovery admitted=false")
                    requestStop("sticky_recovery_ineligible")
                    return@launch
                }
                val safRegistry = ProductSafRootRegistry.load(this@ProductEngineService)
                val unmeteredNetworksOnly = ProductNetworkPreference.read(this@ProductEngineService)
                val callbackRegistered = settings.startNetworkObserver(unmeteredNetworksOnly)
                val initialNetworkState = settings.networkState()
                mutableState.update {
                    it.copy(
                        storageRootReady = false,
                        storageRootLabel = safRegistry.roots.singleOrNull()?.label,
                        preventSleepDuringActiveDownloads = ProductPowerPreference.read(this@ProductEngineService),
                        sharePeerHintChoice = SharePeerHintPreference.read(this@ProductEngineService),
                        network =
                            ProductNetworkState(
                                unmeteredNetworksOnly = unmeteredNetworksOnly,
                                eligibility = initialNetworkState.eligibility,
                                observationRevision = initialNetworkState.revision,
                                callbackRegistered = callbackRegistered,
                            ),
                    )
                }

                PlatformTrustBootstrap.ensureInitialized(applicationContext)
                observePowerAndNotification()
                if (recoveredDataReset.isFailure) return@launch
                if (
                    recoveredJournal != null &&
                    recoveredJournal.phase != ProductDataResetPhase.REMOVING_TORRENTS
                ) {
                    dataReset.resumeDataReset(recoveredJournal)
                    return@launch
                }
                openProductApplication(
                    safRegistry,
                    initialNetworkState,
                    startCompanion = !dataReset.isActive,
                )
                recoveredJournal?.let { dataReset.resumeDataReset(it) }
            } catch (error: Throwable) {
                if (error is CancellationException && stopped.get()) return@launch
                if (!clientReady.isCompleted) {
                    clientReady.completeExceptionally(error)
                }
                Log.e(TAG, "product service initialization failed", error)
                val catalogRecovery = (error as? ProductCatalogOpenException)?.let(::diagnoseCatalogOpenFailure)
                mutableState.update {
                    it.copy(
                        ready = false,
                        storageRootChecking = false,
                        error = ProductError.Technical(productFailureDetail(error, getString(R.string.error_operation_failed))),
                        catalogRecovery = catalogRecovery,
                    )
                }
                updateWhileForeground {
                    notificationCoordinator.updateOngoingNotification(
                        getString(R.string.notification_needs_attention),
                    )
                }
                lifecycleCoordinator.terminal(ProductLifetimeStopReason.INITIALIZATION_FAILED)
            }
        }
    }

    override fun onStartCommand(
        intent: Intent?,
        flags: Int,
        startId: Int,
    ): Int {
        val rejection = startupRejection
        if (dataSyncQuotaTimedOut) {
            // Joined shutdown still owns this service generation and its start ID.
            latestStartId.set(startId)
            Log.w(TAG, "product_quota_restart blocked=true phase=shutdown")
            acknowledgeFencedStart(intent)
            if (shutdownComplete.isCompleted && !stopSelfResult(startId)) stopSelf()
            return START_NOT_STICKY
        }
        if (rejection != null) {
            if (rejection == StartupRejection.QUOTA_EXHAUSTED) acknowledgeFencedStart(intent)
            if (!stopSelfResult(startId)) stopSelf()
            return START_NOT_STICKY
        }
        latestStartId.set(startId)
        if (
            intent?.action != ACTION_BACKGROUND_ADMITTED &&
                intent?.action != ACTION_BACKGROUND_REVOKED &&
                !acknowledgeForegroundServiceStart()
        ) {
            requestStop("foreground_start_acknowledgement_failed", startId)
            return START_NOT_STICKY
        }
        startCommandReceived = true
        firstStartCommand.complete(intent == null)
        if (intent?.action == ACTION_STOP) {
            lifecycleCoordinator.terminal(ProductLifetimeStopReason.EXPLICIT_STOP)
            requestStop("notification_stop", startId)
        } else if (intent?.action == externalIntakeAction(packageName)) {
            if (!rejectMutationDuringDataReset()) externalIntake.admitExternalIntent(intent)
        } else if (intent?.action == ACTION_ENABLE_CHROMEOS_COMPANION) {
            companion.enableChromeOsCompanion()
        } else if (
            intent?.action == ACTION_DEBUG_TORRENT_CONTROL &&
                ProductSafDocuments.isDebuggable(this)
        ) {
            val torrentId = intent.getStringExtra(EXTRA_DEBUG_TORRENT_ID)
            val action = intent.getStringExtra(EXTRA_DEBUG_TORRENT_ACTION)
            if (!torrentId.isNullOrBlank() && !action.isNullOrBlank()) {
                exerciseTorrentActionForTest(torrentId, action)
            }
        }
        settings.refreshNotificationEligibility("start")
        return if (
            backgroundAdmitted.get() &&
                intent?.action != ACTION_BACKGROUND_REVOKED &&
                intent?.action != ACTION_STOP &&
                !stopRequested.get()
        ) {
            START_STICKY
        } else {
            START_NOT_STICKY
        }
    }

    private fun acknowledgeFencedStart(intent: Intent?) {
        if (
            intent == null || intent.action == ACTION_BACKGROUND_ADMITTED ||
            intent.action == ACTION_BACKGROUND_REVOKED || intent.action == ACTION_STOP
        ) {
            return
        }
        // A startForegroundService accepted by Android must be acknowledged
        // even when the quota fence prohibits running the engine.
        val notifications =
            if (::notificationCoordinator.isInitialized) notificationCoordinator
            else AndroidNotificationCoordinator(this, mutableState).also { it.initialize(0) }
        val promoted =
            startInitialForeground(
                notifications,
                R.string.notification_finishing_shutdown,
                "quota_acknowledgement",
            )
        if (promoted) stopForeground(STOP_FOREGROUND_REMOVE)
        Log.i(TAG, "product_quota_restart acknowledgement_complete promoted=$promoted")
    }

    /**
     * Tactical 369: classifies a failed catalog open for the recovery screen.
     * Reads only, and never throws: without a diagnosis the generic error
     * remains.
     */
    private fun diagnoseCatalogOpenFailure(failure: ProductCatalogOpenException): CatalogRecoveryStatus? =
        try {
            diagnoseCatalog(failure.profile.absolutePath, failure.detail).also {
                Log.i(TAG, "catalog_recovery reason=${it.reason.name} export=${it.exportAvailable}")
            }
        } catch (error: Throwable) {
            Log.e(TAG, "catalog_recovery_diagnosis_failed", error)
            null
        }

    private suspend fun openProductApplication(
        safRegistry: ProductSafRootRegistryState,
        initialNetworkState: AndroidDefaultNetworkState,
        startCompanion: Boolean,
    ) {
        check(!clientOpen) { "Android application client is already open" }
        val startupStarted = SystemClock.elapsedRealtime()
        fun startupCheckpoint(stage: String) {
            Log.i(TAG, "product_startup stage=$stage elapsed_ms=${SystemClock.elapsedRealtime() - startupStarted}")
        }
        startupCheckpoint("opening")
        val profile = File(filesDir, ProductPrivateProfileReset.PROFILE_DIRECTORY)
        check(profile.mkdirs() || profile.isDirectory)
        val openedClient =
            try {
                withTimeout(PRODUCT_LIFETIME_STARTUP_MILLIS) {
                    AndroidApplicationClient.open(
                        AndroidApplicationConfig(
                            File(noBackupFilesDir, PRODUCT_STATE_DIRECTORY).absolutePath,
                            BuildConfig.VERSION_NAME,
                            profile.absolutePath,
                            "default",
                            "",
                            true,
                            // A root without a grant stays in the engine catalog;
                            // configuring it would let the engine make it current.
                            safRegistry.roots
                                .filter { ProductSafDocuments.hasGrant(this@ProductEngineService, Uri.parse(it.treeUri)) }
                                .map { AndroidPlatformStorageRoot(it.rootId, it.label) },
                            AndroidNetworkPolicy.ONLINE,
                            settings.desiredNetworkPrerequisite(initialNetworkState),
                            15UL,
                            60UL,
                            packageName,
                        ),
                    )
                }
            } catch (error: Exception) {
                if (error is CancellationException) throw error
                // Tactical 369: the native open failed, typically on the
                // torrent catalog; the outer handler classifies it.
                throw ProductCatalogOpenException(profile, error)
            }
        startupCheckpoint("native_open")
        val productSummary = openedClient.productSummary()
        startupCheckpoint("product_summary")
        if (
            settings.desiredNetworkPrerequisite() ==
                AndroidApplicationNetworkPrerequisite.WAITING_FOR_UNMETERED_NETWORK
        ) {
            openedClient.closeNetworkPrerequisite()
        }
        client = openedClient
        clientOpen = true
        // Restored-torrent maintenance may hold the native service lock while
        // awaiting provider work. Start its responders before subscriptions or
        // network convergence can wait for that same lock during startup.
        saf.startProviderResponders()
        startupCheckpoint("provider_responders")
        mutableState.update { it.copy(productSummary = productSummary) }
        settings.startNetworkConvergence()
        saf.forgetPresentedStorage()
        presentationRepository =
            AndroidPresentationRepository(
                scope,
                mutableState,
                stopped,
                onUpdate = { update, product, driveSaf ->
                    // Only the torrent list carries storage, settings and
                    // torrent work; other streams tick several times a second.
                    if (driveSaf) saf.updateSafRootState(product)
                    if (BuildConfig.DEBUG) {
                        productViewTraces(update, product).forEach { Log.i(TAG, it) }
                    }
                    if (driveSaf) {
                        lifecycleCoordinator.updateWork(
                            classifyProductLifetimeTorrentViews(
                                product.torrents.values,
                            ),
                        )
                        saf.advanceSaf(product)
                        settings.driveSettingsMutations()
                    }
                },
                onTorrentListUpdate = notificationCoordinator::onTorrentListUpdate,
                onTorrentListReset = {
                    notificationCoordinator.onTorrentListReset()
                    lifecycleCoordinator.resetWork()
                },
                onError = ::reportError,
            )
        presentationRepository.start(client)
        startupCheckpoint("presentation")
        if (presentationRequests.attach(presentationRepository)) {
            mutableState.update {
                it.copy(presentationGeneration = it.presentationGeneration + 1L)
            }
        }
        saf.reconcileSafRootRegistry()
        startupCheckpoint("root_registry")
        val storageRootHealthy = client.probeSafStorageRoots()
        startupCheckpoint("root_probe")
        Log.i(TAG, "saf_root_health source=startup available=$storageRootHealthy")
        saf.refreshSafRootState()
        startupCheckpoint("root_presentation")
        mutableState.update { it.copy(ready = true, storageRootChecking = false) }
        if (!clientReady.isCompleted) clientReady.complete(Unit)
        if (
            startCompanion &&
            ProductCompanionPreference.shouldStart(
                companion.isChromeOs(),
                ProductCompanionPreference.read(this@ProductEngineService),
            )
        ) {
            companion.startChromeOsCompanionOwners()
        }
        startupCheckpoint("ready")
    }

    /** Closes the client a data reset is about to replace. */
    private suspend fun closeProductApplication() {
        if (!clientOpen) return
        // Before the first suspension: requests made during teardown wait for
        // the replacement repository instead of reaching the closing one.
        presentationRequests.detach()
        settings.stopNetworkConvergence()
        if (::presentationRepository.isInitialized) presentationRepository.close()
        testHarness.closeTrackerEvidence()
        try {
            client.shutdown()
        } finally {
            saf.joinProviderResponders()
            client.close()
            clientOpen = false
        }
        mutableState.update { it.copy(ready = false) }
    }

    fun acknowledgeProductDisclosure(statisticsEnabled: Boolean) =
        mutateProductSummary { client.acknowledgeProductDisclosure(statisticsEnabled) }

    fun setProductStatisticsEnabled(statisticsEnabled: Boolean) =
        mutateProductSummary { client.setProductStatisticsEnabled(statisticsEnabled) }

    fun resetProductStatistics() = mutateProductSummary { client.resetProductStatistics() }

    fun recordProductForegroundSession() =
        mutateProductSummary { client.recordProductForegroundSession() }

    private fun mutateProductSummary(mutation: () -> ProductSummary) {
        if (rejectMutationDuringDataReset()) return
        scope.launch {
            productPrivacyMutation.withLock {
                runCatching {
                    clientReady.await()
                    mutation()
                }.onSuccess { summary ->
                    mutableState.update { it.copy(productSummary = summary, error = null) }
                }.onFailure(::reportError)
            }
        }
    }

    suspend fun productFeedbackPreview(includeStatistics: Boolean) =
        withContext(Dispatchers.IO) {
            clientReady.await()
            client.productFeedbackPreview(
                Build.VERSION.RELEASE,
                "${Build.MANUFACTURER} ${Build.MODEL}",
                includeStatistics,
            )
        }

    suspend fun confirmProductFeedback(
        includeStatistics: Boolean,
        expectedUrl: String,
    ): String =
        withContext(Dispatchers.IO) {
            clientReady.await()
            client.confirmProductFeedback(
                Build.VERSION.RELEASE,
                "${Build.MANUFACTURER} ${Build.MODEL}",
                includeStatistics,
                expectedUrl,
            )
        }

    override fun onBind(intent: Intent?): IBinder? =
        if (startupRejection != null) null else binder

    override fun onDestroy() {
        if (startupRejection != null) {
            scope.cancel()
            super.onDestroy()
            return
        }
        runBlocking(Dispatchers.IO) {
            shutdown("destroy")
        }
        scope.cancel()
        super.onDestroy()
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        Log.i(
            TAG,
            "product_task_removed background_admitted=${backgroundAdmitted.get()}",
        )
        super.onTaskRemoved(rootIntent)
    }

    override fun onTimeout(
        startId: Int,
        fgsType: Int,
    ) {
        Log.w(TAG, "product_service_timeout type=data_sync")
        // Meet Android's foreground deadline before joining storage/engine
        // tasks. The started service still owns the joined shutdown.
        synchronized(foregroundOwnership) {
            dataSyncQuotaTimedOut = true
            demoteForeground()
        }
        if (!ProductDataSyncQuotaFence.markExhausted(this)) {
            Log.e(TAG, "product_quota_fence persist_failed=true")
        }
        testHarness.scheduleQuotaRestartIfArmed()
        lifecycleCoordinator.terminal(ProductLifetimeStopReason.DATA_SYNC_TIMEOUT)
        requestStop("data_sync_timeout", startId)
    }

    // Domain commands. Each controller documents the behavior it owns.

    fun setExternalIntakeStartContent(intakeId: Long, startContent: Boolean) =
        externalIntake.setExternalIntakeStartContent(intakeId, startContent)

    fun confirmExternalIntake(intakeId: Long, awaitFileSelection: Boolean? = null) =
        externalIntake.confirmExternalIntake(intakeId, awaitFileSelection)

    fun retryExternalIntake(intakeId: Long) = externalIntake.retryExternalIntake(intakeId)
    fun cancelExternalIntake(intakeId: Long) = externalIntake.cancelExternalIntake(intakeId)

    fun addMagnet(
        magnet: String,
        skipFiles: List<UInt> = emptyList(),
        startContent: Boolean = true,
        awaitFileSelection: Boolean = false,
        downloadAll: Boolean = false,
    ) = transfers.addMagnet(magnet, skipFiles, startContent, awaitFileSelection, downloadAll)

    /** See [ProductTorrentTransferController.addMagnets]. */
    fun addMagnets(
        magnets: List<String>,
        skipFiles: List<UInt> = emptyList(),
        startContent: Boolean = true,
        awaitFileSelection: Boolean = false,
        downloadAll: Boolean = false,
        summarize: Boolean = false,
    ) = transfers.addMagnets(magnets, skipFiles, startContent, awaitFileSelection, downloadAll, summarize)

    fun clearAlreadyPresentNotice(sequence: Long) = transfers.clearAlreadyPresentNotice(sequence)

    fun addTorrentFile(
        uri: Uri,
        startContent: Boolean = true,
        awaitFileSelection: Boolean = false,
    ) = transfers.addTorrentFile(uri, startContent, awaitFileSelection)

    fun addTorrentFiles(uris: List<Uri>, awaitFileSelection: Boolean = false) =
        transfers.addTorrentFiles(uris, awaitFileSelection)

    fun exportTorrentList(destination: Uri) = transfers.exportTorrentList(destination)
    fun importTorrentList(source: Uri) = transfers.importTorrentList(source)
    fun clearTorrentListNotice(sequence: Long) = transfers.clearTorrentListNotice(sequence)

    fun addTorrentBytes(
        source: ByteArray,
        startContent: Boolean = true,
        selection: FileSelectionIntent = FileSelectionIntent.All,
        awaitFileSelection: Boolean = false,
    ) = transfers.addTorrentBytes(source, startContent, selection, awaitFileSelection)

    fun pause(torrentId: String) = transfers.pause(torrentId)
    fun resume(torrentId: String) = transfers.resume(torrentId)
    fun forceRecheck(torrentId: String) = transfers.forceRecheck(torrentId)
    fun moveDownloadToTop(torrentId: String) = transfers.moveDownloadToTop(torrentId)
    fun moveDownloadToBottom(torrentId: String) = transfers.moveDownloadToBottom(torrentId)
    fun archive(torrentIds: Collection<String>) = transfers.archive(torrentIds)

    fun restoreArchive(torrentIds: Collection<String>, resume: Collection<String> = emptyList()) =
        transfers.restoreArchive(torrentIds, resume)

    fun removeTorrent(torrentId: String, policy: RemovalDataPolicy) =
        transfers.removeTorrent(torrentId, policy)

    fun moveDownloadsToTop(torrentIds: List<String>) = transfers.moveDownloadsToTop(torrentIds)

    fun moveDownloadsToBottom(torrentIds: List<String>) =
        transfers.moveDownloadsToBottom(torrentIds)

    fun clearTorrentCommandFailure(sequence: Long) = transfers.clearTorrentCommandFailure(sequence)
    fun setShowFileSelection(show: Boolean) = transfers.setShowFileSelection(show)

    fun confirmPendingFileSelection(
        torrentId: String,
        catalogId: String,
        base: PendingFileSelectionBase,
        overrides: List<FileSelectionOverride>,
        disableFuture: Boolean,
    ) = transfers.confirmPendingFileSelection(torrentId, catalogId, base, overrides, disableFuture)

    fun downloadAllPendingAdd(torrentId: String, disableFuture: Boolean) =
        transfers.downloadAllPendingAdd(torrentId, disableFuture)

    fun cancelPendingAdd(torrentId: String) = transfers.cancelPendingAdd(torrentId)

    fun setFileSafetyOverride(torrentId: String, files: List<UInt>, allowed: Boolean) =
        transfers.setFileSafetyOverride(torrentId, files, allowed)

    fun updateFileSafety(settings: FileSafetySettings, expected: FileSafetySettings) =
        transfers.updateFileSafety(settings, expected)

    fun setFilePriority(torrentId: String, fileIndices: List<UInt>, priority: FilePriority) =
        transfers.setFilePriority(torrentId, fileIndices, priority)

    fun downloadFilesNow(torrentId: String, fileIndices: List<UInt>) =
        transfers.downloadFilesNow(torrentId, fileIndices)

    fun setSafTree(treeUri: Uri, repairRootId: String? = null, companionRequestId: String? = null) =
        saf.setSafTree(treeUri, repairRootId, companionRequestId)

    fun makeSafRootCurrent(rootId: String) = saf.makeSafRootCurrent(rootId)

    /** See [ProductSafStorageController.removeSafRoot] for what happens to the files. */
    fun removeSafRoot(rootId: String, deleteData: Boolean = false) =
        saf.removeSafRoot(rootId, deleteData)

    /** Call when the activity resumes; Android settings can revoke a folder grant. */
    fun refreshSafStorageState() = saf.refreshSafStorageState()

    fun cancelCompanionRootRequest(requestId: String) = saf.cancelCompanionRootRequest(requestId)
    fun approveCompanionPairing(requestId: String) = companion.approveCompanionPairing(requestId)
    fun rejectCompanionPairing(requestId: String) = companion.rejectCompanionPairing(requestId)
    suspend fun prepareChromeExtensionSetup() = companion.prepareChromeExtensionSetup()

    fun openCompletedFile(storageRoot: String, torrentName: String, file: FileView) =
        media.openCompletedFile(storageRoot, torrentName, file)

    fun openLibraryMedia(item: LibraryMediaItemView) = media.openLibraryMedia(item)
    fun openLibraryFolder(item: LibraryMediaItemView) = media.openLibraryFolder(item)
    fun playMedia(torrentId: String, file: FileView) = media.playMedia(torrentId, file)
    fun playLibraryMedia(item: LibraryMediaItemView) = media.playLibraryMedia(item)

    fun copyMagnets(torrentIds: List<String>, onCopied: (() -> Unit)? = null) =
        media.copyMagnets(torrentIds, onCopied)

    internal fun exportShareLink(
        request: ShareLinkRequest,
        peerHint: Boolean,
        onExported: (ShareLinkExport) -> Unit,
    ) = media.exportShareLink(request, peerHint, onExported)

    fun setSharePeerHintChoice(choice: SharePeerHintChoice) = media.setSharePeerHintChoice(choice)
    fun clearAllData(deleteDownloadedFiles: Boolean) = dataReset.clearAllData(deleteDownloadedFiles)
    fun retryDataReset() = dataReset.retryDataReset()
    fun finishDataResetKeepingRemainingFiles() = dataReset.finishDataResetKeepingRemainingFiles()
    fun dismissCompletedDataReset() = dataReset.dismissCompletedDataReset()
    fun resetClientSettings() = settings.resetClientSettings()
    fun updateClientSettings(patch: ClientSettingsPatch) = settings.updateClientSettings(patch)

    fun updateTorrentSettings(torrentId: String, patch: TorrentSettingsPatch) =
        settings.updateTorrentSettings(torrentId, patch)

    fun setPreventSleepDuringActiveDownloads(enabled: Boolean) =
        settings.setPreventSleepDuringActiveDownloads(enabled)

    fun refreshNotificationEligibility() =
        settings.refreshNotificationEligibility("activity_result")

    internal fun setNotificationPreference(
        preference: ProductNotificationPreference,
        enabled: Boolean,
    ) = settings.setNotificationPreference(preference, enabled)

    internal fun setUnmeteredNetworksOnly(enabled: Boolean) =
        settings.setUnmeteredNetworksOnly(enabled)

    internal fun setBackgroundDownloadsEnabled(enabled: Boolean) =
        settings.setBackgroundDownloadsEnabled(enabled)

    internal fun setKeepSeedingInBackground(enabled: Boolean) =
        settings.setKeepSeedingInBackground(enabled)

    fun shutdownFromUi() {
        lifecycleCoordinator.terminal(ProductLifetimeStopReason.EXPLICIT_STOP)
        requestStop("ui_stop")
    }

    // Debug-only entry points, kept here for evidence runners and tests.

    fun addMagnetWithTrackerPolicyForTest(
        magnet: String,
        policyName: String,
        startContent: Boolean,
    ) = testHarness.addMagnetWithTrackerPolicyForTest(magnet, policyName, startContent)

    fun addMagnetWithEncryptionPolicyForTest(
        magnet: String,
        policyName: String,
        skipFiles: List<UInt> = emptyList(),
    ) = testHarness.addMagnetWithEncryptionPolicyForTest(magnet, policyName, skipFiles)

    fun exerciseTorrentActionForTest(torrentId: String, action: String) =
        testHarness.exerciseTorrentActionForTest(torrentId, action)

    fun subscribeTrackerEvidenceForTest(torrentId: String) =
        testHarness.subscribeTrackerEvidenceForTest(torrentId)

    fun exerciseProductLifecycleForTest(mode: String) =
        testHarness.exerciseProductLifecycleForTest(mode)

    fun armProductQuotaRestartEvidenceForTest() =
        testHarness.armProductQuotaRestartEvidenceForTest()

    fun clearAllDataWithProcessKillForTest(deleteDownloadedFiles: Boolean, completedTorrents: Int) =
        dataReset.clearAllDataWithProcessKillForTest(deleteDownloadedFiles, completedTorrents)

    internal fun resourceSnapshotForTest(): ResourceSnapshot = testHarness.resourceSnapshotForTest()
    fun logMseDhEvidenceForTest() = diagnostics.logMseDhEvidenceForTest()

    fun logDownloadAdmissionEvidenceForTest(mode: String) =
        diagnostics.logDownloadAdmissionEvidenceForTest(mode)

    fun logSeedAdmissionEvidenceForTest(mode: String) =
        diagnostics.logSeedAdmissionEvidenceForTest(mode)

    fun exerciseIpv6PolicyForTest(mode: String) = diagnostics.exerciseIpv6PolicyForTest(mode)

    fun exerciseUnmeteredNetworkPolicyForTest(mode: String) =
        diagnostics.exerciseUnmeteredNetworkPolicyForTest(mode)

    fun exerciseBandwidthPolicyForTest(mode: String) =
        diagnostics.exerciseBandwidthPolicyForTest(mode)

    // Presentation requests outlive the repository a data reset replaces.

    fun selectTorrent(torrentId: String) = presentationRequests.selectTorrent(torrentId)

    fun presentTorrent(
        torrentId: String,
        presentation: TorrentPresentation,
        ownerToken: Any? = null,
    ) = presentationRequests.presentTorrent(torrentId, presentation, ownerToken)

    /**
     * Pass the [ownerToken] the screen presented with, so a leaving screen
     * cannot clear a newer screen of the same torrent.
     */
    fun clearTorrentPresentation(torrentId: String, ownerToken: Any? = null) =
        presentationRequests.clearTorrent(torrentId, ownerToken)

    fun presentCatalogPage(
        torrentId: String,
        presentation: TorrentPresentation,
        offset: UInt,
        ownerToken: Any? = null,
    ) = presentationRequests.presentCatalogPage(torrentId, presentation, offset, ownerToken)

    fun presentPendingFileSelection(torrentId: String, offset: UInt) =
        presentationRequests.presentPendingFileSelection(torrentId, offset)

    fun clearPendingFileSelection() = presentationRequests.clearPendingFileSelection()

    fun presentGlobal(
        presentation: GlobalPresentation,
        speedRange: SpeedRange = SpeedRange.MINUTES2,
    ) = presentationRequests.presentGlobal(presentation, speedRange)

    fun presentLibrary(request: LibraryMediaRequest?) = presentationRequests.presentLibrary(request)

    fun configureDiagnostics(
        profile: DiagnosticProfile,
        severity: DiagnosticSeverity,
        categories: List<DiagnosticCategory>,
        torrentOnly: Boolean,
    ) = presentationRequests.configureDiagnostics(profile, severity, categories, torrentOnly)

    /**
     * Leases the diagnostic stream while Logs is visible. Debug builds keep it
     * leased regardless, for the evidence runners that read the log.
     */
    fun setDiagnosticsActive(active: Boolean) = presentationRequests.setDiagnosticsActive(active)

    private fun rejectMutationDuringDataReset(): Boolean {
        if (!dataReset.isActive) return false
        mutableState.update { it.copy(error = ProductError.Code.DATA_RESET_IN_PROGRESS) }
        return true
    }

    private fun refreshLifecycleInteractions() {
        lifecycleCoordinator.updateInteractions(
            visible = INTERACTION_ACTIVITY in interactionLeases,
            workflowLeaseCount =
                interactionLeases.count { it != INTERACTION_ACTIVITY } +
                    if (dataReset.isActive) 1 else 0,
        )
    }

    private fun stickyRecoveryAllowed(): Boolean {
        val notifications = mutableState.value.notifications.eligibility
        if (!notifications.backgroundNotificationVisible) return false
        return settings.lifecyclePreferences.backgroundDownloadsEnabled ||
            ProductCompanionPreference.shouldStart(
                companion.isChromeOs(),
                ProductCompanionPreference.read(this),
            )
    }

    private fun applyLifecycleDecision(snapshot: ProductLifecycleCoordinatorSnapshot) {
        if (stopped.get() || stopRequested.get()) return
        val decision = snapshot.decision
        mutableState.update {
            it.copy(
                lifecycle =
                    it.lifecycle.copy(
                        foreground = foreground.get(),
                        companionConnections = snapshot.companionConnections,
                        reason = productLifecycleDecisionReason(decision),
                    ),
            )
        }
        Log.i(
            TAG,
            "lifecycle_decision revision=${snapshot.revision} " +
                "decision=${productLifecycleDecisionReason(decision)} " +
                "deadline=${snapshot.scheduledDeadlineMillis ?: "none"}",
        )
        when (decision) {
            is ProductLifetimeDecision.Retain -> {
                if (decision.foregroundRequired && !promoteForeground(snapshot)) return
                if (!decision.foregroundRequired) demoteForeground()
                updateStickyAdmission(decision.stickyAllowed)
                if (decision.stickyAllowed) openRecoveryNetwork(decision.reason)
            }
            is ProductLifetimeDecision.Wait -> {
                if (decision.foregroundRequired && !promoteForeground(snapshot)) return
                updateStickyAdmission(false)
            }
            is ProductLifetimeDecision.Stop -> {
                updateStickyAdmission(false)
                requestStop("lifecycle_${decision.reason.name.lowercase()}")
            }
        }
    }

    private fun promoteForeground(snapshot: ProductLifecycleCoordinatorSnapshot): Boolean {
        return runCatching {
            synchronized(foregroundOwnership) {
                if (dataSyncQuotaTimedOut) return false
                if (foreground.get()) return true
                startForeground(
                    AndroidNotificationContract.ONGOING_NOTIFICATION_ID,
                    notificationCoordinator.ongoingNotification(
                        productLifecycleNotificationText(snapshot, mutableState.value),
                    ),
                )
                foreground.set(true)
                mutableState.update { it.copy(lifecycle = it.lifecycle.copy(foreground = true)) }
                Log.i(TAG, "product_foreground active=true")
            }
            true
        }.getOrElse { error ->
            Log.e(TAG, "foreground promotion failed", error)
            recoveryNetworkGateClosed.set(true)
            if (clientOpen) runCatching { client.closeNetworkPrerequisite() }
            lifecycleCoordinator.terminal(
                ProductLifetimeStopReason.FOREGROUND_PROMOTION_FAILED,
            )
            false
        }
    }

    private fun startInitialForeground(
        notifications: AndroidNotificationCoordinator,
        detail: Int,
        stage: String,
    ): Boolean =
        tryProductForegroundStart(stage) {
            startForeground(
                AndroidNotificationContract.ONGOING_NOTIFICATION_ID,
                notifications.ongoingNotification(getString(detail)),
            )
        }

    private fun acknowledgeForegroundServiceStart(): Boolean {
        val snapshot = lifecycleCoordinator.snapshot() ?: return true
        if (!promoteForeground(snapshot)) return false
        Handler(Looper.getMainLooper()).post {
            lifecycleCoordinator.snapshot()?.let(::applyLifecycleDecision)
        }
        return true
    }

    private fun demoteForeground() {
        synchronized(foregroundOwnership) {
            if (!foreground.get()) return
            stopForeground(STOP_FOREGROUND_REMOVE)
            foreground.set(false)
            mutableState.update { it.copy(lifecycle = it.lifecycle.copy(foreground = false)) }
            Log.i(TAG, "product_foreground active=false")
        }
    }

    private inline fun updateWhileForeground(update: () -> Unit): Boolean =
        synchronized(foregroundOwnership) {
            if (!foreground.get()) return false
            update()
            true
        }

    private fun updateStickyAdmission(admitted: Boolean) {
        if (!backgroundAdmitted.compareAndSet(!admitted, admitted)) return
        val action =
            if (admitted) ACTION_BACKGROUND_ADMITTED else ACTION_BACKGROUND_REVOKED
        runCatching {
            startService(
                Intent(this, ProductEngineService::class.java)
                    .setPackage(packageName)
                    .setAction(action),
            )
        }.onFailure { error ->
            backgroundAdmitted.set(false)
            Log.e(TAG, "background start admission failed", error)
            recoveryNetworkGateClosed.set(true)
            if (clientOpen) runCatching { client.closeNetworkPrerequisite() }
            lifecycleCoordinator.terminal(
                ProductLifetimeStopReason.FOREGROUND_PROMOTION_FAILED,
            )
        }
    }

    private fun openRecoveryNetwork(reason: ProductLifetimeRetentionReason) {
        if (
            reason == ProductLifetimeRetentionReason.CHROMEOS_RECONNECT_GRACE ||
                !recoveryNetworkGateClosed.compareAndSet(true, false)
        ) {
            return
        }
        Log.i(TAG, "lifecycle_recovery network_admitted=true reason=${reason.name.lowercase()}")
        settings.requestNetworkConvergence()
    }

    private fun observePowerAndNotification() {
        powerNotificationJob = scope.launch {
            launch {
                ProductAppLanguage.revisions.collect {
                    notificationCoordinator.onLocaleChanged()
                    updateWhileForeground {
                        notificationCoordinator.updateOngoingNotification(productOngoingNotificationContent(state.value))
                    }
                }
            }
            launch {
                state.collect { product ->
                    val active =
                        product.preventSleepDuringActiveDownloads &&
                            requiresSleepInhibition(product.torrents.values)
                    updatePowerLock(active)
                }
            }
            // The steady-state data writer; locale revisions above explicitly
            // refresh the same semantic content in the new configuration.
            // A newer emission cancels a pending rate post and recomputes it.
            val throttle = ProductOngoingNotificationThrottle()
            state.collectLatest { product ->
                if (!foreground.get()) {
                    throttle.forget()
                    return@collectLatest
                }
                val content = productOngoingNotificationContent(product)
                val wait =
                    throttle.delayMillis(content, SystemClock.elapsedRealtime())
                        ?: return@collectLatest
                if (wait > 0L) delay(wait)
                if (updateWhileForeground { notificationCoordinator.updateOngoingNotification(content) }) {
                    throttle.posted(content, SystemClock.elapsedRealtime())
                }
            }
        }
    }

    private fun updatePowerLock(active: Boolean) {
        if (active) {
            if (powerLock == null) {
                val power = getSystemService(Context.POWER_SERVICE) as PowerManager
                powerLock =
                    power
                        .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "$packageName:download")
                        .apply {
                            setReferenceCounted(false)
                            acquire()
                        }
                Log.i(TAG, "partial_wake_lock acquired=true")
            }
        } else {
            releasePowerLock()
        }
    }

    private fun releasePowerLock() {
        powerLock?.let {
            if (it.isHeld) {
                it.release()
                Log.i(TAG, "partial_wake_lock acquired=false")
            }
        }
        powerLock = null
    }

    private fun requestStop(
        reason: String,
        startId: Int? = null,
    ) {
        if (!stopRequested.compareAndSet(false, true)) return
        recoveryNetworkGateClosed.set(true)
        if (clientOpen) {
            runCatching { client.closeNetworkPrerequisite() }.onFailure { error ->
                Log.w(TAG, "lifecycle network close failed", error)
            }
        }
        scope.launch {
            try {
                shutdown(reason)
            } finally {
                val safeStartId = maxOf(startId ?: 0, latestStartId.get())
                if (safeStartId == 0 || !stopSelfResult(safeStartId)) stopSelf()
                // Published after stopSelf so a bound activity that unbinds in
                // response lets this instance be destroyed before it restarts.
                mutableState.update { it.copy(ready = false, serviceStopped = true) }
            }
        }
    }

    private suspend fun shutdown(reason: String) {
        if (!stopped.compareAndSet(false, true)) {
            shutdownComplete.await()
            return
        }
        Log.i(TAG, "product_shutdown_begin reason=$reason")
        var clientCleanupFailed = false
        try {
            initializationJob?.cancelAndJoin()
            lifecycleCoordinator.close()
            settings.closeNetworkObserver()
            settings.unregisterNotificationBlockReceiver()
            ProductInteractionRegistry.detach()
            interactionLeases.clear()
            dataReset.cancelAndJoin()
            settings.stopNetworkConvergence()
            powerNotificationJob?.cancelAndJoin()
            externalIntake.close()
            if (::presentationRepository.isInitialized) presentationRepository.close()
            testHarness.closeTrackerEvidence()
            companion.cancel()
            updateWhileForeground {
                notificationCoordinator.updateOngoingNotification(
                    getString(R.string.notification_finishing_shutdown),
                )
            }
            notificationCoordinator.close()
            if (clientOpen) {
                val failure =
                    joinProductClientShutdown(
                        shutdown = {
                            Log.i(TAG, "product_shutdown_client_begin")
                            client.shutdown()
                            Log.i(TAG, "product_shutdown_client_complete")
                        },
                        release = {
                            companion.join()
                            saf.joinProviderResponders()
                            client.close()
                            clientOpen = false
                        },
                    )
                if (failure != null) {
                    clientCleanupFailed = true
                    reportError(failure)
                }
            }
            Log.i(
                TAG,
                "product_shutdown_complete reason=$reason cleanup_failed=$clientCleanupFailed",
            )
        } finally {
            releasePowerLock()
            demoteForeground()
            backgroundAdmitted.set(false)
            shutdownComplete.complete(Unit)
        }
    }

    private fun reportError(error: Throwable) {
        Log.e(TAG, "product control failed", error)
        mutableState.update {
            it.copy(
                error =
                    if (error is ProductDataResetInProgressException) {
                        ProductError.Code.DATA_RESET_IN_PROGRESS
                    } else {
                        ProductError.Technical(productFailureDetail(error, getString(R.string.error_operation_failed)))
                    },
            )
        }
    }

    private fun captureResources(): ResourceSnapshot {
        val lifecycle = lifecycleCoordinator.snapshot()
        return ResourceSnapshot(
            shutdownComplete = shutdownComplete.isCompleted,
            interactionLeases = interactionLeases.size,
            notificationReceiverRegistered = settings.isNotificationReceiverRegistered(),
            wakeLockHeld = powerLock?.isHeld == true,
            networkCallbackRegistered = settings.isNetworkCallbackRegistered(),
            foreground = foreground.get(),
            backgroundAdmitted = backgroundAdmitted.get(),
            lifecycleRevision = lifecycle?.revision ?: 0,
            lifecycleDeadlineScheduled = lifecycle?.scheduledDeadlineMillis != null,
            companionConnections = lifecycle?.companionConnections ?: 0,
        )
    }

    companion object {
        const val ACTION_STOP = "org.rstorrent.bootstrap.PRODUCT_STOP"
        const val ACTION_ENABLE_CHROMEOS_COMPANION =
            "org.rstorrent.bootstrap.ENABLE_CHROMEOS_COMPANION"
        const val ACTION_DEBUG_TORRENT_CONTROL =
            "org.rstorrent.bootstrap.PRODUCT_DEBUG_TORRENT_CONTROL"
        const val EXTRA_DEBUG_TORRENT_ID = "torrent_id"
        const val EXTRA_DEBUG_TORRENT_ACTION = "torrent_action"
        private const val ACTION_BACKGROUND_ADMITTED =
            "org.rstorrent.bootstrap.BACKGROUND_ADMITTED"
        private const val ACTION_BACKGROUND_REVOKED =
            "org.rstorrent.bootstrap.BACKGROUND_REVOKED"
        fun externalIntakeAction(packageName: String): String =
            "$packageName.action.EXTERNAL_TORRENT_INTAKE"
        const val INTERACTION_ACTIVITY = "activity"
        const val INTERACTION_NOTIFICATION_PERMISSION = "notification_permission"
        const val INTERACTION_NOTIFICATION_SETTINGS = "notification_settings"
        const val INTERACTION_PLAYBACK = "playback"
        const val INTERACTION_SAF_PICKER = "saf_picker"
        const val INTERACTION_TORRENT_PICKER = "torrent_picker"
        const val INTERACTION_TORRENT_LIST_DOCUMENT = "torrent_list_document"
        const val INTERACTION_TORRENT_LIST_TRANSFER = "torrent_list_transfer"
        private const val PRODUCT_STATE_DIRECTORY = "product-state"
        private const val TAG = "RSTorrentProduct"
    }
}

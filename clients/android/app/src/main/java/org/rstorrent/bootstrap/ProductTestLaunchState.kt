package org.rstorrent.bootstrap

import android.content.Intent
import android.util.Base64
import android.util.Log
import java.util.EnumMap
import org.rstorrent.session.uniffi.FileIndexRange
import org.rstorrent.session.uniffi.FileSelectionIntent

/**
 * Extras of one launch intent. Taking one removes it, so a redelivered intent
 * does not repeat it.
 */
internal interface LaunchArguments {
    fun text(name: String): String?

    fun flag(name: String, default: Boolean): Boolean

    fun remove(name: String)
}

internal class IntentLaunchArguments(private val intent: Intent) : LaunchArguments {
    override fun text(name: String): String? = intent.getStringExtra(name)

    override fun flag(name: String, default: Boolean): Boolean =
        intent.getBooleanExtra(name, default)

    override fun remove(name: String) = intent.removeExtra(name)
}

internal fun LaunchArguments.takeText(name: String): String? = text(name)?.also { remove(name) }

internal fun LaunchArguments.takeNonBlank(name: String): String? =
    text(name)?.takeIf(String::isNotBlank)?.also { remove(name) }

internal fun LaunchArguments.takeFlag(name: String, default: Boolean = false): Boolean =
    flag(name, default).also { remove(name) }

/** A debug-only service call requested through a launch extra. */
internal sealed class ProductTestCommand(val kind: Kind) {
    /** In the order commands held for a service run once it binds. */
    enum class Kind {
        TRACKER_EVIDENCE,
        MSE_EVIDENCE,
        DOWNLOAD_ADMISSION_EVIDENCE,
        SEED_ADMISSION_EVIDENCE,
        BANDWIDTH_POLICY,
        IPV6_POLICY,
        UNMETERED_NETWORK_POLICY,
        LIFECYCLE_EVIDENCE,
        QUOTA_RESTART_EVIDENCE,
        TORRENT_ACTION,
        DATA_RESET,
    }

    data class TrackerEvidence(val torrentId: String) : ProductTestCommand(Kind.TRACKER_EVIDENCE)

    data object MseEvidence : ProductTestCommand(Kind.MSE_EVIDENCE)

    data class DownloadAdmissionEvidence(val mode: String) :
        ProductTestCommand(Kind.DOWNLOAD_ADMISSION_EVIDENCE)

    data class SeedAdmissionEvidence(val mode: String) :
        ProductTestCommand(Kind.SEED_ADMISSION_EVIDENCE)

    data class BandwidthPolicy(val mode: String) : ProductTestCommand(Kind.BANDWIDTH_POLICY)

    data class Ipv6Policy(val mode: String) : ProductTestCommand(Kind.IPV6_POLICY)

    data class UnmeteredNetworkPolicy(val mode: String) :
        ProductTestCommand(Kind.UNMETERED_NETWORK_POLICY)

    data class LifecycleEvidence(val mode: String) : ProductTestCommand(Kind.LIFECYCLE_EVIDENCE)

    data object QuotaRestartEvidence : ProductTestCommand(Kind.QUOTA_RESTART_EVIDENCE)

    data class TorrentAction(val torrentId: String, val action: String) :
        ProductTestCommand(Kind.TORRENT_ACTION)

    data class DataReset(val deleteData: Boolean, val killAfterTorrents: Int?) :
        ProductTestCommand(Kind.DATA_RESET)
}

/** Takes each requested command and passes it to [accept] before reading the next. */
internal fun takeProductTestCommands(
    arguments: LaunchArguments,
    accept: (ProductTestCommand) -> Unit,
) {
    fun takeMode(name: String, command: (String) -> ProductTestCommand) {
        arguments.takeNonBlank(name)?.let { accept(command(it)) }
    }

    if (arguments.takeFlag(MainActivity.EXTRA_PRODUCT_QUOTA_RESTART_EVIDENCE)) {
        accept(ProductTestCommand.QuotaRestartEvidence)
    }
    takeMode(
        MainActivity.EXTRA_PRODUCT_TRACKER_EVIDENCE_TORRENT,
        ProductTestCommand::TrackerEvidence,
    )
    if (arguments.takeFlag(MainActivity.EXTRA_PRODUCT_MSE_EVIDENCE)) {
        accept(ProductTestCommand.MseEvidence)
    }
    takeMode(
        MainActivity.EXTRA_PRODUCT_DOWNLOAD_ADMISSION_EVIDENCE,
        ProductTestCommand::DownloadAdmissionEvidence,
    )
    takeMode(
        MainActivity.EXTRA_PRODUCT_SEED_ADMISSION_EVIDENCE,
        ProductTestCommand::SeedAdmissionEvidence,
    )
    takeMode(MainActivity.EXTRA_PRODUCT_BANDWIDTH_POLICY, ProductTestCommand::BandwidthPolicy)
    takeMode(MainActivity.EXTRA_PRODUCT_IPV6_POLICY, ProductTestCommand::Ipv6Policy)
    takeMode(
        MainActivity.EXTRA_PRODUCT_UNMETERED_NETWORK_POLICY,
        ProductTestCommand::UnmeteredNetworkPolicy,
    )
    takeMode(MainActivity.EXTRA_PRODUCT_LIFECYCLE_EVIDENCE, ProductTestCommand::LifecycleEvidence)
    arguments.takeNonBlank(MainActivity.EXTRA_PRODUCT_TORRENT_ACTION)?.let { action ->
        val torrentId =
            requireNotNull(arguments.takeText(MainActivity.EXTRA_PRODUCT_TORRENT_ID)) {
                "product torrent action has no torrent identity"
            }
        accept(ProductTestCommand.TorrentAction(torrentId, action))
    }
    arguments.takeText(MainActivity.EXTRA_PRODUCT_DATA_RESET)?.let { mode ->
        accept(
            when (mode) {
                "keep" -> ProductTestCommand.DataReset(deleteData = false, killAfterTorrents = null)
                "delete" ->
                    ProductTestCommand.DataReset(deleteData = true, killAfterTorrents = null)
                "delete-kill-after-first" ->
                    ProductTestCommand.DataReset(deleteData = true, killAfterTorrents = 1)
                else -> error("unknown product data reset mode")
            },
        )
    }
}

internal data class ProductTorrentBytesLaunch(
    val base64: String,
    val startContent: Boolean,
    val awaitFileSelection: Boolean,
    val selection: FileSelectionIntent,
)

internal fun takeTorrentBytesLaunch(arguments: LaunchArguments): ProductTorrentBytesLaunch? {
    val base64 = arguments.takeNonBlank(MainActivity.EXTRA_PRODUCT_TORRENT_BASE64) ?: return null
    return ProductTorrentBytesLaunch(
        base64 = base64,
        startContent = arguments.takeFlag(MainActivity.EXTRA_PRODUCT_START_CONTENT, default = true),
        awaitFileSelection = arguments.takeFlag(MainActivity.EXTRA_PRODUCT_AWAIT_FILE_SELECTION),
        selection =
            arguments
                .takeText(MainActivity.EXTRA_PRODUCT_WANTED_FILE_RANGES)
                ?.split(',')
                ?.filter(String::isNotBlank)
                ?.map { encodedRange ->
                    val (start, endExclusive) = encodedRange.split(':', limit = 2)
                    FileIndexRange(start.toUInt(), endExclusive.toUInt())
                }
                ?.let(FileSelectionIntent::WantedRanges)
                ?: FileSelectionIntent.All,
    )
}

internal data class ProductMagnetLaunch(
    val magnet: String,
    val startContent: Boolean,
    val awaitFileSelection: Boolean,
    val skipFiles: List<UInt>,
)

internal fun takeMagnetLaunch(arguments: LaunchArguments): ProductMagnetLaunch? {
    val magnet = arguments.takeNonBlank(MainActivity.EXTRA_PRODUCT_MAGNET) ?: return null
    return ProductMagnetLaunch(
        magnet = magnet,
        startContent = arguments.takeFlag(MainActivity.EXTRA_PRODUCT_START_CONTENT, default = true),
        awaitFileSelection = arguments.takeFlag(MainActivity.EXTRA_PRODUCT_AWAIT_FILE_SELECTION),
        skipFiles =
            arguments
                .takeText(MainActivity.EXTRA_PRODUCT_SKIP_FILES)
                ?.split(',')
                ?.filter(String::isNotBlank)
                ?.map(String::toUInt)
                .orEmpty(),
    )
}

/** A debug-only policy injected into the next magnet add. */
internal sealed interface ProductMagnetPolicy {
    data class Tracker(val name: String) : ProductMagnetPolicy

    data class Encryption(val name: String) : ProductMagnetPolicy
}

/**
 * Work requested through launch extras. It runs at once on a bound service;
 * otherwise the latest request of each kind is held until one binds.
 */
internal class ProductTestLaunchState(private val requests: ProductPendingRequests) {
    private val heldCommands =
        EnumMap<ProductTestCommand.Kind, ProductTestCommand>(ProductTestCommand.Kind::class.java)
    private var heldMagnet: ProductMagnetLaunch? = null
    private var trackerPolicy: String? = null
    private var encryptionPolicy: String? = null

    /** The debug-only extras; callers check that the app is debuggable. */
    fun acceptDebug(arguments: LaunchArguments, service: ProductEngineService?) {
        acceptMagnetPolicies(arguments)
        takeProductTestCommands(arguments) { command ->
            logNetworkCommand(command, stage = "intent")
            if (service == null) hold(command) else service.runTestCommand(command)
        }
        takeTorrentBytesLaunch(arguments)?.let { launch ->
            if (service == null) {
                requests.holdTorrentBytes(launch)
            } else {
                service.addTorrentBytes(launch)
            }
        }
    }

    fun acceptMagnet(arguments: LaunchArguments, service: ProductEngineService?) {
        val launch = takeMagnetLaunch(arguments) ?: return
        if (service == null) heldMagnet = launch else submitMagnet(launch, service)
    }

    fun deliverMagnet(service: ProductEngineService) {
        val launch = heldMagnet ?: return
        heldMagnet = null
        submitMagnet(launch, service)
    }

    fun deliverCommands(service: ProductEngineService) {
        takeHeldCommands().forEach { command ->
            logNetworkCommand(command, stage = "bound")
            service.runTestCommand(command)
        }
    }

    fun hold(command: ProductTestCommand) {
        heldCommands[command.kind] = command
    }

    fun takeHeldCommands(): List<ProductTestCommand> =
        heldCommands.values.toList().also { heldCommands.clear() }

    /** Policies wait for a magnet even when they arrive in an earlier intent. */
    fun acceptMagnetPolicies(arguments: LaunchArguments) {
        arguments.takeNonBlank(MainActivity.EXTRA_PRODUCT_TRACKER_HTTPS_POLICY)?.let {
            trackerPolicy = it
        }
        arguments.takeNonBlank(MainActivity.EXTRA_PRODUCT_ENCRYPTION_POLICY)?.let {
            encryptionPolicy = it
        }
    }

    /** One magnet consumes both policies; the tracker policy wins. */
    fun takeMagnetPolicy(): ProductMagnetPolicy? {
        val policy =
            trackerPolicy?.let(ProductMagnetPolicy::Tracker)
                ?: encryptionPolicy?.let(ProductMagnetPolicy::Encryption)
        trackerPolicy = null
        encryptionPolicy = null
        return policy
    }

    private fun submitMagnet(launch: ProductMagnetLaunch, service: ProductEngineService) {
        when (val policy = takeMagnetPolicy()) {
            is ProductMagnetPolicy.Tracker ->
                service.addMagnetWithTrackerPolicyForTest(
                    launch.magnet,
                    policy.name,
                    launch.startContent,
                )
            is ProductMagnetPolicy.Encryption ->
                service.addMagnetWithEncryptionPolicyForTest(
                    launch.magnet,
                    policy.name,
                    launch.skipFiles,
                )
            null ->
                service.addMagnet(
                    launch.magnet,
                    launch.skipFiles,
                    launch.startContent,
                    launch.awaitFileSelection,
                )
        }
    }
}

private fun ProductEngineService.addTorrentBytes(launch: ProductTorrentBytesLaunch) =
    addTorrentBytes(
        Base64.decode(launch.base64, Base64.DEFAULT),
        launch.startContent,
        launch.selection,
        launch.awaitFileSelection,
    )

private fun ProductEngineService.runTestCommand(command: ProductTestCommand) {
    when (command) {
        is ProductTestCommand.TrackerEvidence -> subscribeTrackerEvidenceForTest(command.torrentId)
        ProductTestCommand.MseEvidence -> logMseDhEvidenceForTest()
        is ProductTestCommand.DownloadAdmissionEvidence ->
            logDownloadAdmissionEvidenceForTest(command.mode)
        is ProductTestCommand.SeedAdmissionEvidence -> logSeedAdmissionEvidenceForTest(command.mode)
        is ProductTestCommand.BandwidthPolicy -> exerciseBandwidthPolicyForTest(command.mode)
        is ProductTestCommand.Ipv6Policy -> exerciseIpv6PolicyForTest(command.mode)
        is ProductTestCommand.UnmeteredNetworkPolicy ->
            exerciseUnmeteredNetworkPolicyForTest(command.mode)
        is ProductTestCommand.LifecycleEvidence -> exerciseProductLifecycleForTest(command.mode)
        ProductTestCommand.QuotaRestartEvidence -> armProductQuotaRestartEvidenceForTest()
        is ProductTestCommand.TorrentAction ->
            exerciseTorrentActionForTest(command.torrentId, command.action)
        is ProductTestCommand.DataReset ->
            if (command.killAfterTorrents == null) {
                clearAllData(command.deleteData)
            } else {
                clearAllDataWithProcessKillForTest(command.deleteData, command.killAfterTorrents)
            }
    }
}

/** Debug evidence: when a network setting was requested, and when it met a new service. */
private fun logNetworkCommand(command: ProductTestCommand, stage: String) {
    when (command) {
        is ProductTestCommand.Ipv6Policy ->
            Log.i("RSTorrentProduct", "ipv6_settings_$stage mode=${command.mode}")
        is ProductTestCommand.UnmeteredNetworkPolicy ->
            Log.i("RSTorrentProduct", "network_policy_$stage mode=${command.mode}")
        else -> Unit
    }
}

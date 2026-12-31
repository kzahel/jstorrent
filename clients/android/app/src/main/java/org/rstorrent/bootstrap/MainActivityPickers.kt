package org.rstorrent.bootstrap

import android.annotation.SuppressLint
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.result.ActivityResult
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import java.io.File

/**
 * The system document pickers. Each holds an interaction lease while it is
 * open, so the service does not take the hidden app for idle. A result goes to
 * the bound service, or to [requests] until one binds.
 *
 * Create this with the activity. Pending results are matched to launchers by
 * registration order, so keep the order of the launchers below.
 */
internal class MainActivityPickers(
    private val activity: ComponentActivity,
    private val connector: ProductServiceConnector,
    private val requests: ProductPendingRequests,
) {
    private val catalogRecovery: CatalogRecoveryModel by activity.viewModels()

    private val treePicker =
        register { result ->
            releaseLease(ProductEngineService.INTERACTION_SAF_PICKER)
            onTreeResult(result)
        }
    private val torrentPicker =
        register { result ->
            releaseLease(ProductEngineService.INTERACTION_TORRENT_PICKER)
            onTorrentResult(result)
        }
    private val torrentListExportPicker =
        register { result ->
            releaseLease(ProductEngineService.INTERACTION_TORRENT_LIST_DOCUMENT)
            result.pickedUri()?.let { destination ->
                val service = connector.service
                if (service == null) {
                    requests.torrentListExportUri = destination.toString()
                } else {
                    service.exportTorrentList(destination)
                }
            }
        }
    private val catalogRecoveryExportPicker =
        register { result ->
            result.pickedUri()?.let { destination ->
                catalogRecovery.export(
                    activity.applicationContext.contentResolver,
                    destination,
                    File(activity.filesDir, ProductPrivateProfileReset.PROFILE_DIRECTORY)
                        .absolutePath,
                )
            }
        }
    private val torrentListImportPicker =
        register { result ->
            releaseLease(ProductEngineService.INTERACTION_TORRENT_LIST_DOCUMENT)
            result.pickedUri()?.let { source ->
                val service = connector.service
                if (service == null) {
                    requests.torrentListImportUri = source.toString()
                } else {
                    service.importTorrentList(source)
                }
            }
        }

    fun pickDownloadFolder(repairRootId: String? = null) {
        requests.repairRootId = repairRootId
        withInteractionLease(ProductEngineService.INTERACTION_SAF_PICKER) {
            treePicker.launch(documentTreeIntent(DOWNLOAD_FOLDER_URI))
        }
    }

    fun pickTorrent(awaitFileSelection: Boolean) {
        requests.torrentAwaitFileSelection = awaitFileSelection
        withInteractionLease(ProductEngineService.INTERACTION_TORRENT_PICKER) {
            torrentPicker.launch(
                Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                    addCategory(Intent.CATEGORY_OPENABLE)
                    type = BITTORRENT_MIME_TYPE
                    putExtra(
                        Intent.EXTRA_MIME_TYPES,
                        arrayOf(BITTORRENT_MIME_TYPE, "application/octet-stream"),
                    )
                    putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    addFlags(Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
                },
            )
        }
    }

    fun exportTorrentList() {
        reportingNoDocumentApp {
            withInteractionLease(ProductEngineService.INTERACTION_TORRENT_LIST_DOCUMENT) {
                torrentListExportPicker.launch(createTorrentListIntent())
            }
        }
    }

    fun importTorrentList() {
        reportingNoDocumentApp {
            withInteractionLease(ProductEngineService.INTERACTION_TORRENT_LIST_DOCUMENT) {
                torrentListImportPicker.launch(
                    Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                        addCategory(Intent.CATEGORY_OPENABLE)
                        type = "*/*"
                        putExtra(Intent.EXTRA_MIME_TYPES, TorrentListDocuments.IMPORT_MIME_TYPES)
                        addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    },
                )
            }
        }
    }

    /** Needs no engine service, so it holds no interaction lease. */
    fun exportFromCatalogRecovery() {
        reportingNoDocumentApp { catalogRecoveryExportPicker.launch(createTorrentListIntent()) }
    }

    @SuppressLint("WrongConstant") // Lint does not follow the masked grant flags.
    private fun onTreeResult(result: ActivityResult) {
        val companionRequestId = requests.companionRootRequestId
        val repairRootId = requests.repairRootId
        requests.repairRootId = null
        val service = connector.service
        val data = result.data
        val treeUri = result.pickedUri()
        if (data == null || treeUri == null) {
            requests.companionRootRequestId = null
            if (companionRequestId != null) {
                if (service == null) {
                    requests.companionCancelledRequestId = companionRequestId
                } else {
                    service.cancelCompanionRootRequest(companionRequestId)
                }
            }
            return
        }
        val flags = data.flags and ProductSafDocuments.GRANT_FLAGS
        activity.contentResolver.takePersistableUriPermission(treeUri, flags)
        // Without a service, the next one to bind reads the persisted choice.
        ProductSafDocuments.persistTree(activity, treeUri, repairRootId)
        if (service != null) {
            requests.companionRootRequestId = null
            service.setSafTree(treeUri, repairRootId, companionRequestId)
        }
    }

    @SuppressLint("WrongConstant") // Lint does not follow the masked grant flags.
    private fun onTorrentResult(result: ActivityResult) {
        val data = result.data
        if (result.resultCode != Activity.RESULT_OK || data == null) return
        val clip = data.clipData
        val picked =
            pickedDocuments(
                clipItems = List(clip?.itemCount ?: 0) { clip?.getItemAt(it)?.uri },
                single = data.data,
            )
        val service = connector.service
        if (picked.size > 1) {
            // No persistable grants: hundreds of them could evict the
            // download folder grants. The adds read each file right away.
            if (service == null) {
                requests.torrentUris = picked.map(Uri::toString)
            } else {
                service.addTorrentFiles(
                    picked,
                    awaitFileSelection = requests.torrentAwaitFileSelection,
                )
                requests.torrentAwaitFileSelection = false
            }
            return
        }
        val torrentUri = picked.singleOrNull() ?: return
        val flags = data.flags and Intent.FLAG_GRANT_READ_URI_PERMISSION
        runCatching { activity.contentResolver.takePersistableUriPermission(torrentUri, flags) }
        if (service == null) {
            requests.torrentUri = torrentUri.toString()
        } else {
            service.addTorrentFile(
                torrentUri,
                startContent = true,
                awaitFileSelection = requests.torrentAwaitFileSelection,
            )
            requests.torrentFileSubmitted()
        }
    }

    private fun register(onResult: (ActivityResult) -> Unit): ActivityResultLauncher<Intent> =
        activity.registerForActivityResult(
            ActivityResultContracts.StartActivityForResult(),
            onResult,
        )

    private fun reportingNoDocumentApp(launch: () -> Unit) {
        try {
            launch()
        } catch (_: ActivityNotFoundException) {
            // No document app can handle the request; say so instead of crashing.
            Toast.makeText(activity, R.string.torrent_list_no_document_app, Toast.LENGTH_LONG)
                .show()
        }
    }

    companion object {
        /** Where the folder picker opens. */
        const val DOWNLOAD_FOLDER_URI =
            "content://com.android.externalstorage.documents/document/primary%3ADownload"
    }
}

/** Picked documents in order; a multiple-selection result carries them as clip data. */
internal fun <T : Any> pickedDocuments(clipItems: List<T?>, single: T?): List<T> =
    if (clipItems.isNotEmpty()) clipItems.filterNotNull().distinct() else listOfNotNull(single)

internal fun documentTreeIntent(initialUri: String): Intent =
    Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).apply {
        addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        addFlags(Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
        addFlags(Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
        addFlags(Intent.FLAG_GRANT_PREFIX_URI_PERMISSION)
        putExtra("android.provider.extra.INITIAL_URI", Uri.parse(initialUri))
    }

/** Holds [lease] from [launch] until its result releases it, or not at all if it throws. */
internal inline fun withInteractionLease(lease: String, launch: () -> Unit) {
    ProductInteractionRegistry.setLease(lease, true)
    try {
        launch()
    } catch (error: RuntimeException) {
        releaseLease(lease)
        throw error
    }
}

internal fun releaseLease(lease: String) = ProductInteractionRegistry.setLease(lease, false)

private fun createTorrentListIntent(): Intent =
    Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
        addCategory(Intent.CATEGORY_OPENABLE)
        type = TorrentListDocuments.EXPORT_MIME_TYPE
        putExtra(Intent.EXTRA_TITLE, TorrentListDocuments.EXPORT_FILE_NAME)
    }

private fun ActivityResult.pickedUri(): Uri? =
    if (resultCode == Activity.RESULT_OK) data?.data else null

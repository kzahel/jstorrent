package org.rstorrent.bootstrap

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import android.util.Log
import java.io.File
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.rstorrent.bootstrap.uniffi.AndroidApplicationClient
import org.rstorrent.session.uniffi.CatalogPageRequest
import org.rstorrent.session.uniffi.Command
import org.rstorrent.session.uniffi.CommandResult
import org.rstorrent.session.uniffi.DeliveryPolicy
import org.rstorrent.session.uniffi.FileView
import org.rstorrent.session.uniffi.LibraryMediaItemView
import org.rstorrent.session.uniffi.MagnetExportOptions
import org.rstorrent.session.uniffi.MagnetExportResult
import org.rstorrent.session.uniffi.MediaUrlOutcome
import org.rstorrent.session.uniffi.SubscriptionSpec
import org.rstorrent.session.uniffi.TorrentView
import org.rstorrent.session.uniffi.ViewProjection
import org.rstorrent.session.uniffi.ViewSelector
import org.rstorrent.session.uniffi.ViewSnapshot
import org.rstorrent.session.uniffi.ViewUpdatePayload

private const val TAG = "RSTorrentProduct"

/**
 * Opens and plays completed files, and exports magnet and share links.
 * [mediaLaunchGate] admits one player launch at a time.
 */
internal class ProductMediaAndShareController(
    private val host: ProductServiceHost,
    private val transfers: ProductTorrentTransferController,
) {
    private val context = host.context
    private val scope = host.scope
    private val mutableState = host.mutableState
    private val client: AndroidApplicationClient
        get() = host.client

    private val mediaLaunchGate = MediaLaunchGate()

    fun openCompletedFile(
        storageRoot: String,
        torrentName: String,
        file: FileView,
    ) {
        if (host.rejectMutationDuringDataReset()) return
        scope.launch(Dispatchers.IO) {
            try {
                openCompletedDocument(storageRoot, torrentName, file, chooser = false)
            } catch (error: Throwable) {
                host.reportError(error)
            }
        }
    }

    /** Library "Open with…": the system chooser for a complete file. */
    fun openLibraryMedia(item: LibraryMediaItemView) {
        if (host.rejectMutationDuringDataReset()) return
        scope.launch(Dispatchers.IO) {
            try {
                val torrent = libraryTorrent(item)
                openCompletedDocument(
                    torrent.storageRoot,
                    libraryContentName(torrent),
                    libraryFile(item),
                    chooser = true,
                )
            } catch (error: CancellationException) {
                throw error
            } catch (error: Throwable) {
                host.reportError(error)
            }
        }
    }

    /** Opens the folder that holds a Library item in the system file manager. */
    fun openLibraryFolder(item: LibraryMediaItemView) {
        if (host.rejectMutationDuringDataReset()) return
        scope.launch(Dispatchers.IO) {
            try {
                val torrent = libraryTorrent(item)
                val file = libraryFile(item)
                val tree =
                    ProductSafRootRegistry.treeForRoot(context, torrent.storageRoot)
                        ?: error(context.getString(R.string.error_folder_unavailable))
                val folder =
                    ProductSafDocuments.containingFolder(
                        context,
                        tree,
                        completedContentPath(libraryContentName(torrent), file),
                    ) ?: error(context.getString(R.string.error_folder_unavailable))
                withContext(Dispatchers.Main.immediate) { openFolderDocument(folder) }
            } catch (error: CancellationException) {
                throw error
            } catch (error: Throwable) {
                host.reportError(error)
            }
        }
    }

    /** Library items exist only with metadata, which names the torrent's content. */
    private fun libraryContentName(torrent: TorrentView): String =
        torrent.displayName ?: error(context.getString(R.string.error_file_unavailable))

    private fun libraryTorrent(item: LibraryMediaItemView): TorrentView =
        mutableState.value.torrents[item.torrentId]
            ?: error(context.getString(R.string.torrent_unavailable))

    /**
     * Library rows carry no path, so read the one catalog page that holds the
     * item. Catalog rows are in file-index order, padding included.
     */
    private suspend fun libraryFile(item: LibraryMediaItemView): FileView {
        host.clientReady.await()
        val pageSize = FILE_CATALOG_PAGE_ROWS
        val subscription =
            client.subscribe(
                SubscriptionSpec(
                    ViewSelector.Torrent(item.torrentId),
                    ViewProjection.FILES,
                    DeliveryPolicy(0U, 512U * 1024U),
                    null,
                    CatalogPageRequest(item.fileIndex / pageSize * pageSize, pageSize),
                ),
            )
        try {
            return withTimeout(10_000) {
                var files: ViewSnapshot.Files? = null
                while (files == null) {
                    val update = subscription.nextUpdate() ?: error("file view closed")
                    when (val payload = update.payload) {
                        is ViewUpdatePayload.Snapshot -> files = payload.snapshot as? ViewSnapshot.Files
                        is ViewUpdatePayload.ResetRequired -> subscription.resync()
                        is ViewUpdatePayload.Patch -> Unit
                    }
                }
                files.files.firstOrNull { it.fileIndex == item.fileIndex }
                    ?: error(context.getString(R.string.error_file_unavailable))
            }
        } finally {
            subscription.close()
        }
    }

    private suspend fun openCompletedDocument(
        storageRoot: String,
        torrentName: String,
        file: FileView,
        chooser: Boolean,
    ) {
        require(file.verifiedBytes == file.lengthBytes) { "File is not complete" }
        val tree =
            ProductSafRootRegistry.treeForRoot(context, storageRoot)
                ?: error("Download folder is unavailable")
        val document =
            ProductSafDocuments.contentDocument(context, tree, completedContentPath(torrentName, file))
                ?: error("Completed file is unavailable")
        val mime = context.contentResolver.getType(document) ?: "application/octet-stream"
        val view =
            Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(document, mime)
                clipData = ClipData.newRawUri(null, document)
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
        withContext(Dispatchers.Main.immediate) {
            context.startActivity(
                if (chooser) {
                    Intent.createChooser(view, context.getString(R.string.action_open_with))
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                } else {
                    view
                },
            )
        }
    }

    /**
     * Android has no single "show folder" intent. The system file manager
     * views a directory document; Google Files and then any viewer are the
     * fallbacks, as in the original JSTorrent app.
     */
    private fun openFolderDocument(folder: Uri) {
        val attempts =
            listOf(
                Intent(Intent.ACTION_VIEW).setDataAndType(
                    folder,
                    DocumentsContract.Document.MIME_TYPE_DIR,
                ),
                Intent(Intent.ACTION_VIEW, folder).setPackage("com.google.android.apps.nbu.files"),
                Intent(Intent.ACTION_VIEW, folder),
            )
        for (attempt in attempts) {
            attempt.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_GRANT_READ_URI_PERMISSION)
            try {
                context.startActivity(attempt)
                return
            } catch (_: ActivityNotFoundException) {
                continue
            }
        }
        error(context.getString(R.string.error_folder_viewer_unavailable))
    }

    fun playMedia(
        torrentId: String,
        file: FileView,
    ) {
        if (host.rejectMutationDuringDataReset()) return
        if (!AndroidMediaPlaybackPolicy.isPlayActionEnabled(file, launchPending = false)) {
            mutableState.update {
                it.copy(error = ProductError.MediaUnavailable(file.mediaAvailability))
            }
            return
        }
        startMediaPlayback(
            torrentId,
            file.fileIndex,
            file.path.lastOrNull() ?: context.getString(R.string.media_fallback_title),
        )
    }

    fun playLibraryMedia(item: LibraryMediaItemView) {
        if (host.rejectMutationDuringDataReset()) return
        if (!AndroidMediaPlaybackPolicy.isLibraryPlayActionEnabled(item, launchPending = false)) {
            mutableState.update {
                it.copy(error = ProductError.MediaUnavailable(item.mediaAvailability))
            }
            return
        }
        startMediaPlayback(item.torrentId, item.fileIndex, item.title)
    }

    fun startMediaPlayback(
        torrentId: String,
        fileIndex: UInt,
        title: String,
    ) {
        if (!mediaLaunchGate.tryAcquire()) return
        mutableState.update { it.copy(mediaLaunchPending = true, error = null) }
        scope.launch {
            try {
                host.clientReady.await()
                val response = client.createMediaUrl(torrentId, fileIndex)
                check(response.torrentId == torrentId && response.fileIndex == fileIndex) {
                    "Playback response did not match the requested file"
                }
                when (val outcome = response.outcome) {
                    is MediaUrlOutcome.Created -> {
                        Log.i(
                            TAG,
                            "media_playback_capability torrent=$torrentId file=$fileIndex " +
                                "outcome=created",
                        )
                        val launch =
                            PlayerActivity.launchIntent(
                                context,
                                outcome.url,
                                title,
                            )
                        withContext(Dispatchers.Main.immediate) {
                            try {
                                context.startActivity(launch)
                            } catch (_: Throwable) {
                                throw IllegalStateException("The player could not be opened")
                            }
                        }
                    }
                    is MediaUrlOutcome.Unavailable -> {
                        Log.i(
                            TAG,
                            "media_playback_capability torrent=$torrentId file=$fileIndex " +
                                "outcome=unavailable reason=${outcome.reason}",
                        )
                        mutableState.update {
                            it.copy(error = ProductError.MediaUnavailable(outcome.reason))
                        }
                    }
                }
            } catch (error: CancellationException) {
                throw error
            } catch (error: Throwable) {
                host.reportError(error)
            } finally {
                mediaLaunchGate.release()
                mutableState.update { it.copy(mediaLaunchPending = false) }
            }
        }
    }

    /**
     * Copies one magnet link per torrent, newline-separated, in the given order.
     * [onCopied] runs after the clipboard holds the links.
     */
    fun copyMagnets(
        torrentIds: List<String>,
        onCopied: (() -> Unit)?,
    ) {
        if (torrentIds.isEmpty()) return
        scope.launch {
            try {
                host.clientReady.await()
                val magnets = torrentIds.map { exportMagnet(it) }
                copyToClipboard(context.getString(R.string.add_magnet_label), magnets.joinToString("\n"))
                onCopied?.invoke()
            } catch (error: Throwable) {
                if (error is CancellationException) throw error
                transfers.reportTorrentCommandFailure(error)
            }
        }
    }

    /**
     * Exports a jstorrent.com share link for [request] (Tactical 357): the
     * engine's magnet with its verified size, the requested files' `so`, a peer
     * hint when [peerHint] is true, plus the client's `jst.*` display keys.
     * [onExported] runs on the main thread.
     */
    fun exportShareLink(
        request: ShareLinkRequest,
        peerHint: Boolean,
        onExported: (ShareLinkExport) -> Unit,
    ) {
        scope.launch {
            try {
                host.clientReady.await()
                val options =
                    MagnetExportOptions(
                        includeSize = true,
                        fileIndices = request.fileIndices,
                        peerHint = peerHint,
                    )
                val result = exportMagnetResult(request.torrentId, options)
                val export =
                    ShareLinkExport(
                        request = request,
                        link = shareLinkFromMagnet(result.magnet, request.file),
                        peerHintRequested = peerHint,
                        peerHints = result.peerHints,
                        peerHintOmission = result.peerHintOmission,
                    )
                withContext(Dispatchers.Main) { onExported(export) }
            } catch (error: Throwable) {
                if (error is CancellationException) throw error
                transfers.reportTorrentCommandFailure(error)
            }
        }
    }

    fun setSharePeerHintChoice(choice: SharePeerHintChoice) {
        if (host.rejectMutationDuringDataReset()) return
        if (!SharePeerHintPreference.persist(context, choice)) {
            mutableState.update { it.copy(error = ProductError.Code.SHARE_SETTING_SAVE_FAILED) }
            return
        }
        mutableState.update { it.copy(sharePeerHintChoice = choice, error = null) }
    }

    private suspend fun exportMagnet(torrentId: String): String = exportMagnetResult(torrentId, options = null).magnet

    private suspend fun exportMagnetResult(
        torrentId: String,
        options: MagnetExportOptions?,
    ): MagnetExportResult {
        val response = host.dispatchForResponse(Command.ExportMagnet(torrentId, options))
        val result = response.result as? CommandResult.ExportMagnet
            ?: error("Magnet export returned no value")
        return result.result
    }

    private fun copyToClipboard(
        label: String,
        text: String,
    ) {
        context.getSystemService(ClipboardManager::class.java)
            .setPrimaryClip(ClipData.newPlainText(label, text))
    }
}

/** A file's path below the download folder, including the torrent's own folder. */
internal fun completedContentPath(
    torrentName: String,
    file: FileView,
): List<String> =
    if (file.path.firstOrNull() == torrentName) {
        file.path
    } else {
        listOf(torrentName) + file.path
    }

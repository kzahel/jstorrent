package org.rstorrent.bootstrap

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import org.rstorrent.bootstrap.ui.LibraryBrowseState
import org.rstorrent.bootstrap.ui.libraryMediaRequest
import org.rstorrent.session.uniffi.ActivePiece
import org.rstorrent.session.uniffi.ActivePieceStageView
import org.rstorrent.session.uniffi.CapabilityStatus
import org.rstorrent.session.uniffi.CatalogPageView
import org.rstorrent.session.uniffi.DhtAddressFamilyView
import org.rstorrent.session.uniffi.DhtBucketView
import org.rstorrent.session.uniffi.DhtFamilyInspectionView
import org.rstorrent.session.uniffi.DhtInspectionView
import org.rstorrent.session.uniffi.DhtLifecycleView
import org.rstorrent.session.uniffi.DhtNetworkPolicyView
import org.rstorrent.session.uniffi.DiagnosticCategory
import org.rstorrent.session.uniffi.DiagnosticEvent
import org.rstorrent.session.uniffi.DiagnosticSeverity
import org.rstorrent.session.uniffi.FileCatalogState
import org.rstorrent.session.uniffi.FileSelectionView
import org.rstorrent.session.uniffi.FileView
import org.rstorrent.session.uniffi.IndexRange
import org.rstorrent.session.uniffi.LibraryFacetsView
import org.rstorrent.session.uniffi.LibraryMediaItemView
import org.rstorrent.session.uniffi.LibraryMediaKind
import org.rstorrent.session.uniffi.LibraryMediaRole
import org.rstorrent.session.uniffi.MediaFileAvailability
import org.rstorrent.session.uniffi.PeerDirection
import org.rstorrent.session.uniffi.PeerFieldCapabilities
import org.rstorrent.session.uniffi.PeerLifecycle
import org.rstorrent.session.uniffi.PeerRole
import org.rstorrent.session.uniffi.PeerSourceView
import org.rstorrent.session.uniffi.PeerTransportKind
import org.rstorrent.session.uniffi.PeerView
import org.rstorrent.session.uniffi.ProgressAssessment
import org.rstorrent.session.uniffi.ProgressDisposition
import org.rstorrent.session.uniffi.ProgressPhase
import org.rstorrent.session.uniffi.ProgressReason
import org.rstorrent.session.uniffi.SeedAdmissionView
import org.rstorrent.session.uniffi.SessionCurrentRatesView
import org.rstorrent.session.uniffi.SpeedCurrentRate
import org.rstorrent.session.uniffi.SpeedHistoryView
import org.rstorrent.session.uniffi.SpeedMetric
import org.rstorrent.session.uniffi.SpeedMetricAvailability
import org.rstorrent.session.uniffi.SpeedPersistenceState
import org.rstorrent.session.uniffi.SpeedRange
import org.rstorrent.session.uniffi.SpeedSeriesView
import org.rstorrent.session.uniffi.StorageRootAvailability
import org.rstorrent.session.uniffi.StorageRootSnapshot
import org.rstorrent.session.uniffi.StorageSettingsSnapshot
import org.rstorrent.session.uniffi.StorageState
import org.rstorrent.session.uniffi.SwarmCatalogState
import org.rstorrent.session.uniffi.SwarmCountsView
import org.rstorrent.session.uniffi.SwarmPeerState
import org.rstorrent.session.uniffi.SwarmPeerView
import org.rstorrent.session.uniffi.TorrentEtaView
import org.rstorrent.session.uniffi.TorrentLifetimeView
import org.rstorrent.session.uniffi.TorrentOperationalState
import org.rstorrent.session.uniffi.TorrentProtocolIdentities
import org.rstorrent.session.uniffi.TorrentSeedingView
import org.rstorrent.session.uniffi.TorrentState
import org.rstorrent.session.uniffi.TorrentTransferLimits
import org.rstorrent.session.uniffi.TorrentView
import org.rstorrent.session.uniffi.TrackerCatalogState
import org.rstorrent.session.uniffi.TrackerSecurityView
import org.rstorrent.session.uniffi.TrackerSourceView
import org.rstorrent.session.uniffi.TrackerStatusView
import org.rstorrent.session.uniffi.TrackerTransportView
import org.rstorrent.session.uniffi.TrackerView
import org.rstorrent.session.uniffi.TransferRateLimit

/** Deterministic snapshots with the same row identities and bounds as presentation updates. */
internal object SyntheticScaleFixtures {
    const val TORRENT_COUNT = 2_000
    const val FILE_COUNT = 10_000
    const val FILE_PAGE_SIZE = 1_024
    const val CONNECTED_PEER_COUNT = 500
    const val SWARM_PEER_COUNT = 2_000
    const val TRACKER_COUNT = 250
    const val LOG_COUNT = 512
    const val PIECE_COUNT = 10_000
    const val VERIFIED_PIECE_COUNT = PIECE_COUNT / 2
    const val ACTIVE_PIECE_COUNT = 200
    const val FIRST_BY_NAME = 1
    const val FASTEST_TORRENT = 5

    private const val LIBRARY_COUNT = 100
    private const val PIECE_BYTES = 256 * 1_024
    private const val BLOCK_BYTES = 16 * 1_024
    private const val DIAGNOSTIC_BURST = 12
    private const val CAPTURE_MILLIS = 120_000
    private const val EPOCH_MILLIS = 1_767_225_600_000L
    private const val ROOT = "downloads"

    val leadTorrentId = torrentId(0)

    private val names = listOf(
        "Coastal Archive Restoration",
        "Alpine Field Recordings",
        "Night Train Documentaries",
        "Open Studio Sessions",
        "River Survey Photographs",
        "Summer Film Workshop",
        "Northern Lights Concerts",
    )
    private val speedMetrics = listOf(
        SpeedMetric.PAYLOAD_RECEIVED,
        SpeedMetric.PAYLOAD_UPLOADED,
        SpeedMetric.STAGED_WRITE,
        SpeedMetric.PAYLOAD_VERIFIED,
        SpeedMetric.PEER_WIRE_RECEIVED,
        SpeedMetric.PEER_WIRE_SENT,
    )
    private val diagnosticTemplates = listOf(
        Triple("tracker", "announce_complete", "Announce completed with 36 peer endpoints"),
        Triple("peer", "peer_connected", "Established an outgoing peer connection over TCP"),
        Triple("scheduler", "request_window", "Refilled the peer request window with 24 blocks"),
        Triple("piece", "piece_verified", "Verified a piece and advanced the checkpoint"),
        Triple("storage", "write_batch_complete", "Flushed 16 staged blocks to the download folder"),
        Triple("discovery", "dht_lookup_complete", "DHT lookup returned 12 candidate peers"),
    )

    fun create(torrentCount: Int = TORRENT_COUNT): ProductState {
        require(torrentCount >= 125)
        val torrents = List(torrentCount, ::torrent).associateBy(TorrentView::torrentId)
        val files = List(FILE_PAGE_SIZE, ::file).associateBy(FileView::fileId)
        val swarm = List(SWARM_PEER_COUNT, ::swarmPeer).associateBy(SwarmPeerView::peerRecordId)
        return ProductState(
            ready = true,
            torrentListLoaded = true,
            storageRootReady = true,
            storageRootChecking = false,
            storageRootLabel = "Downloads",
            storage = StorageSettingsSnapshot(
                roots = listOf(
                    StorageRootSnapshot(ROOT, "Downloads", "Downloads/JSTorrent", StorageRootAvailability.AVAILABLE),
                ),
                defaultRoot = ROOT,
                showAddOptions = true,
                showFileSelection = true,
            ),
            lifecycle = ProductLifecycleState(
                backgroundDownloadsEnabled = true,
                effectiveBackgroundDownloads = true,
            ),
            selectedTorrent = leadTorrentId,
            torrents = torrents,
            files = mapOf(
                leadTorrentId to FileCatalogViewState(
                    FileCatalogState.AVAILABLE,
                    null,
                    CatalogPageView(0U, FILE_PAGE_SIZE.toUInt(), FILE_COUNT.toUInt(), FILE_PAGE_SIZE.toUInt()),
                    files,
                ),
            ),
            peers = mapOf(
                leadTorrentId to List(CONNECTED_PEER_COUNT, ::peer).associateBy(PeerView::connectionId),
            ),
            swarms = mapOf(
                leadTorrentId to SwarmViewState(
                    SwarmCatalogState.ACTIVE,
                    CAPTURE_MILLIS.toString(),
                    SWARM_PEER_COUNT.toUInt(),
                    SwarmCountsView(
                        total = SWARM_PEER_COUNT.toUInt(),
                        eligible = (SWARM_PEER_COUNT - CONNECTED_PEER_COUNT).toUInt(),
                        notConnectable = 0U,
                        dialing = 0U,
                        connected = CONNECTED_PEER_COUNT.toUInt(),
                        backedOff = 0U,
                        failureLimited = 0U,
                        banned = 0U,
                    ),
                    swarm,
                ),
            ),
            trackers = mapOf(
                leadTorrentId to TrackerCatalogViewState(
                    TrackerCatalogState.AVAILABLE,
                    CatalogPageView(0U, TRACKER_COUNT.toUInt(), TRACKER_COUNT.toUInt(), null),
                    List(TRACKER_COUNT, ::tracker).associateBy(TrackerView::trackerId),
                ),
            ),
            diagnostics = List(LOG_COUNT) { diagnostic(it + 1L) },
            pieces = mapOf(
                leadTorrentId to PieceActivityState(
                    leadTorrentId,
                    PIECE_COUNT.toUInt(),
                    List(VERIFIED_PIECE_COUNT) { IndexRange((2 * it).toUInt(), (2 * it + 1).toUInt()) },
                    List(ACTIVE_PIECE_COUNT, ::activePiece),
                ),
            ),
            libraryMedia = libraryPage(torrents.values),
            currentRates = rates(0),
            speed = speedHistory(),
            dht = dhtInspection(),
        )
    }

    /**
     * Runs independent presentation cadences on real time, outside the Compose clock.
     * The caller owns the returned job, including cancellation of all its children.
     */
    fun startChurn(
        scope: CoroutineScope,
        source: MutableStateFlow<ProductState>,
        diagnosticsGate: Mutex,
    ) = scope.launch(Dispatchers.Default) {
        launch {
            while (isActive) {
                delay(100)
                diagnosticsGate.withLock { source.update(::diagnosticTick) }
            }
        }
        launch {
            var tick = 0
            while (isActive) {
                delay(100)
                tick += 1
                source.update { pieceTick(it, tick) }
            }
        }
        launch {
            var tick = 0
            while (isActive) {
                delay(250)
                tick += 1
                source.update { transferTick(it, tick) }
            }
        }
        launch {
            var tick = 0
            while (isActive) {
                delay(500)
                tick += 1
                source.update { rateTick(it, tick) }
            }
        }
    }

    fun torrentId(index: Int): String = "t1-${index.toString(16).padStart(32, '0')}"

    fun fileId(index: Int): String = "$leadTorrentId:file:$index"

    fun diagnosticTick(state: ProductState): ProductState {
        val newest = state.diagnostics.last().sequence.toLong()
        return state.copy(
            diagnostics = state.diagnostics.drop(DIAGNOSTIC_BURST) +
                List(DIAGNOSTIC_BURST) { diagnostic(newest + it + 1) },
            diagnosticSourceEvicted = (newest + DIAGNOSTIC_BURST - LOG_COUNT).toString(),
        )
    }

    fun pieceTick(state: ProductState, tick: Int): ProductState {
        val pieces = state.pieces.getValue(leadTorrentId)
        val active = pieces.active.toMutableList()
        repeat(20) { offset ->
            val index = (tick * 20 + offset) % ACTIVE_PIECE_COUNT
            active[index] = activePiece(index, tick)
        }
        return state.copy(pieces = state.pieces + (leadTorrentId to pieces.copy(active = active)))
    }

    fun rateTick(state: ProductState, tick: Int): ProductState = state.copy(currentRates = rates(tick))

    private fun transferTick(state: ProductState, tick: Int): ProductState {
        val torrents = state.torrents.toMutableMap()
        // Refresh the inspected torrent and a rotating batch of downloading rows.
        repeat(25) { offset ->
            val index = if (offset == 0) 0 else ((tick * 24 + offset) % (torrents.size / 5)) * 5
            val id = torrentId(index)
            val row = torrents.getValue(id)
            val received = row.receivedBytes.toLong() + BLOCK_BYTES
            val remaining = (requireNotNull(row.remainingPayloadBytes).toLong() - BLOCK_BYTES).coerceAtLeast(0)
            val rate = downloadRate(index, tick)
            torrents[id] = row.copy(
                payloadDownloadRateBytes = rate.toString(),
                etaPayloadDownloadRateBytes = rate.toString(),
                eta = TorrentEtaView.Estimate((remaining / rate).toString()),
                requestedBytes = (received + 4L * BLOCK_BYTES).toString(),
                receivedBytes = received.toString(),
                storedBytes = received.toString(),
                remainingPayloadBytes = remaining.toString(),
                verifiedPieceCount = if (index == 0) row.verifiedPieceCount else row.verifiedPieceCount + 1U,
                lifetime = row.lifetime.copy(downloadedPayloadBytes = received.toString()),
            )
        }

        val catalog = state.files.getValue(leadTorrentId)
        val files = catalog.files.toMutableMap()
        repeat(16) { offset ->
            // Keep verified bytes stable while partially downloaded files accumulate blocks.
            val index = ((tick * 16 + offset) % (FILE_PAGE_SIZE / 2)) * 2 + 1
            val id = fileId(index)
            val row = files.getValue(id)
            if (row.selection != FileSelectionView.SKIPPED) {
                val done = (row.doneBytes.toInt() + BLOCK_BYTES).coerceAtMost(row.lengthBytes.toInt())
                files[id] = row.copy(doneBytes = done.toString())
            }
        }

        val peers = state.peers.getValue(leadTorrentId).toMutableMap()
        val swarm = state.swarms.getValue(leadTorrentId)
        val swarmPeers = swarm.peers.toMutableMap()
        repeat(20) { offset ->
            val index = (tick * 20 + offset) % CONNECTED_PEER_COUNT
            val connection = peers.getValue("connection-$index")
            val rate = (index + 1) * 2_048 + tick % 31 * 512
            val downloaded = requireNotNull(connection.payloadDownloadedBytes).toLong() + rate / 4
            peers[connection.connectionId] = connection.copy(
                payloadDownloadRateBytes = rate.toString(),
                payloadDownloadedBytes = downloaded.toString(),
                pendingRequests = (4 + (tick + index) % 40).toUInt(),
            )
            val record = swarmPeers.getValue("peer-$index")
            swarmPeers[record.peerRecordId] = record.copy(
                lastObservedAgeMillis = "0",
                payloadDownloadedBytes = downloaded.toString(),
            )
        }
        return state.copy(
            torrents = torrents,
            files = state.files + (leadTorrentId to catalog.copy(files = files)),
            peers = state.peers + (leadTorrentId to peers),
            swarms = state.swarms + (
                leadTorrentId to swarm.copy(
                    capturedMillis = (CAPTURE_MILLIS + tick * 250L).toString(),
                    peers = swarmPeers,
                )
            ),
        )
    }

    private fun downloadRate(index: Int, tick: Int): Int =
        if (index == FASTEST_TORRENT) 6_000_000 + tick % 41 * 4_096
        else 96_000 + index * 2_048 + tick % 41 * 4_096

    private fun torrent(index: Int): TorrentView {
        val cohort = index % 5
        val downloading = cohort == 0
        val seeding = cohort == 1
        val queued = cohort == 2
        val archived = cohort == 4
        val operational = when (cohort) {
            0 -> TorrentOperationalState.DOWNLOADING
            1 -> TorrentOperationalState.SEEDING
            2 -> TorrentOperationalState.QUEUED
            else -> TorrentOperationalState.PAUSED
        }
        val pieces = if (index == 0) PIECE_COUNT else 1_000 + index
        val verified = when {
            index == 0 -> VERIFIED_PIECE_COUNT
            seeding -> pieces
            else -> index % 500
        }
        val size = pieces.toLong() * PIECE_BYTES
        val downloaded = verified.toLong() * PIECE_BYTES
        val rate = if (downloading) downloadRate(index, 0) else 0
        val ratio = if (downloaded > 0) 15 + index % 370 else null
        val fileCount = if (index == 0) FILE_COUNT else 8
        val selectedFiles = if (index == 0) FILE_COUNT * 4 / 5 else fileCount
        val selectedBytes = size * selectedFiles / fileCount + if (index == 0) PIECE_BYTES / 2 else 0
        val remaining = if (index == 0) selectedFiles.toLong() * PIECE_BYTES / 2 else size - downloaded
        val id = torrentId(index)
        return TorrentView(
            safetySummary = null,
            torrentId = id,
            protocolIdentities = TorrentProtocolIdentities(index.toString(16).padStart(40, '0'), null),
            displayName = "${names[index % names.size]} Volume ${(index + 1).toString().padStart(4, '0')}",
            sourceDisplayName = null,
            sourceSizeBytes = null,
            state = when {
                seeding -> TorrentState.COMPLETE
                downloading || queued -> TorrentState.DOWNLOADING
                else -> TorrentState.PAUSED
            },
            operationalState = operational,
            downloadQueuePosition = if (downloading || queued) (index + 1).toUInt() else null,
            transferLimits = TorrentTransferLimits(TransferRateLimit.Unlimited, TransferRateLimit.Unlimited),
            storageState = StorageState.AVAILABLE,
            storageRoot = ROOT,
            metadataAvailable = true,
            privateTorrent = false,
            awaitingFileSelection = false,
            pendingFileSelectionPosition = null,
            fileCatalogId = "$id:files",
            selectableFileCount = fileCount.toUInt(),
            selectedFileCount = selectedFiles.toUInt(),
            selectableFileBytes = size.toString(),
            selectedFileBytes = selectedBytes.toString(),
            pieceCount = pieces.toUInt(),
            totalSizeBytes = size.toString(),
            verifiedPieceCount = verified.toUInt(),
            requestedBytes = (downloaded + if (downloading) 4L * BLOCK_BYTES else 0L).toString(),
            receivedBytes = downloaded.toString(),
            storedBytes = downloaded.toString(),
            activePeerConnections = when {
                index == 0 -> CONNECTED_PEER_COUNT.toUInt()
                downloading || seeding -> (2 + index % 30).toUInt()
                else -> 0U
            },
            configuredTrackerCount = if (index == 0) TRACKER_COUNT.toUInt() else (2 + index % 8).toUInt(),
            payloadDownloadRateBytes = rate.toString(),
            requiredPayloadBytes = selectedBytes.toString(),
            remainingPayloadBytes = remaining.toString(),
            etaPayloadDownloadRateBytes = rate.toString(),
            eta = if (downloading) TorrentEtaView.Estimate((remaining / rate).toString())
                else TorrentEtaView.Unavailable,
            lifetime = TorrentLifetimeView(
                uploadedPayloadBytes = (downloaded * (ratio ?: 0) / 100).toString(),
                downloadedPayloadBytes = downloaded.toString(),
                activeSeconds = (600L + index * 180).toString(),
                finishedSeconds = if (seeding) (2_000 + index).toString() else "0",
                seedingSeconds = if (seeding) (900 + index).toString() else "0",
                shareRatioHundredths = ratio?.toString(),
            ),
            seeding = TorrentSeedingView(
                if (seeding) SeedAdmissionView.ACTIVE else SeedAdmissionView.INELIGIBLE,
                null,
                null,
            ),
            progress = ProgressAssessment(
                when {
                    downloading || seeding -> ProgressDisposition.ACTIVE
                    queued -> ProgressDisposition.WAITING
                    else -> ProgressDisposition.INACTIVE
                },
                if (seeding) ProgressPhase.COMPLETE else ProgressPhase.TRANSFER,
                when {
                    seeding -> ProgressReason.COMPLETE
                    downloading -> ProgressReason.TRANSFERRING_PIECES
                    queued -> ProgressReason.WAITING_FOR_DISCOVERY
                    else -> ProgressReason.PAUSED
                },
                emptyList(),
            ),
            checking = null,
            archived = archived,
            removalState = null,
            deleteDataSupported = true,
            forceRecheckAvailable = true,
            error = null,
        )
    }

    private fun file(index: Int): FileView {
        val name = when (index % 4) {
            0 -> "Coastal Archive Recording ${index + 1}.mkv"
            1 -> "Field Notes Interview ${index + 1}.flac"
            2 -> "Harbor Camera Segment ${index + 1}.mp4"
            else -> "Restoration Notes ${index + 1}.pdf"
        }
        val selection = when (index % 5) {
            1 -> FileSelectionView.HIGH
            4 -> FileSelectionView.SKIPPED
            else -> FileSelectionView.NORMAL
        }
        // Shift file boundaries half a piece so most files intersect a verified
        // and an unverified piece. The first file also owns the opening half piece.
        val length = if (index == 0) PIECE_BYTES * 3 / 2 else PIECE_BYTES
        val offset = if (index == 0) 0L else index.toLong() * PIECE_BYTES + PIECE_BYTES / 2
        val verified = if (index == 0) PIECE_BYTES else PIECE_BYTES / 2
        val done = if (selection == FileSelectionView.SKIPPED) verified
            else verified + BLOCK_BYTES * (index % 8)
        return FileView(
            safety = null,
            fileId = fileId(index),
            fileIndex = index.toUInt(),
            path = listOf("Coastal Archive", "Collection ${index / 80 + 1}", "Reel ${index / 8 + 1}", name),
            lengthBytes = length.toString(),
            torrentOffsetBytes = offset.toString(),
            firstPiece = index.toUInt(),
            lastPiece = (index + 1).toUInt(),
            selection = selection,
            padding = false,
            doneBytes = done.toString(),
            verifiedBytes = verified.toString(),
            mediaAvailability = MediaFileAvailability.INCOMPLETE,
        )
    }

    private fun endpoint(index: Int): String = "198.18.${index / 250}.${index % 250 + 1}:${6_881 + index}"

    private fun sources(index: Int) = listOf(
        if (index % 3 == 0) PeerSourceView.TRACKER else PeerSourceView.DHT,
        PeerSourceView.PEER_EXCHANGE,
    )

    private fun peer(index: Int): PeerView {
        val available = CapabilityStatus.AVAILABLE
        return PeerView(
            connectionId = "connection-$index",
            torrentId = leadTorrentId,
            peerRecordId = "peer-$index",
            direction = if (index % 3 == 0) PeerDirection.INCOMING else PeerDirection.OUTGOING,
            transport = if (index % 2 == 0) PeerTransportKind.TCP else PeerTransportKind.UTP,
            lifecycle = PeerLifecycle.CONNECTED,
            role = PeerRole.CONTENT,
            peerFlags = emptyList(),
            mseMethod = null,
            lifecycleAgeMillis = (15_000 + index * 80).toString(),
            remoteEndpoint = endpoint(index),
            localEndpoint = "198.19.0.1:6881",
            sources = sources(index),
            peerId = index.toString(16).padStart(40, '0'),
            clientName = when (index % 3) {
                0 -> "Transmission 4.0.6"
                1 -> "qBittorrent 5.0.4"
                else -> "JSTorrent 1.0.41"
            },
            supportsExtensions = true,
            supportsUtMetadata = true,
            localInterested = true,
            remoteInterested = index % 2 == 0,
            remoteChoking = index % 6 == 0,
            localChoking = index % 4 == 0,
            availablePieceCount = (2_000 + index * 11).toUInt(),
            wantedPieceCount = (1_000 + index * 4).toUInt(),
            payloadDownloadRateBytes = ((index + 1) * 2_048).toString(),
            payloadDownloadedBytes = ((index + 1L) * PIECE_BYTES).toString(),
            protocolDownloadRateBytes = "512",
            protocolDownloadedBytes = "65536",
            payloadUploadRateBytes = (index * 512).toString(),
            payloadUploadedBytes = (index * BLOCK_BYTES).toString(),
            pendingRequests = (8 + index % 32).toUInt(),
            targetRequests = 64U,
            queuedPayloadBytes = (index % 32 * BLOCK_BYTES).toString(),
            oldestRequestAgeMillis = "320",
            requestTimeoutMillis = "15000",
            requestPhase = null,
            connectedAgeMillis = (15_000 + index * 80).toString(),
            lastUsefulAgeMillis = "180",
            lastPayloadAgeMillis = "100",
            disconnectReason = null,
            capabilities = PeerFieldCapabilities(
                localEndpoint = available,
                clientName = available,
                utMetadata = available,
                interestDirections = available,
                localChoke = available,
                pieceAvailability = available,
                protocolRates = available,
                upload = available,
                metadataStage = available,
            ),
        )
    }

    private fun swarmPeer(index: Int): SwarmPeerView {
        val connected = index < CONNECTED_PEER_COUNT
        return SwarmPeerView(
            peerRecordId = "peer-$index",
            torrentId = leadTorrentId,
            endpoint = endpoint(index),
            sources = sources(index),
            state = if (connected) SwarmPeerState.CONNECTED else SwarmPeerState.ELIGIBLE,
            connectable = true,
            firstObservedAgeMillis = (31_000 + index * 30).toString(),
            lastObservedAgeMillis = (120 + index * 15).toString(),
            retryInMillis = null,
            dialAttempts = if (connected) 1U else 0U,
            consecutiveFailures = 0U,
            totalFailures = 0U,
            lastDialAgeMillis = if (connected) "15000" else null,
            lastConnectedAgeMillis = if (connected) "15000" else null,
            lastFailure = null,
            lastFailureAgeMillis = null,
            payloadDownloadedBytes = if (connected) ((index + 1L) * PIECE_BYTES).toString() else "0",
            payloadUploadedBytes = if (connected) (index * BLOCK_BYTES).toString() else "0",
            trustPoints = 0,
            hashFailures = 0U,
            validPieces = if (connected) (index + 1).toUInt() else 0U,
            onParole = false,
        )
    }

    private fun tracker(index: Int): TrackerView {
        val udp = index % 4 == 0
        val retrying = index % 13 == 12
        val host = "tracker-${(index + 1).toString().padStart(3, '0')}.example"
        return TrackerView(
            trackerId = "tracker-$index",
            url = if (udp) "udp://$host:6969/announce" else "https://$host/announce",
            transport = if (udp) TrackerTransportView.UDP else TrackerTransportView.HTTPS,
            security = if (udp) TrackerSecurityView.UNENCRYPTED else TrackerSecurityView.ENCRYPTED_SYSTEM_TRUST,
            source = TrackerSourceView.METAINFO,
            tier = (index / 5).toUInt(),
            status = if (retrying) TrackerStatusView.RETRY_WAIT else TrackerStatusView.REANNOUNCE_WAIT,
            announceEvent = null,
            totalAttempts = (3 + index % 8).toUInt(),
            consecutiveFailures = if (retrying) 1U else 0U,
            lastConnectionFamily = null,
            lastPeerCount = if (retrying) null else (index * 3 % 51).toUInt(),
            seeders = if (retrying) null else (6 + index % 80).toUInt(),
            leechers = if (retrying) null else (2 + index % 18).toUInt(),
            intervalSeconds = if (retrying) null else 900U,
            nextAction = null,
            nextActionAtMillis = null,
            lastSuccessAtMillis = if (retrying) null else "105000",
            lastFailureAtMillis = if (retrying) "116000" else null,
            lastError = if (retrying) "Announce timed out" else null,
        )
    }

    private fun diagnostic(sequence: Long): DiagnosticEvent {
        val (category, code, message) = diagnosticTemplates[(sequence % diagnosticTemplates.size).toInt()]
        return DiagnosticEvent(
            sequence = sequence.toString(),
            timestampMillis = (EPOCH_MILLIS + sequence * 8).toString(),
            severity = DiagnosticSeverity.INFO,
            category = DiagnosticCategory(category),
            code = code,
            torrentId = leadTorrentId,
            message = "$message (event $sequence)",
            subjects = emptyList(),
            fields = emptyList(),
        )
    }

    private fun activePiece(index: Int, tick: Int = 0): ActivePiece {
        // Choose unverified pieces distributed across the map, not one hotspot.
        val piece = 50 * index + 1
        val block = (index + tick) % (PIECE_BYTES / BLOCK_BYTES - 2)
        val start = (block * BLOCK_BYTES).toUInt()
        val next = start + BLOCK_BYTES.toUInt()
        return ActivePiece(
            pieceId = "$piece:1",
            pieceIndex = piece.toUInt(),
            attempt = 1U,
            pieceLength = PIECE_BYTES.toUInt(),
            stage = ActivePieceStageView.RECEIVED,
            requested = listOf(IndexRange(next, next + BLOCK_BYTES.toUInt())),
            received = listOf(IndexRange(start, next)),
            stored = if (start > 0U) listOf(IndexRange(0U, start)) else emptyList(),
            ageMillis = (100 + tick * 100L).toString(),
            error = null,
        )
    }

    private fun libraryPage(torrents: Collection<TorrentView>): LibraryMediaViewState {
        val request = libraryMediaRequest(LibraryBrowseState())
        val items = torrents.asSequence().filterNot { it.archived }.take(LIBRARY_COUNT)
            .mapIndexed(::libraryItem).sortedBy(LibraryMediaItemView::title).toList()
        val episodes = items.count { it.role == LibraryMediaRole.EPISODE }.toUInt()
        val movies = items.count { it.role == LibraryMediaRole.MOVIE }.toUInt()
        val tracks = items.count { it.role == LibraryMediaRole.TRACK }.toUInt()
        return LibraryMediaViewState(
            page = CatalogPageView(request.offset, request.limit, items.size.toUInt(), null),
            facets = LibraryFacetsView(
                items = items.size.toUInt(),
                video = episodes + movies,
                audio = tracks,
                episodes = episodes,
                movies = movies,
                otherVideos = 0U,
                tracks = tracks,
                offline = 0U,
                incomplete = items.count { it.lengthBytes != it.verifiedBytes }.toUInt(),
                series = 1U,
                albums = 1U,
                torrents = items.size.toUInt(),
                metadataPending = 0U,
            ),
            items = items,
            groups = emptyList(),
            request = request,
        )
    }

    private fun libraryItem(index: Int, torrent: TorrentView): LibraryMediaItemView {
        val episode = index % 3 == 0
        val track = index % 3 == 2
        val title = when {
            episode -> "Coastal Dispatch Episode ${(index / 3 + 1).toString().padStart(2, '0')}"
            track -> "Harbor Orchestra Live Track ${(index / 3 + 1).toString().padStart(2, '0')}"
            else -> "Under the Northern Sky Cut ${(index / 3 + 1).toString().padStart(2, '0')}"
        }
        val extension = if (track) "flac" else "mkv"
        val complete = torrent.state == TorrentState.COMPLETE
        val leadFile = if (torrent.torrentId == leadTorrentId) file(0) else null
        val length = leadFile?.lengthBytes?.toInt() ?: (5 + index) * 1_024 * 1_024
        return LibraryMediaItemView(
            itemId = "${torrent.torrentId}:0",
            torrentId = torrent.torrentId,
            torrentName = requireNotNull(torrent.displayName),
            fileIndex = 0U,
            fileName = leadFile?.path?.last() ?: "$title.$extension",
            title = title,
            kind = if (track) LibraryMediaKind.AUDIO else LibraryMediaKind.VIDEO,
            role = when {
                episode -> LibraryMediaRole.EPISODE
                track -> LibraryMediaRole.TRACK
                else -> LibraryMediaRole.MOVIE
            },
            seriesTitle = if (episode) "Coastal Dispatch" else null,
            seriesId = if (episode) "series:coastal dispatch" else null,
            seasonNumber = if (episode) 1U else null,
            episodeNumber = if (episode) (index / 3 + 1).toUShort() else null,
            endingEpisodeNumber = null,
            albumTitle = if (track) "Harbor Orchestra Live" else null,
            albumId = if (track) "album:harbor orchestra live" else null,
            discNumber = if (track) 1U else null,
            trackNumber = if (track) (index / 3 + 1).toUShort() else null,
            year = if (episode || track) null else 2024U,
            extension = extension,
            lengthBytes = length.toString(),
            verifiedBytes = leadFile?.verifiedBytes ?: if (complete) length.toString() else (length / 3).toString(),
            offline = false,
            archived = false,
            mediaAvailability = if (complete) MediaFileAvailability.AVAILABLE else MediaFileAvailability.INCOMPLETE,
        )
    }

    private fun rates(tick: Int) = SessionCurrentRatesView(
        capturedMillis = (CAPTURE_MILLIS + tick * 500L).toString(),
        rates = speedMetrics.mapIndexed { index, metric ->
            SpeedCurrentRate(metric, ((index + 1) * 180_000 + tick % 41 * 16_384).toString())
        },
    )

    private fun speedHistory() = SpeedHistoryView(
        capturedMillis = CAPTURE_MILLIS.toString(),
        historyEpoch = "1",
        range = SpeedRange.MINUTES2,
        bucketMillis = "500",
        startMillis = "500",
        completeThroughMillis = CAPTURE_MILLIS.toString(),
        live = true,
        persistence = SpeedPersistenceState.HEALTHY,
        series = speedMetrics.mapIndexed { index, metric ->
            SpeedSeriesView(metric, List(240) { ((index + 1) * 90_000 + it % 37 * 8_192).toString() })
        },
        catalog = speedMetrics.map { SpeedMetricAvailability(it, true, null) },
    )

    private fun dhtInspection() = DhtInspectionView(
        lifecycle = DhtLifecycleView.PARTICIPATING,
        networkPolicy = DhtNetworkPolicyView.ONLINE,
        capturedMillis = CAPTURE_MILLIS.toString(),
        activeTransactions = 12U,
        activeLookups = 3U,
        queriesSent = "2400",
        responsesReceived = "2140",
        queriesReceived = "1250",
        malformedReceived = "3",
        familyMismatched = "0",
        rateLimited = "8",
        discoveredPeers = "340",
        bootstrapAttempts = "4",
        routingRefreshes = "16",
        datagramBytesSent = "178600",
        datagramBytesReceived = "245868",
        announcesSent = "56",
        announcesSucceeded = "54",
        announcesFailed = "2",
        families = listOf(
            DhtFamilyInspectionView(
                family = DhtAddressFamilyView.IPV4,
                lifecycle = DhtLifecycleView.PARTICIPATING,
                localNodeId = "1".repeat(40),
                localAddress = "198.19.0.1:6881",
                observedExternalAddress = null,
                routingNodes = 64U,
                occupiedBuckets = 8U,
                deepestSharedPrefixBits = 7U,
                activeTransactions = 12U,
                activeLookups = 3U,
                queriesSent = "2400",
                responsesReceived = "2140",
                queriesReceived = "1250",
                malformedReceived = "3",
                familyMismatched = "0",
                rateLimited = "8",
                discoveredPeers = "340",
                bootstrapAttempts = "4",
                routingRefreshes = "16",
                datagramBytesSent = "178600",
                datagramBytesReceived = "245868",
                announcesSent = "56",
                announcesSucceeded = "54",
                announcesFailed = "2",
                buckets = List(8) { DhtBucketView(it.toUShort(), 8U, 0U, 2U, "3100") },
            ),
        ),
        lookups = emptyList(),
    )
}

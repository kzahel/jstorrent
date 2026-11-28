use std::sync::Mutex;
use std::time::Instant;

use rstorrent_engine::{
    DiskCheckpointStage, DownloadActivityEvent, DownloadActivitySink, MseHandshakeObservation,
    MseHandshakeOutcome, MseHandshakeSink, PeerEncryptionPolicy, TorrentId,
};

use crate::accounting::TorrentAccountingOwner;
use crate::diagnostics::{
    DiagnosticCategory, DiagnosticDraft, DiagnosticField, DiagnosticSeverity, DiagnosticSubject,
    category,
};
use crate::views::{TorrentActivity, ViewHub};

#[derive(Debug)]
pub(super) struct ViewActivitySink {
    torrent_id: String,
    durable_torrent_id: TorrentId,
    torrent_generation: u64,
    accounting: TorrentAccountingOwner,
    eta_generation: Option<u64>,
    views: ViewHub,
    trace_checkpoint_stages: bool,
    last_checkpoint_stage: Mutex<Option<DiskCheckpointStage>>,
}

const fn checkpoint_stage_name(stage: DiskCheckpointStage) -> &'static str {
    match stage {
        DiskCheckpointStage::Idle => "idle",
        DiskCheckpointStage::Syncing => "syncing",
        DiskCheckpointStage::Committing => "committing",
        DiskCheckpointStage::Error => "error",
    }
}

fn piece_diagnostic_context(
    event: &DownloadActivityEvent,
) -> (Vec<DiagnosticSubject>, Vec<DiagnosticField>) {
    let (piece_index, attempt) = match event {
        DownloadActivityEvent::PieceStarted {
            piece_index,
            attempt,
            ..
        } => (*piece_index, Some(*attempt)),
        DownloadActivityEvent::BlockRequested { piece_index, .. }
        | DownloadActivityEvent::BlockReceived { piece_index, .. }
        | DownloadActivityEvent::BlockStored { piece_index, .. }
        | DownloadActivityEvent::PieceHashing { piece_index }
        | DownloadActivityEvent::PieceVerified { piece_index } => (*piece_index, None),
        _ => return (Vec::new(), Vec::new()),
    };
    let fields = match event {
        DownloadActivityEvent::PieceStarted { piece_length, .. } => {
            vec![DiagnosticField::bytes(
                "piece_length",
                u64::from(*piece_length),
            )]
        }
        DownloadActivityEvent::BlockRequested { begin, length, .. }
        | DownloadActivityEvent::BlockReceived { begin, length, .. }
        | DownloadActivityEvent::BlockStored { begin, length, .. } => vec![
            DiagnosticField::bytes("block_offset", u64::from(*begin)),
            DiagnosticField::bytes("block_length", u64::from(*length)),
        ],
        _ => Vec::new(),
    };
    (
        vec![DiagnosticSubject::Piece {
            piece_index,
            attempt,
        }],
        fields,
    )
}

impl DownloadActivitySink for ViewActivitySink {
    fn record(&self, event: DownloadActivityEvent) {
        if let DownloadActivityEvent::MetadataAcquisitionProgress(progress) = &event {
            let _ = self.views.record_metadata_preparation(
                &self.torrent_id,
                self.eta_generation,
                progress,
            );
            return;
        }
        if matches!(event, DownloadActivityEvent::MetadataAcquisitionFinished) {
            let _ = self
                .views
                .finish_metadata_preparation(&self.torrent_id, self.eta_generation);
            return;
        }
        if let DownloadActivityEvent::IntegrityPreparation(progress) = &event {
            let _ = self.views.record_integrity_preparation(
                &self.torrent_id,
                self.eta_generation,
                *progress,
            );
            return;
        }
        if let DownloadActivityEvent::PeerConnections { captured_at, peers } = &event {
            let _ = self.views.record_peer_connections(
                &self.torrent_id,
                *captured_at,
                peers.as_slice(),
            );
            return;
        }
        if let DownloadActivityEvent::PeerRegistryState { active, snapshot } = &event {
            let _ =
                self.views
                    .record_peer_registry_state(&self.torrent_id, *active, snapshot.as_ref());
            return;
        }
        if let DownloadActivityEvent::TrackerState(snapshot) = &event {
            let captured_at = Instant::now();
            let complete = snapshot
                .records
                .iter()
                .filter_map(|record| record.seeders)
                .max();
            let incomplete = snapshot
                .records
                .iter()
                .filter_map(|record| record.leechers)
                .max();
            let _ = self.accounting.observe_tracker_counts(
                self.durable_torrent_id,
                self.torrent_generation,
                complete,
                incomplete,
            );
            let _ = self
                .views
                .record_tracker_state_at(&self.torrent_id, snapshot, captured_at);
            return;
        }
        if let DownloadActivityEvent::StorageState(snapshot) = &event {
            if self.trace_checkpoint_stages {
                let mut previous = self
                    .last_checkpoint_stage
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if *previous != Some(snapshot.checkpoint_stage) {
                    *previous = Some(snapshot.checkpoint_stage);
                    eprintln!(
                        "checkpoint_stage={} dirty_pieces={} dirty_bytes={} batches_completed={}",
                        checkpoint_stage_name(snapshot.checkpoint_stage),
                        snapshot.checkpoint_dirty_pieces,
                        snapshot.checkpoint_dirty_bytes,
                        snapshot.checkpoint_batches_completed,
                    );
                }
            }
            let _ = self.views.record_disk_runtime(&self.torrent_id, snapshot);
            let _ = self
                .views
                .record_piece_runtime(&self.torrent_id, &snapshot.pieces);
            return;
        }
        if let DownloadActivityEvent::CheckerProgress(progress) = &event {
            let _ = self
                .views
                .record_checker_progress(&self.torrent_id, progress);
            return;
        }
        if let DownloadActivityEvent::CheckerFinished { generation } = &event {
            let _ = self.views.finish_checker(&self.torrent_id, *generation);
            return;
        }
        let piece_activity = match &event {
            DownloadActivityEvent::MetadataVerified { .. } => {
                return self.record_discovery_event(event);
            }
            DownloadActivityEvent::PieceStarted {
                piece_index,
                piece_length,
                attempt,
            } => TorrentActivity::PieceStarted {
                piece_index: *piece_index,
                piece_length: *piece_length,
                attempt: *attempt,
            },
            DownloadActivityEvent::BlockRequested {
                piece_index,
                begin,
                length,
            } => TorrentActivity::BlockRequested {
                piece_index: *piece_index,
                begin: *begin,
                length: *length,
            },
            DownloadActivityEvent::BlockReceived {
                piece_index,
                begin,
                length,
            } => TorrentActivity::BlockReceived {
                piece_index: *piece_index,
                begin: *begin,
                length: *length,
            },
            DownloadActivityEvent::BlockStored {
                piece_index,
                begin,
                length,
            } => TorrentActivity::BlockStored {
                piece_index: *piece_index,
                begin: *begin,
                length: *length,
            },
            DownloadActivityEvent::PieceVerified { piece_index } => {
                TorrentActivity::PieceVerified {
                    piece_index: *piece_index,
                }
            }
            DownloadActivityEvent::PieceHashFailed {
                piece_index,
                failed_bytes,
                ..
            } => TorrentActivity::PieceHashFailed {
                piece_index: *piece_index,
                failed_bytes: *failed_bytes,
            },
            DownloadActivityEvent::PieceHashing { piece_index } => TorrentActivity::PieceHashing {
                piece_index: *piece_index,
            },
            _ => return self.record_discovery_event(event),
        };
        let _ = self.views.record_generation_activity(
            &self.torrent_id,
            self.eta_generation,
            Instant::now(),
            piece_activity,
        );
        if matches!(event, DownloadActivityEvent::PieceHashFailed { .. }) {
            return self.record_discovery_event(event);
        }
        let (severity, category, code, summary) = match event {
            DownloadActivityEvent::PieceStarted { .. } => (
                DiagnosticSeverity::Debug,
                category::SCHEDULER_REQUEST,
                "piece_started",
                "Piece transfer started",
            ),
            DownloadActivityEvent::BlockRequested { .. } => (
                DiagnosticSeverity::Trace,
                category::PEER_PROTOCOL,
                "block_requested",
                "Piece block requested",
            ),
            DownloadActivityEvent::BlockReceived { .. } => (
                DiagnosticSeverity::Trace,
                category::PEER_PROTOCOL,
                "block_received",
                "Piece block received",
            ),
            DownloadActivityEvent::BlockStored { .. } => (
                DiagnosticSeverity::Trace,
                category::STORAGE_IO,
                "block_stored",
                "Piece block stored",
            ),
            DownloadActivityEvent::PieceHashing { .. } => (
                DiagnosticSeverity::Debug,
                category::INTEGRITY_HASH,
                "piece_hashing",
                "Piece hash verification started",
            ),
            DownloadActivityEvent::PieceVerified { .. } => (
                DiagnosticSeverity::Info,
                category::INTEGRITY_HASH,
                "piece_verified",
                "Piece hash verified",
            ),
            _ => unreachable!("discovery events returned before piece diagnostics"),
        };
        let diagnostic_torrent_id = self.torrent_id.clone();
        let _ =
            self.views
                .record_diagnostic_lazy(severity, category, Some(&self.torrent_id), || {
                    let (subjects, fields) = piece_diagnostic_context(&event);
                    DiagnosticDraft {
                        severity,
                        category: DiagnosticCategory::from_static(category),
                        code: code.to_owned(),
                        torrent_id: Some(diagnostic_torrent_id),
                        message: summary.to_owned(),
                        subjects,
                        fields,
                    }
                });
    }
}

impl ViewActivitySink {
    pub(super) fn new(
        torrent_id: String,
        durable_torrent_id: TorrentId,
        torrent_generation: u64,
        accounting: TorrentAccountingOwner,
        eta_generation: Option<u64>,
        views: ViewHub,
        trace_checkpoint_stages: bool,
    ) -> Self {
        Self {
            torrent_id,
            durable_torrent_id,
            torrent_generation,
            accounting,
            eta_generation,
            views,
            trace_checkpoint_stages,
            last_checkpoint_stage: Mutex::new(None),
        }
    }

    fn record_structured(
        &self,
        severity: DiagnosticSeverity,
        category: &'static str,
        code: &'static str,
        message: &'static str,
        subjects: Vec<DiagnosticSubject>,
        fields: Vec<DiagnosticField>,
    ) {
        let _ = self.views.record_structured_diagnostic(DiagnosticDraft {
            severity,
            category: DiagnosticCategory::from_static(category),
            code: code.to_owned(),
            torrent_id: Some(self.torrent_id.clone()),
            message: message.to_owned(),
            subjects,
            fields,
        });
    }

    fn record_discovery_event(&self, event: DownloadActivityEvent) {
        match event {
            DownloadActivityEvent::MetadataAcquisitionProgress(_)
            | DownloadActivityEvent::MetadataAcquisitionFinished
            | DownloadActivityEvent::IntegrityPreparation(_) => {
                unreachable!("preparation projections are handled before diagnostics")
            }
            DownloadActivityEvent::MetadataVerified {
                total_length,
                piece_length,
                piece_count,
                file_count,
            } => {
                self.record_structured(
                    DiagnosticSeverity::Info,
                    category::METADATA_EXCHANGE,
                    "metadata_verified",
                    "Torrent metadata verified",
                    Vec::new(),
                    vec![
                        DiagnosticField::bytes("total_length", total_length),
                        DiagnosticField::bytes("piece_length", u64::from(piece_length)),
                        DiagnosticField::count(
                            "piece_count",
                            u64::try_from(piece_count).unwrap_or(u64::MAX),
                        ),
                        DiagnosticField::count(
                            "file_count",
                            u64::try_from(file_count).unwrap_or(u64::MAX),
                        ),
                    ],
                );
            }
            DownloadActivityEvent::FastResumeAccepted {
                committed_pieces,
                relevant_files,
                artifact_observations,
                part_header_bytes,
                elapsed_millis,
                payload_bytes_read,
                hash_jobs,
            } => {
                self.record_structured(
                    DiagnosticSeverity::Info,
                    category::INTEGRITY_HASH,
                    "fast_resume_accepted",
                    "Committed resume state accepted after structural validation",
                    Vec::new(),
                    vec![
                        DiagnosticField::count(
                            "committed_pieces",
                            u64::try_from(committed_pieces).unwrap_or(u64::MAX),
                        ),
                        DiagnosticField::count(
                            "relevant_files",
                            u64::try_from(relevant_files).unwrap_or(u64::MAX),
                        ),
                        DiagnosticField::count(
                            "artifact_observations",
                            u64::try_from(artifact_observations).unwrap_or(u64::MAX),
                        ),
                        DiagnosticField::bytes("part_header_bytes", part_header_bytes),
                        DiagnosticField::duration_millis("validation_elapsed", elapsed_millis),
                        DiagnosticField::bytes("payload_bytes_read", payload_bytes_read),
                        DiagnosticField::count(
                            "hash_jobs",
                            u64::try_from(hash_jobs).unwrap_or(u64::MAX),
                        ),
                    ],
                );
            }
            DownloadActivityEvent::FastResumeRejected {
                generation,
                reason,
                committed_pieces,
                relevant_files,
                artifact_observations,
                part_header_bytes,
                elapsed_millis,
            } => {
                self.record_structured(
                    DiagnosticSeverity::Info,
                    category::INTEGRITY_HASH,
                    "fast_resume_rejected",
                    "Resume validation selected a complete torrent-local check",
                    Vec::new(),
                    vec![
                        DiagnosticField::count("generation", generation),
                        DiagnosticField::text("reason", format!("{reason:?}")),
                        DiagnosticField::count(
                            "committed_pieces",
                            u64::try_from(committed_pieces).unwrap_or(u64::MAX),
                        ),
                        DiagnosticField::count(
                            "relevant_files",
                            u64::try_from(relevant_files).unwrap_or(u64::MAX),
                        ),
                        DiagnosticField::count(
                            "artifact_observations",
                            u64::try_from(artifact_observations).unwrap_or(u64::MAX),
                        ),
                        DiagnosticField::bytes("part_header_bytes", part_header_bytes),
                        DiagnosticField::duration_millis("validation_elapsed", elapsed_millis),
                    ],
                );
            }
            DownloadActivityEvent::DiscoveryLane {
                protocol,
                operation,
                phase,
            } => {
                self.record_structured(
                    DiagnosticSeverity::Debug,
                    category::DISCOVERY_DHT,
                    "discovery_lane_operation",
                    "Versioned torrent discovery lane changed state",
                    Vec::new(),
                    vec![
                        DiagnosticField::text("protocol", protocol.as_str()),
                        DiagnosticField::text(
                            "operation",
                            format!("{operation:?}").to_ascii_lowercase(),
                        ),
                        DiagnosticField::text("phase", format!("{phase:?}").to_ascii_lowercase()),
                    ],
                );
            }
            DownloadActivityEvent::TrackerAnnounceStarted {
                tracker,
                tier,
                attempt,
                event,
            } => {
                let _ = self
                    .views
                    .set_discovery_activity(&self.torrent_id, true, false);
                let announce_event = format!("{event:?}").to_ascii_lowercase();
                self.record_structured(
                    DiagnosticSeverity::Info,
                    category::TRACKER_ANNOUNCE,
                    "tracker_announce_started",
                    "Contacting tracker",
                    vec![DiagnosticSubject::Tracker {
                        tracker_id: tracker,
                    }],
                    vec![
                        DiagnosticField::count("tier", u64::from(tier)),
                        DiagnosticField::count("attempt", u64::from(attempt)),
                        DiagnosticField::text("event", announce_event),
                    ],
                );
            }
            DownloadActivityEvent::TrackerUdpRetransmitted { tracker, operation } => {
                let _ = self.views.record_diagnostic(
                    DiagnosticSeverity::Debug,
                    category::TRACKER_ANNOUNCE,
                    "tracker_udp_retransmitted",
                    Some(&self.torrent_id),
                    "UDP tracker request retransmitted after silence",
                    &[("tracker", &tracker), ("operation", operation)],
                );
            }
            DownloadActivityEvent::TrackerAnnounceFailed {
                tracker,
                failures,
                retry_in_seconds,
                detail,
            } => {
                self.record_structured(
                    DiagnosticSeverity::Warning,
                    category::TRACKER_ANNOUNCE,
                    "tracker_announce_failed",
                    "Tracker announce failed temporarily",
                    vec![DiagnosticSubject::Tracker {
                        tracker_id: tracker,
                    }],
                    vec![
                        DiagnosticField::count("failures", u64::from(failures)),
                        DiagnosticField::duration_millis(
                            "retry_in",
                            retry_in_seconds.saturating_mul(1_000),
                        ),
                        DiagnosticField::text("detail", detail),
                    ],
                );
            }
            DownloadActivityEvent::TrackerFallbackSelected { tracker, tier } => {
                let tier = tier.to_string();
                let _ = self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::TRACKER_ANNOUNCE,
                    "tracker_fallback_selected",
                    Some(&self.torrent_id),
                    "Trying another tracker in the tier",
                    &[("tracker", &tracker), ("tier", &tier)],
                );
            }
            DownloadActivityEvent::TrackerRetryScheduled {
                tracker,
                retry_in_seconds,
            } => {
                let _ = self
                    .views
                    .set_discovery_activity(&self.torrent_id, false, true);
                let retry = retry_in_seconds.to_string();
                let _ = self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::TRACKER_ANNOUNCE,
                    "tracker_retry_scheduled",
                    Some(&self.torrent_id),
                    "Tracker discovery will retry automatically",
                    &[("tracker", &tracker), ("retry_seconds", &retry)],
                );
            }
            DownloadActivityEvent::TrackerReannounceScheduled {
                tracker,
                announce_in_seconds,
            } => {
                let announce = announce_in_seconds.to_string();
                let _ = self.views.record_diagnostic(
                    DiagnosticSeverity::Debug,
                    category::TRACKER_ANNOUNCE,
                    "tracker_reannounce_scheduled",
                    Some(&self.torrent_id),
                    "Tracker accepted the announce interval",
                    &[("tracker", &tracker), ("announce_seconds", &announce)],
                );
            }
            DownloadActivityEvent::TrackerAnnounceSucceeded {
                tracker,
                peer_count,
                interval_seconds,
            } => {
                self.record_structured(
                    DiagnosticSeverity::Info,
                    category::TRACKER_ANNOUNCE,
                    "tracker_announce_succeeded",
                    "Tracker announce succeeded",
                    vec![DiagnosticSubject::Tracker {
                        tracker_id: tracker,
                    }],
                    vec![
                        DiagnosticField::count("peers", u64::from(peer_count)),
                        DiagnosticField::duration_millis(
                            "announce_interval",
                            interval_seconds.saturating_mul(1_000),
                        ),
                    ],
                );
            }
            DownloadActivityEvent::TrackerWarning { tracker, detail } => {
                let _ = self.views.record_diagnostic(
                    DiagnosticSeverity::Warning,
                    category::TRACKER_ANNOUNCE,
                    "tracker_warning",
                    Some(&self.torrent_id),
                    "Tracker announce succeeded with a warning",
                    &[("tracker", &tracker), ("detail", &detail)],
                );
            }
            DownloadActivityEvent::TrackerPeersUnavailable {
                tracker,
                peer_count,
            } => {
                let _ = self
                    .views
                    .set_discovery_activity(&self.torrent_id, false, true);
                let peers = peer_count.to_string();
                let _ = self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::PEER_CONNECTION,
                    "tracker_peers_unavailable",
                    Some(&self.torrent_id),
                    "Tracker response has no currently eligible peer",
                    &[("tracker", &tracker), ("peers", &peers)],
                );
            }
            DownloadActivityEvent::DhtLookupStarted => {
                let _ = self
                    .views
                    .set_discovery_activity(&self.torrent_id, true, false);
                let _ = self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::DISCOVERY_DHT,
                    "dht_lookup_started",
                    Some(&self.torrent_id),
                    "Searching the distributed hash table for peers",
                    &[],
                );
            }
            DownloadActivityEvent::DhtLookupSucceeded { peer_count } => {
                let peers = peer_count.to_string();
                let _ = self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::DISCOVERY_DHT,
                    "dht_lookup_succeeded",
                    Some(&self.torrent_id),
                    "DHT lookup returned peers",
                    &[("peers", &peers)],
                );
            }
            DownloadActivityEvent::DhtAnnounceCompleted {
                port,
                token_nodes,
                announces_sent,
                announces_succeeded,
                announces_failed,
            } => {
                self.record_structured(
                    if announces_failed == 0 {
                        DiagnosticSeverity::Info
                    } else {
                        DiagnosticSeverity::Warning
                    },
                    category::DISCOVERY_DHT,
                    "dht_announce_completed",
                    "DHT peer announcement traversal completed",
                    Vec::new(),
                    vec![
                        DiagnosticField::count("port", u64::from(port)),
                        DiagnosticField::count("token_nodes", u64::from(token_nodes)),
                        DiagnosticField::count("announces_sent", u64::from(announces_sent)),
                        DiagnosticField::count(
                            "announces_succeeded",
                            u64::from(announces_succeeded),
                        ),
                        DiagnosticField::count("announces_failed", u64::from(announces_failed)),
                    ],
                );
            }
            DownloadActivityEvent::DhtLookupFailed { detail } => {
                let _ = self
                    .views
                    .set_discovery_activity(&self.torrent_id, false, true);
                let _ = self.views.record_diagnostic(
                    DiagnosticSeverity::Warning,
                    category::DISCOVERY_DHT,
                    "dht_lookup_failed",
                    Some(&self.torrent_id),
                    "DHT lookup ended without a peer and may be retried",
                    &[("detail", &detail)],
                );
            }
            DownloadActivityEvent::DhtRetryScheduled { retry_in_seconds } => {
                let retry = retry_in_seconds.to_string();
                let _ = self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::DISCOVERY_DHT,
                    "dht_retry_scheduled",
                    Some(&self.torrent_id),
                    "DHT lookup will retry after bounded backoff",
                    &[("retry_in_seconds", &retry)],
                );
            }
            DownloadActivityEvent::DhtDisabledForPrivateTorrent => {
                let _ = self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::DISCOVERY_DHT,
                    "dht_disabled_private_torrent",
                    Some(&self.torrent_id),
                    "Verified private metadata disabled decentralized discovery",
                    &[],
                );
            }
            DownloadActivityEvent::PeerDialStarted { peer: _ } => {
                let _ = self
                    .views
                    .set_discovery_activity(&self.torrent_id, true, false);
                let _ = self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::PEER_CONNECTION,
                    "peer_dial_started",
                    Some(&self.torrent_id),
                    "Connecting to discovered peer",
                    &[],
                );
            }
            DownloadActivityEvent::DrySwarmProbeStarted {
                record_id,
                failures,
                ordinal,
                next_delay_seconds,
            } => {
                let record = record_id.to_string();
                let failures = failures.to_string();
                let ordinal = ordinal.to_string();
                let next_delay = next_delay_seconds.to_string();
                let _ = self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::PEER_CONNECTION,
                    "dry_swarm_probe_started",
                    Some(&self.torrent_id),
                    "Trying one previously failed peer because no ordinary connection action remains",
                    &[
                        ("record_id", &record),
                        ("failures", &failures),
                        ("probe_ordinal", &ordinal),
                        ("next_delay_seconds", &next_delay),
                    ],
                );
            }
            DownloadActivityEvent::SwarmState(snapshot) => {
                let connected = snapshot.connected_peers.to_string();
                let pending = snapshot.pending_dials.to_string();
                let unchoked = snapshot.unchoked_peers.to_string();
                let missing = snapshot.missing_blocks.to_string();
                let requested = snapshot.requested_blocks.to_string();
                let writing = snapshot.writing_blocks.to_string();
                let reserved = snapshot.outstanding_request_bytes.to_string();
                let oldest = snapshot
                    .oldest_request_age_seconds
                    .map_or_else(|| "none".to_owned(), |value| value.to_string());
                let next_expiry = snapshot
                    .next_request_expiry_seconds
                    .map_or_else(|| "none".to_owned(), |value| value.to_string());
                let next_replacement = snapshot
                    .next_replacement_seconds
                    .map_or_else(|| "none".to_owned(), |value| value.to_string());
                let reason = snapshot
                    .no_request_reason
                    .map_or_else(|| "requestable".to_owned(), |reason| format!("{reason:?}"));
                let _ = self.views.record_diagnostic(
                    DiagnosticSeverity::Debug,
                    category::PERFORMANCE_BACKPRESSURE,
                    "swarm_state_changed",
                    Some(&self.torrent_id),
                    "Torrent request state changed",
                    &[
                        ("connected_peers", &connected),
                        ("pending_dials", &pending),
                        ("unchoked_peers", &unchoked),
                        ("missing_blocks", &missing),
                        ("requested_blocks", &requested),
                        ("writing_blocks", &writing),
                        ("outstanding_request_bytes", &reserved),
                        ("oldest_request_seconds", &oldest),
                        ("next_expiry_seconds", &next_expiry),
                        ("next_replacement_seconds", &next_replacement),
                        ("no_request_reason", &reason),
                    ],
                );
            }
            DownloadActivityEvent::PieceHashFailed {
                piece_index,
                contributor_count,
                failed_bytes,
            } => {
                let piece_index = piece_index.to_string();
                let contributors = contributor_count.to_string();
                let failed_bytes = failed_bytes.to_string();
                let _ = self.views.record_diagnostic(
                    DiagnosticSeverity::Warning,
                    category::INTEGRITY_HASH,
                    "piece_hash_failed",
                    Some(&self.torrent_id),
                    "Piece hash failed; retrying the entire piece",
                    &[
                        ("piece_index", &piece_index),
                        ("contributors", &contributors),
                        ("failed_bytes", &failed_bytes),
                    ],
                );
            }
            DownloadActivityEvent::PieceStarted { .. }
            | DownloadActivityEvent::BlockRequested { .. }
            | DownloadActivityEvent::BlockReceived { .. }
            | DownloadActivityEvent::BlockStored { .. }
            | DownloadActivityEvent::PieceHashing { .. }
            | DownloadActivityEvent::PieceVerified { .. } => {
                unreachable!("piece events are handled before discovery events")
            }
            DownloadActivityEvent::PeerConnections { .. } => {
                unreachable!("peer projections are handled before diagnostic events")
            }
            DownloadActivityEvent::PeerRegistryState { .. } => {
                unreachable!("swarm projections are handled before diagnostic events")
            }
            DownloadActivityEvent::TrackerState(_) => {
                unreachable!("tracker projections are handled before diagnostic events")
            }
            DownloadActivityEvent::StorageState(_) => {
                unreachable!("disk projections are handled before diagnostic events")
            }
            DownloadActivityEvent::CheckerProgress(_)
            | DownloadActivityEvent::CheckerFinished { .. } => {
                unreachable!("checker projections are handled before diagnostic events")
            }
        }
    }
}

impl MseHandshakeSink for ViewActivitySink {
    fn record(&self, observation: MseHandshakeObservation) {
        let role = match observation.role {
            rstorrent_protocol::mse::MseRole::Initiator => "initiator",
            rstorrent_protocol::mse::MseRole::Responder => "responder",
        };
        let policy = match observation.policy {
            PeerEncryptionPolicy::Disabled => "disabled",
            PeerEncryptionPolicy::Allow => "allow",
            PeerEncryptionPolicy::Prefer => "prefer",
            PeerEncryptionPolicy::Required => "required",
        };
        let (severity, code, message, outcome, detail) = match observation.outcome {
            MseHandshakeOutcome::Negotiated(method) => {
                let method = match method {
                    rstorrent_protocol::mse::MseMethod::PlaintextPayload => "plaintext_payload",
                    rstorrent_protocol::mse::MseMethod::Rc4 => "rc4",
                };
                (
                    DiagnosticSeverity::Info,
                    "mse_handshake_negotiated",
                    "Peer stream obfuscation negotiated",
                    "negotiated",
                    method,
                )
            }
            MseHandshakeOutcome::Failed(failure) => (
                if observation.fallback_socket_used {
                    DiagnosticSeverity::Info
                } else {
                    DiagnosticSeverity::Warning
                },
                "mse_handshake_failed",
                "Peer stream obfuscation handshake ended",
                "failed",
                failure.code(),
            ),
        };
        let total_wire = observation
            .wire_bytes_sent
            .saturating_add(observation.wire_bytes_received);
        let classified = observation
            .protocol_bytes_sent
            .saturating_add(observation.protocol_bytes_received)
            .saturating_add(observation.carried_wire_bytes);
        self.record_structured(
            severity,
            category::PEER_PROTOCOL,
            code,
            message,
            Vec::new(),
            vec![
                DiagnosticField::text("role", role),
                DiagnosticField::text("policy", policy),
                DiagnosticField::text("outcome", outcome),
                DiagnosticField::text("detail", detail),
                DiagnosticField::text(
                    "fallback_socket_used",
                    observation.fallback_socket_used.to_string(),
                ),
                DiagnosticField::bytes("wire_bytes_sent", observation.wire_bytes_sent),
                DiagnosticField::bytes("wire_bytes_received", observation.wire_bytes_received),
                DiagnosticField::bytes("protocol_bytes_sent", observation.protocol_bytes_sent),
                DiagnosticField::bytes(
                    "protocol_bytes_received",
                    observation.protocol_bytes_received,
                ),
                DiagnosticField::bytes("carried_wire_bytes", observation.carried_wire_bytes),
                DiagnosticField::bytes("mse_overhead_bytes", total_wire.saturating_sub(classified)),
                DiagnosticField::count("exponentiations", u64::from(observation.exponentiations)),
            ],
        );
    }
}

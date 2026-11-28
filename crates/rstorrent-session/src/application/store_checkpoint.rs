use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use rstorrent_engine::{DownloadCheckpointSink, FileSelectionUpdate, ResumedStorage};
use tokio::sync::Notify;

use super::durable_view_state;
use crate::control::TorrentState;
use crate::diagnostics::{DiagnosticSeverity, category};
use crate::download_manifest::DownloadManifestQueue;
use crate::have::HaveState;
use crate::store::{SessionStore, StorageRootLocation};
use crate::views::ViewHub;

#[derive(Debug)]
pub(super) struct StoreCheckpointSink {
    store: Arc<Mutex<SessionStore>>,
    storage_roots: Arc<BTreeMap<String, StorageRootLocation>>,
    torrent_id: String,
    views: ViewHub,
    recheck_generation: Mutex<Option<u64>>,
    download_manifests: Option<DownloadManifestQueue>,
    product_milestone_wake: Option<Arc<Notify>>,
}

impl StoreCheckpointSink {
    pub(super) fn new(
        store: Arc<Mutex<SessionStore>>,
        storage_roots: Arc<BTreeMap<String, StorageRootLocation>>,
        torrent_id: String,
        views: ViewHub,
        download_manifests: Option<DownloadManifestQueue>,
        product_milestone_wake: Option<Arc<Notify>>,
    ) -> Self {
        Self {
            store,
            storage_roots,
            torrent_id,
            views,
            recheck_generation: Mutex::new(None),
            download_manifests,
            product_milestone_wake,
        }
    }

    pub(super) fn store(&self) -> Result<MutexGuard<'_, SessionStore>, String> {
        self.store
            .lock()
            .map_err(|_| "session store lock is poisoned".to_owned())
    }

    fn mark_manifest(&self) {
        if let Some(manifests) = &self.download_manifests {
            manifests.mark(&self.torrent_id);
        }
    }

    fn refresh(&self) -> Result<(), String> {
        let (snapshot, durable) = {
            let store = self.store()?;
            durable_view_state(&store, &self.storage_roots).map_err(|error| error.to_string())?
        };
        self.views
            .replace_durable(&snapshot, &durable)
            .map_err(|error| error.to_string())
    }
}

impl DownloadCheckpointSink for StoreCheckpointSink {
    fn metadata_verified(&self, raw_info: &[u8]) -> Result<(), String> {
        self.store().and_then(|mut store| {
            store
                .record_metadata(&self.torrent_id, raw_info)
                .map(|_| ())
                .map_err(|error| error.to_string())
        })?;
        self.refresh()?;
        self.views
            .record_diagnostic(
                DiagnosticSeverity::Info,
                category::METADATA_EXCHANGE,
                "metadata_verified",
                Some(&self.torrent_id),
                "Torrent metadata verified",
                &[],
            )
            .map_err(|error| error.to_string())
    }

    fn metadata_file_selection(&self) -> Result<Option<FileSelectionUpdate>, String> {
        let store = self.store()?;
        let resume = store
            .load_resume(&self.torrent_id)
            .map_err(|error| error.to_string())?;
        Ok(Some(FileSelectionUpdate {
            revision: store.revision().map_err(|error| error.to_string())?,
            skip_files: resume
                .skip_files
                .into_iter()
                .map(|index| index as usize)
                .collect(),
            high_priority_files: resume
                .high_priority_files
                .into_iter()
                .map(|index| index as usize)
                .collect(),
        }))
    }

    fn storage_prepared(&self, storage: ResumedStorage) -> Result<(), String> {
        let storage_kind = match storage {
            ResumedStorage::Created => "created",
            ResumedStorage::Existing => "existing",
        };
        if let Some(manifests) = &self.download_manifests {
            manifests.storage_prepared(&self.torrent_id);
        }
        self.views
            .record_diagnostic(
                DiagnosticSeverity::Info,
                category::STORAGE_IO,
                "storage_prepared",
                Some(&self.torrent_id),
                "Torrent storage prepared",
                &[("storage_kind", storage_kind)],
            )
            .map_err(|error| error.to_string())
    }

    fn storage_discovered(
        &self,
        storage: ResumedStorage,
        expected_files: usize,
        present_files: usize,
        oversized_files: usize,
    ) -> Result<u64, String> {
        match storage {
            ResumedStorage::Created => {
                return Err("new storage cannot be committed as discovered".to_owned());
            }
            ResumedStorage::Existing => {}
        }
        let generation = self.store().and_then(|mut store| {
            store
                .begin_recheck_with_generation(&self.torrent_id)
                .map(|(_, generation)| generation)
                .map_err(|error| error.to_string())
        })?;
        // After the pending verification is durable, so a plan in between
        // cannot present soon-to-be-rechecked content as complete.
        if let Some(manifests) = &self.download_manifests {
            manifests.storage_prepared(&self.torrent_id);
        }
        *self
            .recheck_generation
            .lock()
            .map_err(|_| "recheck generation lock is poisoned".to_owned())? = Some(generation);
        self.refresh()?;
        let expected_files = expected_files.to_string();
        let present_files = present_files.to_string();
        let oversized_files = oversized_files.to_string();
        self.views
            .record_diagnostic(
                DiagnosticSeverity::Info,
                category::INTEGRITY_HASH,
                "storage_discovered",
                Some(&self.torrent_id),
                "Existing torrent storage discovered; content recheck started",
                &[
                    ("expected_files", expected_files.as_str()),
                    ("present_files", present_files.as_str()),
                    ("oversized_files", oversized_files.as_str()),
                ],
            )
            .map_err(|error| error.to_string())?;
        Ok(generation)
    }

    fn recheck_started(&self) -> Result<u64, String> {
        let generation = self.store().and_then(|mut store| {
            store
                .begin_recheck_with_generation(&self.torrent_id)
                .map(|(_, generation)| generation)
                .map_err(|error| error.to_string())
        })?;
        *self
            .recheck_generation
            .lock()
            .map_err(|_| "recheck generation lock is poisoned".to_owned())? = Some(generation);
        self.refresh()?;
        self.views
            .record_diagnostic(
                DiagnosticSeverity::Info,
                category::INTEGRITY_HASH,
                "recheck_started",
                Some(&self.torrent_id),
                "Content recheck started",
                &[],
            )
            .map_err(|error| error.to_string())?;
        Ok(generation)
    }

    fn have_rechecked(&self, verified_pieces: &[bool]) -> Result<(), String> {
        let generation = self
            .recheck_generation
            .lock()
            .map_err(|_| "recheck generation lock is poisoned".to_owned())?
            .ok_or_else(|| "recheck completion has no admitted generation".to_owned())?;
        let resume = self.store().and_then(|store| {
            store
                .load_resume(&self.torrent_id)
                .map_err(|error| error.to_string())
        })?;
        let have = resume
            .have
            .ok_or_else(|| "metadata checkpoint did not create have state".to_owned())?;
        let replacement = HaveState::from_pieces(
            have.torrent_id(),
            have.content_fingerprint(),
            verified_pieces.to_vec(),
        )
        .map_err(|error| error.to_string())?;
        self.store().and_then(|mut store| {
            store
                .complete_recheck_generation(&self.torrent_id, generation, &replacement)
                .map_err(|error| error.to_string())?;
            if store
                .load_resume(&self.torrent_id)
                .map_err(|error| error.to_string())?
                .state
                == TorrentState::Complete
            {
                store
                    .mark_complete(&self.torrent_id)
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        })?;
        *self
            .recheck_generation
            .lock()
            .map_err(|_| "recheck generation lock is poisoned".to_owned())? = None;
        self.mark_manifest();
        self.refresh()?;
        self.views
            .record_diagnostic(
                DiagnosticSeverity::Info,
                category::INTEGRITY_HASH,
                "have_rechecked",
                Some(&self.torrent_id),
                "Existing piece state rechecked",
                &[],
            )
            .map_err(|error| error.to_string())
    }

    fn pieces_durable(&self, piece_indices: &[usize]) -> Result<(), String> {
        if piece_indices.is_empty() {
            return Err("durable piece batch must be nonempty".to_owned());
        }
        let mut durable_indices = piece_indices.to_vec();
        durable_indices.sort_unstable();
        durable_indices.dedup();
        let view_indices = durable_indices
            .iter()
            .copied()
            .map(|piece_index| {
                u32::try_from(piece_index)
                    .map_err(|_| "durable piece index overflows u32".to_owned())
            })
            .collect::<Result<Vec<_>, _>>()?;
        let revision = self.store().and_then(|mut store| {
            let revision = store
                .record_pieces(&self.torrent_id, &durable_indices)
                .map_err(|error| error.to_string())?;
            if store
                .load_resume(&self.torrent_id)
                .map_err(|error| error.to_string())?
                .state
                == TorrentState::Complete
            {
                store
                    .mark_complete(&self.torrent_id)
                    .map_err(|error| error.to_string())
            } else {
                Ok(revision)
            }
        })?;
        if let Some(wake) = &self.product_milestone_wake {
            wake.notify_one();
        }
        // The writer's per-torrent interval and body fingerprint keep this
        // change-driven: a sidecar is rewritten only when a file's
        // completion flips.
        self.mark_manifest();
        self.views
            .record_pieces_durable(&self.torrent_id, &view_indices, revision)
            .map_err(|error| error.to_string())?;
        let piece_count = durable_indices.len().to_string();
        self.views
            .record_diagnostic(
                DiagnosticSeverity::Debug,
                category::PIECE_BLOCK,
                "pieces_durable",
                Some(&self.torrent_id),
                "Verified pieces became durable",
                &[("piece_count", &piece_count)],
            )
            .map_err(|error| error.to_string())
    }

    fn pieces_invalidated(&self, piece_indices: &[usize]) -> Result<(), String> {
        if piece_indices.is_empty() {
            return Err("invalidated piece batch must be nonempty".to_owned());
        }
        let mut invalidated = piece_indices.to_vec();
        invalidated.sort_unstable();
        invalidated.dedup();
        self.store().and_then(|mut store| {
            store
                .invalidate_pieces(&self.torrent_id, &invalidated)
                .map(|_| ())
                .map_err(|error| error.to_string())
        })?;
        self.mark_manifest();
        self.refresh()?;
        let piece_count = invalidated.len().to_string();
        self.views
            .record_diagnostic(
                DiagnosticSeverity::Info,
                category::INTEGRITY_HASH,
                "pieces_invalidated_by_selection_route",
                Some(&self.torrent_id),
                "File selection route invalidated uncertain piece evidence",
                &[("piece_count", &piece_count)],
            )
            .map_err(|error| error.to_string())
    }
}

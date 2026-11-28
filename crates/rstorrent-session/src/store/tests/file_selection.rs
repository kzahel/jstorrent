use std::fs;

use rstorrent_protocol::metainfo::{EXPLICIT_IMPORT_METAINFO_LIMITS, Metainfo, MetainfoFile};
use sha1::{Digest, Sha1};

use super::super::{ConfiguredStorageRoot, SessionStore};
use super::support::{
    add_request, added_torrent_id, configured_root, multi_file_info, only_torrent_id,
    safety_command, test_root, torrent_bytes_request,
};
use crate::{
    CONTROL_VERSION, Command, ErrorCode, FileIndexRange, FilePriority, FileSelectionIntent,
    RequestEnvelope, ResponseOutcome, StorageState, TorrentState,
};

#[test]
fn compact_torrent_selection_projects_nonpadding_files() {
    let files = (0..4)
        .map(|index| MetainfoFile {
            path: vec![index.to_string()],
            length: 1,
            offset: index,
            padding: index == 1,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        super::super::project_file_selection(&FileSelectionIntent::None, &files)
            .expect("select no payload files"),
        (FilePriority::Skip, Vec::new())
    );
    assert_eq!(
        super::super::project_file_selection(
            &FileSelectionIntent::WantedRanges {
                ranges: vec![FileIndexRange {
                    start: 2,
                    end_exclusive: 4,
                }],
            },
            &files,
        )
        .expect("select a compact wanted range"),
        (FilePriority::Skip, vec![2, 3])
    );
    assert!(
        super::super::project_file_selection(
            &FileSelectionIntent::WantedRanges {
                ranges: vec![FileIndexRange {
                    start: 2,
                    end_exclusive: 5,
                }],
            },
            &files,
        )
        .is_err()
    );
}

fn multi_file_torrent_source(file_count: u32) -> Vec<u8> {
    let mut info = b"d5:filesl".to_vec();
    for index in 0..file_count {
        let path = format!("f{index}");
        info.extend_from_slice(format!("d6:lengthi1e4:pathl{}:{path}ee", path.len()).as_bytes());
    }
    info.extend_from_slice(
        format!("e4:name4:root12:piece lengthi{file_count}e6:pieces20:aaaaaaaaaaaaaaaaaaaae")
            .as_bytes(),
    );
    let mut source = b"d4:info".to_vec();
    source.extend_from_slice(&info);
    source.push(b'e');
    source
}

#[test]
fn ranged_file_priority_mutates_without_an_enumerated_request() {
    let root = test_root("ranged-file-priority");
    let mut store = SessionStore::open(
        &root,
        "profile",
        &[ConfiguredStorageRoot::path(
            "downloads",
            root.join("payload"),
        )],
    )
    .expect("open store");
    let source = multi_file_torrent_source(8);
    store
        .handle_torrent_bytes(&torrent_bytes_request("add-ranges", &source), source)
        .expect("add multi-file torrent");
    let torrent_id = store.snapshot().expect("snapshot").torrents[0]
        .torrent_id
        .clone();
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "set-ranges".to_owned(),
            expected_revision: None,
            command: Command::SetFilePriorityRanges {
                torrent_id: torrent_id.clone(),
                ranges: vec![
                    FileIndexRange {
                        start: 1,
                        end_exclusive: 3,
                    },
                    FileIndexRange {
                        start: 5,
                        end_exclusive: 8,
                    },
                ],
                priority: FilePriority::Skip,
            },
        })
        .expect("apply range mutation");
    assert_eq!(
        store.load_resume(&torrent_id).expect("resume").skip_files,
        [1, 2, 5, 6, 7]
    );
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn metadata_only_add_and_three_value_file_priority_are_durable() {
    let root = test_root("file-priority");
    let configured = configured_root(&root);
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open store");
    let raw_info = multi_file_info();
    let torrent_id = crate::control::encode_info_hash(Sha1::digest(&raw_info).into());
    let added = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "metadata-only-add".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{torrent_id}"),
                storage_root: "downloads".to_owned(),
                start_content: false,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add metadata-only torrent");
    let torrent_id = added_torrent_id(&added);
    let pending = store.load_resume(&torrent_id).expect("load pending add");
    assert!(!pending.desired_running);
    assert_eq!(pending.state, TorrentState::Paused);
    assert_eq!(pending.storage_state, StorageState::Available);

    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record metadata");
    let ready = store
        .load_resume(&torrent_id)
        .expect("load metadata-only add");
    assert_eq!(ready.state, TorrentState::Paused);
    assert_eq!(ready.storage_state, StorageState::Available);

    let high = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "high-file".to_owned(),
        expected_revision: None,
        command: Command::SetFilePriority {
            torrent_id: torrent_id.clone(),
            file_indices: vec![0],
            priority: FilePriority::High,
        },
    };
    store.handle_durable(&high).expect("raise file priority");
    let raised_revision = store.revision().expect("raised revision");
    assert_eq!(
        store
            .load_resume(&torrent_id)
            .expect("load raised priority")
            .high_priority_files,
        [0]
    );
    let mut repeated_high = high.clone();
    repeated_high.request_id = "high-file-again".to_owned();
    store
        .handle_durable(&repeated_high)
        .expect("repeat high priority");
    assert_eq!(
        store.revision().expect("idempotent priority revision"),
        raised_revision
    );

    let skip = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "skip-file".to_owned(),
        expected_revision: None,
        command: Command::SetFilePriority {
            torrent_id: torrent_id.clone(),
            file_indices: vec![1],
            priority: FilePriority::Skip,
        },
    };
    let skipped = store.handle_durable(&skip).expect("skip file");
    assert!(matches!(skipped.outcome, ResponseOutcome::Success { .. }));
    let selected = store.load_resume(&torrent_id).expect("load selection");
    assert_eq!(selected.skip_files, vec![1]);
    assert_eq!(selected.high_priority_files, vec![0]);
    assert_eq!(selected.state, TorrentState::Paused);
    assert_eq!(
        store.handle_durable(&skip).expect("replay skip receipt"),
        skipped
    );

    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "raise-skipped-file".to_owned(),
            expected_revision: None,
            command: Command::SetFilePriority {
                torrent_id: torrent_id.clone(),
                file_indices: vec![1],
                priority: FilePriority::High,
            },
        })
        .expect("high implies wanted");
    let raised = store.load_resume(&torrent_id).expect("load raised file");
    assert!(raised.skip_files.is_empty());
    assert_eq!(raised.high_priority_files, [0, 1]);
    for (request_id, priority) in [
        ("normalize-raised-file", FilePriority::Normal),
        ("skip-normalized-file", FilePriority::Skip),
    ] {
        store
            .handle_durable(&RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: request_id.to_owned(),
                expected_revision: None,
                command: Command::SetFilePriority {
                    torrent_id: torrent_id.clone(),
                    file_indices: vec![1],
                    priority,
                },
            })
            .expect("transition file priority");
    }
    let transitioned = store.load_resume(&torrent_id).expect("load transitions");
    assert_eq!(transitioned.skip_files, [1]);
    assert_eq!(transitioned.high_priority_files, [0]);

    drop(store);
    let reopened =
        SessionStore::open(&root, "default", &[configured_root(&root)]).expect("reopen store");
    let reopened_resume = reopened
        .load_resume(&torrent_id)
        .expect("load reopened selection");
    assert_eq!(reopened_resume.skip_files, vec![1]);
    assert_eq!(reopened_resume.high_priority_files, vec![0]);
    drop(reopened);
    fs::remove_dir_all(root).expect("remove profile");
}

#[test]
fn select_only_survives_metadata_and_duplicate_expands_once() {
    let root = test_root("select-only");
    let configured = configured_root(&root);
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open store");
    let raw_info = multi_file_info();
    let torrent_id = crate::control::encode_info_hash(Sha1::digest(&raw_info).into());
    let add = |request_id: &str, so: &str| RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: request_id.to_owned(),
        expected_revision: None,
        command: Command::AddMagnet {
            magnet: format!("magnet:?xt=urn:btih:{torrent_id}&so={so}"),
            storage_root: "ignored-on-duplicate".to_owned(),
            start_content: true,
            await_file_selection: false,
            skip_files: Vec::new(),
        },
    };
    let mut first = add("select-one", "1");
    if let Command::AddMagnet { storage_root, .. } = &mut first.command {
        *storage_root = "downloads".to_owned();
    }
    let first = store.handle_durable(&first).expect("add pending selection");
    assert!(matches!(
        first.result,
        Some(crate::CommandResult::AddTorrent {
            result: crate::AddTorrentResult {
                disposition: crate::AddTorrentDisposition::Added,
                ..
            }
        })
    ));
    let torrent_id = added_torrent_id(&first);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("resolve selection");
    let snapshot = store.snapshot().expect("resolved snapshot");
    assert_eq!(snapshot.torrents[0].selection_default, FilePriority::Skip);
    assert_eq!(snapshot.torrents[0].selection_exceptions, [1]);
    assert!(snapshot.torrents[0].skip_files.is_empty());

    let expanded = store
        .handle_durable(&add("expand-zero", "0"))
        .expect("expand");
    assert!(matches!(
        expanded.result,
        Some(crate::CommandResult::AddTorrent {
            result: crate::AddTorrentResult {
                disposition: crate::AddTorrentDisposition::SelectionExpanded {
                    newly_wanted_count: Some(1)
                },
                ..
            }
        })
    ));
    let revision = store.revision().expect("expanded revision");
    let no_op = store
        .handle_durable(&add("expand-zero-again", "0"))
        .expect("no-op");
    assert!(matches!(
        no_op.result,
        Some(crate::CommandResult::AddTorrent {
            result: crate::AddTorrentResult {
                disposition: crate::AddTorrentDisposition::AlreadyPresent,
                ..
            }
        })
    ));
    assert_eq!(store.revision().expect("unchanged revision"), revision);
    assert_eq!(
        store.snapshot().expect("expanded snapshot").torrents[0].selection_exceptions,
        [0, 1]
    );
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn download_all_pending_magnet_survives_reopen_and_late_metadata() {
    let root = test_root("pending-all-before-metadata");
    let configured = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).unwrap();
    let raw_info = multi_file_info();
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let mut add = add_request("pending-all-add");
    if let Command::AddMagnet {
        magnet,
        skip_files,
        await_file_selection,
        ..
    } = &mut add.command
    {
        *magnet = format!(
            "magnet:?xt=urn:btih:{}&so=1",
            super::super::encode_hex(&info_hash)
        );
        skip_files.clear();
        *await_file_selection = true;
    }
    let added = store.handle_durable(&add).unwrap();
    let torrent_id = added_torrent_id(&added);
    let pending = store.snapshot().unwrap();
    assert!(pending.torrents[0].awaiting_file_selection);
    assert!(pending.torrents[0].file_catalog_id.is_none());
    let request = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "pending-download-all".into(),
        expected_revision: None,
        command: Command::DownloadAllPendingAdd {
            torrent_id: torrent_id.clone(),
            disable_future: false,
        },
    };
    // A failed durable write must leave the pending choice and source ranges intact.
    store
        .connection
        .execute_batch(
            "CREATE TRIGGER reject_pending_all BEFORE UPDATE ON torrents
        BEGIN SELECT RAISE(ABORT, 'injected pending write failure'); END;",
        )
        .unwrap();
    let before_failure = store.revision().unwrap();
    let failed = store.handle_durable(&request).unwrap();
    assert!(matches!(
        failed.outcome,
        crate::ResponseOutcome::Error { .. }
    ));
    assert_eq!(store.revision().unwrap(), before_failure);
    assert_eq!(
        store.snapshot().unwrap().torrents[0].selection_default,
        FilePriority::Skip
    );
    assert!(store.snapshot().unwrap().torrents[0].awaiting_file_selection);
    store
        .connection
        .execute_batch("DROP TRIGGER reject_pending_all")
        .unwrap();
    assert_eq!(store.handle_durable(&request).unwrap(), failed);
    assert_eq!(store.revision().unwrap(), before_failure);
    let mut request = request;
    request.request_id = "pending-download-all-retry".into();
    let response = store.handle_durable(&request).unwrap();
    assert!(matches!(
        response.outcome,
        crate::ResponseOutcome::Success { .. }
    ));
    let revision = store.revision().unwrap();
    assert_eq!(store.handle_durable(&request).unwrap(), response);
    assert_eq!(store.revision().unwrap(), revision);
    drop(store);
    let mut store = SessionStore::open(&root, "default", &[configured]).unwrap();
    let snapshot = store.snapshot().unwrap();
    assert!(!snapshot.torrents[0].awaiting_file_selection);
    assert!(snapshot.torrents[0].desired_running);
    assert!(snapshot.storage.show_file_selection);
    assert_eq!(snapshot.torrents[0].selection_default, FilePriority::Normal);
    assert!(snapshot.torrents[0].selection_exceptions.is_empty());
    // Delayed catalog arrival cannot resurrect the magnet's select-only ranges.
    store.record_metadata(&torrent_id, &raw_info).unwrap();
    let resume = store.load_resume(&torrent_id).unwrap();
    assert!(resume.skip_files.is_empty());
    assert!(resume.desired_running);
    let mut all = request.clone();
    let before = store.revision().unwrap();
    all.request_id = "reject-existing-all".into();
    let rejected = store.handle_durable(&all).unwrap();
    assert!(matches!(
        rejected.outcome,
        crate::ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::InvalidTorrentState,
                ..
            }
        }
    ));
    assert_eq!(store.revision().unwrap(), before);
    drop(store);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn download_all_pending_add_disables_future_selection_atomically() {
    let root = test_root("pending-all-disable-future");
    let configured = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).unwrap();
    let mut add = add_request("pending-all-disable-add");
    if let Command::AddMagnet {
        skip_files,
        await_file_selection,
        ..
    } = &mut add.command
    {
        skip_files.clear();
        *await_file_selection = true;
    }
    let torrent_id = added_torrent_id(&store.handle_durable(&add).unwrap());
    assert!(
        store.snapshot().unwrap().torrents[0]
            .file_catalog_id
            .is_none()
    );
    let mut request = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "pending-all-disable".into(),
        expected_revision: None,
        command: Command::DownloadAllPendingAdd {
            torrent_id,
            disable_future: true,
        },
    };
    // The preference is written last; its failure must also roll back the add.
    store
        .connection
        .execute_batch(
            "CREATE TRIGGER reject_preference BEFORE UPDATE ON storage_settings
        BEGIN SELECT RAISE(ABORT, 'injected preference write failure'); END;",
        )
        .unwrap();
    let before_failure = store.revision().unwrap();
    let failed = store.handle_durable(&request).unwrap();
    assert!(matches!(
        failed.outcome,
        crate::ResponseOutcome::Error { .. }
    ));
    assert_eq!(store.revision().unwrap(), before_failure);
    let snapshot = store.snapshot().unwrap();
    assert!(snapshot.torrents[0].awaiting_file_selection);
    assert!(!snapshot.torrents[0].desired_running);
    assert!(snapshot.storage.show_file_selection);
    store
        .connection
        .execute_batch("DROP TRIGGER reject_preference")
        .unwrap();
    request.request_id = "pending-all-disable-retry".into();
    let response = store.handle_durable(&request).unwrap();
    assert!(matches!(
        response.outcome,
        crate::ResponseOutcome::Success { .. }
    ));
    drop(store);
    let store = SessionStore::open(&root, "default", &[configured]).unwrap();
    let snapshot = store.snapshot().unwrap();
    assert!(!snapshot.torrents[0].awaiting_file_selection);
    assert!(snapshot.torrents[0].desired_running);
    assert!(!snapshot.storage.show_file_selection);
    drop(store);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn pending_add_selection_confirms_atomically_and_survives_reopen() {
    let root = test_root("pending-add-selection");
    let configured = configured_root(&root);
    let mut store = SessionStore::open(&root, "default", std::slice::from_ref(&configured))
        .expect("open store");
    let source = multi_file_torrent_source(3);
    let mut request = torrent_bytes_request("pending-add", &source);
    request.start_content = true;
    request.await_file_selection = true;
    let added = store
        .handle_torrent_bytes(&request, source)
        .expect("add pending torrent");
    let torrent_id = added_torrent_id(&added);
    let pending = store.snapshot().expect("pending snapshot");
    let torrent = &pending.torrents[0];
    assert!(torrent.awaiting_file_selection);
    assert!(!torrent.desired_running);
    assert_eq!(torrent.pending_file_selection_position, Some(1));
    assert_eq!(torrent.selectable_file_count, 3);
    assert_eq!(torrent.selected_file_count, 3);
    let catalog_id = torrent.file_catalog_id.clone().expect("catalog identity");

    let bypass = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pending-resume".to_owned(),
            expected_revision: None,
            command: Command::Resume {
                torrent_id: torrent_id.clone(),
            },
        })
        .expect("typed resume response");
    assert!(matches!(
        bypass.outcome,
        crate::ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::InvalidTorrentState,
                ..
            }
        }
    ));

    let confirmation = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "confirm-pending".to_owned(),
        expected_revision: None,
        command: Command::ConfirmPendingFileSelection {
            torrent_id: torrent_id.clone(),
            catalog_id,
            base: crate::PendingFileSelectionBase::All,
            overrides: vec![crate::FileSelectionOverride {
                range: crate::FileIndexRange {
                    start: 1,
                    end_exclusive: 3,
                },
                selected: false,
            }],
            disable_future: true,
        },
    };
    let confirmed = store
        .handle_durable(&confirmation)
        .expect("confirm selection");
    assert!(matches!(
        confirmed.outcome,
        crate::ResponseOutcome::Success { .. }
    ));
    let snapshot = store.snapshot().expect("confirmed snapshot");
    assert!(!snapshot.torrents[0].awaiting_file_selection);
    assert!(snapshot.torrents[0].desired_running);
    assert_eq!(snapshot.torrents[0].skip_files, [1, 2]);
    assert!(!snapshot.storage.show_file_selection);

    drop(store);
    let reopened = SessionStore::open(&root, "default", &[configured]).expect("reopen store");
    let snapshot = reopened.snapshot().expect("reopened snapshot");
    assert!(!snapshot.torrents[0].awaiting_file_selection);
    assert_eq!(snapshot.torrents[0].skip_files, [1, 2]);
    assert!(!snapshot.storage.show_file_selection);
    drop(reopened);
    fs::remove_dir_all(root).expect("remove profile");
}

#[test]
fn disabling_file_selection_releases_queued_adds_with_their_selection() {
    let root = test_root("pending-add-release-queue");
    let configured = configured_root(&root);
    let mut store = SessionStore::open(&root, "default", std::slice::from_ref(&configured))
        .expect("open store");
    let add_pending = |store: &mut SessionStore, request_id: &str, file_count: u32| {
        let source = multi_file_torrent_source(file_count);
        let mut request = torrent_bytes_request(request_id, &source);
        request.await_file_selection = true;
        added_torrent_id(
            &store
                .handle_torrent_bytes(&request, source)
                .expect("add pending torrent"),
        )
    };
    let current = add_pending(&mut store, "pending-current", 2);
    let queued = add_pending(&mut store, "pending-queued", 3);
    let mut magnet = add_request("pending-select-only");
    if let Command::AddMagnet {
        magnet,
        skip_files,
        await_file_selection,
        ..
    } = &mut magnet.command
    {
        *magnet = format!("magnet:?xt=urn:btih:{}&so=1", "ab".repeat(20));
        skip_files.clear();
        *await_file_selection = true;
    }
    let select_only = added_torrent_id(&store.handle_durable(&magnet).unwrap());
    let cancelled = add_pending(&mut store, "pending-cancelled", 4);
    let cancel = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "cancel-pending".to_owned(),
            expected_revision: None,
            command: Command::CancelPendingAdd {
                torrent_id: cancelled.clone(),
            },
        })
        .expect("cancel pending add");
    assert!(matches!(
        cancel.outcome,
        crate::ResponseOutcome::Success { .. }
    ));
    let catalog_id = store
        .snapshot()
        .unwrap()
        .torrents
        .into_iter()
        .find(|torrent| torrent.torrent_id == current)
        .and_then(|torrent| torrent.file_catalog_id)
        .expect("catalog identity");

    let confirmed = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "confirm-none-disable".to_owned(),
            expected_revision: None,
            command: Command::ConfirmPendingFileSelection {
                torrent_id: current.clone(),
                catalog_id,
                base: crate::PendingFileSelectionBase::None,
                overrides: Vec::new(),
                disable_future: true,
            },
        })
        .expect("confirm selection");
    assert!(matches!(
        confirmed.outcome,
        crate::ResponseOutcome::Success { .. }
    ));

    drop(store);
    let store = SessionStore::open(&root, "default", &[configured]).expect("reopen store");
    let snapshot = store.snapshot().expect("released snapshot");
    assert!(!snapshot.storage.show_file_selection);
    let find = |torrent_id: &str| {
        snapshot
            .torrents
            .iter()
            .find(|torrent| torrent.torrent_id == torrent_id)
            .expect("torrent in snapshot")
    };
    // The confirmed torrent keeps its own choice; queued torrents keep
    // their add-time selection rather than inheriting it.
    assert_eq!(find(&current).selection_default, FilePriority::Skip);
    let released = find(&queued);
    assert!(!released.awaiting_file_selection);
    assert!(released.desired_running);
    assert_eq!(released.selection_default, FilePriority::Normal);
    assert!(released.skip_files.is_empty());
    let released = find(&select_only);
    assert!(!released.awaiting_file_selection);
    assert!(released.desired_running);
    assert_eq!(released.selection_default, FilePriority::Skip);
    let pending_ranges: i64 = store
        .connection
        .query_row(
            "SELECT count(*) FROM pending_selection_ranges WHERE torrent_id = ?1",
            [super::super::decode_torrent_id(&select_only)
                .unwrap()
                .as_bytes()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(pending_ranges, 1);
    // Released adds join the download queue in add order.
    let order: Vec<_> = [&current, &queued, &select_only]
        .into_iter()
        .map(|torrent_id| find(torrent_id).download_queue_position.expect("queued"))
        .collect();
    assert!(order[0] < order[1] && order[1] < order[2]);
    // A torrent already being removed is never revived.
    let cancelled_pending: bool = store
        .connection
        .query_row(
            "SELECT awaiting_file_selection FROM torrents WHERE torrent_id = ?1",
            [super::super::decode_torrent_id(&cancelled)
                .unwrap()
                .as_bytes()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(cancelled_pending);
    drop(store);
    fs::remove_dir_all(root).expect("remove profile");
}

#[test]
fn select_only_beyond_old_exception_budget_survives_metadata_and_reopen() {
    let root = test_root("select-only-budget");
    let configured = configured_root(&root);
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open store");
    let source = multi_file_torrent_source((crate::control::MAX_FILE_SELECTION_ENTRIES + 1) as u32);
    let projection = Metainfo::project_bytes_with_limits(&source, EXPLICIT_IMPORT_METAINFO_LIMITS)
        .expect("bounded metainfo");
    let raw_info = &source[projection.info_span];
    let torrent_id = crate::control::encode_info_hash(projection.metainfo.info_hash);
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "select-budget".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!(
                    "magnet:?xt=urn:btih:{torrent_id}&so=0-{}",
                    crate::control::MAX_FILE_SELECTION_ENTRIES
                ),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("persist compact pending range");
    let torrent_id = only_torrent_id(&store);
    store
        .record_metadata(&torrent_id, raw_info)
        .expect("bitmap selection accepts 4097 files");
    assert!(
        store
            .load_resume(&torrent_id)
            .unwrap()
            .skip_files
            .is_empty()
    );
    assert_eq!(
        super::super::file_state::read_mask(
            store.connection(),
            &super::super::decode_torrent_id(&torrent_id).unwrap(),
            "exceptions"
        )
        .unwrap()
        .indices()
        .len(),
        4097
    );
    drop(store);
    let store = SessionStore::open(&root, "default", &[configured_root(&root)]).unwrap();
    assert!(
        store
            .load_resume(&torrent_id)
            .unwrap()
            .skip_files
            .is_empty()
    );
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn all_skipped_idles_running_intent_and_normal_resumes_without_recheck() {
    let root = test_root("all-skipped");
    let configured = configured_root(&root);
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open store");
    let raw_info = multi_file_info();
    let torrent_id = crate::control::encode_info_hash(Sha1::digest(&raw_info).into());
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "running-add".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{torrent_id}"),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add running torrent");
    let torrent_id = only_torrent_id(&store);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record metadata");
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "skip-all".to_owned(),
            expected_revision: None,
            command: Command::SetFilePriority {
                torrent_id: torrent_id.clone(),
                file_indices: vec![0, 1],
                priority: FilePriority::Skip,
            },
        })
        .expect("skip all files");
    let idle = store
        .load_resume(&torrent_id)
        .expect("load all-skipped state");
    assert!(idle.desired_running);
    assert_eq!(idle.state, TorrentState::Paused);
    assert_eq!(idle.skip_files, vec![0, 1]);
    assert!(!idle.verification.is_pending());
    let verification_generation = idle.verification.requested();

    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "normal-one".to_owned(),
            expected_revision: None,
            command: Command::SetFilePriority {
                torrent_id: torrent_id.clone(),
                file_indices: vec![1],
                priority: FilePriority::Normal,
            },
        })
        .expect("restore normal priority");
    let resumed = store.load_resume(&torrent_id).expect("load resumed state");
    assert!(resumed.desired_running);
    assert_eq!(resumed.state, TorrentState::Downloading);
    assert_eq!(resumed.skip_files, vec![0]);
    assert_eq!(resumed.verification.requested(), verification_generation);
    assert!(!resumed.verification.is_pending());
    drop(store);
    fs::remove_dir_all(root).expect("remove profile");
}

#[test]
fn download_files_commits_one_replay_safe_wanted_and_running_revision() {
    let root = test_root("download-files-atomic");
    let configured = configured_root(&root);
    let mut store = SessionStore::open(&root, "default", std::slice::from_ref(&configured))
        .expect("open store");
    let raw_info = multi_file_info();
    let torrent_id = crate::control::encode_info_hash(Sha1::digest(&raw_info).into());
    let added = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "download-files-add".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{torrent_id}"),
                storage_root: "downloads".to_owned(),
                start_content: false,
                await_file_selection: false,
                skip_files: vec![0, 1],
            },
        })
        .expect("add paused all-skipped torrent");
    let torrent_id = added_torrent_id(&added);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record metadata");
    let before = store.load_resume(&torrent_id).expect("load paused intent");
    let revision_before = store.revision().expect("load revision");
    let verification_before = before.verification;
    assert!(!before.desired_running);
    assert_eq!(before.skip_files, [0, 1]);

    let request = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "download-files".to_owned(),
        expected_revision: Some(revision_before.to_string()),
        command: Command::DownloadFiles {
            torrent_id: torrent_id.clone(),
            file_indices: vec![1],
        },
    };
    let first = store
        .handle_durable(&request)
        .expect("download skipped file");
    assert!(matches!(first.outcome, ResponseOutcome::Success { .. }));
    assert_eq!(
        first.revision.parse::<u64>().expect("response revision"),
        revision_before + 1
    );
    let running = store.load_resume(&torrent_id).expect("load running intent");
    assert!(running.desired_running);
    assert_eq!(running.skip_files, [0]);
    assert!(running.download_queue_position.is_some());
    assert_eq!(running.verification, verification_before);

    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pause-after-download".to_owned(),
            expected_revision: None,
            command: Command::Pause {
                torrent_id: torrent_id.clone(),
            },
        })
        .expect("pause after download request");
    let revision_after_pause = store.revision().expect("paused revision");
    assert_eq!(store.handle_durable(&request).expect("exact replay"), first);
    let replayed = store.load_resume(&torrent_id).expect("load after replay");
    assert!(!replayed.desired_running);
    assert_eq!(replayed.skip_files, [0]);
    assert_eq!(
        store.revision().expect("replay revision"),
        revision_after_pause
    );

    let stale = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "download-files-stale".to_owned(),
            expected_revision: Some(revision_before.to_string()),
            command: Command::DownloadFiles {
                torrent_id: torrent_id.clone(),
                file_indices: vec![0],
            },
        })
        .expect("reject stale download");
    assert!(matches!(
        stale.outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::StaleRevision,
                ..
            }
        }
    ));
    let after_stale = store.load_resume(&torrent_id).expect("load after stale");
    assert!(!after_stale.desired_running);
    assert_eq!(after_stale.skip_files, [0]);

    let wanted_paused_revision = store.revision().expect("wanted paused revision");
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "download-wanted-paused".to_owned(),
            expected_revision: None,
            command: Command::DownloadFiles {
                torrent_id: torrent_id.clone(),
                file_indices: vec![1],
            },
        })
        .expect("start already wanted file");
    assert_eq!(
        store.revision().expect("wanted running revision"),
        wanted_paused_revision + 1
    );
    let no_op_revision = store.revision().expect("no-op baseline");
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "download-wanted-running".to_owned(),
            expected_revision: None,
            command: Command::DownloadFiles {
                torrent_id: torrent_id.clone(),
                file_indices: vec![1],
            },
        })
        .expect("accept wanted running no-op");
    assert_eq!(store.revision().expect("unchanged no-op"), no_op_revision);

    for (request_id, command) in [
        (
            "pause-before-archive",
            Command::Pause {
                torrent_id: torrent_id.clone(),
            },
        ),
        (
            "archive-before-download",
            Command::Archive {
                torrent_id: torrent_id.clone(),
            },
        ),
    ] {
        store
            .handle_durable(&RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: request_id.to_owned(),
                expected_revision: None,
                command,
            })
            .expect("prepare archived torrent");
    }
    let archived_revision = store.revision().expect("archived revision");
    let archived = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "download-archived".to_owned(),
            expected_revision: None,
            command: Command::DownloadFiles {
                torrent_id: torrent_id.clone(),
                file_indices: vec![0],
            },
        })
        .expect("reject archived download");
    assert!(matches!(
        archived.outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::InvalidTorrentState,
                ..
            }
        }
    ));
    let after_archived = store
        .load_resume(&torrent_id)
        .expect("load rejected archived intent");
    assert!(!after_archived.desired_running);
    assert_eq!(after_archived.skip_files, [0]);
    assert_eq!(after_archived.verification, verification_before);
    assert_eq!(
        store.revision().expect("unchanged archived"),
        archived_revision
    );

    drop(store);
    let reopened = SessionStore::open(&root, "default", &[configured]).expect("reopen store");
    let reopened_resume = reopened
        .load_resume(&torrent_id)
        .expect("load reopened intent");
    assert!(!reopened_resume.desired_running);
    assert_eq!(reopened_resume.skip_files, [0]);
    assert_eq!(
        reopened.revision().expect("reopened revision"),
        archived_revision
    );
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn bitmap_large_ranges_and_high_priorities_survive_reopen() {
    let root = test_root("bitmap-large-ranges");
    let mut store = SessionStore::open(&root, "default", &[configured_root(&root)]).unwrap();
    let source = multi_file_torrent_source(10_000);
    let request = torrent_bytes_request("bitmap-import", &source);
    let response = store.handle_torrent_bytes(&request, source).unwrap();
    let id = added_torrent_id(&response);
    for (label, start, end, priority) in [
        ("bitmap-skip", 0, 5000, FilePriority::Skip),
        ("bitmap-high", 5000, 10000, FilePriority::High),
    ] {
        let response = safety_command(
            &mut store,
            label,
            Command::SetFilePriorityRanges {
                torrent_id: id.clone(),
                ranges: vec![crate::FileIndexRange {
                    start,
                    end_exclusive: end,
                }],
                priority,
            },
        );
        assert!(matches!(
            response.outcome,
            crate::ResponseOutcome::Success { .. }
        ));
    }
    drop(store);
    let mut store = SessionStore::open(&root, "default", &[configured_root(&root)]).unwrap();
    let resume = store.load_resume(&id).unwrap();
    assert_eq!(resume.skip_files.len(), 5000);
    assert_eq!(resume.high_priority_files.len(), 5000);
    safety_command(
        &mut store,
        "bitmap-clear-range",
        Command::SetFilePriorityRanges {
            torrent_id: id.clone(),
            ranges: vec![crate::FileIndexRange {
                start: 0,
                end_exclusive: 10000,
            }],
            priority: FilePriority::Normal,
        },
    );
    let resume = store.load_resume(&id).unwrap();
    assert!(resume.skip_files.is_empty());
    assert!(resume.high_priority_files.is_empty());
    // The replacement holds packed bytes, not 10,000 exception rows.
    let bytes: i64 = store
        .connection()
        .query_row(
            "SELECT length(exceptions) + length(high) + length(allowed) FROM file_state",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(bytes, 0);
    drop(store);
    fs::remove_dir_all(root).unwrap();
}

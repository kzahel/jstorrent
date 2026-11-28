use std::fs;

use sha1::{Digest, Sha1};

use super::super::{SessionStore, StoreError};
use super::support::{
    add_hash_request, added_torrent_id, configured_root, only_torrent_id, queued_ids, test_root,
};
use crate::have::HaveState;
use crate::{CONTROL_VERSION, Command, RequestEnvelope, StorageState, TorrentState};

#[test]
fn records_only_hash_matching_metadata_and_have_state() {
    let root = test_root("metadata");
    let configured = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", &[configured]).expect("open session store");
    let raw_info = b"d6:lengthi4e4:name4:test12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
    let torrent_id: [u8; 20] = Sha1::digest(raw_info).into();
    let torrent_id = crate::control::encode_info_hash(torrent_id);
    let request = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "add".to_owned(),
        expected_revision: None,
        command: Command::AddMagnet {
            magnet: format!("magnet:?xt=urn:btih:{torrent_id}&x.pe=127.0.0.1:1"),
            storage_root: "downloads".to_owned(),
            start_content: true,
            await_file_selection: false,
            skip_files: Vec::new(),
        },
    };
    let added = store.handle_durable(&request).expect("add source");
    let torrent_id = added_torrent_id(&added);
    store
        .record_metadata(&torrent_id, raw_info)
        .expect("record metadata");
    store.record_piece(&torrent_id, 0).expect("record piece");
    let resume = store.load_resume(&torrent_id).expect("load resume");
    assert_eq!(resume.raw_info.as_deref(), Some(raw_info.as_slice()));
    assert_eq!(resume.have.expect("have state").pieces(), &[true]);
    assert_eq!(
        store.snapshot().expect("snapshot").torrents[0].state,
        TorrentState::Complete
    );

    let wrong_id = "000102030405060708090a0b0c0d0e0f10111213";
    assert!(matches!(
        store.record_metadata(wrong_id, raw_info),
        Err(StoreError::DurableState(_))
    ));

    let reserved_name = format!(
        ".{}.rstorrent-staging",
        "0123456789abcdef0123456789abcdef01234567"
    );
    let mut reserved_info = format!(
        "d6:lengthi4e4:name{}:{}12:piece lengthi4e6:pieces20:",
        reserved_name.len(),
        reserved_name
    )
    .into_bytes();
    reserved_info.extend_from_slice(b"aaaaaaaaaaaaaaaaaaaae");
    let reserved_hash: [u8; 20] = Sha1::digest(&reserved_info).into();
    let reserved_id = crate::control::encode_info_hash(reserved_hash);
    let reserved = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-reserved-name".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{reserved_id}"),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add reserved-name source");
    let reserved_id = added_torrent_id(&reserved);
    store
        .record_metadata(&reserved_id, &reserved_info)
        .expect("legacy hash-shaped artifact names no longer collide with owned artifacts");
    assert!(store.load_resume(&reserved_id).is_ok());
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn records_piece_batch_in_one_revision_and_rolls_back_invalid_index() {
    let root = test_root("piece-batch");
    let configured = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", &[configured]).expect("open session store");
    let mut raw_info = b"d6:lengthi12e4:name5:batch12:piece lengthi4e6:pieces60:".to_vec();
    raw_info.extend_from_slice(&[b'a'; 20]);
    raw_info.extend_from_slice(&[b'b'; 20]);
    raw_info.extend_from_slice(&[b'c'; 20]);
    raw_info.push(b'e');
    let torrent_id: [u8; 20] = Sha1::digest(&raw_info).into();
    let torrent_id = crate::control::encode_info_hash(torrent_id);
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-batch".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{torrent_id}&x.pe=127.0.0.1:1"),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add source");
    let torrent_id = only_torrent_id(&store);
    assert!(!store.snapshot().expect("metadata snapshot").torrents[0].force_recheck_available);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record metadata");

    assert_eq!(
        store
            .record_pieces(&torrent_id, &[2, 0, 2])
            .expect("record batch"),
        3
    );
    assert_eq!(store.revision().expect("revision"), 3);
    assert_eq!(
        store
            .load_resume(&torrent_id)
            .expect("load batch")
            .have
            .expect("have state")
            .pieces(),
        &[true, false, true]
    );

    assert!(matches!(
        store.record_pieces(&torrent_id, &[1, 3]),
        Err(StoreError::Have(_))
    ));
    assert!(matches!(
        store.record_pieces(&torrent_id, &[]),
        Err(StoreError::DurableState(_))
    ));
    assert_eq!(store.revision().expect("revision after rollback"), 3);
    assert_eq!(
        store
            .load_resume(&torrent_id)
            .expect("load after rollback")
            .have
            .expect("have state")
            .pieces(),
        &[true, false, true]
    );
    assert_eq!(store.record_piece(&torrent_id, 1).expect("single piece"), 4);
    assert_eq!(
        store
            .load_resume(&torrent_id)
            .expect("load complete batch")
            .have
            .expect("have state")
            .pieces(),
        &[true, true, true]
    );
    assert_eq!(
        store
            .invalidate_pieces(&torrent_id, &[1, 1])
            .expect("invalidate uncertain piece"),
        5
    );
    assert_eq!(
        store
            .load_resume(&torrent_id)
            .expect("load invalidated batch")
            .have
            .expect("have state")
            .pieces(),
        &[true, false, true]
    );
    assert!(matches!(
        store.invalidate_pieces(&torrent_id, &[3]),
        Err(StoreError::Have(_))
    ));
    assert!(matches!(
        store.invalidate_pieces(&torrent_id, &[]),
        Err(StoreError::DurableState(_))
    ));
    assert_eq!(store.revision().expect("revision after invalidation"), 5);
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn piece_checkpoint_preserves_direct_storage_state() {
    let root = test_root("direct-piece-checkpoint");
    let mut store = SessionStore::open(&root, "default", &[configured_root(&root)]).expect("open");
    let raw_info = b"d6:lengthi4e4:name4:test12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
    let torrent_id: [u8; 20] = Sha1::digest(raw_info).into();
    let torrent_id = crate::control::encode_info_hash(torrent_id);
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-direct-checkpoint".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{torrent_id}"),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add source");
    let torrent_id = only_torrent_id(&store);
    store
        .record_metadata(&torrent_id, raw_info)
        .expect("record metadata");

    store
        .record_piece(&torrent_id, 0)
        .expect("checkpoint final-owned piece");

    let resume = store.load_resume(&torrent_id).expect("load resume");
    assert_eq!(resume.storage_state, StorageState::Available);
    assert!(
        resume.download_queue_position.is_none(),
        "the durable piece checkpoint owns completion queue removal"
    );
    assert_eq!(resume.have.expect("have state").pieces(), &[true]);
    store
        .mark_complete(&torrent_id)
        .expect("derived completion callback remains an idempotent no-op");
    assert!(
        store
            .load_resume(&torrent_id)
            .expect("load completed resume")
            .download_queue_position
            .is_none()
    );
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn resume_requeues_a_paused_seed_made_incomplete_by_recheck() {
    let root = test_root("paused-recheck-resume-queue");
    let mut store = SessionStore::open(&root, "default", &[configured_root(&root)]).expect("open");
    let raw_info = b"d6:lengthi4e4:name4:test12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
    let hash = crate::control::encode_info_hash(Sha1::digest(raw_info).into());
    let mut add = add_hash_request("add-rechecked-seed", 1);
    if let Command::AddMagnet { magnet, .. } = &mut add.command {
        *magnet = format!("magnet:?xt=urn:btih:{hash}");
    }
    let id = added_torrent_id(&store.handle_durable(&add).expect("add"));
    store.record_metadata(&id, raw_info).expect("metadata");
    store.record_piece(&id, 0).expect("complete piece");
    store.mark_complete(&id).expect("complete");
    let request = |name: &str, command| RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: name.to_owned(),
        expected_revision: None,
        command,
    };
    store
        .handle_durable(&request(
            "pause-seed",
            Command::Pause {
                torrent_id: id.clone(),
            },
        ))
        .expect("pause");
    // Resuming an intact seed must not insert it into the download queue.
    store
        .handle_durable(&request(
            "resume-intact",
            Command::Resume {
                torrent_id: id.clone(),
            },
        ))
        .expect("resume intact");
    assert!(queued_ids(&store).is_empty());
    store
        .handle_durable(&request(
            "pause-recheck",
            Command::Pause {
                torrent_id: id.clone(),
            },
        ))
        .expect("pause before check");
    let (_, generation) = store.begin_recheck_with_generation(&id).expect("begin");
    let old = store.load_resume(&id).expect("resume").have.expect("have");
    let missing = HaveState::from_pieces(old.torrent_id(), old.content_fingerprint(), vec![false])
        .expect("missing evidence");
    store
        .complete_recheck_generation(&id, generation, &missing)
        .expect("check");
    assert_eq!(
        store.load_resume(&id).expect("paused result").state,
        TorrentState::Paused
    );
    assert!(queued_ids(&store).is_empty());
    let ahead = added_torrent_id(
        &store
            .handle_durable(&add_hash_request("add-ahead", 2))
            .expect("add queued neighbor"),
    );
    let resume = request(
        "resume-damaged",
        Command::Resume {
            torrent_id: id.clone(),
        },
    );
    let response = store.handle_durable(&resume).expect("resume missing piece");
    assert_eq!(queued_ids(&store), [ahead.clone(), id.clone()]);
    assert_eq!(
        store.handle_durable(&resume).expect("exact replay"),
        response
    );
    store
        .handle_durable(&request(
            "resume-again",
            Command::Resume {
                torrent_id: id.clone(),
            },
        ))
        .expect("idempotent resume");
    assert_eq!(queued_ids(&store), [ahead.clone(), id.clone()]);
    drop(store);
    let reopened = SessionStore::open(&root, "default", &[]).expect("reopen");
    assert_eq!(queued_ids(&reopened), [ahead, id]);
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn running_complete_recheck_requeues_only_when_wanted_content_is_missing() {
    let root = test_root("recheck-requeue");
    let mut store = SessionStore::open(&root, "default", &[configured_root(&root)]).expect("open");
    let mut raw_info = b"d6:lengthi8e4:name6:repair12:piece lengthi4e6:pieces40:".to_vec();
    raw_info.extend_from_slice(&[b'a'; 20]);
    raw_info.extend_from_slice(&[b'b'; 20]);
    raw_info.push(b'e');
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let info_hash = crate::control::encode_info_hash(info_hash);
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-recheck-requeue".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{info_hash}"),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add repair source");
    let torrent_id = only_torrent_id(&store);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record repair metadata");
    store
        .record_pieces(&torrent_id, &[0, 1])
        .expect("record complete have");
    store.mark_complete(&torrent_id).expect("mark complete");
    assert!(
        store
            .load_resume(&torrent_id)
            .expect("complete resume")
            .download_queue_position
            .is_none()
    );

    let (_, generation) = store
        .begin_recheck_with_generation(&torrent_id)
        .expect("begin repair check");
    let previous = store
        .load_resume(&torrent_id)
        .expect("checking resume")
        .have
        .expect("checking have");
    let missing = HaveState::from_pieces(
        previous.torrent_id(),
        previous.content_fingerprint(),
        vec![true, false],
    )
    .expect("missing wanted evidence");
    store
        .complete_recheck_generation(&torrent_id, generation, &missing)
        .expect("complete repair check");
    let repair = store.load_resume(&torrent_id).expect("repair resume");
    assert_eq!(repair.state, TorrentState::Downloading);
    assert!(repair.download_queue_position.is_some());

    store
        .record_piece(&torrent_id, 1)
        .expect("record repaired piece");
    store
        .mark_complete(&torrent_id)
        .expect("mark repaired complete");
    let (_, generation) = store
        .begin_recheck_with_generation(&torrent_id)
        .expect("begin complete check");
    let complete = store
        .load_resume(&torrent_id)
        .expect("second checking resume")
        .have
        .expect("second checking have");
    store
        .complete_recheck_generation(&torrent_id, generation, &complete)
        .expect("complete intact check");
    assert!(
        store
            .load_resume(&torrent_id)
            .expect("intact resume")
            .download_queue_position
            .is_none(),
        "an intact complete torrent must remain outside the download queue"
    );

    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn discovered_storage_requests_one_idempotent_recheck_generation() {
    let root = test_root("adopt-storage-recheck");
    let configured = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("open");
    let raw_info = b"d6:lengthi4e4:name4:test12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
    let torrent_id: [u8; 20] = Sha1::digest(raw_info).into();
    let torrent_id = crate::control::encode_info_hash(torrent_id);
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-adopted-storage".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{torrent_id}"),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add source");
    let torrent_id = only_torrent_id(&store);
    store
        .record_metadata(&torrent_id, raw_info)
        .expect("record metadata");
    let before = store.load_resume(&torrent_id).expect("load unowned row");
    assert_eq!(before.storage_state, StorageState::Available);
    assert!(!before.verification.is_pending());

    let (revision, generation) = store
        .begin_recheck_with_generation(&torrent_id)
        .expect("begin direct-storage recheck");
    let adopted = store.load_resume(&torrent_id).expect("load adopted row");
    assert_eq!(adopted.state, TorrentState::Checking);
    assert_eq!(adopted.storage_state, StorageState::Available);
    assert!(adopted.verification.is_pending());
    assert_eq!(adopted.verification.requested(), generation);
    assert_eq!(store.revision().expect("adoption revision"), revision);
    assert_eq!(
        store
            .begin_recheck_with_generation(&torrent_id)
            .expect("join pending direct-storage recheck"),
        (revision, generation)
    );
    drop(store);

    let mut reopened =
        SessionStore::open(&root, "default", &[configured]).expect("reopen adopted store");
    let restarted = reopened.load_resume(&torrent_id).expect("load restart row");
    assert_eq!(restarted.state, TorrentState::Checking);
    assert_eq!(restarted.verification.requested(), generation);
    assert!(restarted.verification.is_pending());
    assert_eq!(
        reopened
            .begin_recheck_with_generation(&torrent_id)
            .expect("join pending adoption recheck"),
        (revision, generation)
    );
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn force_recheck_lifts_a_recorded_storage_quarantine() {
    let root = test_root("force-recheck-quarantine");
    let mut store = SessionStore::open(&root, "default", &[configured_root(&root)])
        .expect("open session store");
    let mut raw_info = b"d6:lengthi8e4:name10:quarantine12:piece lengthi4e6:pieces40:".to_vec();
    raw_info.extend_from_slice(&[b'a'; 20]);
    raw_info.extend_from_slice(&[b'b'; 20]);
    raw_info.push(b'e');
    let torrent_id: [u8; 20] = Sha1::digest(&raw_info).into();
    let torrent_id = crate::control::encode_info_hash(torrent_id);
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-quarantine".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{torrent_id}"),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add source");
    let torrent_id = only_torrent_id(&store);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record metadata");
    store.record_piece(&torrent_id, 0).expect("record piece 0");
    store.record_piece(&torrent_id, 1).expect("record piece 1");
    store
        .mark_needs_repair(
            &torrent_id,
            "access seed verified content root: storage file acquisition was invalidated",
        )
        .expect("quarantine");
    let quarantined = &store.snapshot().expect("quarantined snapshot").torrents[0];
    assert_eq!(quarantined.state, TorrentState::NeedsRepair);
    assert!(quarantined.force_recheck_available);

    let recheck = |request_id: &str| RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: request_id.to_owned(),
        expected_revision: None,
        command: Command::ForceRecheck {
            torrent_id: torrent_id.clone(),
        },
    };
    store
        .handle_durable(&recheck("recheck-quarantined"))
        .expect("recheck quarantined torrent");
    let checking = store.load_resume(&torrent_id).expect("checking state");
    assert_eq!(checking.state, TorrentState::Checking);
    assert_eq!(checking.quarantine_reason, None);
    let generation = checking.verification.requested();

    // A quarantine recorded while the check is pending is lifted too,
    // without starting a second generation.
    store
        .mark_needs_repair(&torrent_id, "content root has an unexpected type")
        .expect("quarantine during check");
    assert_eq!(
        store.load_resume(&torrent_id).expect("requarantined").state,
        TorrentState::NeedsRepair
    );
    store
        .handle_durable(&recheck("recheck-pending-quarantined"))
        .expect("recheck pending quarantined torrent");
    let checking = store.load_resume(&torrent_id).expect("checking again");
    assert_eq!(checking.state, TorrentState::Checking);
    assert_eq!(checking.verification.requested(), generation);
    assert!(
        store.snapshot().expect("snapshot").torrents[0]
            .error
            .is_none()
    );
}

#[test]
fn force_recheck_is_deduplicated_and_replaces_have_with_state() {
    let root = test_root("force-recheck");
    let mut store = SessionStore::open(&root, "default", &[configured_root(&root)])
        .expect("open session store");
    let mut raw_info = b"d6:lengthi12e4:name7:recheck12:piece lengthi4e6:pieces60:".to_vec();
    raw_info.extend_from_slice(&[b'a'; 20]);
    raw_info.extend_from_slice(&[b'b'; 20]);
    raw_info.extend_from_slice(&[b'c'; 20]);
    raw_info.push(b'e');
    let torrent_id: [u8; 20] = Sha1::digest(&raw_info).into();
    let torrent_id = crate::control::encode_info_hash(torrent_id);
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-force-recheck".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{torrent_id}"),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add source");
    let torrent_id = only_torrent_id(&store);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record metadata");
    assert!(store.snapshot().expect("staging snapshot").torrents[0].force_recheck_available);
    store.record_piece(&torrent_id, 0).expect("record old have");

    let request = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "force-recheck".to_owned(),
        expected_revision: None,
        command: Command::ForceRecheck {
            torrent_id: torrent_id.clone(),
        },
    };
    let response = store.handle_durable(&request).expect("request recheck");
    let checking = store.load_resume(&torrent_id).expect("load checking state");
    let first_generation = checking.verification.requested();
    assert!(checking.verification.is_pending());
    assert_eq!(checking.state, TorrentState::Checking);
    let current_have = checking.have.as_ref().expect("old have remains input");
    assert_eq!(current_have.pieces(), &[true, false, false]);
    assert_eq!(
        store.snapshot().expect("checking snapshot").torrents[0].verified_piece_count,
        0,
        "old have is input only while checking"
    );
    let revision = store.revision().expect("checking revision");
    assert_eq!(
        store.handle_durable(&request).expect("replay recheck"),
        response
    );
    assert_eq!(store.revision().expect("revision after replay"), revision);
    store
        .handle_durable(&RequestEnvelope {
            request_id: "equivalent-pending-recheck".to_owned(),
            ..request.clone()
        })
        .expect("deduplicate equivalent pending request");
    assert_eq!(store.revision().expect("pending revision"), revision);
    assert_eq!(
        store
            .load_resume(&torrent_id)
            .expect("pending generation")
            .verification
            .requested(),
        first_generation
    );

    let replacement = HaveState::from_pieces(
        current_have.torrent_id(),
        current_have.content_fingerprint(),
        vec![false, true, true],
    )
    .expect("replacement have");
    store
        .complete_recheck(&torrent_id, &replacement)
        .expect("complete running recheck");
    let completed = store.load_resume(&torrent_id).expect("load replacement");
    assert_eq!(completed.state, TorrentState::Downloading);
    assert_eq!(
        completed.have.expect("replacement have").pieces(),
        &[false, true, true]
    );

    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pause-before-recheck".to_owned(),
            expected_revision: None,
            command: Command::Pause {
                torrent_id: torrent_id.clone(),
            },
        })
        .expect("pause torrent");
    let (_, second_generation) = store
        .begin_recheck_with_generation(&torrent_id)
        .expect("begin paused recheck");
    assert!(second_generation > first_generation);
    assert!(matches!(
        store.complete_recheck_generation(&torrent_id, first_generation, &replacement),
        Err(StoreError::DurableState(_))
    ));
    assert!(
        store
            .load_resume(&torrent_id)
            .expect("new generation remains pending")
            .verification
            .is_pending()
    );
    store
        .complete_recheck_generation(&torrent_id, second_generation, &replacement)
        .expect("complete paused recheck");
    assert_eq!(
        store.load_resume(&torrent_id).expect("paused result").state,
        TorrentState::Paused
    );
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

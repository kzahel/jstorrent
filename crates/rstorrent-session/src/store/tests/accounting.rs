use std::fs;

use rusqlite::Connection;
use sha1::{Digest, Sha1};

use super::super::{
    MAX_ACCOUNTING_BATCH, MAX_PENDING_PRODUCT_MILESTONES, SessionStore, StoreError,
    TorrentAccounting, TorrentAccountingUpdate, append_product_milestone,
};
use super::support::{
    add_hash_request, added_torrent_id, configured_root, only_torrent_id, test_root,
};
use crate::have::HaveState;
use crate::{CONTROL_VERSION, Command, ProductMilestoneKind, RequestEnvelope, ResponseOutcome};

#[test]
fn product_milestone_outbox_is_ordered_durable_and_acknowledged_by_epoch() {
    let root = test_root("product-outbox");
    let configured = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("open");

    let first_request = add_hash_request("product-add-first", 0x31);
    let first = store.handle_durable(&first_request).expect("add first");
    assert!(matches!(first.outcome, ResponseOutcome::Success { .. }));
    store
        .handle_durable(&add_hash_request("product-add-duplicate", 0x31))
        .expect("reject duplicate without a milestone");
    store
        .handle_durable(&first_request)
        .expect("replay accepted receipt without a milestone");

    let milestones = store
        .pending_product_milestones()
        .expect("read first milestone");
    assert_eq!(milestones.len(), 1);
    assert_eq!(milestones[0].sequence, 1);
    assert_eq!(milestones[0].kind, ProductMilestoneKind::TorrentAdded);
    let source_epoch = milestones[0].source_epoch;
    assert!(matches!(
        store.acknowledge_product_milestones([7; 16], 1),
        Err(StoreError::DurableState(_))
    ));
    assert!(matches!(
        store.acknowledge_product_milestones(source_epoch, 2),
        Err(StoreError::DurableState(_))
    ));
    assert_eq!(
        store
            .acknowledge_product_milestones(source_epoch, 1)
            .expect("acknowledge first milestone"),
        1
    );
    assert!(
        store
            .pending_product_milestones()
            .expect("empty outbox")
            .is_empty()
    );
    drop(store);

    let mut reopened =
        SessionStore::open(&root, "default", &[configured]).expect("reopen product outbox");
    reopened
        .handle_durable(&add_hash_request("product-add-second", 0x32))
        .expect("add second");
    let milestones = reopened
        .pending_product_milestones()
        .expect("read second milestone");
    assert_eq!(milestones.len(), 1);
    assert_eq!(milestones[0].source_epoch, source_epoch);
    assert_eq!(milestones[0].sequence, 2);
    assert_eq!(milestones[0].kind, ProductMilestoneKind::TorrentAdded);

    drop(reopened);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn product_milestone_outbox_drops_only_derived_work_at_its_bound() {
    let maximum = usize::try_from(MAX_PENDING_PRODUCT_MILESTONES).expect("bound fits usize");
    let mut store = SessionStore::open_ephemeral("default", &[]).expect("open ephemeral");
    let transaction = store.connection.transaction().expect("begin outbox fill");
    for _ in 0..maximum {
        assert!(
            append_product_milestone(&transaction, ProductMilestoneKind::TorrentAdded)
                .expect("append bounded milestone")
        );
    }
    assert!(
        !append_product_milestone(&transaction, ProductMilestoneKind::DownloadCompleted)
            .expect("drop over-bound milestone")
    );
    transaction.commit().expect("commit bounded outbox");

    assert_eq!(
        store
            .pending_product_milestones()
            .expect("read bounded outbox")
            .len(),
        maximum
    );
    assert_eq!(
        store
            .dropped_product_milestone_count()
            .expect("read drop count"),
        1
    );
}

#[test]
fn downloaded_completion_emits_once_and_recheck_or_repair_cannot_reemit() {
    let root = test_root("product-completion");
    let configured = configured_root(&root);
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open");
    let mut raw_info = b"d6:lengthi8e4:name6:metric12:piece lengthi4e6:pieces40:".to_vec();
    raw_info.extend_from_slice(&[b'a'; 20]);
    raw_info.extend_from_slice(&[b'b'; 20]);
    raw_info.push(b'e');
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let info_hash = crate::control::encode_info_hash(info_hash);
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "product-completion-add".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{info_hash}"),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add completion source");
    let torrent_id = only_torrent_id(&store);
    let added = store
        .pending_product_milestones()
        .expect("read add milestone");
    store
        .acknowledge_product_milestones(added[0].source_epoch, added[0].sequence)
        .expect("acknowledge add milestone");
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record metadata");

    store
        .record_piece(&torrent_id, 0)
        .expect("record incomplete piece");
    assert!(
        store
            .pending_product_milestones()
            .expect("no early completion")
            .is_empty()
    );
    store
        .record_piece(&torrent_id, 1)
        .expect("record downloaded completion");
    let completed = store
        .pending_product_milestones()
        .expect("read completion milestone");
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].kind, ProductMilestoneKind::DownloadCompleted);
    assert!(
        store
            .load_resume(&torrent_id)
            .expect("completed resume")
            .download_queue_position
            .is_none(),
        "downloaded completion and queue removal must be one transaction"
    );

    store
        .record_piece(&torrent_id, 1)
        .expect("repeat complete evidence");
    assert_eq!(
        store
            .pending_product_milestones()
            .expect("still one completion")
            .len(),
        1
    );
    store
        .acknowledge_product_milestones(completed[0].source_epoch, completed[0].sequence)
        .expect("acknowledge completion");

    store
        .invalidate_pieces(&torrent_id, &[1])
        .expect("invalidate completed piece");
    store
        .record_piece(&torrent_id, 1)
        .expect("repair completed piece");
    let (_, generation) = store
        .begin_recheck_with_generation(&torrent_id)
        .expect("begin completed recheck");
    let complete = store
        .load_resume(&torrent_id)
        .expect("load complete recheck evidence")
        .have
        .expect("complete have state");
    store
        .complete_recheck_generation(&torrent_id, generation, &complete)
        .expect("complete recheck");
    assert!(
        store
            .pending_product_milestones()
            .expect("no repair or recheck milestone")
            .is_empty()
    );

    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn complete_existing_content_adoption_disables_later_completion_counting() {
    let root = test_root("product-completion-adoption");
    let configured = configured_root(&root);
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open");
    let raw_info = b"d6:lengthi4e4:name4:test12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
    let info_hash: [u8; 20] = Sha1::digest(raw_info).into();
    let info_hash = crate::control::encode_info_hash(info_hash);
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "product-adoption-add".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{info_hash}"),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add adoption source");
    let torrent_id = only_torrent_id(&store);
    let added = store
        .pending_product_milestones()
        .expect("read add milestone");
    store
        .acknowledge_product_milestones(added[0].source_epoch, added[0].sequence)
        .expect("acknowledge add milestone");
    store
        .record_metadata(&torrent_id, raw_info)
        .expect("record metadata");
    let (_, generation) = store
        .begin_recheck_with_generation(&torrent_id)
        .expect("begin adoption recheck");
    let empty = store
        .load_resume(&torrent_id)
        .expect("load adoption identity")
        .have
        .expect("empty have state");
    let complete =
        HaveState::from_pieces(empty.torrent_id(), empty.content_fingerprint(), vec![true])
            .expect("complete adopted have state");
    store
        .complete_recheck_generation(&torrent_id, generation, &complete)
        .expect("adopt existing complete data");
    store
        .invalidate_pieces(&torrent_id, &[0])
        .expect("invalidate adopted piece");
    store
        .record_piece(&torrent_id, 0)
        .expect("repair adopted piece");
    assert!(
        store
            .pending_product_milestones()
            .expect("adoption never counts as a downloaded completion")
            .is_empty()
    );

    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn schema_23_accounting_batches_are_exact_monotonic_and_bounded() {
    let root = test_root("schema-23-accounting");
    let configured = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).unwrap();
    let added = store
        .handle_durable(&add_hash_request("add-accounting-target", 8))
        .unwrap();
    let torrent_id = added_torrent_id(&added);
    let durable_id = store.load_resume(&torrent_id).unwrap().torrent_id;
    assert_eq!(
        store.load_resume(&torrent_id).unwrap().accounting,
        TorrentAccounting::default()
    );

    let accounting = TorrentAccounting {
        total_uploaded: 8_192,
        total_downloaded: 4_096,
        active_seconds: 60,
        finished_seconds: 40,
        seeding_seconds: 30,
        tracker_complete: Some(u32::MAX),
        tracker_incomplete: None,
    };
    store
        .replace_accounting_batch(&[TorrentAccountingUpdate {
            torrent_id: durable_id,
            accounting,
        }])
        .unwrap();
    assert_eq!(
        store.load_resume(&torrent_id).unwrap().accounting,
        accounting
    );

    let regression = TorrentAccounting {
        total_uploaded: accounting.total_uploaded - 1,
        ..accounting
    };
    assert!(
        store
            .replace_accounting_batch(&[TorrentAccountingUpdate {
                torrent_id: durable_id,
                accounting: regression,
            }])
            .is_err()
    );
    assert_eq!(
        store.load_resume(&torrent_id).unwrap().accounting,
        accounting
    );

    let malformed = TorrentAccounting {
        active_seconds: 1,
        finished_seconds: 2,
        ..accounting
    };
    assert!(
        store
            .replace_accounting_batch(&[TorrentAccountingUpdate {
                torrent_id: durable_id,
                accounting: malformed,
            }])
            .is_err()
    );
    let oversized = vec![
        TorrentAccountingUpdate {
            torrent_id: durable_id,
            accounting,
        };
        MAX_ACCOUNTING_BATCH + 1
    ];
    assert!(matches!(
        store.replace_accounting_batch(&oversized),
        Err(StoreError::ResourceLimit { .. })
    ));

    let database_path = store.database_path().unwrap().to_owned();
    drop(store);
    let reopened = SessionStore::open(&root, "default", std::slice::from_ref(&configured)).unwrap();
    assert_eq!(
        reopened.load_resume(&torrent_id).unwrap().accounting,
        accounting
    );
    drop(reopened);

    let connection = Connection::open(database_path).unwrap();
    connection
        .pragma_update(None, "ignore_check_constraints", true)
        .unwrap();
    connection
        .execute(
            "UPDATE torrents SET active_seconds = 1, finished_seconds = 2",
            [],
        )
        .unwrap();
    drop(connection);
    let corrupt = SessionStore::open(&root, "default", &[configured]).unwrap();
    assert!(matches!(
        corrupt.load_resume(&torrent_id),
        Err(StoreError::DurableState(_))
    ));
    drop(corrupt);
    fs::remove_dir_all(root).unwrap();
}

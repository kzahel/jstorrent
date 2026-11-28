use std::fs;

use rstorrent_protocol::identity::V2InfoHash;
use rstorrent_protocol::magnet::Magnet;
use rstorrent_protocol::merkle::file_root_from_data;
use rstorrent_protocol::metainfo::EXPLICIT_IMPORT_METAINFO_LIMITS;
use sha1::{Digest, Sha1};
use sha2::Sha256;

use super::super::{
    PendingReconciliation, SessionStore, StoreError, StoredTrackerSource, StoredTrackerTransport,
};
use super::support::{
    added_torrent_id, configured_root, export_request, only_torrent_id, test_root,
    torrent_bytes_request, torrent_source,
};
use crate::have::HaveState;
use crate::{
    CONTROL_VERSION, Command, ErrorCode, FilePriority, MagnetExportSource, RequestEnvelope,
    ResponseOutcome, TorrentState,
};

fn hybrid_raw_info() -> Vec<u8> {
    fn bstr(output: &mut Vec<u8>, value: &[u8]) {
        output.extend_from_slice(value.len().to_string().as_bytes());
        output.push(b':');
        output.extend_from_slice(value);
    }
    let roots = [
        file_root_from_data(&[1]).expect("first root"),
        file_root_from_data(&[2]).expect("second root"),
    ];
    let mut tree = vec![b'd'];
    for (name, root) in [(b'a', roots[0]), (b'b', roots[1])] {
        bstr(&mut tree, &[name]);
        tree.extend_from_slice(b"d0:d6:lengthi1e11:pieces root32:");
        tree.extend_from_slice(&root);
        tree.extend_from_slice(b"ee");
    }
    tree.push(b'e');
    let mut info = b"d9:file tree".to_vec();
    info.extend_from_slice(&tree);
    info.extend_from_slice(
        concat!(
            "5:filesl",
            "d6:lengthi1e4:pathl1:aee",
            "d4:attr1:p6:lengthi16383ee",
            "d6:lengthi1e4:pathl1:bee",
            "e12:meta versioni2e4:name4:root12:piece lengthi16384e",
            "6:pieces40:"
        )
        .as_bytes(),
    );
    info.extend_from_slice(&[7; 40]);
    info.push(b'e');
    info
}

#[test]
fn canonical_magnet_preserves_supported_discovery_sources() {
    let parsed = rstorrent_protocol::magnet::Magnet::parse(
        "magnet:?xt=urn:btih:000102030405060708090a0b0c0d0e0f10111213\
         &dn=Source+display+name\
         &x.pe=[::1]:6881\
         &tr=UDP%3A%2F%2FTRACKER.EXAMPLE%3A6969%2Fannounce\
         &tr=udp%3A%2F%2F%5B2001%3Adb8%3A%3A1%5D%3A80\
         &tr=https%3A%2F%2Ftracker.example%2Fsecret%3Fpasskey%3Dabc%26x%3D1",
    )
    .expect("parse magnet");

    assert_eq!(
        super::super::canonical_magnet(&parsed),
        "magnet:?xt=urn:btih:000102030405060708090a0b0c0d0e0f10111213\
         &dn=Source%20display%20name\
         &x.pe=[::1]:6881\
         &tr=UDP%3A%2F%2FTRACKER.EXAMPLE%3A6969%2Fannounce\
         &tr=udp%3A%2F%2F%5B2001%3Adb8%3A%3A1%5D%3A80\
         &tr=https%3A%2F%2Ftracker.example%2Fsecret%3Fpasskey%3Dabc%26x%3D1"
    );

    let dual = rstorrent_protocol::magnet::Magnet::parse(&format!(
        "magnet:?xt=urn:btmh:1220{}&xt=urn:btih:000102030405060708090a0b0c0d0e0f10111213",
        "aa".repeat(32)
    ))
    .expect("dual-topic magnet");
    assert_eq!(
        super::super::canonical_magnet(&dual),
        format!(
            "magnet:?xt=urn:btih:000102030405060708090a0b0c0d0e0f10111213&xt=urn:btmh:1220{}",
            "aa".repeat(32)
        )
    );
}

#[test]
fn dual_topic_magnet_reserves_both_full_aliases_for_one_owner() {
    let root = test_root("dual-topic-aliases");
    let configured = configured_root(&root);
    let source = format!(
        "magnet:?xt=urn:btih:000102030405060708090a0b0c0d0e0f10111213&xt=urn:btmh:1220{}",
        "aa".repeat(32)
    );
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open");
    let added = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-dual-topic".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: source.clone(),
                storage_root: "downloads".to_owned(),
                start_content: false,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add dual-topic magnet");
    let torrent_id = added_torrent_id(&added);
    let owner = super::super::decode_torrent_id(&torrent_id).expect("owner id");
    let hashes = super::super::read_info_hashes(&store.connection, &owner).expect("aliases");
    assert!(hashes.is_hybrid());
    assert_eq!(hashes.v2_hash(), Some(V2InfoHash::new([0xaa; 32])));
    let (export, _) = store
        .export_base_magnet(&torrent_id)
        .expect("hybrid export");
    assert_eq!(export.magnet, source);
}

#[test]
fn hybrid_metadata_reconciles_provisional_aliases_into_first_owner() {
    let root = test_root("hybrid-reconciliation");
    let configured = configured_root(&root);
    let raw_info = hybrid_raw_info();
    let v1 = super::super::encode_hex(&Sha1::digest(&raw_info));
    let v2 = super::super::encode_hex(&Sha256::digest(&raw_info));
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open");
    let mut add = |request_id: &str, magnet: String| {
        let response = store
            .handle_durable(&RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: request_id.to_owned(),
                expected_revision: None,
                command: Command::AddMagnet {
                    magnet,
                    storage_root: "downloads".to_owned(),
                    start_content: true,
                    await_file_selection: false,
                    skip_files: Vec::new(),
                },
            })
            .expect("add provisional magnet");
        added_torrent_id(&response)
    };
    let first = add(
        "add-v1-provisional",
        format!(
            "magnet:?xt=urn:btih:{v1}&x.pe=127.0.0.1:6001&tr=http%3A%2F%2Fone.example%2Fannounce&so=0"
        ),
    );
    let second = add(
        "add-v2-provisional",
        format!(
            "magnet:?xt=urn:btmh:1220{v2}&x.pe=127.0.0.1:6002&tr=http%3A%2F%2Ftwo.example%2Fannounce&so=1"
        ),
    );
    let error = store
        .record_metadata(&second, &raw_info)
        .expect_err("later owner stops after committing reconciliation");
    assert!(matches!(
        error,
        StoreError::Reconciled {
            ref winner,
            ref loser,
        } if winner == &first && loser == &second
    ));
    let snapshot = store.snapshot().expect("reconciled snapshot");
    assert_eq!(snapshot.torrents.len(), 1);
    assert_eq!(snapshot.torrents[0].torrent_id, first);
    let winner = super::super::decode_torrent_id(&first).expect("winner id");
    assert!(
        super::super::read_info_hashes(&store.connection, &winner)
            .expect("winner aliases")
            .is_hybrid()
    );
    let resume = store.load_resume(&first).expect("winner resume");
    assert_eq!(resume.raw_info.as_deref(), Some(raw_info.as_slice()));
    assert_eq!(resume.skip_files, vec![1]);
    let tracker_count: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM torrent_trackers WHERE torrent_id = ?1",
            [winner.as_bytes().as_slice()],
            |row| row.get(0),
        )
        .unwrap();
    let hint_count: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM torrent_peer_hints WHERE torrent_id = ?1",
            [winner.as_bytes().as_slice()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!((tracker_count, hint_count), (2, 2));
    assert_eq!(
        store.take_pending_reconciliations(),
        [PendingReconciliation {
            winner: first,
            loser: second,
        }]
    );
}

#[test]
fn first_provisional_owner_can_complete_hybrid_reconciliation() {
    let root = test_root("hybrid-reconciliation-first-completes");
    let configured = configured_root(&root);
    let raw_info = hybrid_raw_info();
    let v1 = super::super::encode_hex(&Sha1::digest(&raw_info));
    let v2 = super::super::encode_hex(&Sha256::digest(&raw_info));
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open");
    let mut add = |request_id: &str, magnet: String| {
        let response = store
            .handle_durable(&RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: request_id.to_owned(),
                expected_revision: None,
                command: Command::AddMagnet {
                    magnet,
                    storage_root: "downloads".to_owned(),
                    start_content: true,
                    await_file_selection: false,
                    skip_files: Vec::new(),
                },
            })
            .expect("add provisional magnet");
        added_torrent_id(&response)
    };
    let first = add("first-v1", format!("magnet:?xt=urn:btih:{v1}"));
    let second = add("second-v2", format!("magnet:?xt=urn:btmh:1220{v2}"));
    store
        .record_metadata(&first, &raw_info)
        .expect("first owner records authenticated metadata");
    assert!(store.record_metadata(&second, &raw_info).is_err());
    assert_eq!(only_torrent_id(&store), first);
    assert_eq!(
        store.take_pending_reconciliations(),
        [PendingReconciliation {
            winner: first,
            loser: second,
        }]
    );
}

#[test]
fn v2_only_hybrid_metadata_expands_aliases_for_same_owner() {
    let root = test_root("hybrid-v2-owner-expansion");
    let configured = configured_root(&root);
    let raw_info = hybrid_raw_info();
    let v2 = super::super::encode_hex(&Sha256::digest(&raw_info));
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open");
    let added = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-v2-hybrid-owner".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btmh:1220{v2}&so=0"),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add v2 provisional owner");
    let torrent_id = added_torrent_id(&added);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("expand authenticated hybrid aliases");
    let resume = store.load_resume(&torrent_id).expect("load hybrid owner");
    assert!(resume.info_hashes.is_hybrid());
    assert_eq!(resume.raw_info.as_deref(), Some(raw_info.as_slice()));
    assert_eq!(resume.skip_files, vec![1]);
}

#[test]
fn tracker_only_magnet_survives_catalog_reopen() {
    let root = test_root("tracker-magnet");
    let configured = configured_root(&root);
    let source = "magnet:?xt=urn:btih:000102030405060708090a0b0c0d0e0f10111213\
         &tr=UDP%3A%2F%2FTRACKER.EXAMPLE%3A6969%2Fannounce\
         &tr=https%3A%2F%2Ftracker.example%2Fannounce%3Fpasskey%3Dabc";
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("open");
    let added = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-tracker-only".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: source.to_owned(),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("persist tracker-only source");
    let torrent_id = added_torrent_id(&added);
    drop(store);

    let reopened = SessionStore::open(&root, "default", &[configured]).expect("reopen");
    let resume = reopened
        .load_resume(&torrent_id)
        .expect("load resumed source");
    assert_eq!(
        resume.magnet,
        "magnet:?xt=urn:btih:000102030405060708090a0b0c0d0e0f10111213\
         &tr=UDP%3A%2F%2FTRACKER.EXAMPLE%3A6969%2Fannounce\
         &tr=https%3A%2F%2Ftracker.example%2Fannounce%3Fpasskey%3Dabc"
    );
    assert_eq!(resume.trackers.len(), 2);
    assert_eq!(resume.trackers[0].transport, StoredTrackerTransport::Udp);
    assert_eq!(resume.trackers[1].transport, StoredTrackerTransport::Https);
    assert_eq!(
        resume.trackers[1].url,
        "https://tracker.example/announce?passkey=abc"
    );
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn torrent_bytes_are_atomic_exact_replayable_and_restartable() {
    let root = test_root("torrent-bytes");
    let configured = configured_root(&root);
    let source = torrent_source();
    let projection = rstorrent_protocol::metainfo::Metainfo::project_bytes_with_limits(
        &source,
        rstorrent_protocol::metainfo::EXPLICIT_IMPORT_METAINFO_LIMITS,
    )
    .expect("fixture metainfo");
    let info_hash = crate::control::encode_info_hash(projection.metainfo.info_hash);
    let raw_info = source[projection.info_span.clone()].to_vec();
    let request = torrent_bytes_request("add-torrent-bytes", &source);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("open");

    let accepted = store
        .handle_torrent_bytes(&request, source.clone())
        .expect("accept source bytes");
    assert!(matches!(accepted.outcome, ResponseOutcome::Success { .. }));
    assert_eq!(accepted.revision, "1");
    let torrent_id = added_torrent_id(&accepted);
    let stored_receipt: String = store
        .connection
        .query_row(
            "SELECT request_json FROM request_receipts WHERE request_id = ?1",
            [&request.request_id],
            |row| row.get(0),
        )
        .expect("inspect byte-intake receipt");
    let legacy_receipt = serde_json::to_string(&serde_json::json!({
        "operation": "add_torrent_bytes",
        "request": {
            "version": request.version,
            "request_id": request.request_id,
            "storage_root": request.storage_root,
            "start_content": request.start_content,
            "await_file_selection": request.await_file_selection,
            "selection": request.selection,
            "source_length": request.source_length,
            "source_sha256": super::super::encode_digest(&Sha256::digest(&source)),
        },
    }))
    .expect("encode legacy receipt shape");
    assert_eq!(stored_receipt, legacy_receipt);
    assert_eq!(
        store
            .handle_torrent_bytes(&request, source.clone())
            .expect("replay source bytes"),
        accepted
    );
    let resume = store.load_resume(&torrent_id).expect("load imported row");
    assert_eq!(resume.raw_info.as_deref(), Some(raw_info.as_slice()));
    assert_eq!(resume.state, TorrentState::Paused);
    assert!(!resume.desired_running);
    assert_eq!(resume.magnet, format!("magnet:?xt=urn:btih:{info_hash}"));
    assert_eq!(resume.trackers.len(), 1);
    assert_eq!(resume.trackers[0].tier, 0);
    assert_eq!(resume.trackers[0].position, 0);
    assert_eq!(resume.trackers[0].transport, StoredTrackerTransport::Udp);
    assert_eq!(resume.trackers[0].source, StoredTrackerSource::Metainfo);
    let (kind, fidelity, exact_source, digest): (String, String, Vec<u8>, Vec<u8>) = store
        .connection
        .query_row(
            "SELECT kind, fidelity, metainfo, sha256
             FROM torrent_source WHERE torrent_id = ?1",
            [super::super::decode_torrent_id(&torrent_id)
                .expect("owner")
                .as_bytes()
                .as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("inspect exact source");
    assert_eq!((kind.as_str(), fidelity.as_str()), ("metainfo", "verbatim"));
    assert_eq!(exact_source, source);
    assert_eq!(digest, Sha256::digest(&source).as_slice());
    let tracker: (String, String, String) = store
        .connection
        .query_row(
            "SELECT url, transport, source FROM torrent_trackers
             WHERE torrent_id = ?1",
            [super::super::decode_torrent_id(&torrent_id)
                .expect("owner")
                .as_bytes()
                .as_slice()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("inspect projected tracker");
    assert_eq!(
        tracker,
        (
            "udp://tracker.example:6969/passkey".to_owned(),
            "udp".to_owned(),
            "metainfo".to_owned(),
        )
    );
    drop(store);

    let reopened = SessionStore::open(&root, "default", &[configured]).expect("reopen");
    let reopened_resume = reopened
        .load_resume(&torrent_id)
        .expect("restart imported row");
    assert_eq!(
        reopened_resume.raw_info.as_deref(),
        Some(raw_info.as_slice())
    );
    assert_eq!(reopened_resume.trackers, resume.trackers);
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn torrent_bytes_reject_length_conflict_duplicate_and_stale_without_mutation() {
    let root = test_root("torrent-bytes-errors");
    let configured = configured_root(&root);
    let source = torrent_source();
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("open");

    let mut mismatch = torrent_bytes_request("mismatch", &source);
    mismatch.source_length += 1;
    let rejected = store
        .handle_torrent_bytes(&mismatch, source.clone())
        .expect("reject length mismatch");
    assert!(matches!(
        rejected.outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::InvalidRequest,
                ..
            }
        }
    ));
    assert_eq!(store.revision().expect("unchanged revision"), 0);
    assert!(
        store
            .snapshot()
            .expect("empty snapshot")
            .torrents
            .is_empty()
    );

    let request = torrent_bytes_request("shared-id", &source);
    store
        .handle_torrent_bytes(&request, source.clone())
        .expect("accept first source");
    let mut conflict = request.clone();
    conflict.start_content = true;
    let conflicted = store
        .handle_torrent_bytes(&conflict, source.clone())
        .expect("request conflict");
    assert!(matches!(
        conflicted.outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::RequestConflict,
                ..
            }
        }
    ));
    let mut changed_source = source.clone();
    let comment = changed_source
        .windows(b"preserve me exact".len())
        .position(|window| window == b"preserve me exact")
        .expect("fixture comment");
    changed_source[comment] = b'P';
    let source_conflicted = store
        .handle_torrent_bytes(&request, changed_source)
        .expect("source bytes conflict");
    assert!(matches!(
        source_conflicted.outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::RequestConflict,
                ..
            }
        }
    ));
    let duplicate = store
        .handle_torrent_bytes(
            &torrent_bytes_request("duplicate-source", &source),
            source.clone(),
        )
        .expect("duplicate response");
    assert!(matches!(duplicate.outcome, ResponseOutcome::Success { .. }));
    assert!(matches!(
        duplicate.result,
        Some(crate::CommandResult::AddTorrent {
            result: crate::AddTorrentResult {
                disposition: crate::AddTorrentDisposition::AlreadyPresent,
                ..
            }
        })
    ));
    let mut stale = torrent_bytes_request("stale-source", &source);
    stale.expected_revision = Some("0".to_owned());
    let stale = store
        .handle_torrent_bytes(&stale, source.clone())
        .expect("stale response");
    assert!(matches!(
        stale.outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::StaleRevision,
                ..
            }
        }
    ));
    assert_eq!(store.revision().expect("one accepted revision"), 1);
    assert_eq!(store.snapshot().expect("one torrent").torrents.len(), 1);
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

fn pure_v2_torrent_source() -> Vec<u8> {
    let root: [u8; 32] = Sha256::digest(b"x").into();
    let mut info = b"d9:file treed1:ad0:d6:lengthi1e11:pieces root32:".to_vec();
    info.extend_from_slice(&root);
    info.extend_from_slice(b"eee12:meta versioni2e4:name4:root12:piece lengthi16384ee");
    let mut source = b"d4:info".to_vec();
    source.extend_from_slice(&info);
    source.extend_from_slice(b"12:piece layersdee");
    source
}

#[test]
fn pure_v2_magnet_metadata_export_and_restart_keep_full_identity() {
    let root = test_root("pure-v2-magnet");
    let configured = configured_root(&root);
    let source = pure_v2_torrent_source();
    let projection = rstorrent_protocol::content::TorrentContentProjection::from_bytes_with_limits(
        &source,
        EXPLICIT_IMPORT_METAINFO_LIMITS,
    )
    .expect("fixture pure-v2 metainfo");
    let raw_info = source[projection.info_span].to_vec();
    let identity = projection
        .content
        .info_hashes()
        .v2_hash()
        .expect("pure-v2 identity");
    let exact_source = format!(
        "magnet:?dn=Exact&xt=urn:btmh:1220{}&x.pe=127.0.0.1:49001&so=0\
         &tr=udp%3A%2F%2Ftracker.example%3A6969%2Fannounce",
        identity.to_string().to_uppercase()
    );
    let add = |request_id: &str, magnet: String| RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: request_id.to_owned(),
        expected_revision: None,
        command: Command::AddMagnet {
            magnet,
            storage_root: "downloads".to_owned(),
            start_content: false,
            await_file_selection: false,
            skip_files: Vec::new(),
        },
    };
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("open");
    let added = store
        .handle_durable(&add("add-v2-magnet", exact_source.clone()))
        .expect("add pure-v2 magnet");
    let torrent_id = added_torrent_id(&added);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record SHA-256 authenticated v2 info");

    let resume = store.load_resume(&torrent_id).expect("load v2 magnet");
    assert_eq!(resume.info_hashes.v1_hash(), None);
    assert_eq!(resume.info_hashes.v2_hash(), Some(identity));
    assert_eq!(resume.raw_info.as_deref(), Some(raw_info.as_slice()));
    assert_eq!(
        resume.have.as_ref().map(HaveState::pieces),
        Some([false].as_slice())
    );
    assert_eq!(resume.skip_files, Vec::<u32>::new());
    assert_eq!(
        resume.magnet,
        super::super::canonical_magnet(&Magnet::parse(&exact_source).unwrap())
    );

    let revision = store.revision().expect("revision after metadata");
    let duplicate = store
        .handle_durable(&add(
            "duplicate-v2-magnet",
            format!("magnet:?xt=urn:btmh:1220{identity}"),
        ))
        .expect("deduplicate full v2 identity");
    assert_eq!(added_torrent_id(&duplicate), torrent_id);
    assert_eq!(store.revision().expect("unchanged revision"), revision);

    let exported = store
        .handle_durable(&export_request("export-v2-verbatim", &torrent_id))
        .expect("export v2 source");
    let result = match exported.result.expect("export result") {
        crate::CommandResult::ExportMagnet { result } => result,
        crate::CommandResult::AddTorrent { .. } => panic!("unexpected add result"),
    };
    assert_eq!(result.magnet, exact_source);
    assert_eq!(result.source, MagnetExportSource::Verbatim);

    store
        .connection
        .execute(
            "UPDATE torrent_source SET sha256 = zeroblob(32) WHERE torrent_id = ?1",
            [super::super::decode_torrent_id(&torrent_id)
                .expect("owner")
                .as_bytes()
                .as_slice()],
        )
        .expect("invalidate retained source");
    let fallback = store
        .handle_durable(&export_request("export-v2-fallback", &torrent_id))
        .expect("synthesize v2 magnet");
    let result = match fallback.result.expect("fallback result") {
        crate::CommandResult::ExportMagnet { result } => result,
        crate::CommandResult::AddTorrent { .. } => panic!("unexpected add result"),
    };
    assert_eq!(result.source, MagnetExportSource::Synthesized);
    assert!(
        result
            .magnet
            .starts_with(&format!("magnet:?xt=urn:btmh:1220{identity}&dn=root"))
    );

    drop(store);
    let reopened = SessionStore::open(&root, "default", &[configured]).expect("reopen");
    let resumed = reopened.load_resume(&torrent_id).expect("resume v2 magnet");
    assert_eq!(resumed.info_hashes.v2_hash(), Some(identity));
    assert_eq!(resumed.raw_info, Some(raw_info));
    drop(reopened);
    fs::remove_dir_all(root).expect("remove profile");
}

#[test]
fn pure_v2_bytes_are_full_identity_deduplicated_and_restartable() {
    let root = test_root("pure-v2-torrent-bytes");
    let configured = configured_root(&root);
    let source = pure_v2_torrent_source();
    let projection = rstorrent_protocol::content::TorrentContentProjection::from_bytes_with_limits(
        &source,
        EXPLICIT_IMPORT_METAINFO_LIMITS,
    )
    .expect("fixture pure-v2 metainfo");
    let raw_info = source[projection.info_span.clone()].to_vec();
    let expected_v2 = projection
        .content
        .info_hashes()
        .v2_hash()
        .expect("v2 identity");
    let request = torrent_bytes_request("add-pure-v2", &source);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("open");

    let added = store
        .handle_torrent_bytes(&request, source.clone())
        .expect("accept pure-v2 source");
    assert!(matches!(added.outcome, ResponseOutcome::Success { .. }));
    let torrent_id = added_torrent_id(&added);
    let resume = store.load_resume(&torrent_id).expect("load v2 resume");
    assert_eq!(resume.info_hashes.v1_hash(), None);
    assert_eq!(resume.info_hashes.v2_hash(), Some(expected_v2));
    assert_eq!(resume.raw_info, Some(raw_info));
    assert_eq!(resume.metainfo_source.as_deref(), Some(source.as_slice()));
    assert_eq!(
        resume.have.as_ref().map(|have| have.pieces()),
        Some([false].as_slice())
    );
    assert_eq!(
        resume.magnet,
        format!("magnet:?xt=urn:btmh:1220{expected_v2}")
    );
    assert_eq!(resume.state, TorrentState::Paused);

    for (request_id, priority) in [
        ("skip-pure-v2-file", FilePriority::Skip),
        ("restore-pure-v2-file", FilePriority::Normal),
    ] {
        store
            .handle_durable(&RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: request_id.to_owned(),
                expected_revision: None,
                command: Command::SetFilePriority {
                    torrent_id: torrent_id.clone(),
                    file_indices: vec![0],
                    priority,
                },
            })
            .expect("change pure-v2 file priority");
        assert_eq!(
            store
                .load_resume(&torrent_id)
                .expect("load pure-v2 selection")
                .skip_files,
            if priority == FilePriority::Skip {
                vec![0]
            } else {
                Vec::new()
            }
        );
    }

    let selection_revision = store.revision().expect("selection revision");
    let duplicate = store
        .handle_torrent_bytes(
            &torrent_bytes_request("duplicate-pure-v2", &source),
            source.clone(),
        )
        .expect("deduplicate pure-v2 source");
    let duplicate_id = added_torrent_id(&duplicate);
    assert_eq!(duplicate_id, torrent_id);
    assert_eq!(duplicate.revision, selection_revision.to_string());

    store
        .record_piece(&torrent_id, 0)
        .expect("record pure-v2 piece");
    let reset = store
        .reset_have_from_metadata(&torrent_id)
        .expect("reset pure-v2 have from retained source");
    assert_eq!(reset.pieces(), &[false]);

    drop(store);
    let reopened = SessionStore::open(&root, "default", &[configured]).expect("reopen");
    let resumed = reopened
        .load_resume(&torrent_id)
        .expect("resume after reopen");
    assert_eq!(resumed.metainfo_source, Some(source));
    assert_eq!(resumed.info_hashes.v2_hash(), Some(expected_v2));
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test profile");
}

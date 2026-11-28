use std::fs;
use std::net::{Ipv4Addr, SocketAddrV4};

use rstorrent_protocol::magnet::{MAX_MAGNET_LENGTH, MAX_TRACKERS, Magnet};
use rstorrent_protocol::metainfo::{EXPLICIT_IMPORT_METAINFO_LIMITS, Metainfo};
use rusqlite::params;
use sha1::{Digest, Sha1};

use super::super::{
    MAX_FILE_SELECTION_ENTRIES, SessionStore, StoredTracker, StoredTrackerSource,
    StoredTrackerTransport, synthesize_magnet_export,
};
use super::support::{
    added_torrent_id, configured_root, export_request, test_root, torrent_bytes_request,
};
use crate::share_peer_hints::ShareEndpointFacts;
use crate::{
    CONTROL_VERSION, Command, ErrorCode, MagnetExportOptions, MagnetExportSource, MagnetPeerHint,
    MagnetPeerHintOmission, MagnetPeerHintScope, RequestEnvelope, ResponseOutcome,
};

#[test]
fn magnet_export_preserves_verified_source_and_falls_back_after_corruption() {
    let root = test_root("magnet-export-source");
    let configured = configured_root(&root);
    let source = "magnet:?dn=Original%20Name&ws=https%3A%2F%2Fseed.example%2Ffile\
         &tr=udp%3A%2F%2Ftracker.example%3A6969%2Fannounce\
         &xt=urn:btih:000102030405060708090A0B0C0D0E0F10111213&xl=4096";
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open");
    let added = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-export-source".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: source.to_owned(),
                storage_root: "downloads".to_owned(),
                start_content: false,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add exact source");
    assert_eq!(added.revision, "1");
    let torrent_id = added_torrent_id(&added);
    let resume = store.load_resume(&torrent_id).expect("load named source");
    let operational = Magnet::parse(&resume.magnet).expect("parse operational magnet");
    assert_eq!(operational.display_name.as_deref(), Some("Original Name"));
    assert_eq!(operational.exact_length, Some(4096));

    let owner = super::super::decode_torrent_id(&torrent_id).expect("owner");
    store
        .connection
        .execute(
            "UPDATE torrents SET magnet = ?2 WHERE torrent_id = ?1",
            params![
                owner.as_bytes().as_slice(),
                "magnet:?xt=urn:btih:000102030405060708090a0b0c0d0e0f10111213\
                 &tr=udp%3A%2F%2Ftracker.example%3A6969%2Fannounce"
            ],
        )
        .expect("simulate older operational magnet");
    let recovered = store
        .load_resume(&torrent_id)
        .expect("recover retained source name");
    let recovered = Magnet::parse(&recovered.magnet).expect("parse recovered magnet");
    assert_eq!(recovered.display_name.as_deref(), Some("Original Name"));
    assert_eq!(recovered.exact_length, Some(4096));

    let export = store
        .handle_durable(&export_request("export-verbatim", &torrent_id))
        .expect("export exact source");
    assert_eq!(export.revision, "1");
    let result = match export.result.expect("export result") {
        crate::CommandResult::ExportMagnet { result } => result,
        crate::CommandResult::AddTorrent { .. } => panic!("unexpected add result"),
    };
    assert_eq!(result.magnet, source);
    assert_eq!(result.source, MagnetExportSource::Verbatim);
    assert_eq!(result.omitted_tracker_count, 0);

    store
        .connection
        .execute(
            "UPDATE torrent_source SET fidelity = 'canonicalized' WHERE torrent_id = ?1",
            [owner.as_bytes().as_slice()],
        )
        .expect("mark source as migrated canonical text");
    let canonicalized = store
        .handle_durable(&export_request("export-canonicalized", &torrent_id))
        .expect("export canonicalized source");
    let result = match canonicalized.result.expect("canonicalized result") {
        crate::CommandResult::ExportMagnet { result } => result,
        crate::CommandResult::AddTorrent { .. } => panic!("unexpected add result"),
    };
    assert_eq!(result.magnet, source);
    assert_eq!(result.source, MagnetExportSource::Canonicalized);

    store
        .connection
        .execute(
            "UPDATE torrent_source SET sha256 = zeroblob(32) WHERE torrent_id = ?1",
            [owner.as_bytes().as_slice()],
        )
        .expect("corrupt retained source digest");
    let fallback = store
        .handle_durable(&export_request("export-fallback", &torrent_id))
        .expect("fall back from corrupt source");
    assert_eq!(fallback.revision, "1");
    let result = match fallback.result.expect("fallback result") {
        crate::CommandResult::ExportMagnet { result } => result,
        crate::CommandResult::AddTorrent { .. } => panic!("unexpected add result"),
    };
    assert_eq!(result.source, MagnetExportSource::Synthesized);
    assert_eq!(
        result.magnet,
        "magnet:?xt=urn:btih:000102030405060708090a0b0c0d0e0f10111213\
         &tr=udp%3A%2F%2Ftracker.example%3A6969%2Fannounce"
    );
    assert_eq!(result.omitted_tracker_count, 0);

    let missing = store
        .handle_durable(&export_request(
            "export-missing",
            "t1-ffffffffffffffffffffffffffffffff",
        ))
        .expect("return typed missing result");
    assert!(matches!(
        missing.outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::UnknownTorrent,
                ..
            }
        }
    ));
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn metainfo_export_synthesizes_verified_name_and_ordered_trackers() {
    let root = test_root("metainfo-magnet-export");
    let configured = configured_root(&root);
    let source = rich_torrent_source();
    let projection = Metainfo::project_bytes_with_limits(&source, EXPLICIT_IMPORT_METAINFO_LIMITS)
        .expect("project rich metainfo");
    let info_hash = crate::control::encode_info_hash(projection.metainfo.info_hash);
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open");
    let added = store
        .handle_torrent_bytes(&torrent_bytes_request("add-rich-metainfo", &source), source)
        .expect("add rich metainfo");
    let torrent_id = added_torrent_id(&added);
    let export = store
        .handle_durable(&export_request("export-rich-metainfo", &torrent_id))
        .expect("export synthesized magnet");
    assert_eq!(export.revision, added.revision);
    let result = match export.result.expect("export result") {
        crate::CommandResult::ExportMagnet { result } => result,
        crate::CommandResult::AddTorrent { .. } => panic!("unexpected add result"),
    };
    assert_eq!(result.source, MagnetExportSource::Synthesized);
    assert_eq!(result.omitted_tracker_count, 0);
    assert_eq!(
        result.magnet,
        format!(
            "magnet:?xt=urn:btih:{info_hash}\
             &dn=Test%20%26%20Stuff\
             &tr=udp%3A%2F%2Ftracker.example%3A6969%2Fannounce\
             &tr=https%3A%2F%2Fbackup.example%2Fannounce%3Fkey%3Dabc"
        )
    );
    assert_eq!(
        Magnet::parse(&result.magnet)
            .expect("parse synthesized magnet")
            .trackers
            .len(),
        2
    );
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn synthesized_magnet_reports_count_and_length_omissions() {
    let tracker = |position: u32, url: String| StoredTracker {
        tier: 0,
        position,
        url,
        transport: StoredTrackerTransport::Udp,
        source: StoredTrackerSource::Metainfo,
    };
    let count_trackers = (0..MAX_TRACKERS + 2)
        .map(|index| {
            tracker(
                index as u32,
                format!("udp://tracker-{index}.example:80/announce"),
            )
        })
        .collect::<Vec<_>>();
    let count_bounded = synthesize_magnet_export([7; 20], None, &count_trackers);
    assert_eq!(count_bounded.omitted_tracker_count, 2);
    assert_eq!(
        Magnet::parse(&count_bounded.magnet)
            .expect("parse count-bounded magnet")
            .trackers
            .len(),
        MAX_TRACKERS
    );

    let large_token = "%".repeat(1_900);
    let mut length_trackers = (0..3)
        .map(|index| {
            tracker(
                index,
                format!("https://large-{index}.example/announce?token={large_token}"),
            )
        })
        .collect::<Vec<_>>();
    let short = "udp://short.example:80/announce";
    length_trackers.push(tracker(3, short.to_owned()));
    let length_bounded = synthesize_magnet_export([8; 20], Some("Bounded"), &length_trackers);
    assert!(length_bounded.magnet.len() <= MAX_MAGNET_LENGTH);
    assert_eq!(length_bounded.omitted_tracker_count, 1);
    assert!(
        length_bounded
            .magnet
            .ends_with("&tr=udp%3A%2F%2Fshort.example%3A80%2Fannounce")
    );
    assert_eq!(
        Magnet::parse(&length_bounded.magnet)
            .expect("parse length-bounded magnet")
            .trackers
            .len(),
        3
    );
}

fn rich_torrent_source() -> Vec<u8> {
    let primary = "udp://tracker.example:6969/announce";
    let backup = "https://backup.example/announce?key=abc";
    let name = "Test & Stuff";
    let info = format!(
        "d6:lengthi4e4:name{}:{name}12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae",
        name.len()
    );
    format!(
        "d13:announce-listll{}:{primary}el{}:{backup}ee4:info{info}e",
        primary.len(),
        backup.len()
    )
    .into_bytes()
}

fn share_request(
    request_id: &str,
    torrent_id: &str,
    options: MagnetExportOptions,
) -> RequestEnvelope {
    RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: request_id.to_owned(),
        expected_revision: None,
        command: Command::ExportMagnet {
            torrent_id: torrent_id.to_owned(),
            options: Some(options),
        },
    }
}

fn export_result(response: crate::ResponseEnvelope) -> crate::MagnetExportResult {
    match response.result.expect("export result") {
        crate::CommandResult::ExportMagnet { result } => result,
        crate::CommandResult::AddTorrent { .. } => panic!("unexpected add result"),
    }
}

fn error_code(response: &crate::ResponseEnvelope) -> ErrorCode {
    match &response.outcome {
        ResponseOutcome::Error { error } => error.code,
        ResponseOutcome::Success { .. } => panic!("expected an error response"),
    }
}

/// Four files: `a` (2 bytes), a padding file, `b` and `c` (4 bytes each).
fn share_raw_info(private: bool) -> Vec<u8> {
    let files = concat!(
        "d6:lengthi2e4:pathl1:aee",
        "d4:attr1:p6:lengthi2ee",
        "d6:lengthi4e4:pathl1:bee",
        "d6:lengthi4e4:pathl1:cee",
    );
    let mut raw =
        format!("d5:filesl{files}e4:name5:share12:piece lengthi4e6:pieces60:").into_bytes();
    raw.extend_from_slice(&[7; 60]);
    if private {
        raw.extend_from_slice(b"7:privatei1e");
    }
    raw.push(b'e');
    raw
}

fn add_share_torrent(
    store: &mut SessionStore,
    request_id: &str,
    raw_info: &[u8],
) -> (String, String) {
    let hash = super::super::encode_hex(&Sha1::digest(raw_info));
    let source = format!(
        "magnet:?xt=urn:btih:{hash}&dn=Shared&xl=999&so=3&x.pe=10.0.0.9:1\
         &tr=udp%3A%2F%2Ftracker.example%3A6969"
    );
    let added = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: request_id.to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: source.clone(),
                storage_root: "downloads".to_owned(),
                start_content: false,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add share magnet");
    (added_torrent_id(&added), source)
}

fn lan_facts() -> ShareEndpointFacts {
    ShareEndpointFacts {
        ipv4_listener: Some(SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 20), 6881)),
        ..ShareEndpointFacts::default()
    }
}

#[test]
fn share_export_replaces_owned_parameters_from_verified_metadata() {
    let root = test_root("share-export");
    let configured = configured_root(&root);
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open");
    let raw_info = share_raw_info(false);
    let (torrent_id, source) = add_share_torrent(&mut store, "add-share", &raw_info);

    // Before metadata: no verified size or file list, and no hint.
    let pending = export_result(
        store
            .handle_durable_with_share_endpoints(
                &share_request(
                    "share-pending",
                    &torrent_id,
                    MagnetExportOptions {
                        include_size: true,
                        file_indices: Vec::new(),
                        peer_hint: true,
                    },
                ),
                Some(&lan_facts()),
            )
            .expect("share before metadata"),
    );
    let hash = super::super::encode_hex(&Sha1::digest(&raw_info));
    assert_eq!(
        pending.magnet,
        format!("magnet:?xt=urn:btih:{hash}&dn=Shared&tr=udp%3A%2F%2Ftracker.example%3A6969")
    );
    assert!(pending.peer_hints.is_empty());
    assert_eq!(
        pending.peer_hint_omission,
        Some(MagnetPeerHintOmission::MetadataPending)
    );
    let selection_pending = store
        .handle_durable(&share_request(
            "share-pending-files",
            &torrent_id,
            MagnetExportOptions {
                file_indices: vec![0],
                ..MagnetExportOptions::default()
            },
        ))
        .expect("typed pending selection error");
    assert_eq!(
        error_code(&selection_pending),
        ErrorCode::InvalidTorrentState
    );

    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record metadata");

    // Without options the retained source is still exported verbatim,
    // and the wire result carries no share fields.
    let plain = store
        .handle_durable(&export_request("share-plain", &torrent_id))
        .expect("plain export");
    let wire = serde_json::to_value(plain.result.as_ref().expect("result")).expect("wire");
    assert!(wire["result"].get("peer_hints").is_none());
    assert!(wire["result"].get("peer_hint_omission").is_none());
    let plain = export_result(plain);
    assert_eq!(plain.magnet, source);
    assert_eq!(plain.source, MagnetExportSource::Verbatim);

    let shared = export_result(
        store
            .handle_durable_with_share_endpoints(
                &share_request(
                    "share-rich",
                    &torrent_id,
                    MagnetExportOptions {
                        include_size: true,
                        file_indices: vec![0, 2],
                        peer_hint: true,
                    },
                ),
                Some(&lan_facts()),
            )
            .expect("rich share"),
    );
    assert_eq!(
        shared.magnet,
        format!(
            "magnet:?xt=urn:btih:{hash}&dn=Shared&tr=udp%3A%2F%2Ftracker.example%3A6969\
             &xl=12&so=0-2&x.pe=192.168.1.20:6881"
        )
    );
    assert_eq!(shared.source, MagnetExportSource::Verbatim);
    assert_eq!(
        shared.peer_hints,
        vec![MagnetPeerHint {
            endpoint: "192.168.1.20:6881".to_owned(),
            scope: MagnetPeerHintScope::LocalNetwork,
        }]
    );
    assert_eq!(shared.peer_hint_omission, None);
    let parsed = Magnet::parse(&shared.magnet).expect("shared magnet parses");
    assert_eq!(parsed.exact_length, Some(12));
    assert_eq!(parsed.select_only.expect("selection").canonical(), "0-2");

    // A gap holding a real file is kept; options can also drop keys.
    let split = export_result(
        store
            .handle_durable(&share_request(
                "share-split",
                &torrent_id,
                MagnetExportOptions {
                    file_indices: vec![0, 3],
                    ..MagnetExportOptions::default()
                },
            ))
            .expect("split share"),
    );
    assert!(split.magnet.ends_with("&so=0,3"), "{}", split.magnet);
    assert!(!split.magnet.contains("xl="));
    assert!(!split.magnet.contains("x.pe="));

    // Without a network runtime a requested hint reports why.
    let offline = export_result(
        store
            .handle_durable(&share_request(
                "share-offline",
                &torrent_id,
                MagnetExportOptions {
                    peer_hint: true,
                    ..MagnetExportOptions::default()
                },
            ))
            .expect("offline share"),
    );
    assert_eq!(
        offline.peer_hint_omission,
        Some(MagnetPeerHintOmission::IncomingDisabled)
    );

    for (request_id, indices, code) in [
        ("share-padding", vec![1], ErrorCode::InvalidRequest),
        ("share-outside", vec![4], ErrorCode::InvalidRequest),
        ("share-unsorted", vec![2, 0], ErrorCode::InvalidRequest),
        ("share-duplicate", vec![2, 2], ErrorCode::InvalidRequest),
        (
            "share-too-many",
            (0..=MAX_FILE_SELECTION_ENTRIES as u32).collect(),
            ErrorCode::InvalidRequest,
        ),
    ] {
        let rejected = store
            .handle_durable(&share_request(
                request_id,
                &torrent_id,
                MagnetExportOptions {
                    file_indices: indices,
                    ..MagnetExportOptions::default()
                },
            ))
            .expect("typed selection error");
        assert_eq!(error_code(&rejected), code, "{request_id}");
    }
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn share_export_never_hints_a_private_torrent() {
    let root = test_root("share-private");
    let configured = configured_root(&root);
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open");
    let raw_info = share_raw_info(true);
    let (torrent_id, _) = add_share_torrent(&mut store, "add-private-share", &raw_info);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record private metadata");
    let shared = export_result(
        store
            .handle_durable_with_share_endpoints(
                &share_request(
                    "share-private",
                    &torrent_id,
                    MagnetExportOptions {
                        include_size: true,
                        file_indices: Vec::new(),
                        peer_hint: true,
                    },
                ),
                Some(&lan_facts()),
            )
            .expect("private share"),
    );
    assert!(shared.peer_hints.is_empty());
    assert_eq!(
        shared.peer_hint_omission,
        Some(MagnetPeerHintOmission::PrivateTorrent)
    );
    assert!(!shared.magnet.contains("x.pe="), "{}", shared.magnet);
    assert!(shared.magnet.contains("&xl=12"), "{}", shared.magnet);
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

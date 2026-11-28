use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use rstorrent_engine::dht::{DHT_SNAPSHOT_VERSION, DhtIdentity, DhtSnapshot};
use rstorrent_protocol::dht::{DhtEndpoint, DhtIp, NodeContact, NodeId};
use rusqlite::{Connection, params};
use sha1::{Digest, Sha1};

use super::super::{ConfiguredStorageRoot, SCHEMA_VERSION, SessionStore, StoreError};
use super::support::{
    add_hash_request, add_request, added_torrent_id, configured_root, test_root,
    torrent_bytes_request,
};
use crate::have::{MAX_DURABLE_HAVE_STATE_BYTES, MAX_DURABLE_PIECES};
use crate::{
    CONTROL_VERSION, ClientSettings, Command, ErrorCode, ListenerPolicy, PortMappingPolicy,
    RequestEnvelope, ResponseOutcome, TorrentState,
};

fn maximum_torrent_source(fill: u8) -> Vec<u8> {
    let outer_bytes = rstorrent_protocol::metainfo::EXPLICIT_IMPORT_METAINFO_LIMITS.max_outer_bytes;
    let info_bytes = outer_bytes - b"d4:info".len() - 1;
    let mut prefix = b"d6:lengthi1e4:name1:a12:piece lengthi1e6:pieces20:".to_vec();
    prefix.extend_from_slice(&[0; 20]);
    prefix.extend_from_slice(b"6:source");
    let mut value_bytes = info_bytes - prefix.len() - 1;
    loop {
        let actual = prefix.len() + value_bytes.to_string().len() + 1 + value_bytes + 1;
        if actual == info_bytes {
            break;
        }
        if actual < info_bytes {
            value_bytes += info_bytes - actual;
        } else {
            value_bytes -= actual - info_bytes;
        }
    }
    let mut source = Vec::with_capacity(outer_bytes);
    source.extend_from_slice(b"d4:info");
    source.extend_from_slice(&prefix);
    source.extend_from_slice(value_bytes.to_string().as_bytes());
    source.push(b':');
    source.resize(source.len() + value_bytes, fill);
    source.extend_from_slice(b"ee");
    assert_eq!(source.len(), outer_bytes);
    source
}

#[test]
fn ephemeral_store_is_private_bounded_and_preserves_receipts() {
    let configured = ConfiguredStorageRoot::platform("downloads");
    let mut first = SessionStore::open_ephemeral("same-profile", std::slice::from_ref(&configured))
        .expect("open first ephemeral store");
    let second = SessionStore::open_ephemeral("same-profile", std::slice::from_ref(&configured))
        .expect("open second ephemeral store");

    assert_eq!(first.database_path(), None);
    assert_eq!(first.revision().expect("first revision"), 0);
    assert_eq!(second.revision().expect("second revision"), 0);
    let journal: String = first
        .connection
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .expect("journal mode");
    let synchronous: i64 = first
        .connection
        .pragma_query_value(None, "synchronous", |row| row.get(0))
        .expect("synchronous");
    let temp_store: i64 = first
        .connection
        .pragma_query_value(None, "temp_store", |row| row.get(0))
        .expect("temp store");
    let foreign_keys: i64 = first
        .connection
        .pragma_query_value(None, "foreign_keys", |row| row.get(0))
        .expect("foreign keys");
    assert_eq!(journal.to_ascii_lowercase(), "memory");
    assert_eq!(synchronous, 0);
    assert_eq!(temp_store, 2);
    assert_eq!(foreign_keys, 1);
    let usage = first.page_usage().expect("page usage");
    assert!(usage.page_count <= usage.maximum_page_count);
    let maximum_bytes = usage.page_size * usage.maximum_page_count;
    assert!(maximum_bytes <= super::super::EPHEMERAL_SESSION_MAX_BYTES);
    assert!(super::super::EPHEMERAL_SESSION_MAX_BYTES - maximum_bytes < usage.page_size);

    let request = add_request("ephemeral-replay");
    let accepted = first.handle_durable(&request).expect("accept request");
    let torrent_id = added_torrent_id(&accepted);
    assert_eq!(
        first.handle_durable(&request).expect("replay request"),
        accepted
    );
    let mut conflict = request;
    conflict.command = Command::Pause { torrent_id };
    assert!(matches!(
        first
            .handle_durable(&conflict)
            .expect("return conflict response")
            .outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::RequestConflict,
                ..
            }
        }
    ));
    assert_eq!(second.revision().expect("isolated revision"), 0);
    assert!(
        second
            .snapshot()
            .expect("isolated snapshot")
            .torrents
            .is_empty()
    );

    drop(first);
    let fresh = SessionStore::open_ephemeral("same-profile", &[configured])
        .expect("open fresh ephemeral store");
    assert_eq!(fresh.revision().expect("fresh revision"), 0);
    assert!(
        fresh
            .snapshot()
            .expect("fresh snapshot")
            .torrents
            .is_empty()
    );
}

#[test]
fn ephemeral_page_cap_rolls_back_current_metadata_transaction() {
    let configured = ConfiguredStorageRoot::platform("downloads");
    let mut store = SessionStore::open_ephemeral_with_maximum_bytes(
        "bounded",
        std::slice::from_ref(&configured),
        512 * 1024,
    )
    .expect("open bounded ephemeral store");
    let raw_info = single_file_info_for_pieces(100_000, 16_384);
    let torrent_id = crate::control::encode_info_hash(Sha1::digest(&raw_info).into());
    let request = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "bounded-add".to_owned(),
        expected_revision: None,
        command: Command::AddMagnet {
            magnet: format!("magnet:?xt=urn:btih:{torrent_id}"),
            storage_root: "downloads".to_owned(),
            start_content: false,
            await_file_selection: false,
            skip_files: Vec::new(),
        },
    };
    let added = store.handle_durable(&request).expect("add pending magnet");
    let torrent_id = added_torrent_id(&added);
    let revision = store.revision().expect("revision before exhaustion");

    let error = store
        .record_metadata(&torrent_id, &raw_info)
        .expect_err("metadata must exceed the page cap");
    assert!(error.is_resource_limit(), "unexpected error: {error}");
    assert!(matches!(
        crate::application_error_response(
            "bounded-metadata".to_owned(),
            revision,
            &crate::ApplicationError::Store(error),
        )
        .outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::ResourceLimit,
                ..
            }
        }
    ));
    assert_eq!(store.revision().expect("rolled back revision"), revision);
    let resume = store
        .load_resume(&torrent_id)
        .expect("store remains responsive");
    assert_eq!(resume.state, TorrentState::Paused);
    assert!(resume.raw_info.is_none());
}

#[test]
#[ignore = "allocates two maximum metainfo sources to profile the live page cap"]
fn maximum_ephemeral_source_fits_and_following_import_rolls_back() {
    let configured = ConfiguredStorageRoot::platform("downloads");
    let mut store =
        SessionStore::open_ephemeral("maximum-source", std::slice::from_ref(&configured))
            .expect("open default ephemeral store");
    let first_source = maximum_torrent_source(b'a');
    let first_request = torrent_bytes_request("maximum-source-first", &first_source);
    let first = store
        .handle_torrent_bytes(&first_request, first_source)
        .expect("first maximum source fits");
    assert!(matches!(first.outcome, ResponseOutcome::Success { .. }));
    let usage = store.page_usage().expect("first import page usage");
    assert!(usage.page_count < usage.maximum_page_count);
    assert!(usage.page_count * usage.page_size > 120 * 1024 * 1024);
    println!(
        "maximum ephemeral source page use: {} of {} bytes",
        usage.page_count * usage.page_size,
        usage.maximum_page_count * usage.page_size
    );
    let first_lengths: (i64, i64) = store
        .connection
        .query_row(
            "SELECT length(s.metainfo), length(t.raw_info)
               FROM torrent_source s
               JOIN torrents t USING (torrent_id)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("inspect maximum source and exact info");
    assert_eq!(
        first_lengths,
        (
            rstorrent_protocol::metainfo::EXPLICIT_IMPORT_METAINFO_LIMITS.max_outer_bytes as i64,
            (rstorrent_protocol::metainfo::EXPLICIT_IMPORT_METAINFO_LIMITS.max_outer_bytes
                - b"d4:info".len()
                - 1) as i64,
        )
    );

    let revision = store.revision().expect("revision before exhaustion");
    let second_source = maximum_torrent_source(b'b');
    let second_request = torrent_bytes_request("maximum-source-second", &second_source);
    let error = store
        .handle_torrent_bytes(&second_request, second_source)
        .expect_err("following maximum source exceeds the live page cap");
    assert!(error.is_resource_limit(), "unexpected error: {error}");
    assert_eq!(store.revision().expect("rolled back revision"), revision);
    assert_eq!(
        store
            .snapshot()
            .expect("store remains responsive")
            .torrents
            .len(),
        1
    );
    assert_eq!(
        store
            .connection
            .query_row("SELECT COUNT(*) FROM torrent_source", [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("count intact source rows"),
        1
    );
}

fn single_file_info_for_pieces(piece_count: usize, piece_length: u32) -> Vec<u8> {
    let total_length = u64::try_from(piece_count)
        .expect("piece count fits u64")
        .checked_mul(u64::from(piece_length))
        .expect("fixture length");
    let hash_bytes = piece_count.checked_mul(20).expect("fixture hash bytes");
    let mut info = format!(
        "d6:lengthi{total_length}e4:name1:x12:piece lengthi{piece_length}e6:pieces{hash_bytes}:"
    )
    .into_bytes();
    info.resize(info.len() + hash_bytes, 0);
    info.push(b'e');
    info
}

#[test]
fn creates_reopens_and_refuses_newer_schema() {
    let root = test_root("schema");
    let configured = configured_root(&root);
    let store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("open");
    assert_eq!(store.revision().expect("revision"), 0);
    let database_path = store
        .database_path()
        .expect("durable database path")
        .to_owned();
    drop(store);

    let store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("reopen");
    assert_eq!(store.revision().expect("revision"), 0);
    drop(store);

    let connection = Connection::open(database_path).expect("open raw database");
    connection
        .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .expect("set newer version");
    drop(connection);
    assert!(matches!(
        SessionStore::open(&root, "default", &[configured]),
        Err(StoreError::UnsupportedSchema { .. })
    ));
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn current_schema_enforces_owner_and_full_alias_authority() {
    let mut store = SessionStore::open_ephemeral(
        "identity-schema",
        &[ConfiguredStorageRoot::platform("downloads")],
    )
    .expect("open current schema");
    let added = store
        .handle_durable(&add_request("identity-owner"))
        .expect("add owner");
    let owner = super::super::decode_torrent_id(&added_torrent_id(&added)).expect("owner ID");
    let stored_v1: Vec<u8> = store
        .connection
        .query_row(
            "SELECT full_hash FROM torrent_identities
             WHERE torrent_id = ?1 AND protocol = 'v1'",
            [owner.as_bytes().as_slice()],
            |row| row.get(0),
        )
        .expect("v1 alias");
    assert_eq!(stored_v1.len(), 20);

    store
        .connection
        .execute(
            "INSERT INTO torrent_identities(torrent_id, protocol, full_hash)
             VALUES (?1, 'v2', ?2)",
            rusqlite::params![owner.as_bytes().as_slice(), [7_u8; 32].as_slice()],
        )
        .expect("attach second protocol alias");
    assert!(
        store
            .connection
            .execute(
                "INSERT INTO torrent_identities(torrent_id, protocol, full_hash)
                 VALUES (?1, 'v2', ?2)",
                rusqlite::params![owner.as_bytes().as_slice(), [8_u8; 32].as_slice()],
            )
            .is_err()
    );
    assert!(
        store
            .connection
            .execute(
                "INSERT INTO torrents(
                    torrent_id, storage_root, desired_state,
                    created_revision, updated_revision
                 ) VALUES (zeroblob(16), 'downloads', 'paused', 0, 0)",
                [],
            )
            .is_err()
    );
    let second = [9_u8; 16];
    store
        .connection
        .execute(
            "INSERT INTO torrents(
                torrent_id, storage_root, desired_state,
                created_revision, updated_revision
             ) VALUES (?1, 'downloads', 'paused', 0, 0)",
            [second.as_slice()],
        )
        .expect("second owner");
    assert!(
        store
            .connection
            .execute(
                "INSERT INTO torrent_identities(torrent_id, protocol, full_hash)
                 VALUES (?1, 'v1', ?2)",
                rusqlite::params![second.as_slice(), stored_v1],
            )
            .is_err()
    );
}

#[test]
fn dht_snapshot_round_trips_and_rejects_corrupt_rows() {
    let root = test_root("dht-state");
    let configured = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("open");
    assert_eq!(store.load_dht_snapshot().expect("empty state"), None);
    let snapshot = DhtSnapshot {
        version: DHT_SNAPSHOT_VERSION,
        identities_v4: vec![DhtIdentity {
            address: IpAddr::V4(Ipv4Addr::LOCALHOST),
            node_id: NodeId([1; 20]),
        }],
        identities_v6: vec![DhtIdentity {
            address: IpAddr::V6(Ipv6Addr::LOCALHOST),
            node_id: NodeId([6; 20]),
        }],
        nodes_v4: vec![NodeContact {
            id: NodeId([2; 20]),
            address: DhtEndpoint::new(DhtIp::V4([127, 0, 0, 1]), 6881),
        }],
        nodes_v6: Vec::new(),
    };
    store
        .save_dht_snapshot(snapshot.clone())
        .expect("save DHT state");
    assert_eq!(
        store.load_dht_snapshot().expect("load DHT state"),
        Some(snapshot)
    );
    let database = store
        .database_path()
        .expect("durable database path")
        .to_owned();
    drop(store);
    let connection = Connection::open(&database).expect("inspect database");
    connection
        .execute(
            "UPDATE dht_state SET format_version = 99 WHERE singleton = 1",
            [],
        )
        .expect("corrupt version");
    drop(connection);
    let store = SessionStore::open(&root, "default", &[configured]).expect("reopen");
    assert!(matches!(
        store.load_dht_snapshot(),
        Err(StoreError::DurableState(_))
    ));
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn durable_geometry_and_resource_limits_are_exact() {
    let root = test_root("durable-resource-limits");
    let configured = configured_root(&root);
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open store");
    let raw_info = single_file_info_for_pieces(40_960, 256 * 1024);
    let torrent_id = crate::control::encode_info_hash(Sha1::digest(&raw_info).into());
    let added = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-large-geometry".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{torrent_id}"),
                storage_root: "downloads".to_owned(),
                start_content: false,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add geometry");
    let torrent_id = added_torrent_id(&added);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("persist 40,960-piece geometry");
    assert_eq!(
        store
            .load_resume(&torrent_id)
            .expect("load geometry")
            .have
            .expect("have state")
            .pieces()
            .len(),
        40_960
    );

    assert_eq!(
        super::super::bounded_piece_count(MAX_DURABLE_PIECES as i64).expect("exact piece limit"),
        MAX_DURABLE_PIECES
    );
    assert!(matches!(
        super::super::bounded_piece_count((MAX_DURABLE_PIECES + 1) as i64),
        Err(StoreError::ResourceLimit {
            resource: "piece count",
            actual,
            maximum,
        }) if actual == MAX_DURABLE_PIECES + 1 && maximum == MAX_DURABLE_PIECES
    ));
    super::super::validate_have_state_length(&vec![0; MAX_DURABLE_HAVE_STATE_BYTES])
        .expect("exact have-state limit");
    assert!(matches!(
        super::super::validate_have_state_length(&vec![0; MAX_DURABLE_HAVE_STATE_BYTES + 1]),
        Err(StoreError::ResourceLimit {
            resource: "have-state bytes",
            actual,
            maximum,
        }) if actual == MAX_DURABLE_HAVE_STATE_BYTES + 1
            && maximum == MAX_DURABLE_HAVE_STATE_BYTES
    ));

    let revision = store.revision().expect("revision before rejection");
    let oversized = vec![0; super::super::DURABLE_METAINFO_LIMITS.max_info_bytes + 1];
    assert!(matches!(
        store.record_metadata(&torrent_id, &oversized),
        Err(StoreError::ResourceLimit {
            resource: "raw_info bytes",
            actual,
            maximum,
        }) if actual == oversized.len()
            && maximum == super::super::DURABLE_METAINFO_LIMITS.max_info_bytes
    ));
    assert_eq!(store.revision().expect("unchanged revision"), revision);

    let database_path = store
        .database_path()
        .expect("durable database path")
        .to_owned();
    drop(store);
    let connection = Connection::open(database_path).expect("inspect exact schema bounds");
    let exact_id = [0x55_u8; 16];
    let exact_have = vec![0_u8; MAX_DURABLE_HAVE_STATE_BYTES];
    connection
        .execute(
            "INSERT INTO torrents(
                torrent_id, magnet, storage_root, desired_state,
                raw_info, content_fingerprint, piece_count, have_state, archived,
                created_revision, updated_revision
             ) VALUES (
                ?1, 'magnet:', 'downloads', 'paused',
                x'', zeroblob(32), ?2, ?3, 0, 0, 0
             )",
            rusqlite::params![exact_id.as_slice(), MAX_DURABLE_PIECES as i64, exact_have],
        )
        .expect("schema accepts exact durable bounds");
    assert!(
        connection
            .execute(
                "UPDATE torrents SET piece_count = ?1 WHERE torrent_id = ?2",
                rusqlite::params![(MAX_DURABLE_PIECES + 1) as i64, exact_id.as_slice()],
            )
            .is_err()
    );
    assert!(
        connection
            .execute(
                "UPDATE torrents SET have_state = ?1 WHERE torrent_id = ?2",
                rusqlite::params![
                    vec![0_u8; MAX_DURABLE_HAVE_STATE_BYTES + 1],
                    exact_id.as_slice()
                ],
            )
            .is_err()
    );
    drop(connection);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn corrupt_database_is_reported_without_recreation() {
    let root = test_root("corrupt-database");
    fs::create_dir_all(&root).expect("create profile root");
    let database = root.join("session.db");
    let corrupt = b"not a SQLite database";
    fs::write(&database, corrupt).expect("write corrupt database");
    let configured = configured_root(&root);
    assert!(matches!(
        SessionStore::open(&root, "default", &[configured]),
        Err(StoreError::UnsafeProfileFile { .. })
    ));
    assert_eq!(
        fs::read(database).expect("read preserved corrupt database"),
        corrupt
    );
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn open_normalizes_archived_rows_written_before_archive_implied_pause() {
    let root = test_root("archive-normalize");
    let configured = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("open");
    let running = added_torrent_id(
        &store
            .handle_durable(&add_hash_request("add-running", 0x21))
            .expect("add running"),
    );
    let mut pending_add = add_hash_request("add-pending", 0x22);
    if let Command::AddMagnet {
        await_file_selection,
        ..
    } = &mut pending_add.command
    {
        *await_file_selection = true;
    }
    let pending = added_torrent_id(&store.handle_durable(&pending_add).expect("add pending"));
    let paused = added_torrent_id(
        &store
            .handle_durable(&add_hash_request("add-paused", 0x23))
            .expect("add paused"),
    );
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "archive-paused".to_owned(),
            expected_revision: None,
            command: Command::Archive {
                torrent_id: paused.clone(),
            },
        })
        .expect("archive paused");
    let database_path = store.database_path().expect("durable path").to_owned();
    drop(store);

    // Simulate rows committed by a build where archive kept running intent.
    let connection = Connection::open(&database_path).expect("open raw database");
    connection
        .execute(
            "UPDATE torrents SET archived = 1 WHERE torrent_id IN (?1, ?2)",
            params![
                super::super::decode_torrent_id(&running)
                    .expect("running id")
                    .as_bytes(),
                super::super::decode_torrent_id(&pending)
                    .expect("pending id")
                    .as_bytes(),
            ],
        )
        .expect("write legacy archive rows");
    drop(connection);

    let store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("reopen");
    let normalized_revision = store.revision().expect("revision");
    let snapshot = store.snapshot().expect("snapshot");
    let torrent = |id: &str| {
        snapshot
            .torrents
            .iter()
            .find(|torrent| torrent.torrent_id == id)
            .expect("torrent")
    };
    assert!(torrent(&running).archived);
    assert!(
        !store
            .load_resume(&running)
            .expect("running")
            .desired_running
    );
    assert!(!torrent(&pending).archived);
    assert!(torrent(&pending).awaiting_file_selection);
    assert!(torrent(&paused).archived);
    drop(store);

    let store = SessionStore::open(&root, "default", &[configured]).expect("reopen again");
    assert_eq!(store.revision().expect("idempotent"), normalized_revision);
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn fresh_profile_uses_product_defaults_without_rewriting_reopen() {
    let root = test_root("fresh-client-settings");
    let configured = configured_root(&root);
    let store = SessionStore::open_with_initial_client_settings(
        &root,
        "default",
        std::slice::from_ref(&configured),
        &ClientSettings::fresh_profile_default(),
    )
    .expect("open fresh product profile");
    assert_eq!(
        store.client_settings().expect("read fresh settings"),
        ClientSettings::fresh_profile_default()
    );
    drop(store);

    let reopened = SessionStore::open(&root, "default", &[configured]).expect("reopen profile");
    assert_eq!(
        reopened.client_settings().expect("read retained settings"),
        ClientSettings::fresh_profile_default()
    );
    drop(reopened);
    fs::remove_dir_all(root).expect("remove profile");
}

#[test]
fn network_opt_in_upgrade_preserves_running_intent_data_and_port_preference() {
    let root = test_root("network-opt-in-upgrade");
    let configured = configured_root(&root);
    let mut store = SessionStore::open_with_initial_client_settings(
        &root,
        "default",
        std::slice::from_ref(&configured),
        &ClientSettings::fresh_profile_default(),
    )
    .unwrap();
    let added = store
        .handle_durable(&add_hash_request("network-upgrade-torrent", 8))
        .unwrap();
    let torrent_id = added_torrent_id(&added);
    let paused = store
        .handle_durable(&add_hash_request("network-upgrade-paused-torrent", 9))
        .unwrap();
    let paused_id = added_torrent_id(&paused);
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pause-network-upgrade-torrent".into(),
            expected_revision: None,
            command: Command::Pause {
                torrent_id: paused_id.clone(),
            },
        })
        .unwrap();
    let prior = ClientSettings {
        listener: ListenerPolicy::FixedLocalNetwork { port: 42123 },
        upload_slots: 7,
        ..ClientSettings::fresh_profile_default()
    };
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "legacy-network-settings".into(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: prior.clone().into(),
            },
        })
        .unwrap();
    let before = store.snapshot().unwrap();
    assert!(
        before
            .torrents
            .iter()
            .any(|t| t.torrent_id == torrent_id && t.desired_running)
    );
    assert!(
        before
            .torrents
            .iter()
            .any(|t| t.torrent_id == paused_id && !t.desired_running)
    );
    assert!(store.apply_quiet_network_defaults_once(false).unwrap());
    let after = store.snapshot().unwrap();
    assert_eq!(after.torrents, before.torrents);
    assert_eq!(after.torrents.len(), 2);
    assert_eq!(after.client_settings.listener, ListenerPolicy::Disabled);
    assert_eq!(
        after.client_settings.port_mapping,
        PortMappingPolicy::Disabled
    );
    assert_eq!(after.client_settings.preferred_listen_port, 42123);
    assert_eq!(after.client_settings.upload_slots, 7);
    // The marker is durable: re-enabled networking is never held again,
    // and Restore defaults keeps the marker.
    let enabled = ClientSettings {
        listener: ListenerPolicy::AutomaticLocalNetwork,
        port_mapping: PortMappingPolicy::Upnp,
        ..after.client_settings.clone()
    };
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "user-enables-network".into(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: enabled.clone().into(),
            },
        })
        .unwrap();
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "restore-defaults".into(),
            expected_revision: None,
            command: Command::ResetClientSettings,
        })
        .unwrap();
    drop(store);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).unwrap();
    let revision = store.revision().unwrap();
    assert!(!store.apply_quiet_network_defaults_once(false).unwrap());
    assert_eq!(store.revision().unwrap(), revision);
    drop(store);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn legacy_network_defaults_marker_is_recorded_without_changing_settings() {
    let root = test_root("legacy-network-defaults");
    let configured = configured_root(&root);
    let enabled = ClientSettings {
        listener: ListenerPolicy::AutomaticLocalNetwork,
        port_mapping: PortMappingPolicy::Upnp,
        ..ClientSettings::default()
    };
    let mut store = SessionStore::open_with_initial_client_settings(
        &root,
        "default",
        std::slice::from_ref(&configured),
        &enabled,
    )
    .unwrap();
    let revision = store.revision().unwrap();
    assert!(!store.apply_quiet_network_defaults_once(true).unwrap());
    assert!(!store.apply_quiet_network_defaults_once(false).unwrap());
    assert_eq!(store.client_settings().unwrap(), enabled);
    assert_eq!(store.revision().unwrap(), revision);
    drop(store);
    fs::remove_dir_all(root).unwrap();
}

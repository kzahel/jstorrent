use std::collections::BTreeMap;
use std::fs;
use std::time::Duration;

use rstorrent_engine::{TorrentId, torrent_storage_paths};
use rstorrent_protocol::metadata::{
    MetadataMessage, encode_extension_handshake, encode_metadata_data, parse_metadata_message,
};
use rstorrent_protocol::peer_wire::{
    EXTENSION_PROTOCOL_RESERVED_BIT, EXTENSION_PROTOCOL_RESERVED_INDEX, FrameDecoder,
    HANDSHAKE_LENGTH, PeerMessage, decode_handshake, encode_handshake_with_reserved,
    encode_message,
};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::super::{ApplicationConfig, ApplicationService};
use super::support::{
    add_request, add_store_torrent, config, multi_file_info, read_peer_message, single_file_info,
    spawn_gated_metadata_peer, test_root, torrent_bytes_request, wait_for_torrent_state,
};
use crate::control::encode_info_hash;
use crate::{
    AddTorrentBytesRequest, CONTROL_VERSION, Command, CommandResult, DeliveryPolicy, FilePriority,
    RequestEnvelope, ResponseOutcome, SessionStore, StorageState, SubscriptionSpec, TorrentState,
    ViewProjection, ViewSelector, ViewSnapshot, ViewUpdatePayload,
};

#[tokio::test]
async fn torrent_list_round_trips_into_a_fresh_profile_and_reimport_adds_nothing() {
    let source_root = test_root("torrent-list-source");
    let mut source = ApplicationService::open(config(&source_root))
        .await
        .expect("open source profile");
    let payload = (0..32_768)
        .map(|offset| ((offset * 31 + offset / 13) & 0xff) as u8)
        .collect::<Vec<_>>();
    let metainfo = |info: &[u8]| {
        let mut bytes = b"d4:info".to_vec();
        bytes.extend_from_slice(info);
        bytes.push(b'e');
        bytes
    };
    let add = |request_id: &str, bytes: &[u8], start: bool| AddTorrentBytesRequest {
        version: CONTROL_VERSION,
        request_id: request_id.to_owned(),
        expected_revision: None,
        storage_root: "downloads".to_owned(),
        start_content: start,
        await_file_selection: false,
        selection: crate::FileSelectionIntent::All,
        source_length: bytes.len() as u32,
    };
    let added_id = |response: crate::ResponseEnvelope| match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("add did not report a torrent: {response:?}"),
    };
    let existing = metainfo(&single_file_info("existing.bin", &payload, 16_384));
    let existing_id = added_id(
        source
            .add_torrent_bytes(add("add-existing", &existing, true), existing.clone())
            .await
            .expect("add existing"),
    );
    let multi = metainfo(&multi_file_info());
    let multi_id = added_id(
        source
            .add_torrent_bytes(add("add-multi", &multi, false), multi.clone())
            .await
            .expect("add multi"),
    );
    let archived = metainfo(&single_file_info("archived.bin", b"archived", 8));
    let archived_id = added_id(
        source
            .add_torrent_bytes(add("add-archived", &archived, false), archived.clone())
            .await
            .expect("add archived"),
    );
    let magnet_id = added_id(
        source
            .dispatch(add_request("add-magnet", &"ab".repeat(20)))
            .await
            .expect("add magnet"),
    );
    let own_limits = crate::TorrentSettingsPatch {
        upload_rate_limit: Some(crate::TransferRateLimit::Limited {
            bytes_per_second: 64 * 1_024,
        }),
        seed_stop_ratio_percent: Some(crate::TorrentSeedStopLimit::Limited { value: 150 }),
        ..Default::default()
    };
    for (request_id, command) in [
        (
            "skip-b",
            Command::SetFilePriority {
                torrent_id: multi_id.clone(),
                file_indices: vec![1],
                priority: FilePriority::Skip,
            },
        ),
        (
            "high-a",
            Command::SetFilePriority {
                torrent_id: multi_id.clone(),
                file_indices: vec![0],
                priority: FilePriority::High,
            },
        ),
        (
            "multi-limits",
            Command::UpdateTorrentSettings {
                torrent_id: multi_id.clone(),
                patch: own_limits,
            },
        ),
        (
            "archive",
            Command::Archive {
                torrent_id: archived_id.clone(),
            },
        ),
    ] {
        let response = source
            .dispatch(RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: request_id.to_owned(),
                expected_revision: None,
                command,
            })
            .await
            .expect(request_id);
        assert!(
            matches!(response.outcome, ResponseOutcome::Success { .. }),
            "{request_id}: {response:?}"
        );
    }
    let bundle = source.export_torrent_list().await.expect("export");
    let expected = source.store_mut().unwrap().snapshot().unwrap().torrents;
    source.shutdown().await.expect("shutdown source");
    drop(source);

    let target_root = test_root("torrent-list-target");
    let target_configuration = config(&target_root);
    let existing_output = target_root.join("payload/existing.bin");
    fs::create_dir_all(existing_output.parent().unwrap()).expect("target payload root");
    fs::write(&existing_output, &payload).expect("existing payload on disk");
    let mut target = ApplicationService::open(target_configuration)
        .await
        .expect("open target profile");
    let destination = crate::TorrentListImportTarget {
        storage_root: "downloads".to_owned(),
        keep_matching_locations: true,
    };
    let report = target
        .import_torrent_bundle(bundle.clone(), destination.clone())
        .await
        .expect("import bundle");
    assert_eq!(
        report,
        crate::TorrentListImportReport {
            added: 4,
            already_present: 0,
            failed: Vec::new(),
        }
    );
    let imported = target.store_mut().unwrap().snapshot().unwrap().torrents;
    let by_identity = |torrents: &[crate::TorrentSnapshot]| {
        torrents
            .iter()
            .map(|torrent| (torrent.protocol_identities.clone().v1, torrent.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    let expected = by_identity(&expected);
    let imported = by_identity(&imported);
    assert_eq!(
        expected.keys().collect::<Vec<_>>(),
        imported.keys().collect::<Vec<_>>()
    );
    for (identity, original) in &expected {
        let copy = &imported[identity];
        assert_eq!(
            copy.desired_running, original.desired_running,
            "{identity:?}"
        );
        assert_eq!(copy.archived, original.archived, "{identity:?}");
        assert_eq!(copy.selection_default, original.selection_default);
        assert_eq!(copy.selection_exceptions, original.selection_exceptions);
        assert_eq!(copy.high_priority_files, original.high_priority_files);
        assert_eq!(copy.transfer_limits, original.transfer_limits);
        assert_eq!(copy.seed_stop_limits, original.seed_stop_limits);
        assert_eq!(copy.metadata_available, original.metadata_available);
    }
    let ids = [&existing_id, &multi_id, &archived_id, &magnet_id];
    assert_eq!(ids.len(), 4);
    let existing_copy = imported
        .values()
        .find(|torrent| torrent.desired_running && torrent.metadata_available)
        .expect("imported running torrent")
        .torrent_id
        .clone();
    wait_for_torrent_state(
        &mut target,
        &existing_copy,
        TorrentState::Complete,
        "imported-existing-payload",
    )
    .await;
    assert_eq!(fs::read(&existing_output).expect("payload kept"), payload);

    let again = target
        .import_torrent_bundle(bundle, destination)
        .await
        .expect("import again");
    assert_eq!(
        again,
        crate::TorrentListImportReport {
            added: 0,
            already_present: 4,
            failed: Vec::new(),
        }
    );
    let unknown_root = target
        .import_torrent_bundle(
            Vec::new(),
            crate::TorrentListImportTarget {
                storage_root: "downloads".to_owned(),
                keep_matching_locations: false,
            },
        )
        .await;
    assert!(unknown_root.is_err(), "an unreadable bundle adds nothing");
    target.shutdown().await.expect("shutdown target");
    drop(target);
    fs::remove_dir_all(source_root).expect("remove source root");
    fs::remove_dir_all(target_root).expect("remove target root");
}

#[tokio::test]
async fn pending_torrent_bytes_restarts_without_payload_artifacts() {
    let root = test_root("pending-torrent-bytes");
    let raw_info = multi_file_info();
    let mut source = b"d4:info".to_vec();
    source.extend_from_slice(&raw_info);
    source.push(b'e');
    let mut service = ApplicationService::open(config(&root))
        .await
        .expect("open application");

    let mut request = torrent_bytes_request("pending-torrent-bytes", &source, true);
    request.await_file_selection = true;
    let response = service
        .add_torrent_bytes(request, source)
        .await
        .expect("add torrent bytes");
    assert!(matches!(response.outcome, ResponseOutcome::Success { .. }));
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("torrent bytes add result"),
    };
    let resume = service
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("load imported torrent");
    assert_eq!(resume.raw_info.as_deref(), Some(raw_info.as_slice()));
    assert_eq!(resume.state, TorrentState::Paused);
    assert!(!resume.desired_running);
    let snapshot = service
        .store_mut()
        .expect("store")
        .snapshot()
        .expect("snapshot");
    assert!(snapshot.torrents[0].awaiting_file_selection);
    let paths = torrent_storage_paths(
        &root.join("payload"),
        "multi",
        torrent_id.parse().expect("opaque owner"),
    )
    .expect("storage paths");
    assert!(!paths.content.exists());
    assert!(!paths.part.exists());
    service.shutdown().await.expect("shutdown application");
    drop(service);

    let mut reopened = ApplicationService::open(config(&root))
        .await
        .expect("reopen application");
    let resume = reopened
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("restart imported torrent");
    assert_eq!(resume.raw_info.as_deref(), Some(raw_info.as_slice()));
    assert_eq!(resume.state, TorrentState::Paused);
    let snapshot = reopened
        .store_mut()
        .expect("store")
        .snapshot()
        .expect("restart snapshot");
    assert!(snapshot.torrents[0].awaiting_file_selection);
    assert!(!paths.content.exists());
    assert!(!paths.part.exists());
    reopened.shutdown().await.expect("shutdown reopened");
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test root");
}

async fn assert_metadata_only_add(await_file_selection: bool) {
    let root = test_root(if await_file_selection {
        "pending-selection-metadata-add"
    } else {
        "metadata-only-add"
    });
    let raw_info = multi_file_info();
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let torrent_id = encode_info_hash(info_hash);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind metadata peer");
    let address = listener.local_addr().expect("metadata peer address");
    let peer_task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept metadata peer");
        let mut handshake = [0; HANDSHAKE_LENGTH];
        stream
            .read_exact(&mut handshake)
            .await
            .expect("read metadata handshake");
        let handshake =
            decode_handshake(&handshake, info_hash).expect("metadata handshake identity");
        assert!(handshake.supports_extensions());
        let mut reserved = [0; 8];
        reserved[EXTENSION_PROTOCOL_RESERVED_INDEX] = EXTENSION_PROTOCOL_RESERVED_BIT;
        stream
            .write_all(&encode_handshake_with_reserved(
                info_hash,
                *b"-RS-META-ONLY-000000",
                reserved,
            ))
            .await
            .expect("send metadata handshake");
        let mut decoder = FrameDecoder::new();
        let mut pending = std::collections::VecDeque::new();
        assert!(matches!(
            read_peer_message(&mut stream, &mut decoder, &mut pending).await,
            PeerMessage::Extended { id: 0, .. }
        ));
        stream
            .write_all(
                &encode_message(&PeerMessage::Extended {
                    id: 0,
                    payload: encode_extension_handshake(Some(raw_info.len())),
                })
                .expect("encode extension handshake"),
            )
            .await
            .expect("send extension handshake");
        let PeerMessage::Extended {
            id: 1,
            payload: request,
        } = read_peer_message(&mut stream, &mut decoder, &mut pending).await
        else {
            panic!("metadata request expected");
        };
        assert_eq!(
            parse_metadata_message(&request).expect("parse metadata request"),
            MetadataMessage::Request { piece: 0 }
        );
        stream
            .write_all(
                &encode_message(&PeerMessage::Extended {
                    id: 1,
                    payload: encode_metadata_data(0, raw_info.len(), &raw_info)
                        .expect("encode metadata"),
                })
                .expect("encode metadata message"),
            )
            .await
            .expect("send metadata");
        let mut tail = [0; 32];
        match stream.read(&mut tail).await {
            Ok(0) => {}
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
            outcome => panic!("metadata connection did not close: {outcome:?}"),
        }
    });

    let mut service = ApplicationService::open(config(&root))
        .await
        .expect("open application");
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: format!("metadata-only-add-{await_file_selection}"),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{torrent_id}&x.pe={address}"),
                storage_root: "downloads".to_owned(),
                start_content: await_file_selection,
                await_file_selection,
                skip_files: Vec::new(),
            },
        })
        .await
        .expect("add metadata-only torrent");
    let snapshot = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let mut ready = None;
        for sequence in 0..100 {
            tokio::task::yield_now().await;
            let response = service
                .dispatch(RequestEnvelope {
                    version: CONTROL_VERSION,
                    request_id: format!("metadata-snapshot-{sequence}"),
                    expected_revision: None,
                    command: Command::Snapshot,
                })
                .await
                .expect("metadata snapshot");
            let ResponseOutcome::Success { snapshot } = response.outcome else {
                panic!("snapshot failed");
            };
            if snapshot.torrents[0].metadata_available {
                ready = Some(snapshot);
                break;
            }
        }
        ready.expect("metadata did not become available")
    })
    .await
    .expect("metadata-only add timed out");
    assert_eq!(snapshot.torrents[0].state, TorrentState::Paused);
    assert_eq!(snapshot.torrents[0].storage_state, StorageState::Available);
    assert_eq!(
        snapshot.torrents[0].awaiting_file_selection,
        await_file_selection
    );
    let owner = snapshot.torrents[0]
        .torrent_id
        .parse::<TorrentId>()
        .expect("opaque owner");
    let paths =
        torrent_storage_paths(&root.join("payload"), "multi", owner).expect("plan content paths");
    assert!(!paths.content.exists());
    assert!(!paths.part.exists());
    tokio::time::timeout(std::time::Duration::from_secs(1), peer_task)
        .await
        .expect("metadata peer did not join")
        .expect("metadata peer task");
    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn metadata_only_add_verifies_metadata_without_content_artifacts() {
    assert_metadata_only_add(false).await;
}

#[tokio::test]
async fn download_all_pending_add_admits_late_metadata_without_another_confirmation() {
    let root = test_root("pending-all-late-metadata");
    let raw_info = multi_file_info();
    let hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let (peer, release, peer_task) = spawn_gated_metadata_peer(raw_info).await;
    let mut service = ApplicationService::open(config(&root)).await.unwrap();
    let added = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pending-add".into(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!(
                    "magnet:?xt=urn:btih:{}&x.pe={peer}&so=1",
                    encode_info_hash(hash)
                ),
                storage_root: "downloads".into(),
                start_content: true,
                await_file_selection: true,
                skip_files: vec![],
            },
        })
        .await
        .unwrap();
    let Some(CommandResult::AddTorrent { result }) = added.result else {
        panic!("add result")
    };
    let id = result.torrent_id;
    let paths = torrent_storage_paths(&root.join("payload"), "multi", id.parse().unwrap()).unwrap();
    assert!(!paths.content.exists());
    assert!(!paths.part.exists());
    let confirmed = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "download-all".into(),
            expected_revision: None,
            command: Command::DownloadAllPendingAdd {
                torrent_id: id.clone(),
                disable_future: false,
            },
        })
        .await
        .unwrap();
    assert!(matches!(confirmed.outcome, ResponseOutcome::Success { .. }));
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let response = service
                .dispatch(RequestEnvelope {
                    version: CONTROL_VERSION,
                    request_id: "all-snapshot".into(),
                    expected_revision: None,
                    command: Command::Snapshot,
                })
                .await
                .unwrap();
            let ResponseOutcome::Success { snapshot } = response.outcome else {
                panic!("snapshot")
            };
            if snapshot.torrents[0].metadata_available {
                assert!(!snapshot.torrents[0].awaiting_file_selection);
                assert!(snapshot.torrents[0].desired_running);
                assert_eq!(
                    snapshot.torrents[0].selected_file_count,
                    snapshot.torrents[0].selectable_file_count
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("late metadata admitted");
    tokio::time::timeout(Duration::from_secs(2), peer_task)
        .await
        .unwrap()
        .unwrap();
    service.shutdown().await.unwrap();
    drop(service);
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn pending_selection_add_verifies_metadata_without_content_artifacts() {
    assert_metadata_only_add(true).await;
}

#[tokio::test]
async fn startup_projects_provisional_magnet_display_name() {
    let root = test_root("magnet-display-name");
    let configuration = config(&root);
    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &configuration.storage_roots,
    )
    .expect("open store");
    let response = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-named-magnet".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: "magnet:?xt=urn:btih:000102030405060708090a0b0c0d0e0f10111213&dn=Waiting+for+metadata".to_owned(),
                storage_root: "downloads".to_owned(),
                start_content: false,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add named magnet");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("named magnet add omitted its torrent owner"),
    };
    drop(store);

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open service");
    let summary = service
        .subscribe(SubscriptionSpec {
            selector: ViewSelector::TorrentList,
            projection: ViewProjection::Summary,
            delivery: DeliveryPolicy {
                min_interval_millis: 0,
                max_queue_bytes: 256 * 1024,
            },
            diagnostics: None,
            catalog_page: None,
        })
        .expect("summary");
    let update = summary.next_update().await.expect("summary snapshot");
    let ViewUpdatePayload::Snapshot {
        snapshot: ViewSnapshot::TorrentList { torrents, .. },
    } = update.payload
    else {
        panic!("expected torrent-list snapshot");
    };
    let torrent = torrents
        .iter()
        .find(|torrent| torrent.torrent_id == torrent_id)
        .expect("named torrent row");
    assert!(torrent.display_name.is_none());
    assert_eq!(
        torrent.source_display_name.as_deref(),
        Some("Waiting for metadata")
    );
    assert!(!torrent.private_torrent);

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove magnet-name test root");
}

#[tokio::test]
async fn startup_projects_magnet_size_claim_until_metadata() {
    async fn summary_row(configuration: &ApplicationConfig) -> crate::TorrentView {
        let mut service = ApplicationService::open(configuration.clone())
            .await
            .expect("open service");
        let summary = service
            .subscribe(SubscriptionSpec {
                selector: ViewSelector::TorrentList,
                projection: ViewProjection::Summary,
                delivery: DeliveryPolicy {
                    min_interval_millis: 0,
                    max_queue_bytes: 256 * 1024,
                },
                diagnostics: None,
                catalog_page: None,
            })
            .expect("summary");
        let update = summary.next_update().await.expect("summary snapshot");
        let ViewUpdatePayload::Snapshot {
            snapshot: ViewSnapshot::TorrentList { mut torrents, .. },
        } = update.payload
        else {
            panic!("expected torrent-list snapshot");
        };
        drop(summary);
        service.shutdown().await.expect("shutdown");
        torrents.remove(0)
    }

    let root = test_root("magnet-size-claim");
    let configuration = config(&root);
    let raw_info = b"d5:filesld6:lengthi4e4:pathl8:file.bineee4:name5:sized12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
    let info_hash = encode_info_hash(Sha1::digest(raw_info).into());
    let open_store = || {
        SessionStore::open(
            configuration
                .durable_profile_root()
                .expect("durable profile root"),
            &configuration.profile_id,
            &configuration.storage_roots,
        )
        .expect("open store")
    };
    let mut store = open_store();
    let response = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-sized-magnet".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{info_hash}&xl=1048576"),
                storage_root: "downloads".to_owned(),
                start_content: false,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add sized magnet");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("sized magnet add omitted its torrent owner"),
    };
    drop(store);

    let claimed = summary_row(&configuration).await;
    assert_eq!(claimed.source_size_bytes.as_deref(), Some("1048576"));
    assert_eq!(claimed.total_size_bytes, None);
    let wire = serde_json::to_value(&claimed).expect("serialize claimed row");
    assert_eq!(wire["source_size_bytes"], "1048576");

    let mut store = open_store();
    store
        .record_metadata(&torrent_id, raw_info)
        .expect("record metadata");
    drop(store);
    let verified = summary_row(&configuration).await;
    assert_eq!(verified.source_size_bytes, None);
    assert_eq!(verified.total_size_bytes.as_deref(), Some("4"));
    let wire = serde_json::to_value(&verified).expect("serialize verified row");
    assert!(wire.get("source_size_bytes").is_none());

    fs::remove_dir_all(root).expect("remove magnet-size test root");
}

#[tokio::test]
async fn startup_projects_verified_metadata_name() {
    let root = test_root("metadata-name");
    let configuration = config(&root);
    let raw_info = b"d5:filesld6:lengthi4e4:pathl8:file.bineee4:name5:named12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
    let info_hash: [u8; 20] = Sha1::digest(raw_info).into();
    let torrent_id = encode_info_hash(info_hash);
    let configured_root = configuration.storage_roots[0].clone();
    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &[configured_root],
    )
    .expect("open store");
    let torrent_id = add_store_torrent(&mut store, "add", &torrent_id);
    store
        .record_metadata(&torrent_id, raw_info)
        .expect("record metadata");
    drop(store);

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open service");
    let summary = service
        .subscribe(SubscriptionSpec {
            selector: ViewSelector::TorrentList,
            projection: ViewProjection::Summary,
            delivery: DeliveryPolicy {
                min_interval_millis: 0,
                max_queue_bytes: 256 * 1024,
            },
            diagnostics: None,
            catalog_page: None,
        })
        .expect("summary");
    let update = summary.next_update().await.expect("summary snapshot");
    let ViewUpdatePayload::Snapshot {
        snapshot: ViewSnapshot::TorrentList { torrents, .. },
    } = update.payload
    else {
        panic!("expected torrent-list snapshot");
    };
    assert_eq!(torrents[0].display_name.as_deref(), Some("named"));
    assert!(!torrents[0].private_torrent);

    let files = service
        .subscribe(SubscriptionSpec {
            selector: ViewSelector::Torrent {
                torrent_id: torrent_id.clone(),
            },
            projection: ViewProjection::Files,
            delivery: DeliveryPolicy {
                min_interval_millis: 0,
                max_queue_bytes: 256 * 1024,
            },
            diagnostics: None,
            catalog_page: Some(crate::CatalogPageRequest::default()),
        })
        .expect("files");
    let update = files.next_update().await.expect("files snapshot");
    let ViewUpdatePayload::Snapshot {
        snapshot:
            ViewSnapshot::Files {
                filesystem_content_base,
                ..
            },
    } = update.payload
    else {
        panic!("expected files snapshot");
    };
    assert_eq!(
        filesystem_content_base.as_deref(),
        root.join("payload").join("named").to_str()
    );

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove metadata-name test root");
}

#[tokio::test]
async fn startup_projects_verified_private_flag() {
    let root = test_root("metadata-private");
    let configuration = config(&root);
    let raw_info = b"d5:filesld6:lengthi4e4:pathl8:file.bineee4:name7:private12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaa7:privatei1ee";
    let info_hash: [u8; 20] = Sha1::digest(raw_info).into();
    let torrent_id = encode_info_hash(info_hash);
    let configured_root = configuration.storage_roots[0].clone();
    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &[configured_root],
    )
    .expect("open store");
    let torrent_id = add_store_torrent(&mut store, "add", &torrent_id);
    store
        .record_metadata(&torrent_id, raw_info)
        .expect("record metadata");
    drop(store);

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open service");
    let summary = service
        .subscribe(SubscriptionSpec {
            selector: ViewSelector::TorrentList,
            projection: ViewProjection::Summary,
            delivery: DeliveryPolicy {
                min_interval_millis: 0,
                max_queue_bytes: 256 * 1024,
            },
            diagnostics: None,
            catalog_page: None,
        })
        .expect("summary");
    let update = summary.next_update().await.expect("summary snapshot");
    let ViewUpdatePayload::Snapshot {
        snapshot: ViewSnapshot::TorrentList { torrents, .. },
    } = update.payload
    else {
        panic!("expected torrent-list snapshot");
    };
    assert_eq!(torrents[0].display_name.as_deref(), Some("private"));
    assert!(torrents[0].private_torrent);
    let wire = serde_json::to_value(&torrents[0]).expect("serialize torrent view");
    assert_eq!(wire["private_torrent"], serde_json::Value::Bool(true));

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove metadata-private test root");
}

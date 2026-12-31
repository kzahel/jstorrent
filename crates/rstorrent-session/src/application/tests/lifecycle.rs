use std::fs;
use std::sync::Arc;
use std::time::Duration;

use rstorrent_engine::{
    ApplicationNetworkPrerequisite, ByteMetric, ByteMetricSink, DownloadError, NetworkConfig,
    NetworkPolicy,
};
use rstorrent_protocol::peer_wire::{
    HANDSHAKE_LENGTH, PeerMessage, decode_handshake, encode_handshake, encode_message,
};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::super::{
    ApplicationConfig, ApplicationService, ProductIdentity, drain_product_milestones,
    handle_task_outcome, source_build_id,
};
use super::support::{
    add_request, add_store_torrent, config, default_config, multi_file_info,
    persist_client_settings, spawn_metadata_peer, test_root, wait_for_active_route,
    wait_for_client_settings, wait_for_incoming_close,
};
use crate::control::encode_info_hash;
use crate::{
    CONTROL_VERSION, ClientSettings, Command, CommandResult, ConfiguredStorageRoot, DeliveryPolicy,
    DiagnosticFilter, FilePriority, ListenerPolicy, OpenViewSetOptions, OpenViewSetRequest,
    ProductStateOwner, RemovalDataPolicy, RequestEnvelope, ResponseOutcome, SessionStore,
    SubscriptionSpec, TorrentState, ViewDeliveryPolicy, ViewPatch, ViewProjection, ViewSelector,
    ViewSetError, ViewSetOwner, ViewSetUpdate, ViewSnapshot, ViewSpec,
};

#[test]
fn product_milestone_drain_replays_after_product_commit_and_preserves_gaps() {
    let root = test_root("product-drain-replay");
    let configured = ConfiguredStorageRoot::path("downloads", root.join("payload"));
    let store = Arc::new(std::sync::Mutex::new(
        SessionStore::open_ephemeral("test", std::slice::from_ref(&configured))
            .expect("open profile"),
    ));
    store
        .lock()
        .expect("lock profile")
        .handle_durable(&add_request(
            "product-drain-first",
            "1010101010101010101010101010101010101010",
        ))
        .expect("add first torrent");
    let product_state = ProductStateOwner::open_ephemeral("0.1.0").expect("open product state");
    let pending = store
        .lock()
        .expect("lock profile")
        .pending_product_milestones()
        .expect("read pending milestone");
    product_state
        .apply_milestones(&pending)
        .expect("simulate product commit before profile acknowledgement");

    let replay = drain_product_milestones(&store, &product_state).expect("replay drain");
    assert_eq!(replay.applied, 1);
    assert_eq!(
        product_state
            .summary()
            .expect("read replayed summary")
            .torrents_added,
        "1"
    );
    assert!(
        store
            .lock()
            .expect("lock profile")
            .pending_product_milestones()
            .expect("read acknowledged outbox")
            .is_empty()
    );

    store
        .lock()
        .expect("lock profile")
        .handle_durable(&add_request(
            "product-drain-second",
            "2020202020202020202020202020202020202020",
        ))
        .expect("add second torrent");
    let fresh_product = ProductStateOwner::open_ephemeral("0.1.0").expect("fresh product");
    let error = drain_product_milestones(&store, &fresh_product)
        .expect_err("a lost product watermark must not guess across a gap");
    assert!(error.contains("sequence gap"));
    assert_eq!(
        store
            .lock()
            .expect("lock profile")
            .snapshot()
            .expect("torrent state remains authoritative")
            .torrents
            .len(),
        2
    );
    assert_eq!(
        store
            .lock()
            .expect("lock profile")
            .pending_product_milestones()
            .expect("failed drain remains pending")
            .len(),
        1
    );
    assert_eq!(
        fresh_product
            .summary()
            .expect("fresh product remains unchanged")
            .torrents_added,
        "0"
    );
}

#[tokio::test]
async fn application_owns_and_joins_the_product_milestone_drain() {
    let root = test_root("product-drain-owner");
    let product_state = ProductStateOwner::open_ephemeral("0.1.0").expect("open product state");
    let mut config = default_config(&root).with_initial_network_prerequisite(
        ApplicationNetworkPrerequisite::WaitingForUnmeteredNetwork,
    );
    config.product_state = Some(product_state.clone());
    let mut application = ApplicationService::open(config)
        .await
        .expect("open application");
    application
        .dispatch(add_request(
            "product-owner-add",
            "3030303030303030303030303030303030303030",
        ))
        .await
        .expect("add through application");
    application.shutdown().await.expect("join application");

    let summary = product_state.summary().expect("read product summary");
    assert_eq!(summary.torrents_added, "1");
    let reopened = SessionStore::open(
        &root.join("profile"),
        "test",
        &[ConfiguredStorageRoot::path(
            "downloads",
            root.join("payload"),
        )],
    )
    .expect("reopen drained profile");
    assert!(
        reopened
            .pending_product_milestones()
            .expect("joined drain acknowledged outbox")
            .is_empty()
    );

    drop(reopened);
    drop(application);
    fs::remove_dir_all(root).expect("remove test root");
}

#[test]
fn fresh_profile_defaults_follow_the_network_boundary() {
    let root = test_root("fresh-network-defaults");
    let loopback = default_config(&root).with_fresh_profile_defaults();
    assert_eq!(
        loopback.initial_client_settings.listener,
        ListenerPolicy::AutomaticLoopback
    );
    assert_eq!(
        loopback.initial_client_settings.port_mapping,
        crate::PortMappingPolicy::Disabled
    );

    let mut online = default_config(&root);
    online.network.policy = NetworkPolicy::Online;
    let online = online.with_fresh_profile_defaults();
    assert_eq!(
        online.initial_client_settings.listener,
        ListenerPolicy::AutomaticLocalNetwork
    );
    assert_eq!(
        online.initial_client_settings.port_mapping,
        crate::PortMappingPolicy::Upnp
    );

    let mut offline = default_config(&root);
    offline.network.policy = NetworkPolicy::Offline;
    let offline = offline.with_fresh_profile_defaults();
    assert_eq!(
        offline.initial_client_settings.listener,
        ListenerPolicy::Disabled
    );
    assert_eq!(
        offline.initial_client_settings.port_mapping,
        crate::PortMappingPolicy::Disabled
    );
}

#[tokio::test]
async fn hello_reports_the_host_product_and_its_profile() {
    let root = test_root("hello-product");
    let mut application = ApplicationService::open(default_config(&root))
        .await
        .expect("open application without product");
    assert_eq!(application.api_hello().product, None);
    application.shutdown().await.expect("join application");
    // Shadowing would keep the first service, and its catalog, open.
    drop(application);

    let product = ProductIdentity {
        identifier: Some("com.jstorrent.check".to_owned()),
        ..ProductIdentity::for_this_build("desktop", "0.3.1")
    };
    let mut application = ApplicationService::open(default_config(&root).with_product(product))
        .await
        .expect("open application with product");
    let reported = application.api_hello().product.expect("hello product");
    assert_eq!(reported.kind, "desktop");
    assert_eq!(reported.version, "0.3.1");
    assert_eq!(reported.build_id, source_build_id());
    assert!(!reported.target.is_empty());
    assert_eq!(reported.identifier.as_deref(), Some("com.jstorrent.check"));
    assert_eq!(reported.profile_id, "test");
    assert_eq!(
        reported.profile_location,
        Some(root.join("profile").display().to_string())
    );
    application.shutdown().await.expect("join application");
    drop(application);
    fs::remove_dir_all(root).expect("remove test root");
}

async fn connect_application_active(
    service: &ApplicationService,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
) -> tokio::net::TcpStream {
    let address = service
        .incoming_peer_snapshot()
        .expect("incoming service enabled")
        .listen_address;
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("connect application active route");
    stream
        .write_all(&encode_handshake(info_hash, peer_id))
        .await
        .expect("send active-route handshake");
    let mut handshake = [0; HANDSHAKE_LENGTH];
    stream
        .read_exact(&mut handshake)
        .await
        .expect("read active-route handshake");
    decode_handshake(&handshake, info_hash).expect("valid active-route handshake");
    stream
}

async fn wait_for_incoming_established(service: &ApplicationService, expected: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = service
                .incoming_peer_snapshot()
                .expect("incoming service remains active");
            if snapshot.established == expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("incoming peer count did not converge");
}

#[tokio::test]
async fn application_shutdown_closes_view_sets_and_wakes_waiters() {
    let root = test_root("view-set-shutdown");
    let mut service = ApplicationService::open(config(&root))
        .await
        .expect("open application");
    let owner = ViewSetOwner::trusted("test-owner");
    let opened = service
        .open_view_set(
            owner.clone(),
            OpenViewSetRequest {
                views: vec![ViewSpec::TorrentList {
                    view_id: "library".to_owned(),
                    delivery: ViewDeliveryPolicy::default(),
                }],
                options: OpenViewSetOptions::default(),
            },
        )
        .expect("open view set");
    let view_set = service
        .view_set(&owner, &opened.view_set_id)
        .expect("view set handle");
    let cursor = opened.initial.cursor;
    let waiter = tokio::spawn(async move { view_set.next_updates(&cursor, 20_000).await });
    tokio::task::yield_now().await;

    service.shutdown().await.expect("shutdown");
    let result = tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
        .await
        .expect("waiter timed out")
        .expect("waiter task");
    assert_eq!(result, Err(ViewSetError::Closed));
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn ephemeral_application_owns_loopback_state_until_joined_shutdown() {
    let root = test_root("ephemeral-loopback");
    let payload_root = root.join("payload");
    fs::create_dir_all(&payload_root).expect("pre-provision payload root");
    let absent_profile = root.join("profile-was-never-configured");
    let raw_info = multi_file_info();
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let torrent_id = encode_info_hash(info_hash);
    let (address, peer_task) = spawn_metadata_peer(raw_info).await;
    let mut application_config = ApplicationConfig::ephemeral(
        "ephemeral-test".to_owned(),
        vec![ConfiguredStorageRoot::path(
            "downloads",
            payload_root.clone(),
        )],
        NetworkConfig::new(
            NetworkPolicy::LoopbackOnly,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(5),
        ),
    );
    application_config.peer_transport_policy = rstorrent_engine::PeerTransportPolicy::TcpOnly;
    let mut service = ApplicationService::open(application_config.clone())
        .await
        .expect("open ephemeral application");
    assert!(!absent_profile.exists());
    let usage = service
        .store
        .lock()
        .expect("session store")
        .page_usage()
        .expect("session page usage");
    assert!(usage.page_count <= usage.maximum_page_count);

    let diagnostics = service
        .subscribe(SubscriptionSpec {
            selector: ViewSelector::TorrentList,
            projection: ViewProjection::Diagnostics,
            delivery: DeliveryPolicy {
                min_interval_millis: 0,
                max_queue_bytes: 256 * 1024,
            },
            diagnostics: Some(DiagnosticFilter::default()),
            catalog_page: None,
        })
        .expect("diagnostic subscription")
        .next_update()
        .await
        .expect("diagnostic snapshot");
    assert!(
        serde_json::to_string(&diagnostics)
            .expect("encode diagnostics")
            .contains("ephemeral")
    );

    let response = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "ephemeral-add".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{torrent_id}&x.pe={address}"),
                storage_root: "downloads".to_owned(),
                start_content: false,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .await
        .expect("add ephemeral metadata-only torrent");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("ephemeral add result"),
    };
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            tokio::task::yield_now().await;
            let response = service
                .dispatch(RequestEnvelope {
                    version: CONTROL_VERSION,
                    request_id: "ephemeral-wait".to_owned(),
                    expected_revision: None,
                    command: Command::Snapshot,
                })
                .await
                .expect("ephemeral snapshot");
            let ResponseOutcome::Success { snapshot } = response.outcome else {
                panic!("snapshot failed");
            };
            if snapshot.torrents[0].metadata_available {
                break;
            }
        }
    })
    .await
    .expect("ephemeral metadata timed out");
    tokio::time::timeout(std::time::Duration::from_secs(1), peer_task)
        .await
        .expect("ephemeral peer did not join")
        .expect("ephemeral peer task");

    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "ephemeral-selection".to_owned(),
            expected_revision: None,
            command: Command::SetFilePriority {
                torrent_id: torrent_id.clone(),
                file_indices: vec![1],
                priority: FilePriority::Skip,
            },
        })
        .await
        .expect("change ephemeral selection");
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "ephemeral-setting".to_owned(),
            expected_revision: None,
            command: Command::SetShowAddOptions { show: false },
        })
        .await
        .expect("change ephemeral setting");
    service
        .speed_recorder
        .record(ByteMetric::PayloadReceived, 4096);

    let owner = ViewSetOwner::trusted("ephemeral-client");
    let opened = service
        .open_view_set(
            owner.clone(),
            OpenViewSetRequest {
                views: vec![ViewSpec::TorrentList {
                    view_id: "library".to_owned(),
                    delivery: ViewDeliveryPolicy::default(),
                }],
                options: OpenViewSetOptions::default(),
            },
        )
        .expect("open ephemeral view set");
    service
        .close_view_set(&owner, &opened.view_set_id)
        .expect("close last ephemeral view set");
    let snapshot = service
        .store
        .lock()
        .expect("session store")
        .snapshot()
        .expect("snapshot after detachment");
    assert_eq!(snapshot.torrents[0].skip_files, vec![1]);
    assert!(!snapshot.storage.show_add_options);
    assert!(!absent_profile.exists());
    assert_eq!(
        fs::read_dir(&payload_root)
            .expect("read payload root")
            .count(),
        0
    );

    service.shutdown().await.expect("joined ephemeral shutdown");
    assert!(
        service
            .store
            .lock()
            .expect("session store after shutdown")
            .load_dht_snapshot()
            .expect("load in-memory DHT snapshot")
            .is_some()
    );
    drop(service);
    assert!(!absent_profile.exists());
    assert_eq!(
        fs::read_dir(&payload_root)
            .expect("read payload root")
            .count(),
        0
    );

    let mut fresh = ApplicationService::open(application_config)
        .await
        .expect("open fresh ephemeral application");
    let fresh_snapshot = fresh
        .store
        .lock()
        .expect("fresh session store")
        .snapshot()
        .expect("fresh snapshot");
    assert_eq!(fresh_snapshot.revision, "0");
    assert!(fresh_snapshot.torrents.is_empty());
    assert!(fresh_snapshot.storage.show_add_options);
    assert!(
        fresh
            .store
            .lock()
            .expect("fresh session store")
            .load_dht_snapshot()
            .expect("load fresh DHT snapshot")
            .is_none()
    );
    fresh.shutdown().await.expect("shutdown fresh application");
    drop(fresh);
    fs::remove_dir_all(root).expect("remove ephemeral test root");
}

#[tokio::test]
async fn ephemeral_application_opens_and_closes_offline_without_a_profile() {
    let root = test_root("ephemeral-offline");
    let payload_root = root.join("payload");
    fs::create_dir_all(&payload_root).expect("pre-provision payload root");
    let absent_profile = root.join("profile-was-never-configured");
    let mut application_config = ApplicationConfig::ephemeral(
        "offline-ephemeral".to_owned(),
        vec![ConfiguredStorageRoot::path(
            "downloads",
            payload_root.clone(),
        )],
        NetworkConfig::new(
            NetworkPolicy::Offline,
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(1),
        ),
    );
    application_config.dht.bootstrap_nodes.clear();
    let mut service = ApplicationService::open(application_config)
        .await
        .expect("open offline ephemeral application");
    assert_eq!(service.revision().expect("offline revision"), 0);
    assert!(!absent_profile.exists());
    let settings = ClientSettings {
        listener: ListenerPolicy::AutomaticLoopback,
        peer_connection_limit: 17,
        upload_slots: 0,
        upload_rate_limit: crate::TransferRateLimit::Limited {
            bytes_per_second: 12 * 1_024,
        },
        download_rate_limit: crate::TransferRateLimit::Limited {
            bytes_per_second: 48 * 1_024,
        },
        ..ClientSettings::default()
    };
    let response = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "ephemeral-live-client-settings".to_owned(),
            expected_revision: Some("0".to_owned()),
            command: Command::UpdateClientSettings {
                patch: settings.clone().into(),
            },
        })
        .await
        .expect("apply ephemeral client settings");
    assert!(matches!(response.outcome, ResponseOutcome::Success { .. }));
    let runtime = wait_for_client_settings(&service, |runtime| {
        runtime.configured == settings
            && runtime.transport_application == crate::ClientSettingsApplicationState::Applied
            && runtime.peer_connections_application
                == crate::ClientSettingsApplicationState::Applied
            && runtime.upload_slots_application == crate::ClientSettingsApplicationState::Applied
            && runtime.bandwidth_application == crate::ClientSettingsApplicationState::Applied
    })
    .await;
    assert_eq!(runtime.effective_peer_connection_limit, 17);
    assert_eq!(runtime.effective_upload_slots, 0);
    assert_eq!(
        runtime.effective_upload_rate_limit,
        settings.upload_rate_limit
    );
    assert_eq!(
        runtime.effective_download_rate_limit,
        settings.download_rate_limit
    );
    assert!(service.incoming_peer_snapshot().is_some());
    assert_eq!(service.revision().expect("ephemeral revision"), 1);
    assert!(!absent_profile.exists());
    service
        .shutdown()
        .await
        .expect("shutdown offline ephemeral application");
    assert!(service.incoming_peer_snapshot().is_none());
    drop(service);
    assert!(!absent_profile.exists());
    assert_eq!(
        fs::read_dir(&payload_root)
            .expect("read payload root")
            .count(),
        0
    );
    fs::remove_dir_all(root).expect("remove offline ephemeral test root");
}

#[tokio::test]
async fn clear_app_data_reopens_empty_profile_and_preserves_external_files() {
    let root = test_root("clear-app-data");
    let payload = root.join("payload");
    fs::create_dir_all(&payload).expect("create payload root");
    let external_file = payload.join("unrelated.txt");
    fs::write(&external_file, b"keep").expect("write unrelated file");
    let mut configuration = config(&root);
    configuration.storage_roots.clear();
    let mut service = ApplicationService::open(configuration.clone())
        .await
        .expect("open application");
    service
        .install_path_storage_root(&payload)
        .expect("register selected root");
    let subscriptions = service.subscription_handle();
    let spec = SubscriptionSpec {
        selector: ViewSelector::TorrentList,
        projection: ViewProjection::Summary,
        delivery: DeliveryPolicy {
            min_interval_millis: 0,
            max_queue_bytes: 64 * 1024,
        },
        diagnostics: None,
        catalog_page: None,
    };
    let original = subscriptions
        .subscribe(spec.clone())
        .expect("original stream");
    let original_epoch = original
        .next_update()
        .await
        .expect("original snapshot")
        .epoch;
    let profile_root = root.join("profile");
    let private_sentinel = profile_root.join("unrelated-private.txt");
    fs::write(&private_sentinel, b"keep").expect("write private sentinel");
    let invalid = service
        .dispatch(RequestEnvelope {
            version: 0,
            request_id: "clear-invalid-version".to_owned(),
            expected_revision: None,
            command: Command::ClearAppData,
        })
        .await
        .expect("invalid version response");
    assert!(matches!(invalid.outcome, ResponseOutcome::Error { .. }));
    assert_eq!(service.storage_snapshot().unwrap().roots.len(), 1);
    let response = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "clear-empty-app-data".to_owned(),
            expected_revision: None,
            command: Command::ClearAppData,
        })
        .await
        .expect("clear app data");
    assert!(matches!(response.outcome, ResponseOutcome::Success { .. }));
    assert!(service.storage_snapshot().unwrap().roots.is_empty());
    assert_eq!(service.revision().unwrap(), 0);
    assert_eq!(fs::read(&external_file).unwrap(), b"keep");
    assert_eq!(fs::read(&private_sentinel).unwrap(), b"keep");
    assert_eq!(original.next_update().await, None);
    let fresh = subscriptions.subscribe(spec.clone()).expect("fresh stream");
    let fresh_snapshot = fresh.next_update().await.expect("fresh snapshot");
    assert_ne!(fresh_snapshot.epoch, original_epoch);
    assert_eq!(fresh_snapshot.revision, "0");
    service.shutdown().await.expect("shutdown cleared service");
    assert_eq!(fresh.next_update().await, None);
    assert!(matches!(
        subscriptions.subscribe(spec),
        Err(crate::SubscriptionError::Closed)
    ));
    drop(service);
    let mut reopened = ApplicationService::open(configuration)
        .await
        .expect("reopen cleared profile");
    assert!(reopened.storage_snapshot().unwrap().roots.is_empty());
    reopened
        .shutdown()
        .await
        .expect("shutdown reopened service");
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn clear_app_data_rejects_retained_torrents_without_mutation() {
    let root = test_root("clear-app-data-retained");
    let mut service = ApplicationService::open(config(&root))
        .await
        .expect("open application");
    let added = service
        .dispatch(add_request("clear-retained-add", &"ac".repeat(20)))
        .await
        .expect("add torrent");
    assert!(matches!(added.outcome, ResponseOutcome::Success { .. }));
    let refused = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "clear-retained-refused".to_owned(),
            expected_revision: None,
            command: Command::ClearAppData,
        })
        .await
        .expect("clear response");
    assert!(matches!(refused.outcome, ResponseOutcome::Error { .. }));
    assert_eq!(service.storage_snapshot().unwrap().roots.len(), 1);
    assert_eq!(
        service
            .store_mut()
            .unwrap()
            .snapshot()
            .unwrap()
            .torrents
            .len(),
        1
    );
    service.shutdown().await.expect("shutdown application");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn pause_is_durable_and_prevents_restart() {
    let root = test_root("pause");
    let info_hash = "000102030405060708090a0b0c0d0e0f10111213";
    let mut service = ApplicationService::open(config(&root))
        .await
        .expect("open service");
    let response = service
        .dispatch(add_request("add", info_hash))
        .await
        .expect("add");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("pause add result"),
    };
    let paused = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pause".to_owned(),
            expected_revision: None,
            command: Command::Pause {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("pause");
    let ResponseOutcome::Success { snapshot } = paused.outcome else {
        panic!("pause should succeed");
    };
    assert_eq!(snapshot.torrents[0].state, TorrentState::Paused);
    service.shutdown().await.expect("shutdown");
    drop(service);

    let mut reopened = ApplicationService::open(config(&root))
        .await
        .expect("reopen service");
    let snapshot = reopened
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "snapshot".to_owned(),
            expected_revision: None,
            command: Command::Snapshot,
        })
        .await
        .expect("snapshot");
    let ResponseOutcome::Success { snapshot } = snapshot.outcome else {
        panic!("snapshot should succeed");
    };
    assert_eq!(snapshot.torrents[0].state, TorrentState::Paused);
    reopened.shutdown().await.expect("shutdown reopened");
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn pause_joins_content_peer_before_view_set_removal() {
    let root = test_root("pause-peer-cleanup");
    let configuration = config(&root);
    persist_client_settings(
        &configuration,
        ClientSettings {
            listener: ListenerPolicy::AutomaticLoopback,
            ..ClientSettings::default()
        },
    );
    let payload = b"view";
    let mut raw_info =
        b"d5:filesld6:lengthi4e4:pathl4:testeee4:name4:root12:piece lengthi4e6:pieces20:".to_vec();
    raw_info.extend_from_slice(&Sha1::digest(payload));
    raw_info.push(b'e');
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let torrent_id = encode_info_hash(info_hash);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind paused content peer");
    let address = listener.local_addr().expect("content peer address");
    let (closed_sender, mut closed_receiver) = tokio::sync::mpsc::unbounded_channel();
    let peer_task = tokio::spawn(async move {
        for generation in 0..4 {
            let (mut stream, _) = listener.accept().await.expect("accept content peer");
            let mut handshake = [0; HANDSHAKE_LENGTH];
            stream
                .read_exact(&mut handshake)
                .await
                .expect("read content handshake");
            decode_handshake(&handshake, info_hash).expect("content handshake identity");
            stream
                .write_all(&encode_handshake(info_hash, *b"-RS-APP-PAUSE-000000"))
                .await
                .expect("send content handshake");
            stream
                .write_all(&encode_message(&PeerMessage::Bitfield(vec![0x80])).expect("bitfield"))
                .await
                .expect("send content bitfield");
            let mut buffer = [0; 128];
            loop {
                if stream
                    .read(&mut buffer)
                    .await
                    .expect("wait for lifecycle fence")
                    == 0
                {
                    break;
                }
            }
            closed_sender
                .send(generation)
                .expect("report closed content generation");
        }
    });

    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &configuration.storage_roots,
    )
    .expect("open setup store");
    let response = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-paused-content".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{torrent_id}&x.pe={address}"),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add content torrent");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("content add result"),
    };
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record content metadata");
    drop(store);

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open content service");
    wait_for_active_route(&service, 1).await;
    let active_control = service
        .active_download()
        .expect("active content generation")
        .1
        .control
        .clone();
    assert!(active_control.incoming_content_routable());
    let mut incoming_peer =
        connect_application_active(&service, info_hash, *b"-RS-ACTIVE-PAUSE-000").await;
    wait_for_incoming_established(&service, 1).await;
    let owner = ViewSetOwner::trusted("pause-peer-owner");
    let opened = service
        .open_view_set(
            owner.clone(),
            OpenViewSetRequest {
                views: vec![
                    ViewSpec::TorrentPeers {
                        view_id: "peers".to_owned(),
                        torrent_id: torrent_id.clone(),
                        delivery: ViewDeliveryPolicy::default(),
                    },
                    ViewSpec::TorrentSummary {
                        view_id: "summary".to_owned(),
                        torrent_id: torrent_id.clone(),
                        delivery: ViewDeliveryPolicy::default(),
                    },
                ],
                options: OpenViewSetOptions::default(),
            },
        )
        .expect("open peer view set");
    let view_set = service
        .view_set(&owner, &opened.view_set_id)
        .expect("peer view set handle");
    let mut cursor = opened.initial.cursor.clone();
    let mut summary_torrent = opened
        .initial
        .updates
        .iter()
        .find_map(|update| match update {
            ViewSetUpdate::Snapshot {
                snapshot: ViewSnapshot::Torrent { torrent, .. },
                ..
            } => torrent.clone(),
            _ => None,
        })
        .expect("initial selected torrent");
    let mut active_peer = opened
        .initial
        .updates
        .iter()
        .find_map(|update| match update {
            ViewSetUpdate::Snapshot {
                snapshot: ViewSnapshot::Peers { peers, .. },
                ..
            } => peers
                .iter()
                .find(|peer| peer.lifecycle == crate::PeerLifecycle::Connected)
                .map(|peer| peer.connection_id.clone()),
            _ => None,
        });
    if active_peer.is_none() {
        active_peer = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                let batch = view_set
                    .next_updates(&cursor, 1_000)
                    .await
                    .expect("connected peer update");
                cursor = batch.cursor.clone();
                if let Some(connection_id) = batch.updates.iter().find_map(|update| match update {
                    ViewSetUpdate::Snapshot {
                        snapshot: ViewSnapshot::Peers { peers, .. },
                        ..
                    } => peers
                        .iter()
                        .find(|peer| peer.lifecycle == crate::PeerLifecycle::Connected)
                        .map(|peer| peer.connection_id.clone()),
                    ViewSetUpdate::Patch {
                        patch:
                            ViewPatch::Peers {
                                upsert, updates, ..
                            },
                        ..
                    } => upsert
                        .iter()
                        .find(|peer| peer.lifecycle == crate::PeerLifecycle::Connected)
                        .map(|peer| peer.connection_id.clone())
                        .or_else(|| {
                            updates.iter().find_map(|update| {
                                update
                                    .fields
                                    .iter()
                                    .any(|field| {
                                        matches!(
                                            field,
                                            crate::PeerFieldUpdate::Lifecycle {
                                                value: crate::PeerLifecycle::Connected
                                            }
                                        )
                                    })
                                    .then(|| update.connection_id.clone())
                            })
                        }),
                    _ => None,
                }) {
                    break Some(connection_id);
                }
            }
        })
        .await
        .expect("content peer never became visible");
    }
    let active_peer = active_peer.expect("connected content peer row");

    let paused = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pause-content".to_owned(),
            expected_revision: None,
            command: Command::Pause {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("pause content torrent");
    let ResponseOutcome::Success { snapshot } = paused.outcome else {
        panic!("pause should succeed");
    };
    assert_eq!(snapshot.torrents[0].state, TorrentState::Paused);
    wait_for_incoming_close(&mut incoming_peer, "pause").await;
    assert!(!active_control.incoming_content_routable());
    let incoming_terminal = service
        .incoming_peer_snapshot()
        .expect("incoming listener remains active");
    assert_eq!(incoming_terminal.registrations, 0);
    assert_eq!(incoming_terminal.established, 0);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), closed_receiver.recv())
            .await
            .expect("content peer did not close before pause receipt"),
        Some(0)
    );

    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        let mut removed = false;
        let mut summary_is_terminal = false;
        while !removed || !summary_is_terminal {
            let batch = view_set
                .next_updates(&cursor, 1_000)
                .await
                .expect("terminal peer updates");
            cursor = batch.cursor.clone();
            for update in batch.updates {
                match update {
                    ViewSetUpdate::Patch {
                        patch: ViewPatch::Peers { removed: ids, .. },
                        ..
                    } => removed |= ids.contains(&active_peer),
                    ViewSetUpdate::Patch {
                        patch:
                            ViewPatch::Torrent {
                                change: crate::TorrentViewChange::Update { update },
                            },
                        ..
                    } => {
                        update
                            .apply(&mut summary_torrent)
                            .expect("selected torrent update");
                        summary_is_terminal |= summary_torrent.active_peer_connections == 0
                            && summary_torrent.payload_download_rate_bytes == "0";
                    }
                    ViewSetUpdate::Patch {
                        patch:
                            ViewPatch::Torrent {
                                change:
                                    crate::TorrentViewChange::Replace {
                                        torrent: Some(torrent),
                                    },
                            },
                        ..
                    } => {
                        summary_torrent = torrent;
                        summary_is_terminal |= summary_torrent.active_peer_connections == 0
                            && summary_torrent.payload_download_rate_bytes == "0";
                    }
                    ViewSetUpdate::Snapshot {
                        snapshot:
                            ViewSnapshot::Torrent {
                                torrent: Some(torrent),
                            },
                        ..
                    } => {
                        summary_is_terminal |= torrent.active_peer_connections == 0
                            && torrent.payload_download_rate_bytes == "0";
                    }
                    _ => {}
                }
            }
        }
    })
    .await
    .expect("pause did not publish terminal peer views");

    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "resume-content-lifecycle".to_owned(),
            expected_revision: None,
            command: Command::Resume {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("resume active content");
    wait_for_active_route(&service, 1).await;
    let recheck_control = service
        .active_download()
        .expect("resumed content generation")
        .1
        .control
        .clone();
    assert!(recheck_control.incoming_content_routable());
    let mut recheck_peer =
        connect_application_active(&service, info_hash, *b"-RS-ACTIVE-RECHECK-0").await;
    wait_for_incoming_established(&service, 1).await;
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "force-recheck-active-content".to_owned(),
            expected_revision: None,
            command: Command::ForceRecheck {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("force recheck active content");
    wait_for_incoming_close(&mut recheck_peer, "force recheck").await;
    assert!(!recheck_control.incoming_content_routable());
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), closed_receiver.recv())
            .await
            .expect("rechecked content peer did not close"),
        Some(1)
    );

    wait_for_active_route(&service, 1).await;
    let archive_control = service
        .active_download()
        .expect("rechecked content generation")
        .1
        .control
        .clone();
    assert!(archive_control.incoming_content_routable());
    let mut archive_peer =
        connect_application_active(&service, info_hash, *b"-RS-ACTIVE-ARCHIVE-0").await;
    wait_for_incoming_established(&service, 1).await;
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "archive-active-content".to_owned(),
            expected_revision: None,
            command: Command::Archive {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("archive active content");
    wait_for_incoming_close(&mut archive_peer, "archive").await;
    assert!(!archive_control.incoming_content_routable());
    wait_for_active_route(&service, 0).await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), closed_receiver.recv())
            .await
            .expect("archived content peer did not close"),
        Some(2)
    );

    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "restore-active-content".to_owned(),
            expected_revision: None,
            command: Command::RestoreArchive {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("restore active content");
    // Restore leaves the archived torrent paused until it is started again.
    wait_for_active_route(&service, 0).await;
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "resume-restored-content".to_owned(),
            expected_revision: None,
            command: Command::Resume {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("resume restored content");
    wait_for_active_route(&service, 1).await;
    let removal_control = service
        .active_download()
        .expect("restored content generation")
        .1
        .control
        .clone();
    assert!(removal_control.incoming_content_routable());
    let mut removal_peer =
        connect_application_active(&service, info_hash, *b"-RS-ACTIVE-REMOVE-00").await;
    wait_for_incoming_established(&service, 1).await;
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "remove-active-content".to_owned(),
            expected_revision: None,
            command: Command::RemoveTorrent {
                torrent_id: torrent_id.clone(),
                data: RemovalDataPolicy::Keep,
            },
        })
        .await
        .expect("remove active content");
    wait_for_incoming_close(&mut removal_peer, "removal").await;
    assert!(!removal_control.incoming_content_routable());
    wait_for_active_route(&service, 0).await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), closed_receiver.recv())
            .await
            .expect("removed content peer did not close"),
        Some(3)
    );
    tokio::time::timeout(Duration::from_secs(1), peer_task)
        .await
        .expect("content lifecycle generations did not join")
        .expect("content lifecycle peer task");
    assert!(!service.torrent_runtimes.contains_key(&torrent_id));

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn owner_cleanup_failure_is_not_accepted_as_joined_pause() {
    let root = test_root("pause-cleanup-failure");
    let configuration = config(&root);
    let info_hash = "000102030405060708090a0b0c0d0e0f10111213";
    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &configuration.storage_roots,
    )
    .expect("open setup store");
    let torrent_id = add_store_torrent(&mut store, "add-cleanup-failure", info_hash);
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pause-cleanup-failure".to_owned(),
            expected_revision: None,
            command: Command::Pause {
                torrent_id: torrent_id.clone(),
            },
        })
        .expect("persist paused intent");
    drop(store);

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open paused service");
    let result = handle_task_outcome(
        &service.store,
        &service.storage_roots,
        &service.views,
        &torrent_id,
        Err(DownloadError::PeerCleanup {
            failure: "download cancelled".to_owned(),
            cleanup: "one peer connection remains".to_owned(),
        }),
    );
    assert!(
        result
            .expect_err("cleanup failure must propagate")
            .contains("one peer connection remains")
    );

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

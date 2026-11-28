use std::collections::BTreeMap;
use std::fs;
use std::net::Ipv4Addr;
use std::time::Duration;

use rstorrent_engine::DEFAULT_PEER_ID;
use rstorrent_protocol::metadata::encode_extension_handshake;
use rstorrent_protocol::peer_wire::{BlockRequest, PeerMessage, encode_message};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::super::ApplicationService;
use super::support::{
    add_store_torrent, available_port_on, client_settings_runtime, config,
    connect_application_seed, connect_application_seed_with_expected_availability,
    connect_application_seed_with_extensions, persist_client_settings, read_peer_message,
    single_file_info, test_root, torrent_peer_views, wait_for_client_settings,
    wait_for_seed_registrations, wait_for_torrent_state,
};
use crate::control::encode_info_hash;
use crate::{
    CONTROL_VERSION, ClientSettings, Command, DeliveryPolicy, ListenerPolicy, PeerDirection,
    PeerFlagView, PeerLifecycle, PeerRole, PeerSourceView, PeerTransportKind, RemovalDataPolicy,
    RequestEnvelope, SessionStore, SubscriptionSpec, SwarmCatalogState, SwarmPeerState,
    SwarmPeerView, TorrentState, ViewProjection, ViewSelector, ViewSnapshot, ViewUpdatePayload,
};

async fn torrent_summary(service: &ApplicationService, torrent_id: &str) -> crate::TorrentView {
    let subscription = service
        .subscribe(SubscriptionSpec {
            selector: ViewSelector::Torrent {
                torrent_id: torrent_id.to_owned(),
            },
            projection: ViewProjection::Summary,
            delivery: DeliveryPolicy {
                min_interval_millis: 0,
                max_queue_bytes: 8 * 1_024,
            },
            diagnostics: None,
            catalog_page: None,
        })
        .expect("subscribe to torrent summary");
    let update = subscription
        .next_update()
        .await
        .expect("initial torrent summary snapshot");
    let ViewUpdatePayload::Snapshot {
        snapshot: ViewSnapshot::Torrent {
            torrent: Some(torrent),
        },
    } = update.payload
    else {
        panic!("expected selected torrent summary snapshot");
    };
    torrent
}

async fn torrent_swarm_view(
    service: &ApplicationService,
    torrent_id: &str,
) -> (SwarmCatalogState, Vec<SwarmPeerView>) {
    let subscription = service
        .subscribe(SubscriptionSpec {
            selector: ViewSelector::Torrent {
                torrent_id: torrent_id.to_owned(),
            },
            projection: ViewProjection::Swarm,
            delivery: DeliveryPolicy {
                min_interval_millis: 0,
                max_queue_bytes: 4096,
            },
            diagnostics: None,
            catalog_page: None,
        })
        .expect("subscribe to torrent swarm");
    let update = subscription
        .next_update()
        .await
        .expect("initial torrent swarm snapshot");
    let ViewUpdatePayload::Snapshot {
        snapshot: ViewSnapshot::Swarm { state, peers, .. },
    } = update.payload
    else {
        panic!("expected torrent swarm snapshot");
    };
    (state, peers)
}

#[tokio::test]
async fn seed_goal_crossing_and_live_limits_reconcile_and_restart_exactly() {
    let root = test_root("seed-goal-admission");
    let configuration = config(&root);
    persist_client_settings(
        &configuration,
        ClientSettings {
            listener: ListenerPolicy::AutomaticLoopback,
            active_seeds: crate::ActiveSeedLimit::Limited { torrents: 1 },
            ..ClientSettings::default()
        },
    );
    fs::create_dir_all(root.join("payload")).expect("create seed payload root");
    let payload = b"abcdefg";
    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &configuration.storage_roots,
    )
    .expect("open seed-goal store");
    let mut seeds = Vec::new();
    for sequence in 0..2 {
        let name = format!("goal-seed-{sequence}.bin");
        let raw_info = single_file_info(&name, payload, payload.len());
        let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
        let torrent_id = add_store_torrent(
            &mut store,
            &format!("add-goal-seed-{sequence}"),
            &encode_info_hash(info_hash),
        );
        store
            .record_metadata(&torrent_id, &raw_info)
            .expect("record seed metadata");
        store
            .record_pieces(&torrent_id, &[0])
            .expect("record seed piece");
        store.mark_complete(&torrent_id).expect("complete seed");
        fs::write(root.join("payload").join(name), payload).expect("write seed payload");
        seeds.push((torrent_id, info_hash));
    }
    seeds.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    let preferred = seeds[0].clone();
    let initially_goal_unmet = seeds[1].clone();
    store
        .replace_accounting_batch(&[
            crate::store::TorrentAccountingUpdate {
                torrent_id: preferred.0.parse().expect("preferred owner"),
                accounting: crate::store::TorrentAccounting {
                    total_uploaded: 14,
                    total_downloaded: 7,
                    active_seconds: 1_801,
                    finished_seconds: 100,
                    seeding_seconds: 100,
                    tracker_complete: Some(2),
                    tracker_incomplete: Some(100),
                },
            },
            crate::store::TorrentAccountingUpdate {
                torrent_id: initially_goal_unmet.0.parse().expect("goal-unmet owner"),
                accounting: crate::store::TorrentAccounting {
                    total_uploaded: 13,
                    total_downloaded: 7,
                    active_seconds: 1_801,
                    finished_seconds: 100,
                    seeding_seconds: 100,
                    tracker_complete: Some(2),
                    tracker_incomplete: Some(0),
                },
            },
        ])
        .expect("seed rank accounting");
    drop(store);

    let mut service = ApplicationService::open(configuration.clone())
        .await
        .expect("open ranked seed service");
    wait_for_seed_registrations(&service, 1).await;
    assert_eq!(
        service.admitted_seeds,
        [initially_goal_unmet.0.clone()].into_iter().collect()
    );
    let runtime = client_settings_runtime(&service).await;
    assert_eq!(
        runtime.effective_active_seeds,
        crate::ActiveSeedLimit::Limited { torrents: 1 }
    );
    assert_eq!(runtime.active_seed_count, 1);
    assert_eq!(runtime.inactive_seed_count, 0);
    let active_view = torrent_summary(&service, &initially_goal_unmet.0).await;
    assert_eq!(
        active_view.operational_state,
        crate::TorrentOperationalState::Seeding
    );
    assert_eq!(active_view.lifetime.uploaded_payload_bytes, "13");
    assert_eq!(active_view.lifetime.downloaded_payload_bytes, "7");
    assert_eq!(
        active_view.lifetime.share_ratio_hundredths.as_deref(),
        Some("185")
    );
    assert_eq!(
        active_view.seeding.admission,
        crate::SeedAdmissionView::Active
    );
    assert_eq!(
        active_view.seeding.goal.as_ref().map(|goal| goal.status),
        Some(crate::SeedGoalStatusView::Unmet)
    );
    let queued_view = torrent_summary(&service, &preferred.0).await;
    assert_eq!(
        queued_view.operational_state,
        crate::TorrentOperationalState::Queued
    );
    assert_eq!(
        queued_view.seeding.admission,
        crate::SeedAdmissionView::Queued
    );
    let generations = service
        .torrent_runtimes
        .iter()
        .map(|(torrent_id, runtime)| (torrent_id.clone(), runtime.generation()))
        .collect::<BTreeMap<_, _>>();

    let (mut peer, mut decoder, mut pending) = connect_application_seed_with_expected_availability(
        &service,
        initially_goal_unmet.1,
        *b"-RS-GOAL-CROSS-00000",
        false,
        vec![0b1000_0000],
    )
    .await;
    peer.write_all(&encode_message(&PeerMessage::Interested).expect("encode interest"))
        .await
        .expect("send interest");
    assert_eq!(
        read_peer_message(&mut peer, &mut decoder, &mut pending).await,
        PeerMessage::Unchoke
    );
    peer.write_all(
        &encode_message(&PeerMessage::Request(BlockRequest {
            index: 0,
            begin: 0,
            length: 1,
        }))
        .expect("encode one-byte request"),
    )
    .await
    .expect("request goal-crossing byte");
    assert_eq!(
        read_peer_message(&mut peer, &mut decoder, &mut pending).await,
        PeerMessage::Piece {
            index: 0,
            begin: 0,
            block: b"a".to_vec(),
        }
    );
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "reconcile-seed-goal-crossing".to_owned(),
            expected_revision: None,
            command: Command::Snapshot,
        })
        .await
        .expect("reconcile crossed seed goal");
    assert_eq!(peer.read(&mut [0; 1]).await.expect("demoted peer close"), 0);
    wait_for_seed_registrations(&service, 1).await;
    assert_eq!(
        service.admitted_seeds,
        [preferred.0.clone()].into_iter().collect()
    );
    let crossed_view = torrent_summary(&service, &initially_goal_unmet.0).await;
    assert_eq!(
        crossed_view.operational_state,
        crate::TorrentOperationalState::Queued
    );
    assert_eq!(crossed_view.lifetime.uploaded_payload_bytes, "14");
    assert_eq!(
        crossed_view.lifetime.share_ratio_hundredths.as_deref(),
        Some("200")
    );
    assert_eq!(
        crossed_view.seeding.admission,
        crate::SeedAdmissionView::Queued
    );
    let crossed_goal = crossed_view.seeding.goal.expect("completed seed goal");
    assert_eq!(crossed_goal.status, crate::SeedGoalStatusView::Met);
    assert!(crossed_goal.share_ratio_met);
    service
        .maintain_accounting(true)
        .expect("flush crossed seed goal accounting");
    assert_eq!(
        service
            .store_mut()
            .unwrap()
            .load_resume(&initially_goal_unmet.0)
            .unwrap()
            .accounting
            .total_uploaded,
        14
    );

    for (request_id, limit, expected) in [
        (
            "zero-active-seeds",
            crate::ActiveSeedLimit::Limited { torrents: 0 },
            0,
        ),
        (
            "unlimited-active-seeds",
            crate::ActiveSeedLimit::Unlimited,
            2,
        ),
        (
            "one-active-seed",
            crate::ActiveSeedLimit::Limited { torrents: 1 },
            1,
        ),
    ] {
        service
            .dispatch(RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: request_id.to_owned(),
                expected_revision: None,
                command: Command::UpdateClientSettings {
                    patch: crate::ClientSettingsPatch {
                        active_seeds: Some(limit),
                        ..crate::ClientSettingsPatch::default()
                    },
                },
            })
            .await
            .expect("apply active-seed limit");
        wait_for_seed_registrations(&service, expected).await;
        assert_eq!(service.admitted_seeds.len(), expected);
        let runtime = client_settings_runtime(&service).await;
        assert_eq!(runtime.effective_active_seeds, limit);
        assert_eq!(runtime.active_seed_count, expected as u16);
        assert_eq!(runtime.inactive_seed_count, 0);
    }
    assert_eq!(
        service.admitted_seeds,
        [preferred.0.clone()].into_iter().collect()
    );
    for (torrent_id, _) in &seeds {
        assert!(
            service
                .store_mut()
                .unwrap()
                .load_resume(torrent_id)
                .unwrap()
                .desired_running,
            "queued seed must retain desired-running intent: {torrent_id}"
        );
    }
    assert_eq!(
        service
            .torrent_runtimes
            .iter()
            .map(|(torrent_id, runtime)| (torrent_id.clone(), runtime.generation()))
            .collect::<BTreeMap<_, _>>(),
        generations
    );

    service
        .shutdown()
        .await
        .expect("shutdown ranked seed service");
    drop(service);
    let mut reopened = ApplicationService::open(configuration)
        .await
        .expect("reopen ranked seed service");
    wait_for_seed_registrations(&reopened, 1).await;
    assert_eq!(
        reopened.admitted_seeds,
        [preferred.0.clone()].into_iter().collect()
    );
    assert_eq!(
        reopened
            .store_mut()
            .unwrap()
            .load_resume(&initially_goal_unmet.0)
            .unwrap()
            .accounting
            .total_uploaded,
        14
    );
    reopened.shutdown().await.expect("shutdown reopened seeds");
    drop(reopened);
    fs::remove_dir_all(root).expect("remove seed-goal root");
}

#[tokio::test]
async fn seed_stop_limit_stops_durably_and_keep_seeding_survives_restart() {
    let root = test_root("seed-stop-limit");
    let configuration = config(&root);
    persist_client_settings(
        &configuration,
        ClientSettings {
            listener: ListenerPolicy::AutomaticLoopback,
            seed_stop_ratio_percent: crate::SeedStopLimit::Limited { value: 200 },
            ..ClientSettings::default()
        },
    );
    fs::create_dir_all(root.join("payload")).expect("create seed payload root");
    let payload = b"abcdefg";
    let name = "stop-limit-seed.bin";
    let raw_info = single_file_info(name, payload, payload.len());
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &configuration.storage_roots,
    )
    .expect("open stop-limit store");
    let torrent_id = add_store_torrent(
        &mut store,
        "add-stop-limit-seed",
        &encode_info_hash(info_hash),
    );
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record seed metadata");
    store
        .record_pieces(&torrent_id, &[0])
        .expect("record seed piece");
    store.mark_complete(&torrent_id).expect("complete seed");
    fs::write(root.join("payload").join(name), payload).expect("write seed payload");
    store
        .replace_accounting_batch(&[crate::store::TorrentAccountingUpdate {
            torrent_id: torrent_id.parse().expect("seed owner"),
            accounting: crate::store::TorrentAccounting {
                total_uploaded: 13,
                total_downloaded: 7,
                active_seconds: 100,
                finished_seconds: 100,
                seeding_seconds: 100,
                tracker_complete: None,
                tracker_incomplete: None,
            },
        }])
        .expect("just-below-limit accounting");
    drop(store);

    let mut service = ApplicationService::open(configuration.clone())
        .await
        .expect("open stop-limit service");
    wait_for_seed_registrations(&service, 1).await;
    let below = torrent_summary(&service, &torrent_id).await;
    assert_eq!(
        below.operational_state,
        crate::TorrentOperationalState::Seeding
    );
    assert_eq!(below.seeding.stop, None);

    // One uploaded byte reaches exactly 200%.
    let (mut peer, mut decoder, mut pending) = connect_application_seed_with_expected_availability(
        &service,
        info_hash,
        *b"-RS-STOP-LIMIT-00000",
        false,
        vec![0b1000_0000],
    )
    .await;
    peer.write_all(&encode_message(&PeerMessage::Interested).expect("encode interest"))
        .await
        .expect("send interest");
    assert_eq!(
        read_peer_message(&mut peer, &mut decoder, &mut pending).await,
        PeerMessage::Unchoke
    );
    peer.write_all(
        &encode_message(&PeerMessage::Request(BlockRequest {
            index: 0,
            begin: 0,
            length: 1,
        }))
        .expect("encode one-byte request"),
    )
    .await
    .expect("request limit-crossing byte");
    assert_eq!(
        read_peer_message(&mut peer, &mut decoder, &mut pending).await,
        PeerMessage::Piece {
            index: 0,
            begin: 0,
            block: b"a".to_vec(),
        }
    );
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "reconcile-stop-limit".to_owned(),
            expected_revision: None,
            command: Command::Snapshot,
        })
        .await
        .expect("reconcile reached stop limit");
    assert_eq!(peer.read(&mut [0; 1]).await.expect("stopped peer close"), 0);
    wait_for_seed_registrations(&service, 0).await;
    let stopped = torrent_summary(&service, &torrent_id).await;
    assert_eq!(
        stopped.operational_state,
        crate::TorrentOperationalState::Paused
    );
    assert_eq!(
        stopped.seeding.stop,
        Some(crate::SeedStopView {
            limits: crate::TorrentSeedStopLimits::default(),
            stopped: true,
        })
    );
    let resume = service
        .store_mut()
        .unwrap()
        .load_resume(&torrent_id)
        .unwrap();
    assert!(!resume.desired_running);

    // A user Pause of a limit-stopped torrent keeps the limit reason.
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pause-limit-stopped".to_owned(),
            expected_revision: None,
            command: Command::Pause {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("pause limit-stopped torrent");
    assert!(
        torrent_summary(&service, &torrent_id)
            .await
            .seeding
            .stop
            .is_some_and(|stop| stop.stopped)
    );

    // Resume means keep seeding: the torrent's own limits become off.
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "keep-seeding".to_owned(),
            expected_revision: None,
            command: Command::Resume {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("keep seeding");
    wait_for_seed_registrations(&service, 1).await;
    let kept = crate::SeedStopView {
        limits: crate::TorrentSeedStopLimits {
            ratio_percent: crate::TorrentSeedStopLimit::Off,
            time_seconds: crate::TorrentSeedStopLimit::Off,
        },
        stopped: false,
    };
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "reconcile-kept".to_owned(),
            expected_revision: None,
            command: Command::Snapshot,
        })
        .await
        .expect("reconcile kept seed");
    let resumed = torrent_summary(&service, &torrent_id).await;
    assert_eq!(
        resumed.operational_state,
        crate::TorrentOperationalState::Seeding
    );
    assert_eq!(resumed.seeding.stop, Some(kept.clone()));

    service
        .shutdown()
        .await
        .expect("shutdown stop-limit service");
    drop(service);
    let mut reopened = ApplicationService::open(configuration)
        .await
        .expect("reopen stop-limit service");
    wait_for_seed_registrations(&reopened, 1).await;
    assert_eq!(
        torrent_summary(&reopened, &torrent_id).await.seeding.stop,
        Some(kept)
    );
    reopened
        .shutdown()
        .await
        .expect("shutdown reopened service");
    drop(reopened);
    fs::remove_dir_all(root).expect("remove stop-limit root");
}

#[tokio::test]
async fn lowered_seed_time_limit_stops_active_and_queued_seeds() {
    let root = test_root("seed-stop-time");
    let configuration = config(&root);
    persist_client_settings(
        &configuration,
        ClientSettings {
            listener: ListenerPolicy::AutomaticLoopback,
            active_seeds: crate::ActiveSeedLimit::Limited { torrents: 1 },
            ..ClientSettings::default()
        },
    );
    fs::create_dir_all(root.join("payload")).expect("create seed payload root");
    let payload = b"abcdefg";
    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &configuration.storage_roots,
    )
    .expect("open time-limit store");
    let mut seeds = Vec::new();
    for (sequence, finished_seconds) in [(0, 100_u64), (1, 40)] {
        let name = format!("time-limit-seed-{sequence}.bin");
        let raw_info = single_file_info(&name, payload, payload.len());
        let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
        let torrent_id = add_store_torrent(
            &mut store,
            &format!("add-time-limit-seed-{sequence}"),
            &encode_info_hash(info_hash),
        );
        store
            .record_metadata(&torrent_id, &raw_info)
            .expect("metadata");
        store.record_pieces(&torrent_id, &[0]).expect("piece");
        store.mark_complete(&torrent_id).expect("complete");
        fs::write(root.join("payload").join(name), payload).expect("payload");
        store
            .replace_accounting_batch(&[crate::store::TorrentAccountingUpdate {
                torrent_id: torrent_id.parse().expect("owner"),
                accounting: crate::store::TorrentAccounting {
                    total_uploaded: 0,
                    total_downloaded: 7,
                    active_seconds: finished_seconds,
                    finished_seconds,
                    seeding_seconds: finished_seconds,
                    tracker_complete: None,
                    tracker_incomplete: None,
                },
            }])
            .expect("accounting");
        seeds.push((torrent_id, finished_seconds));
    }
    drop(store);

    let mut service = ApplicationService::open(configuration.clone())
        .await
        .expect("open time-limit service");
    wait_for_seed_registrations(&service, 1).await;

    // 60 seconds stops the 100-second seed, whether active or queued,
    // and leaves the 40-second seed running.
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "lower-time-limit".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: crate::ClientSettingsPatch {
                    seed_stop_time_seconds: Some(crate::SeedStopLimit::Limited { value: 60 }),
                    ..crate::ClientSettingsPatch::default()
                },
            },
        })
        .await
        .expect("lower seed time limit");
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "reconcile-time-limit".to_owned(),
            expected_revision: None,
            command: Command::Snapshot,
        })
        .await
        .expect("reconcile time limit");
    wait_for_seed_registrations(&service, 1).await;
    for (torrent_id, finished_seconds) in &seeds {
        let resume = service
            .store_mut()
            .unwrap()
            .load_resume(torrent_id)
            .unwrap();
        let view = torrent_summary(&service, torrent_id).await;
        if *finished_seconds >= 60 {
            assert!(!resume.desired_running, "{torrent_id} must stop");
            assert!(view.seeding.stop.is_some_and(|stop| stop.stopped));
        } else {
            assert!(resume.desired_running, "{torrent_id} must keep running");
            assert_eq!(view.seeding.stop, None);
            assert!(service.admitted_seeds.contains(torrent_id));
        }
    }

    // Raising the limit does not restart a stopped torrent.
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "clear-time-limit".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: crate::ClientSettingsPatch {
                    seed_stop_time_seconds: Some(crate::SeedStopLimit::Off),
                    ..crate::ClientSettingsPatch::default()
                },
            },
        })
        .await
        .expect("clear seed time limit");
    assert!(
        !service
            .store_mut()
            .unwrap()
            .load_resume(&seeds[0].0)
            .unwrap()
            .desired_running
    );
    service
        .shutdown()
        .await
        .expect("shutdown time-limit service");
    drop(service);
    fs::remove_dir_all(root).expect("remove time-limit root");
}

#[tokio::test]
async fn durable_complete_torrent_applies_slots_live_and_fences_lifecycle() {
    let root = test_root("incoming-seed-lifecycle");
    let payload = b"abcdefg";
    let raw_info = single_file_info("seed.bin", payload, 4);
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let info_hash_hex = crate::control::encode_info_hash(info_hash);
    // Keep the preferred port occupied so automatic selection uses a fresh
    // OS-assigned port, isolated from installed clients on the public default.
    let preferred_blocker = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("reserve preferred listener port");
    let preferred_port = preferred_blocker
        .local_addr()
        .expect("preferred address")
        .port();
    let configuration = config(&root);
    persist_client_settings(
        &configuration,
        ClientSettings {
            listener: ListenerPolicy::AutomaticLoopback,
            preferred_listen_port: preferred_port,
            port_mapping: crate::PortMappingPolicy::Disabled,
            peer_connection_limit: 1,
            upload_slots: 1,
            active_downloads: 3,
            upload_rate_limit: Default::default(),
            download_rate_limit: Default::default(),
            encryption: Default::default(),
            ipv6_enabled: true,
            tracker_https_server_authentication: Default::default(),
            ..ClientSettings::default()
        },
    );
    fs::create_dir_all(root.join("payload")).expect("create payload root");
    fs::write(root.join("payload/seed.bin"), payload).expect("write direct payload");
    let torrent_id = {
        let mut store = SessionStore::open(
            configuration
                .durable_profile_root()
                .expect("durable profile"),
            &configuration.profile_id,
            &configuration.storage_roots,
        )
        .expect("open fixture store");
        let torrent_id = add_store_torrent(&mut store, "add-seed", &info_hash_hex);
        store
            .record_metadata(&torrent_id, &raw_info)
            .expect("record seed metadata");
        store
            .record_pieces(&torrent_id, &[0, 1])
            .expect("record verified pieces");
        store.mark_complete(&torrent_id).expect("complete seed");
        torrent_id
    };

    let mut first = ApplicationService::open(configuration.clone())
        .await
        .expect("open first application lifetime");
    let first_runtime = client_settings_runtime(&first).await;
    assert_eq!(first_runtime.effective_peer_connection_limit, 1);
    assert_eq!(first_runtime.effective_upload_slots, 1);
    assert_eq!(first_runtime.effective_peer_connection_limit, 1);
    let first_incoming = first
        .incoming_peer_snapshot()
        .expect("configured listener is active");
    assert_eq!(first_incoming.peer_budget.configured_limit, 1);
    assert_eq!(first_incoming.peer_budget.effective_limit, 1);
    assert!(
        first.admitted_seeds.contains(&torrent_id),
        "completed seed must win the default seed limit"
    );
    assert!(
        first
            .torrent_runtimes
            .get(&torrent_id)
            .unwrap()
            .handle()
            .has_seed_registration(),
        "admitted completed seed must own its registration"
    );
    assert!(
        first
            .torrent_runtimes
            .get(&torrent_id)
            .unwrap()
            .handle()
            .has_current_seed_registration(&first.session_network().incoming_seeding()),
        "admitted completed seed token must remain current"
    );
    wait_for_seed_registrations(&first, 1).await;
    let (mut peer, mut decoder, mut pending) =
        connect_application_seed_with_extensions(&first, info_hash, DEFAULT_PEER_ID, true).await;
    let peer_endpoint = peer.local_addr().expect("incoming peer endpoint");
    let listener_endpoint = peer.peer_addr().expect("listener endpoint");
    peer.write_all(
        &encode_message(&PeerMessage::Extended {
            id: 0,
            payload: encode_extension_handshake(None),
        })
        .expect("encode remote extension handshake"),
    )
    .await
    .expect("send remote extension handshake");
    peer.write_all(&encode_message(&PeerMessage::Interested).expect("encode interested"))
        .await
        .expect("send interest");
    assert_eq!(
        read_peer_message(&mut peer, &mut decoder, &mut pending).await,
        PeerMessage::Unchoke
    );
    peer.write_all(
        &encode_message(&PeerMessage::Request(
            rstorrent_protocol::peer_wire::BlockRequest {
                index: 1,
                begin: 0,
                length: 3,
            },
        ))
        .expect("encode payload request"),
    )
    .await
    .expect("send payload request");
    assert_eq!(
        read_peer_message(&mut peer, &mut decoder, &mut pending).await,
        PeerMessage::Piece {
            index: 1,
            begin: 0,
            block: b"efg".to_vec(),
        }
    );

    let incoming_peer = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(peer) = torrent_peer_views(&first, &torrent_id)
                .await
                .into_iter()
                .find(|peer| {
                    peer.remote_interested == Some(true)
                        && peer.supports_ut_metadata == Some(true)
                        && peer.payload_uploaded_bytes.as_deref() == Some("3")
                })
            {
                break peer;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("incoming upload reaches the Peers projection");
    assert_eq!(incoming_peer.direction, PeerDirection::Incoming);
    assert_eq!(incoming_peer.transport, PeerTransportKind::Tcp);
    assert_eq!(incoming_peer.lifecycle, PeerLifecycle::Connected);
    assert_eq!(incoming_peer.role, PeerRole::Content);
    assert_eq!(incoming_peer.remote_endpoint, peer_endpoint.to_string());
    assert_eq!(
        incoming_peer.local_endpoint.as_deref(),
        Some(listener_endpoint.to_string().as_str())
    );
    assert_eq!(incoming_peer.sources, [PeerSourceView::Incoming]);
    assert_eq!(incoming_peer.supports_extensions, Some(true));
    assert_eq!(incoming_peer.remote_interested, Some(true));
    assert_eq!(incoming_peer.local_choking, Some(false));
    assert!(incoming_peer.peer_record_id.is_some());
    assert!(incoming_peer.peer_id.is_some());
    assert!(incoming_peer.client_name.is_some());
    assert!(incoming_peer.payload_upload_rate_bytes.is_some());
    assert_eq!(
        incoming_peer.peer_flags,
        [
            PeerFlagView::Incoming,
            PeerFlagView::UploadAllowed,
            PeerFlagView::ExtensionProtocol,
            PeerFlagView::MetadataExtension,
            PeerFlagView::OptimisticUnchoke,
        ]
    );
    assert_eq!(
        incoming_peer.capabilities.local_endpoint,
        crate::CapabilityStatus::Available
    );
    assert_eq!(
        incoming_peer.capabilities.ut_metadata,
        crate::CapabilityStatus::Available
    );
    assert_eq!(
        incoming_peer.capabilities.interest_directions,
        crate::CapabilityStatus::Available
    );
    assert_eq!(
        incoming_peer.capabilities.local_choke,
        crate::CapabilityStatus::Available
    );
    assert_eq!(
        incoming_peer.capabilities.upload,
        crate::CapabilityStatus::Available
    );

    let connected_swarm_peer = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (state, peers) = torrent_swarm_view(&first, &torrent_id).await;
            assert_eq!(state, SwarmCatalogState::Active);
            if let Some(peer) = peers
                .into_iter()
                .find(|peer| peer.endpoint == peer_endpoint.to_string())
            {
                break peer;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("incoming peer reaches the Swarm projection");
    assert_eq!(connected_swarm_peer.sources, [PeerSourceView::Incoming]);
    assert_eq!(connected_swarm_peer.state, SwarmPeerState::Connected);
    assert!(!connected_swarm_peer.connectable);
    assert_eq!(connected_swarm_peer.payload_downloaded_bytes, "0");
    assert!(
        connected_swarm_peer
            .payload_uploaded_bytes
            .parse::<u64>()
            .expect("exact live Swarm upload total")
            >= 3
    );

    let handover_port = available_port_on(Ipv4Addr::LOCALHOST)
        .await
        .expect("find incoming handover port");
    let handover_settings = ClientSettings {
        listener: ListenerPolicy::FixedLoopback {
            port: handover_port,
        },
        preferred_listen_port: preferred_port,
        port_mapping: crate::PortMappingPolicy::Disabled,
        peer_connection_limit: 1,
        upload_slots: 1,
        active_downloads: 3,
        upload_rate_limit: Default::default(),
        download_rate_limit: Default::default(),
        encryption: Default::default(),
        ipv6_enabled: true,
        tracker_https_server_authentication: Default::default(),
        ..ClientSettings::default()
    };
    first
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "handover-established-incoming-upload".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: handover_settings.clone().into(),
            },
        })
        .await
        .expect("handover established incoming upload");
    wait_for_client_settings(&first, |runtime| {
        runtime.configured == handover_settings
            && runtime.transport_application == crate::ClientSettingsApplicationState::Applied
    })
    .await;
    let handover_snapshot = first
        .incoming_peer_snapshot()
        .expect("incoming runtime remains active after handover");
    assert_eq!(handover_snapshot.listen_address.port(), handover_port);
    assert_eq!(handover_snapshot.registrations, 1);
    assert_eq!(handover_snapshot.established, 1);
    assert_eq!(handover_snapshot.payload_bytes_sent, 3);
    peer.write_all(
        &encode_message(&PeerMessage::Request(
            rstorrent_protocol::peer_wire::BlockRequest {
                index: 0,
                begin: 0,
                length: 4,
            },
        ))
        .expect("encode post-handover payload request"),
    )
    .await
    .expect("send post-handover payload request");
    assert_eq!(
        read_peer_message(&mut peer, &mut decoder, &mut pending).await,
        PeerMessage::Piece {
            index: 0,
            begin: 0,
            block: b"abcd".to_vec(),
        }
    );
    TcpStream::connect((Ipv4Addr::LOCALHOST, handover_port))
        .await
        .expect("replacement listener accepts");
    assert!(TcpStream::connect(listener_endpoint).await.is_err());
    assert_eq!(
        first
            .incoming_peer_snapshot()
            .expect("incoming runtime remains observable")
            .payload_bytes_sent,
        7
    );

    drop(peer);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if torrent_peer_views(&first, &torrent_id).await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("closed incoming peer leaves the Peers projection");
    let closed_swarm_peer = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (_, peers) = torrent_swarm_view(&first, &torrent_id).await;
            if let Some(peer) = peers.into_iter().find(|peer| {
                peer.endpoint == peer_endpoint.to_string()
                    && peer.state == SwarmPeerState::NotConnectable
            }) {
                break peer;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("closed incoming peer remains as non-connectable swarm history");
    assert_eq!(closed_swarm_peer.sources, [PeerSourceView::Incoming]);
    assert!(!closed_swarm_peer.connectable);
    assert_eq!(closed_swarm_peer.payload_downloaded_bytes, "0");
    assert_eq!(closed_swarm_peer.payload_uploaded_bytes, "7");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            first
                .maintain_accounting(true)
                .expect("force exact accounting checkpoint");
            if first
                .store_mut()
                .unwrap()
                .load_resume(&torrent_id)
                .unwrap()
                .accounting
                .total_uploaded
                == 7
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("final incoming payload reaches durable accounting");
    assert_eq!(
        first
            .accounting_high_water()
            .unwrap()
            .uncommitted_payload_bytes,
        7
    );

    let zero_slots = ClientSettings {
        upload_slots: 0,
        active_downloads: 3,
        upload_rate_limit: Default::default(),
        download_rate_limit: Default::default(),
        ..handover_settings
    };
    first
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "configure-zero-upload-slots".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: zero_slots.clone().into(),
            },
        })
        .await
        .expect("persist zero upload slots");
    let configured = wait_for_client_settings(&first, |runtime| {
        runtime.effective_upload_slots == 0
            && runtime.upload_slots_application == crate::ClientSettingsApplicationState::Applied
    })
    .await;
    assert_eq!(configured.configured, zero_slots);
    assert_eq!(configured.effective_upload_slots, 0);
    assert_eq!(
        configured.upload_slots_application,
        crate::ClientSettingsApplicationState::Applied
    );
    assert_eq!(
        configured.configured.active_seeds,
        crate::ActiveSeedLimit::Limited { torrents: 5 }
    );
    assert!(first.admitted_seeds.contains(&torrent_id));
    assert!(
        first
            .torrent_runtimes
            .get(&torrent_id)
            .unwrap()
            .handle()
            .has_current_seed_registration(&first.session_network().incoming_seeding())
    );
    let mut second = first;
    let second_runtime = client_settings_runtime(&second).await;
    assert_eq!(second_runtime.configured, zero_slots);
    assert_eq!(second_runtime.effective_upload_slots, 0);
    assert_eq!(
        second_runtime.upload_slots_application,
        crate::ClientSettingsApplicationState::Applied
    );
    wait_for_seed_registrations(&second, 1).await;
    let runtime_generation = second
        .torrent_runtimes
        .get(&torrent_id)
        .expect("complete torrent owns one runtime")
        .generation();
    let (mut choked_peer, mut choked_decoder, mut choked_pending) =
        connect_application_seed(&second, info_hash, *b"-RS-CHOKED--00000000").await;
    choked_peer
        .write_all(&encode_message(&PeerMessage::Interested).expect("encode interested"))
        .await
        .expect("send zero-slot interest");
    assert!(
        tokio::time::timeout(
            Duration::from_millis(100),
            read_peer_message(&mut choked_peer, &mut choked_decoder, &mut choked_pending,),
        )
        .await
        .is_err(),
        "zero upload slots must not unchoke an interested peer"
    );
    let choked_snapshot = second
        .incoming_peer_snapshot()
        .expect("incoming service remains active");
    assert_eq!(choked_snapshot.upload_scheduler.interested, 1);
    assert_eq!(choked_snapshot.upload_scheduler.regular, 0);
    assert_eq!(choked_snapshot.upload_scheduler.optimistic, 0);
    drop(choked_peer);
    let (mut archived_peer, _, _) =
        connect_application_seed(&second, info_hash, *b"-RS-ARCHIVE-00000000").await;
    second
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "archive-seed".to_owned(),
            expected_revision: None,
            command: Command::Archive {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("archive seed");
    assert_eq!(
        archived_peer
            .read(&mut [0; 1])
            .await
            .expect("observe archive close"),
        0
    );
    wait_for_seed_registrations(&second, 0).await;
    second
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "restore-seed".to_owned(),
            expected_revision: None,
            command: Command::RestoreArchive {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("restore seed");
    wait_for_seed_registrations(&second, 0).await;
    second
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "resume-restored-seed".to_owned(),
            expected_revision: None,
            command: Command::Resume {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("resume restored seed");
    wait_for_seed_registrations(&second, 1).await;
    assert_eq!(
        second
            .torrent_runtimes
            .get(&torrent_id)
            .expect("restored seed retains its runtime")
            .generation(),
        runtime_generation
    );

    let (mut recheck_peer, _, _) =
        connect_application_seed(&second, info_hash, *b"-RS-RECHECK-00000000").await;
    second
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "recheck-seed".to_owned(),
            expected_revision: None,
            command: Command::ForceRecheck {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("force recheck seed");
    assert_eq!(
        recheck_peer
            .read(&mut [0; 1])
            .await
            .expect("observe recheck close"),
        0
    );
    // Force checker termination before any application maintenance. A
    // persisted Complete snapshot can precede completed-seed admission.
    tokio::time::timeout(Duration::from_secs(5), async {
        while !second
            .active_download_for(&torrent_id)
            .expect("recheck generation awaits application maintenance")
            .task
            .is_finished()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("recheck generation termination deadline");
    assert_eq!(
        second
            .store_mut()
            .unwrap()
            .load_resume(&torrent_id)
            .unwrap()
            .state,
        TorrentState::Complete,
    );
    assert_eq!(second.incoming_peer_snapshot().unwrap().registrations, 0);
    // This directly owned service has no background maintenance owner.
    // Drive the ordinary command path after termination to join the
    // checker and restore admission before observing its registration.
    wait_for_torrent_state(
        &mut second,
        &torrent_id,
        TorrentState::Complete,
        "rechecked-seed-complete",
    )
    .await;
    wait_for_seed_registrations(&second, 1).await;
    assert_eq!(
        second
            .torrent_runtimes
            .get(&torrent_id)
            .expect("rechecked seed retains its runtime")
            .generation(),
        runtime_generation
    );

    let (mut paused_peer, _, _) =
        connect_application_seed(&second, info_hash, *b"-RS-PAUSED--00000000").await;
    second
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pause-seed".to_owned(),
            expected_revision: None,
            command: Command::Pause {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("pause seed");
    assert_eq!(
        paused_peer
            .read(&mut [0; 1])
            .await
            .expect("observe pause close"),
        0
    );
    wait_for_seed_registrations(&second, 0).await;
    second
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "resume-seed".to_owned(),
            expected_revision: None,
            command: Command::Resume {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("resume seed");
    wait_for_seed_registrations(&second, 1).await;
    assert_eq!(
        second
            .torrent_runtimes
            .get(&torrent_id)
            .expect("resumed seed retains its runtime")
            .generation(),
        runtime_generation
    );

    second
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "remove-seed".to_owned(),
            expected_revision: None,
            command: Command::RemoveTorrent {
                torrent_id: torrent_id.clone(),
                data: RemovalDataPolicy::Keep,
            },
        })
        .await
        .expect("remove seed");
    wait_for_seed_registrations(&second, 0).await;
    assert!(!second.torrent_runtimes.contains_key(&torrent_id));
    let terminal = second
        .incoming_peer_snapshot()
        .expect("incoming service remains enabled");
    assert_eq!(terminal.pending, 0);
    assert_eq!(terminal.established, 0);
    assert_eq!(terminal.reads, 0);
    second.shutdown().await.expect("shutdown second lifetime");
    drop(second);
    fs::remove_dir_all(root).expect("remove test root");
}

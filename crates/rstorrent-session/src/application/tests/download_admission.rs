use std::collections::BTreeSet;
use std::fs;
use std::sync::Arc;
use std::time::Duration;

use rstorrent_protocol::peer_wire::{PeerMessage, encode_message};
use sha1::{Digest, Sha1};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

use super::super::ApplicationService;
use super::support::{
    add_store_torrent, config, connect_application_seed, persist_client_settings,
    serve_single_piece_peer, single_file_info, spawn_gated_metadata_peer, spawn_metadata_peer,
    test_root, wait_for_seed_registrations,
};
use crate::control::encode_info_hash;
use crate::{
    CONTROL_VERSION, ClientSettings, Command, CommandResult, ListenerPolicy, RequestEnvelope,
    SessionStore, TorrentState,
};

#[tokio::test]
async fn startup_and_live_limit_changes_admit_only_durable_queue_heads() {
    let root = test_root("automatic-admission-limits");
    let configuration = config(&root);
    persist_client_settings(
        &configuration,
        ClientSettings {
            active_downloads: 1,
            ..ClientSettings::default()
        },
    );
    let mut listeners = Vec::new();
    for _ in 0..4 {
        listeners.push(
            TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind held metadata peer"),
        );
    }
    let info_hashes = (1_u8..=4)
        .map(|value| format!("{value:02x}").repeat(20))
        .collect::<Vec<_>>();
    let mut ids = Vec::new();
    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &configuration.storage_roots,
    )
    .expect("open setup store");
    for (index, listener) in listeners.iter().enumerate() {
        let response = store
            .handle_durable(&RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: format!("add-admission-{index}"),
                expected_revision: None,
                command: Command::AddMagnet {
                    magnet: format!(
                        "magnet:?xt=urn:btih:{}&x.pe={}",
                        info_hashes[index],
                        listener.local_addr().expect("listener address")
                    ),
                    storage_root: "downloads".to_owned(),
                    start_content: false,
                    await_file_selection: false,
                    skip_files: Vec::new(),
                },
            })
            .expect("persist queued magnet");
        let torrent_id = match response.result {
            Some(CommandResult::AddTorrent { result }) => result.torrent_id,
            _ => panic!("queued magnet add result"),
        };
        ids.push(torrent_id);
    }
    drop(store);

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open queued application");
    let (first_stream, _) = tokio::time::timeout(Duration::from_secs(2), listeners[0].accept())
        .await
        .expect("first queue head dials")
        .expect("accept first queue head");
    assert_eq!(service.active_download_ids(), vec![ids[0].clone()]);
    let initial_runtime = service.views.client_settings_for_testing();
    assert_eq!(initial_runtime.configured.active_downloads, 1);
    assert_eq!(initial_runtime.effective_active_downloads, 1);
    assert_eq!(initial_runtime.active_download_count, 1);
    assert_eq!(initial_runtime.checking_count, 0);
    assert_eq!(
        service
            .session_download_resource_snapshot()
            .registered_generations,
        1
    );
    for listener in &listeners[1..] {
        assert!(
            tokio::time::timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err(),
            "queued torrents must not dial"
        );
    }

    let increased = ClientSettings {
        active_downloads: 3,
        ..ClientSettings::default()
    };
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "increase-active-downloads".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: increased.clone().into(),
            },
        })
        .await
        .expect("increase active limit");
    let (second_stream, _) = tokio::time::timeout(Duration::from_secs(2), listeners[1].accept())
        .await
        .expect("second queue entry dials")
        .expect("accept second queue entry");
    let (third_stream, _) = tokio::time::timeout(Duration::from_secs(2), listeners[2].accept())
        .await
        .expect("third queue entry dials")
        .expect("accept third queue entry");
    assert_eq!(
        service
            .active_download_ids()
            .into_iter()
            .collect::<BTreeSet<_>>(),
        ids[..3].iter().cloned().collect::<BTreeSet<_>>()
    );
    let increased_runtime = service.views.client_settings_for_testing();
    assert_eq!(increased_runtime.effective_active_downloads, 3);
    assert_eq!(increased_runtime.active_download_count, 3);
    assert_eq!(
        service
            .session_download_resource_snapshot()
            .registered_generations,
        3
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), listeners[3].accept())
            .await
            .is_err()
    );

    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "decrease-active-downloads".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: ClientSettings {
                    active_downloads: 1,
                    ..increased
                }
                .into(),
            },
        })
        .await
        .expect("decrease active limit");
    assert_eq!(service.active_download_ids(), vec![ids[0].clone()]);
    let decreased_runtime = service.views.client_settings_for_testing();
    assert_eq!(decreased_runtime.effective_active_downloads, 1);
    assert_eq!(decreased_runtime.active_download_count, 1);
    let snapshot = service
        .store_mut()
        .expect("store")
        .snapshot()
        .expect("snapshot");
    assert!(
        snapshot
            .torrents
            .iter()
            .all(|torrent| torrent.download_queue_position.is_some())
    );
    assert_eq!(
        service
            .session_download_resource_snapshot()
            .registered_generations,
        1
    );

    drop((first_stream, second_stream, third_stream));
    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn terminal_wake_promotes_the_next_download_without_a_command() {
    let root = test_root("automatic-admission-terminal-wake");
    let configuration = config(&root);
    persist_client_settings(
        &configuration,
        ClientSettings {
            active_downloads: 1,
            ..ClientSettings::default()
        },
    );
    let first_info = single_file_info("first.bin", b"first", 5);
    let second_info = single_file_info("second.bin", b"second", 6);
    let first_hash = encode_info_hash(Sha1::digest(&first_info).into());
    let second_hash = encode_info_hash(Sha1::digest(&second_info).into());
    let (first_peer, release_first, first_task) = spawn_gated_metadata_peer(first_info).await;
    let (second_peer, second_task) = spawn_metadata_peer(second_info).await;
    let service = Arc::new(tokio::sync::Mutex::new(
        ApplicationService::open(configuration)
            .await
            .expect("open application"),
    ));
    ApplicationService::ensure_maintenance_owner(&service).await;
    let mut ids = Vec::new();
    for (request_id, info_hash, peer) in [
        ("add-first-metadata", &first_hash, first_peer),
        ("add-second-metadata", &second_hash, second_peer),
    ] {
        let response = service
            .lock()
            .await
            .dispatch(RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: request_id.to_owned(),
                expected_revision: None,
                command: Command::AddMagnet {
                    magnet: format!("magnet:?xt=urn:btih:{info_hash}&x.pe={peer}"),
                    storage_root: "downloads".to_owned(),
                    start_content: false,
                    await_file_selection: false,
                    skip_files: Vec::new(),
                },
            })
            .await
            .expect("add metadata acquisition");
        ids.push(match response.result {
            Some(CommandResult::AddTorrent { result }) => result.torrent_id,
            _ => panic!("metadata acquisition add result"),
        });
    }
    let first_id = ids[0].clone();
    let second_id = ids[1].clone();
    assert_eq!(
        service.lock().await.active_download_ids(),
        vec![first_id.clone()]
    );
    release_first
        .send(())
        .expect("release first metadata response");

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let complete = {
                let service = service.lock().await;
                service
                    .store_mut()
                    .expect("store")
                    .load_resume(&second_id)
                    .expect("second resume")
                    .raw_info
                    .is_some()
            };
            if complete {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("terminal wake did not promote the second torrent");
    first_task.await.expect("first metadata peer");
    second_task.await.expect("second metadata peer");
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if service.lock().await.active_download_ids().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("terminal owner did not reap the final metadata task");
    assert_eq!(
        service
            .lock()
            .await
            .session_download_resource_snapshot()
            .registered_generations,
        0
    );
    service.lock().await.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn platform_download_cap_is_visible_without_rewriting_configuration() {
    let root = test_root("automatic-admission-platform-cap");
    let mut configuration = config(&root);
    configuration.active_download_cap = Some(2);
    persist_client_settings(
        &configuration,
        ClientSettings {
            active_downloads: 3,
            ..ClientSettings::default()
        },
    );
    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open capped application");
    let runtime = service.views.client_settings_for_testing();
    assert_eq!(runtime.configured.active_downloads, 3);
    assert_eq!(runtime.effective_active_downloads, 2);
    assert_eq!(
        runtime.active_downloads_clamp_reason,
        Some(crate::ActiveDownloadsClampReason::PlatformLimit)
    );
    assert_eq!(runtime.active_download_count, 0);
    assert_eq!(runtime.checking_count, 0);

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn one_hundred_runnable_torrents_own_only_three_content_generations() {
    let root = test_root("automatic-admission-hundred-runnable");
    let configuration = config(&root);
    persist_client_settings(
        &configuration,
        ClientSettings {
            active_downloads: 3,
            ..ClientSettings::default()
        },
    );
    let listeners = [
        TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener one"),
        TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener two"),
        TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener three"),
    ];
    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &configuration.storage_roots,
    )
    .expect("open setup store");
    let mut ids = Vec::new();
    for sequence in 1_u64..=100 {
        let info_hash = format!("{sequence:040x}");
        let peer = usize::try_from(sequence - 1)
            .ok()
            .and_then(|index| listeners.get(index))
            .map(|listener| listener.local_addr().expect("listener address"));
        let magnet = match peer {
            Some(peer) => format!("magnet:?xt=urn:btih:{info_hash}&x.pe={peer}"),
            None => format!("magnet:?xt=urn:btih:{info_hash}"),
        };
        let response = store
            .handle_durable(&RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: format!("add-hundred-{sequence}"),
                expected_revision: None,
                command: Command::AddMagnet {
                    magnet,
                    storage_root: "downloads".to_owned(),
                    start_content: false,
                    await_file_selection: false,
                    skip_files: Vec::new(),
                },
            })
            .expect("persist runnable magnet");
        ids.push(match response.result {
            Some(CommandResult::AddTorrent { result }) => result.torrent_id,
            _ => panic!("runnable magnet add result"),
        });
    }
    drop(store);

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open hundred-torrent application");
    let mut streams = Vec::new();
    for listener in &listeners {
        streams.push(
            tokio::time::timeout(Duration::from_secs(2), listener.accept())
                .await
                .expect("admitted torrent dials")
                .expect("accept admitted torrent")
                .0,
        );
    }
    assert_eq!(
        service
            .active_download_ids()
            .into_iter()
            .collect::<BTreeSet<_>>(),
        ids[..3].iter().cloned().collect::<BTreeSet<_>>()
    );
    let snapshot = service
        .store_mut()
        .expect("store")
        .snapshot()
        .expect("snapshot");
    assert_eq!(snapshot.torrents.len(), 100);
    assert_eq!(
        snapshot
            .torrents
            .iter()
            .filter(|torrent| torrent.download_queue_position.is_some())
            .count(),
        100
    );
    let resources = service.session_download_resource_snapshot();
    assert_eq!(resources.registered_generations, 3);
    assert_eq!(resources.active_storage_writes, 0);
    assert_eq!(resources.active_storage_hashes, 0);
    let runtime = service.views.client_settings_for_testing();
    assert_eq!(runtime.active_download_count, 3);
    assert_eq!(runtime.checking_count, 0);
    let discovery = service
        .session_network()
        .discovery_handle()
        .snapshot()
        .await
        .expect("discovery snapshot");
    assert_eq!(discovery.registrations, 100);
    assert_eq!(discovery.active_registrations, 3);
    assert!(discovery.tracker_operations <= 3);
    assert!(discovery.dht_operations <= 3);

    drop(streams);
    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn five_hundred_complete_seeds_share_upload_slots_with_three_downloads() {
    let root = test_root("automatic-admission-five-hundred-seeds");
    let configuration = config(&root);
    persist_client_settings(
        &configuration,
        ClientSettings {
            listener: ListenerPolicy::AutomaticLoopback,
            port_mapping: crate::PortMappingPolicy::Disabled,
            peer_connection_limit: 200,
            upload_slots: 8,
            active_downloads: 3,
            active_seeds: crate::ActiveSeedLimit::Unlimited,
            ..ClientSettings::default()
        },
    );
    fs::create_dir_all(root.join("payload")).expect("create seed payload root");
    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &configuration.storage_roots,
    )
    .expect("open seed catalog store");
    let payload = b"abcdefg";
    let mut seed_ids = Vec::with_capacity(500);
    let mut seed_identities = Vec::with_capacity(500);
    for sequence in 0..500_u16 {
        let name = format!("seed-{sequence}.bin");
        let raw_info = single_file_info(&name, payload, 4);
        let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
        let torrent_id = encode_info_hash(info_hash);
        let torrent_id =
            add_store_torrent(&mut store, &format!("add-seed-{sequence}"), &torrent_id);
        store
            .record_metadata(&torrent_id, &raw_info)
            .expect("record complete seed metadata");
        store
            .record_pieces(&torrent_id, &[0, 1])
            .expect("record complete seed pieces");
        store.mark_complete(&torrent_id).expect("complete seed row");
        fs::write(root.join("payload").join(name), payload).expect("write complete seed payload");
        seed_identities.push((torrent_id.clone(), info_hash));
        seed_ids.push(torrent_id);
    }

    let listeners = [
        TcpListener::bind("127.0.0.1:0")
            .await
            .expect("first active listener"),
        TcpListener::bind("127.0.0.1:0")
            .await
            .expect("second active listener"),
        TcpListener::bind("127.0.0.1:0")
            .await
            .expect("third active listener"),
    ];
    for (index, listener) in listeners.iter().enumerate() {
        let torrent_id = format!("{:040x}", 10_000 + index);
        store
            .handle_durable(&RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: format!("add-active-{index}"),
                expected_revision: None,
                command: Command::AddMagnet {
                    magnet: format!(
                        "magnet:?xt=urn:btih:{torrent_id}&x.pe={}",
                        listener.local_addr().expect("active listener address")
                    ),
                    storage_root: "downloads".to_owned(),
                    start_content: false,
                    await_file_selection: false,
                    skip_files: Vec::new(),
                },
            })
            .expect("add active download row");
    }
    drop(store);

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open combined seed and download session");
    let mut active_streams = Vec::new();
    for listener in &listeners {
        active_streams.push(
            tokio::time::timeout(Duration::from_secs(2), listener.accept())
                .await
                .expect("active download dials")
                .expect("accept active download")
                .0,
        );
    }
    wait_for_seed_registrations(&service, 497).await;
    assert_eq!(service.active_download_ids().len(), 3);
    assert_eq!(service.admitted_seeds.len(), 497);
    let admitted_seed = seed_identities
        .iter()
        .find(|(torrent_id, _)| service.admitted_seeds.contains(torrent_id))
        .map(|(_, info_hash)| *info_hash)
        .expect("one ranked seed wins admission");
    let resources = service.session_download_resource_snapshot();
    assert_eq!(resources.registered_generations, 3);
    assert_eq!(resources.active_storage_hashes, 0);
    let accounting = service
        .accounting_high_water()
        .expect("seed-scale accounting high water");
    assert_eq!(accounting.tracked_rows, 503);
    assert_eq!(accounting.uncommitted_payload_bytes, 0);
    assert!(accounting.dirty_rows <= 500);
    {
        let store = service.store_mut().expect("store after seed admission");
        for torrent_id in &seed_ids {
            let resume = store.load_resume(torrent_id).expect("complete seed resume");
            assert_eq!(resume.verification.requested(), 0);
            assert_eq!(resume.verification.completed(), 0);
        }
    }

    let mut incoming_peers = Vec::new();
    for generation in 1_u8..=10 {
        let (mut stream, decoder, pending) =
            connect_application_seed(&service, admitted_seed, [generation; 20]).await;
        stream
            .write_all(&encode_message(&PeerMessage::Interested).expect("encode interest"))
            .await
            .expect("send seed interest");
        incoming_peers.push((stream, decoder, pending));
    }
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let snapshot = service
                .incoming_peer_snapshot()
                .expect("incoming session remains active");
            if snapshot.upload_scheduler.interested == 10
                && snapshot.upload_scheduler.regular == 7
                && snapshot.upload_scheduler.optimistic == 1
            {
                break snapshot;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("global upload grants converge beside downloads");
    let combined = service
        .incoming_peer_snapshot()
        .expect("combined incoming snapshot");
    assert_eq!(combined.registrations, 497);
    assert_eq!(combined.established, 10);
    assert_eq!(combined.upload_scheduler.peers, 10);
    assert_eq!(combined.upload_scheduler.interested, 10);
    assert_eq!(combined.upload_scheduler.regular, 7);
    assert_eq!(combined.upload_scheduler.optimistic, 1);
    assert_eq!(combined.torrent_uploads.len(), 497);
    assert_eq!(
        combined
            .torrent_uploads
            .iter()
            .map(|torrent| torrent.peers)
            .sum::<usize>(),
        10
    );
    assert!(combined.peer_budget.total <= 200);
    assert!(combined.peer_budget.total_high_water <= 200);
    let storage_resources = service.storage_file_pool_snapshot();
    assert!(storage_resources.owned_high_water <= 40);
    assert_eq!(storage_resources.platform_pending, 0);

    service.shutdown().await.expect("shutdown combined session");
    let terminal = service.session_download_resource_snapshot();
    assert_eq!(terminal.registered_generations, 0);
    assert_eq!(terminal.outstanding_request_bytes, 0);
    assert_eq!(terminal.buffered_payload_bytes, 0);
    drop((incoming_peers, active_streams, service));
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn three_payload_downloads_progress_and_completion_promotes_the_fourth() {
    let root = test_root("automatic-admission-three-payloads");
    let configuration = config(&root);
    let limits = configuration.download_resource_limits;
    persist_client_settings(
        &configuration,
        ClientSettings {
            active_downloads: 3,
            ..ClientSettings::default()
        },
    );
    let fixtures = [
        ("small.bin", vec![0x11; 4 * 1024]),
        ("large-a.bin", vec![0x22; 128 * 1024]),
        ("large-b.bin", vec![0x33; 96 * 1024]),
        ("promoted.bin", vec![0x44; 64 * 1024]),
    ];
    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &configuration.storage_roots,
    )
    .expect("open setup store");
    let mut torrent_ids = Vec::new();
    let mut request_started = Vec::new();
    let mut payload_releases = Vec::new();
    let mut peer_tasks = Vec::new();
    for (index, (name, payload)) in fixtures.iter().enumerate() {
        let raw_info = single_file_info(name, payload, payload.len());
        let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
        let torrent_id = encode_info_hash(info_hash);
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind controlled content peer");
        let peer = listener.local_addr().expect("controlled peer address");
        let (started_sender, started_receiver) = tokio::sync::oneshot::channel();
        let (release_sender, release_receiver) = tokio::sync::oneshot::channel();
        peer_tasks.push(tokio::spawn(serve_single_piece_peer(
            listener,
            info_hash,
            payload.clone(),
            started_sender,
            release_receiver,
        )));
        request_started.push(started_receiver);
        payload_releases.push(Some(release_sender));
        let response = store
            .handle_durable(&RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: format!("add-controlled-payload-{index}"),
                expected_revision: None,
                command: Command::AddMagnet {
                    magnet: format!("magnet:?xt=urn:btih:{torrent_id}&x.pe={peer}"),
                    storage_root: "downloads".to_owned(),
                    start_content: true,
                    await_file_selection: false,
                    skip_files: Vec::new(),
                },
            })
            .expect("add controlled payload torrent");
        let torrent_id = match response.result {
            Some(CommandResult::AddTorrent { result }) => result.torrent_id,
            _ => panic!("controlled payload add result"),
        };
        store
            .record_metadata(&torrent_id, &raw_info)
            .expect("record controlled metadata");
        torrent_ids.push(torrent_id);
    }
    drop(store);

    let service = Arc::new(tokio::sync::Mutex::new(
        ApplicationService::open(configuration)
            .await
            .expect("open controlled application"),
    ));
    ApplicationService::ensure_maintenance_owner(&service).await;
    for started in &mut request_started[..3] {
        tokio::time::timeout(Duration::from_secs(3), started)
            .await
            .expect("admitted payload request deadline")
            .expect("admitted payload peer remains connected");
    }
    let mut expected_active = torrent_ids[..3].to_vec();
    expected_active.sort_unstable();
    assert_eq!(service.lock().await.active_download_ids(), expected_active);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut request_started[3],)
            .await
            .is_err(),
        "the fourth payload owner must remain queued"
    );

    payload_releases[0]
        .take()
        .expect("small payload release")
        .send(())
        .expect("release small payload");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let promoted = {
                let service = service.lock().await;
                let complete = service
                    .store_mut()
                    .expect("store")
                    .load_resume(&torrent_ids[0])
                    .expect("small resume")
                    .state
                    == TorrentState::Complete;
                complete
                    && service
                        .active_download_ids()
                        .iter()
                        .any(|torrent_id| torrent_id == &torrent_ids[3])
            };
            if promoted {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("small completion did not promote the fourth payload");
    tokio::time::timeout(Duration::from_secs(3), &mut request_started[3])
        .await
        .expect("promoted payload request deadline")
        .expect("promoted payload peer remains connected");

    for release in payload_releases.iter_mut().skip(1) {
        release
            .take()
            .expect("payload release")
            .send(())
            .expect("release controlled payload");
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let complete = {
                let service = service.lock().await;
                torrent_ids.iter().all(|torrent_id| {
                    service
                        .store_mut()
                        .expect("store")
                        .load_resume(torrent_id)
                        .expect("controlled resume")
                        .state
                        == TorrentState::Complete
                }) && service.active_download_ids().is_empty()
            };
            if complete {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("controlled payloads did not converge");
    for task in peer_tasks {
        task.await.expect("controlled peer task");
    }

    let resources = service.lock().await.session_download_resource_snapshot();
    assert_eq!(resources.registered_generations, 0);
    assert_eq!(resources.registered_generations_high_water, 3);
    assert_eq!(resources.outstanding_request_bytes, 0);
    assert_eq!(resources.buffered_payload_bytes, 0);
    assert_eq!(resources.active_piece_bytes, 0);
    assert_eq!(resources.active_pieces, 0);
    assert!(resources.outstanding_request_high_water <= limits.max_outstanding_request_bytes);
    assert!(resources.buffered_payload_high_water <= limits.max_buffered_payload_bytes);
    assert!(resources.active_piece_bytes_high_water <= limits.max_active_piece_bytes);
    assert!(resources.active_pieces_high_water <= limits.max_active_pieces);
    for (name, payload) in &fixtures {
        assert_eq!(
            fs::read(root.join("payload").join(name)).expect("read direct payload"),
            *payload
        );
    }

    service.lock().await.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rstorrent_engine::dht::BootstrapNode;
use rstorrent_engine::{
    ApplicationNetworkPrerequisite, NetworkConfig, NetworkPolicy, PeerBudgetDirection,
};
use rstorrent_protocol::dht::{
    DhtEndpoint, DhtIp, Message as DhtMessage, NodeId, decode_message as decode_dht,
    encode_response as encode_dht_response,
};
use rstorrent_protocol::peer_wire::{
    FrameDecoder, HANDSHAKE_LENGTH, PeerMessage, decode_handshake, encode_handshake, encode_message,
};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

use super::super::{ApplicationConfig, ApplicationService};
use super::support::{
    add_request, add_store_torrent, available_port_on, client_settings_runtime, config,
    default_config, persist_client_settings, single_file_info, test_root, wait_for_client_settings,
};
use crate::control::encode_info_hash;
use crate::{
    CONTROL_VERSION, ClientSettings, Command, CommandResult, ConfiguredStorageRoot, DeliveryPolicy,
    DhtLifecycleView, DiagnosticFilter, EncryptionPolicy, ListenerBindFailureReason,
    ListenerPolicy, ListenerStatus, ProgressReason, RequestEnvelope, ResponseOutcome, SessionStore,
    SubscriptionSpec, TorrentState, ViewPatch, ViewProjection, ViewSelector, ViewSnapshot,
    ViewUpdatePayload,
};

#[test]
fn application_network_prerequisite_defaults_allowed_and_can_start_closed() {
    let root = test_root("network-prerequisite-config");
    let allowed = default_config(&root);
    assert_eq!(
        allowed.initial_network_prerequisite,
        ApplicationNetworkPrerequisite::Allowed
    );

    let closed = allowed.with_initial_network_prerequisite(
        ApplicationNetworkPrerequisite::WaitingForUnmeteredNetwork,
    );
    assert_eq!(
        closed.initial_network_prerequisite,
        ApplicationNetworkPrerequisite::WaitingForUnmeteredNetwork
    );
}

#[tokio::test]
async fn application_network_prerequisite_starts_closed_and_restarts_owners() {
    let root = test_root("network-prerequisite-runtime");
    let mut application =
        ApplicationService::open(default_config(&root).with_initial_network_prerequisite(
            ApplicationNetworkPrerequisite::WaitingForUnmeteredNetwork,
        ))
        .await
        .expect("open initially blocked application");

    assert!(application.session_network.is_none());
    assert_eq!(application.peer_budget_snapshot().total, 0);
    assert_eq!(application.mse_dh_work_snapshot().tracked, 0);
    let initial = application.network_prerequisite_snapshot();
    assert!(!initial.is_allowed());
    assert_eq!(application.effective_network_prerequisite(), initial);
    let initially_blocked_view = client_settings_runtime(&application).await;
    assert_eq!(
        initially_blocked_view.application_network.state,
        crate::ApplicationNetworkRuntimeState::Blocked
    );
    assert_eq!(
        initially_blocked_view
            .application_network
            .requested_prerequisite,
        crate::ApplicationNetworkPrerequisiteView::WaitingForUnmeteredNetwork
    );

    let allowed = application
        .network_prerequisite_handle()
        .allow()
        .expect("allow application networking");
    application
        .reconcile_network_prerequisite()
        .await
        .expect("start network owners");
    assert!(application.session_network.is_some());
    assert_eq!(application.effective_network_prerequisite(), allowed);
    assert!(application.session_udp_snapshot().is_some());

    let blocked = application
        .network_prerequisite_handle()
        .close()
        .expect("close application networking");
    application
        .reconcile_network_prerequisite()
        .await
        .expect("stop network owners");
    assert!(application.session_network.is_none());
    assert_eq!(application.effective_network_prerequisite(), blocked);
    assert!(application.session_udp_snapshot().is_none());
    let blocked_view = client_settings_runtime(&application).await;
    assert_eq!(
        blocked_view.application_network.state,
        crate::ApplicationNetworkRuntimeState::Blocked
    );
    assert_eq!(
        application
            .session_download_resource_snapshot()
            .registered_generations,
        0
    );

    application.shutdown().await.expect("shutdown application");
}

#[tokio::test]
async fn blocked_network_preserves_add_and_pause_intent() {
    let root = test_root("network-prerequisite-intent");
    let configuration = default_config(&root).with_initial_network_prerequisite(
        ApplicationNetworkPrerequisite::WaitingForUnmeteredNetwork,
    );
    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &configuration.storage_roots,
    )
    .expect("open blocked intent store");
    let raw_info = single_file_info("paused.bin", b"paused payload", 14);
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let torrent_id = add_store_torrent(
        &mut store,
        "add-blocked-intent",
        &encode_info_hash(info_hash),
    );
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record blocked intent metadata");
    drop(store);
    let mut application = ApplicationService::open(configuration)
        .await
        .expect("open blocked intent application");
    assert!(application.active_download_ids().is_empty());
    assert!(
        application
            .store_mut()
            .expect("store")
            .load_resume(&torrent_id)
            .expect("added blocked torrent")
            .desired_running
    );

    application
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pause-while-network-blocked".to_owned(),
            expected_revision: None,
            command: Command::Pause {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("pause while blocked");
    assert!(
        !application
            .store_mut()
            .expect("store")
            .load_resume(&torrent_id)
            .expect("paused blocked torrent")
            .desired_running
    );

    application
        .network_prerequisite_handle()
        .allow()
        .expect("allow paused blocked application");
    application
        .reconcile_network_prerequisite()
        .await
        .expect("start owners around paused torrent");
    assert!(application.active_download_ids().is_empty());
    assert!(
        !application
            .store_mut()
            .expect("store")
            .load_resume(&torrent_id)
            .expect("paused torrent after allow")
            .desired_running
    );

    application.shutdown().await.expect("shutdown application");
    drop(application);
    fs::remove_dir_all(root).expect("remove test root");
}

async fn dht_runtime(service: &ApplicationService) -> crate::DhtInspectionView {
    let subscription = service
        .subscribe(SubscriptionSpec {
            selector: ViewSelector::SessionDht,
            projection: ViewProjection::Dht,
            delivery: DeliveryPolicy {
                min_interval_millis: 0,
                max_queue_bytes: 256 * 1024,
            },
            diagnostics: None,
            catalog_page: None,
        })
        .expect("subscribe to DHT runtime");
    let update = subscription
        .next_update()
        .await
        .expect("initial DHT runtime snapshot");
    let ViewUpdatePayload::Snapshot {
        snapshot: ViewSnapshot::SessionDht { inspection },
    } = update.payload
    else {
        panic!("expected session DHT snapshot");
    };
    inspection
}

fn dht_ipv4_node_id(inspection: &crate::DhtInspectionView) -> &str {
    inspection
        .families
        .iter()
        .find(|family| family.family == crate::DhtAddressFamilyView::Ipv4)
        .map(|family| family.local_node_id.as_str())
        .expect("IPv4 DHT family")
}

async fn read_peer_message_or_closed(
    stream: &mut TcpStream,
    decoder: &mut FrameDecoder,
    pending: &mut std::collections::VecDeque<PeerMessage>,
) -> Option<PeerMessage> {
    loop {
        if let Some(message) = pending.pop_front() {
            return Some(message);
        }
        let mut bytes = [0_u8; 1_024];
        let length = stream.read(&mut bytes).await.expect("read peer message");
        if length == 0 {
            return None;
        }
        pending.extend(decoder.push(&bytes[..length]).expect("decode peer message"));
    }
}

#[allow(clippy::too_many_arguments)]
async fn serve_restartable_two_piece_peer(
    listener: TcpListener,
    info_hash: [u8; 20],
    payload: Vec<u8>,
    piece_length: usize,
    withheld_request: tokio::sync::oneshot::Sender<()>,
    first_connection_closed: tokio::sync::oneshot::Sender<()>,
    connections: Arc<AtomicU64>,
    wire_writes: Arc<AtomicU64>,
) {
    let mut first_piece = None;
    let mut withheld_request = Some(withheld_request);
    let mut first_connection_closed = Some(first_connection_closed);
    for connection_index in 0..2 {
        let (mut stream, _) = listener.accept().await.expect("accept restartable peer");
        connections.fetch_add(1, Ordering::Relaxed);
        let mut handshake = [0; HANDSHAKE_LENGTH];
        stream
            .read_exact(&mut handshake)
            .await
            .expect("read restartable peer handshake");
        decode_handshake(&handshake, info_hash).expect("restartable peer identity");
        stream
            .write_all(&encode_handshake(info_hash, *b"-RS-NET-GATE-0000000"))
            .await
            .expect("send restartable peer handshake");
        wire_writes.fetch_add(1, Ordering::Relaxed);
        stream
            .write_all(&encode_message(&PeerMessage::Bitfield(vec![0xc0])).expect("bitfield"))
            .await
            .expect("send restartable peer bitfield");
        wire_writes.fetch_add(1, Ordering::Relaxed);
        let mut decoder = FrameDecoder::new();
        let mut pending = std::collections::VecDeque::new();
        loop {
            let Some(message) =
                read_peer_message_or_closed(&mut stream, &mut decoder, &mut pending).await
            else {
                assert_eq!(connection_index, 0, "resumed peer closed before completion");
                first_connection_closed
                    .take()
                    .expect("first close signal")
                    .send(())
                    .ok();
                break;
            };
            match message {
                PeerMessage::Interested => {
                    stream
                        .write_all(&encode_message(&PeerMessage::Unchoke).expect("unchoke"))
                        .await
                        .expect("send restartable peer unchoke");
                    wire_writes.fetch_add(1, Ordering::Relaxed);
                }
                PeerMessage::Request(request) => {
                    let selected = *first_piece.get_or_insert(request.index);
                    if connection_index == 0 && request.index != selected {
                        if let Some(signal) = withheld_request.take() {
                            signal.send(()).ok();
                        }
                        continue;
                    }
                    let piece_index = usize::try_from(request.index).expect("piece index");
                    let piece_start = piece_index.checked_mul(piece_length).expect("piece start");
                    let piece_end = piece_start.saturating_add(piece_length).min(payload.len());
                    let begin = usize::try_from(request.begin).expect("request begin");
                    let length = usize::try_from(request.length).expect("request length");
                    let end = begin.checked_add(length).expect("request end");
                    assert!(piece_start + end <= piece_end);
                    stream
                        .write_all(
                            &encode_message(&PeerMessage::Piece {
                                index: request.index,
                                begin: request.begin,
                                block: payload[piece_start + begin..piece_start + end].to_vec(),
                            })
                            .expect("piece"),
                        )
                        .await
                        .expect("send restartable peer piece");
                    wire_writes.fetch_add(1, Ordering::Relaxed);
                    if connection_index == 1
                        && request.index != selected
                        && end == piece_end - piece_start
                    {
                        return;
                    }
                }
                PeerMessage::KeepAlive
                | PeerMessage::NotInterested
                | PeerMessage::Have(_)
                | PeerMessage::Bitfield(_) => {}
                message => panic!("unexpected restartable peer message: {message:?}"),
            }
        }
    }
}

#[tokio::test]
async fn live_network_prerequisite_resumes_verified_controlled_transfer() {
    let root = test_root("live-network-controlled-transfer");
    let configuration = config(&root);
    let piece_length = 16 * 1_024;
    let payload = (0..piece_length * 2)
        .map(|index| u8::try_from(index % 251).expect("fixture byte"))
        .collect::<Vec<_>>();
    let raw_info = single_file_info("network-gate.bin", &payload, piece_length);
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let info_hash_hex = encode_info_hash(info_hash);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind restartable controlled peer");
    let peer = listener.local_addr().expect("restartable peer address");
    let (withheld_sender, withheld_receiver) = tokio::sync::oneshot::channel();
    let (closed_sender, closed_receiver) = tokio::sync::oneshot::channel();
    let connections = Arc::new(AtomicU64::new(0));
    let wire_writes = Arc::new(AtomicU64::new(0));
    let peer_task = tokio::spawn(serve_restartable_two_piece_peer(
        listener,
        info_hash,
        payload.clone(),
        piece_length,
        withheld_sender,
        closed_sender,
        connections.clone(),
        wire_writes.clone(),
    ));

    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &configuration.storage_roots,
    )
    .expect("open controlled transfer store");
    let response = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-network-gate-transfer".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{info_hash_hex}&x.pe={peer}"),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add controlled network-gate torrent");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("controlled network-gate add result"),
    };
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record controlled network-gate metadata");
    drop(store);

    let service = Arc::new(tokio::sync::Mutex::new(
        ApplicationService::open(configuration)
            .await
            .expect("open controlled network-gate application"),
    ));
    ApplicationService::ensure_maintenance_owner(&service).await;
    tokio::time::timeout(Duration::from_secs(5), withheld_receiver)
        .await
        .expect("second piece request deadline")
        .expect("second piece request signal");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let verified = {
                let service = service.lock().await;
                service
                    .store_mut()
                    .expect("store")
                    .load_resume(&torrent_id)
                    .expect("controlled resume")
                    .have
                    .as_ref()
                    .map_or(0, |have| {
                        have.pieces().iter().filter(|piece| **piece).count()
                    })
            };
            if verified == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("first controlled piece was not verified");

    let prerequisite = service.lock().await.network_prerequisite_handle();
    let close_started = Instant::now();
    let blocked = prerequisite.close().expect("close controlled generation");
    assert!(close_started.elapsed() < Duration::from_millis(50));
    assert!(
        service
            .lock()
            .await
            .active_download_for(&torrent_id)
            .expect("controlled download exists at synchronous close")
            .control
            .is_cancelled()
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        service.lock().await.reconcile_network_prerequisite().await
    })
    .await
    .expect("network close convergence deadline")
    .expect("network close convergence");
    tokio::time::timeout(Duration::from_secs(1), closed_receiver)
        .await
        .expect("controlled peer close deadline")
        .expect("controlled peer close signal");
    let writes_after_close = wire_writes.load(Ordering::Acquire);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(wire_writes.load(Ordering::Acquire), writes_after_close);
    assert_eq!(connections.load(Ordering::Acquire), 1);

    {
        let service = service.lock().await;
        assert_eq!(service.effective_network_prerequisite(), blocked);
        assert!(service.session_network.is_none());
        let resume = service
            .store_mut()
            .expect("store")
            .load_resume(&torrent_id)
            .expect("blocked controlled resume");
        assert!(resume.desired_running);
        assert_eq!(
            resume
                .have
                .as_ref()
                .expect("verified pieces")
                .pieces()
                .iter()
                .filter(|piece| **piece)
                .count(),
            1
        );
        assert_eq!(
            service
                .session_download_resource_snapshot()
                .registered_generations,
            0
        );
    }

    let allowed = prerequisite.allow().expect("allow controlled generation");
    tokio::time::timeout(Duration::from_secs(5), async {
        service.lock().await.reconcile_network_prerequisite().await
    })
    .await
    .expect("network allow convergence deadline")
    .expect("network allow convergence");
    assert_eq!(
        service.lock().await.effective_network_prerequisite(),
        allowed
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let complete = {
                let service = service.lock().await;
                service
                    .store_mut()
                    .expect("store")
                    .load_resume(&torrent_id)
                    .expect("resumed controlled transfer")
                    .state
                    == TorrentState::Complete
            };
            if complete {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("controlled transfer did not resume automatically");
    peer_task.await.expect("restartable peer task");
    assert_eq!(connections.load(Ordering::Acquire), 2);
    assert_eq!(
        fs::read(root.join("payload/network-gate.bin")).expect("read completed payload"),
        payload
    );

    service.lock().await.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

fn dht_endpoint(address: SocketAddr) -> DhtEndpoint {
    let port = address.port();
    match address.ip() {
        IpAddr::V4(address) => DhtEndpoint::new(DhtIp::V4(address.octets()), port),
        IpAddr::V6(address) => DhtEndpoint::new(DhtIp::V6(address.octets()), port),
    }
}

async fn answer_dht_query(router: &UdpSocket) -> SocketAddr {
    let mut packet = [0_u8; 1024];
    let (length, client) = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        router.recv_from(&mut packet),
    )
    .await
    .expect("DHT query timed out")
    .expect("receive DHT query");
    let DhtMessage::Query(query) = decode_dht(&packet[..length]).expect("decode DHT query") else {
        panic!("DHT query expected");
    };
    let response = encode_dht_response(
        &query.transaction,
        NodeId([9; 20]),
        &[],
        &[],
        None,
        dht_endpoint(client),
    )
    .expect("encode DHT response");
    router
        .send_to(&response, client)
        .await
        .expect("send DHT response");
    client
}

async fn local_network_ipv4() -> Option<Ipv4Addr> {
    let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.ok()?;
    probe
        .connect((Ipv4Addr::new(239, 255, 255, 250), 1_900))
        .await
        .ok()?;
    let SocketAddr::V4(address) = probe.local_addr().ok()? else {
        return None;
    };
    let address = *address.ip();
    (!address.is_unspecified()
        && !address.is_loopback()
        && !address.is_multicast()
        && !address.is_broadcast())
    .then_some(address)
}

#[tokio::test]
async fn application_coordinates_tcp_and_dht_udp_endpoints() {
    let root = test_root("coordinated-session-sockets");
    let preferred_probe = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind preferred-port probe");
    let preferred_port = preferred_probe.local_addr().unwrap().port();
    let preferred_udp_probe = UdpSocket::bind((Ipv4Addr::LOCALHOST, preferred_port))
        .await
        .expect("bind preferred UDP-port probe");
    drop(preferred_probe);
    drop(preferred_udp_probe);
    let router = UdpSocket::bind("127.0.0.1:0")
        .await
        .expect("bind DHT router");
    let router_address = router.local_addr().expect("DHT router address");
    let mut configuration = config(&root);
    configuration.dht.bootstrap_nodes = vec![BootstrapNode::Address(router_address)];
    persist_client_settings(
        &configuration,
        ClientSettings {
            listener: ListenerPolicy::AutomaticLoopback,
            preferred_listen_port: preferred_port,
            ..ClientSettings::default()
        },
    );
    let mut application = ApplicationService::open(configuration)
        .await
        .expect("open coordinated application");
    let runtime = client_settings_runtime(&application).await;
    let ListenerStatus::Listening {
        address: tcp_address,
        port: tcp_port,
    } = runtime.listener_status
    else {
        panic!("coordinated TCP listener must be active");
    };
    let crate::SessionUdpStatus::Bound {
        address: udp_address,
        port: udp_port,
        coordinated_with_tcp,
    } = runtime.session_udp_status
    else {
        panic!("session UDP endpoint must be active");
    };
    assert_eq!(tcp_address, "127.0.0.1");
    assert_eq!(udp_address, tcp_address);
    assert_eq!(tcp_port, preferred_port);
    assert_eq!(udp_port, tcp_port);
    assert!(coordinated_with_tcp);
    assert_eq!(
        application
            .session_network()
            .session_udp_local_address_for(rstorrent_engine::AddressFamily::Ipv6),
        Some(SocketAddr::from((Ipv6Addr::LOCALHOST, preferred_port)))
    );
    assert_eq!(
        application.session_network().session_udp_snapshot().tasks,
        2
    );
    assert_eq!(
        application
            .session_network()
            .session_udp_snapshot()
            .task_high_water,
        2
    );
    let ipv6_generation = application
        .session_network()
        .session_udp_generation_for(rstorrent_engine::AddressFamily::Ipv6)
        .expect("IPv6 UDP generation exists");

    let observed_dht_source = answer_dht_query(&router).await;
    assert_eq!(observed_dht_source.ip().to_string(), udp_address);
    assert_eq!(observed_dht_source.port(), udp_port);
    let tcp = TcpStream::connect((tcp_address.as_str(), tcp_port))
        .await
        .expect("connect observed TCP endpoint");
    drop(tcp);
    let advertised = *application
        .session_network()
        .advertised_endpoint()
        .subscribe_wire()
        .borrow();
    assert_eq!(
        advertised.ipv6.endpoint,
        Some(SocketAddr::from((Ipv6Addr::LOCALHOST, preferred_port)))
    );
    TcpStream::connect((Ipv6Addr::LOCALHOST, preferred_port))
        .await
        .expect("IPv6 TCP endpoint accepts");
    let dht_before = dht_runtime(&application).await;
    let dht_node_id = dht_ipv4_node_id(&dht_before).to_owned();
    let replacement_port = available_port_on(Ipv4Addr::LOCALHOST)
        .await
        .expect("find replacement coordinated port");
    let replacement = ClientSettings {
        listener: ListenerPolicy::FixedLoopback {
            port: replacement_port,
        },
        preferred_listen_port: preferred_port,
        ..ClientSettings::default()
    };
    application
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "replace-coordinated-session-sockets".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: replacement.clone().into(),
            },
        })
        .await
        .expect("replace coordinated session sockets");
    let replaced = wait_for_client_settings(&application, |runtime| {
        runtime.configured == replacement
            && runtime.transport_application == crate::ClientSettingsApplicationState::Applied
            && matches!(
                runtime.listener_status,
                ListenerStatus::Listening { port, .. } if port == replacement_port
            )
    })
    .await;
    assert!(matches!(
        replaced.session_udp_status,
        crate::SessionUdpStatus::Bound {
            port,
            coordinated_with_tcp: true,
            ..
        } if port == replacement_port
    ));
    assert_eq!(
        dht_ipv4_node_id(&dht_runtime(&application).await),
        dht_node_id
    );
    assert_eq!(
        application
            .session_network()
            .session_udp_local_address_for(rstorrent_engine::AddressFamily::Ipv6),
        Some(SocketAddr::from((Ipv6Addr::LOCALHOST, replacement_port)))
    );
    assert!(
        application
            .session_network()
            .session_udp_generation_for(rstorrent_engine::AddressFamily::Ipv6)
            .expect("replacement IPv6 UDP generation exists")
            > ipv6_generation
    );
    TcpStream::connect((Ipv4Addr::LOCALHOST, replacement_port))
        .await
        .expect("new TCP endpoint accepts after handover");
    TcpStream::connect((Ipv6Addr::LOCALHOST, replacement_port))
        .await
        .expect("new IPv6 TCP endpoint accepts after handover");
    assert!(
        TcpStream::connect((Ipv4Addr::LOCALHOST, tcp_port))
            .await
            .is_err()
    );
    assert_eq!(
        application
            .session_network()
            .session_udp_snapshot()
            .task_high_water,
        3
    );
    let ipv4_only = ClientSettings {
        ipv6_enabled: false,
        ..replacement.clone()
    };
    application
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "disable-ipv6-session-sockets".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: ipv4_only.clone().into(),
            },
        })
        .await
        .expect("disable IPv6");
    let disabled = wait_for_client_settings(&application, |runtime| {
        runtime.configured == ipv4_only
            && !runtime.effective_ipv6_enabled
            && runtime.transport_application == crate::ClientSettingsApplicationState::Applied
    })
    .await;
    assert!(!disabled.effective_ipv6_enabled);
    assert_eq!(
        application
            .session_network()
            .session_udp_local_address_for(rstorrent_engine::AddressFamily::Ipv6),
        None
    );
    assert_eq!(
        application.session_network().session_udp_snapshot().tasks,
        1
    );
    assert!(
        TcpStream::connect((Ipv6Addr::LOCALHOST, replacement_port))
            .await
            .is_err()
    );
    TcpStream::connect((Ipv4Addr::LOCALHOST, replacement_port))
        .await
        .expect("IPv4 remains serving while IPv6 is disabled");

    application
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "reenable-ipv6-session-sockets".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: replacement.clone().into(),
            },
        })
        .await
        .expect("re-enable IPv6");
    wait_for_client_settings(&application, |runtime| {
        runtime.configured == replacement
            && runtime.effective_ipv6_enabled
            && runtime.transport_application == crate::ClientSettingsApplicationState::Applied
    })
    .await;
    assert_eq!(
        application.session_network().session_udp_snapshot().tasks,
        2
    );
    TcpStream::connect((Ipv6Addr::LOCALHOST, replacement_port))
        .await
        .expect("IPv6 listener returns after re-enable");
    application.shutdown().await.expect("joined shutdown");
    assert!(application.session_network.is_none());
    drop(application);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn incoming_off_closes_pending_inbound_and_preserves_outgoing_udp_generation() {
    let root = test_root("incoming-off-preserves-outgoing");
    let mut config = default_config(&root);
    config.initial_client_settings.listener = ListenerPolicy::AutomaticLoopback;
    config.initial_client_settings.ipv6_enabled = false;
    config.initial_client_settings.dht_enabled = false;
    let mut application = ApplicationService::open(config).await.unwrap();
    let generation = application.session_network().session_udp_generation();
    let handle = application.session_network().utp_handle().unwrap();
    let address = application
        .session_network()
        .session_udp_local_address_for(rstorrent_engine::AddressFamily::Ipv4)
        .unwrap();
    let socket = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let (mut remote_udp, remote_dht) = rstorrent_engine::SessionUdpService::start(socket).unwrap();
    let mut remote_utp = rstorrent_engine::UtpService::start(&mut remote_udp).unwrap();
    let (outgoing, received) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(
            handle.connect(remote_udp.local_address()),
            remote_utp.accept()
        )
    })
    .await
    .unwrap();
    let mut outgoing = outgoing.unwrap();
    let mut received = received.unwrap();
    let inbound = remote_utp
        .handle()
        .connect_with_timeout(address, Duration::from_secs(2))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if application.incoming_peer_snapshot().unwrap().pending == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    application
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "incoming-off".into(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: crate::ClientSettingsPatch {
                    listener: Some(ListenerPolicy::Disabled),
                    ..Default::default()
                },
            },
        })
        .await
        .unwrap();
    wait_for_client_settings(&application, |s| {
        matches!(s.listener_status, crate::ListenerStatus::Disabled)
            && s.transport_application == crate::ClientSettingsApplicationState::Applied
    })
    .await;
    assert_eq!(
        application.session_network().session_udp_generation(),
        generation
    );
    assert_eq!(handle.snapshot().active_connections, 1);
    assert!(application.incoming_peer_snapshot().is_none());
    tokio::time::timeout(Duration::from_secs(2), async {
        outgoing.write_all(b"alive").await.unwrap();
        outgoing.flush().await.unwrap();
        let mut bytes = [0; 5];
        received.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes, b"alive");
        received.write_all(b"reply").await.unwrap();
        received.flush().await.unwrap();
        outgoing.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes, b"reply");
    })
    .await
    .unwrap();
    assert!(
        remote_utp
            .handle()
            .connect_with_timeout(address, Duration::from_millis(150))
            .await
            .is_err()
    );
    drop(inbound);
    drop(outgoing);
    drop(received);
    application.shutdown().await.unwrap();
    remote_utp.shutdown().await.unwrap();
    drop(remote_dht);
    remote_udp.shutdown().await.unwrap();
    drop(application);
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn idle_dht_follows_running_library_intent_without_changing_preference() {
    let root = test_root("idle-dht-library-intent");
    let mut config = default_config(&root);
    config.defer_idle_dht = true;
    let mut application = ApplicationService::open(config).await.unwrap();
    wait_for_client_settings(&application, |s| {
        s.configured.dht_enabled && !s.effective_dht_enabled
    })
    .await;
    let added = application
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "discovery-work".into(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{}", "ab".repeat(20)),
                storage_root: "downloads".into(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .await
        .unwrap();
    let Some(crate::CommandResult::AddTorrent { result }) = added.result else {
        panic!("missing added torrent");
    };
    wait_for_client_settings(&application, |s| s.effective_dht_enabled).await;
    application
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pause-discovery-work".into(),
            expected_revision: None,
            command: Command::Pause {
                torrent_id: result.torrent_id,
            },
        })
        .await
        .unwrap();
    wait_for_client_settings(&application, |s| {
        s.configured.dht_enabled && !s.effective_dht_enabled
    })
    .await;
    application.shutdown().await.unwrap();
    drop(application);
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn session_utp_default_and_tcp_override_have_joined_lifecycles() {
    let default_root = test_root("session-utp-default-on");
    let default_config = default_config(&default_root);
    assert_eq!(
        default_config.peer_transport_policy,
        rstorrent_engine::PeerTransportPolicy::PreferUtp
    );
    let ephemeral_config = ApplicationConfig::ephemeral(
        "utp-default-ephemeral".to_owned(),
        Vec::new(),
        NetworkConfig::new(
            NetworkPolicy::LoopbackOnly,
            Duration::from_secs(5),
            Duration::from_secs(5),
        ),
    );
    assert_eq!(
        ephemeral_config.peer_transport_policy,
        rstorrent_engine::PeerTransportPolicy::PreferUtp
    );
    let mut default_application = ApplicationService::open(default_config)
        .await
        .expect("open default application");
    let default_utp = default_application
        .session_network()
        .utp_handle()
        .expect("default policy starts uTP");
    assert_eq!(default_utp.snapshot().active_connections, 0);
    assert_eq!(default_utp.snapshot().incoming_half_open, 0);
    assert_eq!(default_utp.snapshot().worker_panics, 0);
    default_application
        .shutdown()
        .await
        .expect("default application shutdown");
    assert_eq!(default_utp.snapshot().active_connections, 0);
    assert_eq!(default_utp.snapshot().incoming_half_open, 0);
    assert_eq!(default_utp.snapshot().worker_panics, 0);
    drop(default_application);
    fs::remove_dir_all(default_root).expect("remove default root");

    let tcp_root = test_root("session-utp-tcp-override");
    let mut tcp_config = config(&tcp_root);
    tcp_config.peer_transport_policy = rstorrent_engine::PeerTransportPolicy::TcpOnly;
    let mut tcp_application = ApplicationService::open(tcp_config)
        .await
        .expect("open TCP-only application");
    assert!(tcp_application.session_network().utp_handle().is_none());
    tcp_application
        .shutdown()
        .await
        .expect("TCP-only application shutdown");
    drop(tcp_application);
    fs::remove_dir_all(tcp_root).expect("remove TCP-only root");
}

#[tokio::test]
async fn rapid_client_settings_changes_converge_only_to_latest_generation() {
    let root = test_root("rapid-client-settings");
    let mut reservations = Vec::new();
    while reservations.len() < 3 {
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("reserve rapid-settings TCP port");
        let port = tcp.local_addr().expect("reserved TCP address").port();
        if let Ok(udp) = UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).await {
            reservations.push((tcp, udp, port));
        }
    }
    let ports = reservations
        .iter()
        .map(|(_, _, port)| *port)
        .collect::<Vec<_>>();
    drop(reservations);
    let mut configuration = config(&root);
    configuration.initial_client_settings = ClientSettings {
        listener: ListenerPolicy::AutomaticLoopback,
        ..ClientSettings::default()
    };
    let mut application = ApplicationService::open(configuration)
        .await
        .expect("open rapid-settings application");
    let dht_before = dht_runtime(&application).await;
    let dht_node_id = dht_ipv4_node_id(&dht_before).to_owned();
    let attempts = [
        ClientSettings {
            listener: ListenerPolicy::FixedLoopback { port: ports[0] },
            preferred_listen_port: ports[0],
            peer_connection_limit: 101,
            upload_slots: 1,
            ..ClientSettings::default()
        },
        ClientSettings {
            listener: ListenerPolicy::FixedLoopback { port: ports[1] },
            preferred_listen_port: ports[1],
            peer_connection_limit: 102,
            upload_slots: 2,
            ..ClientSettings::default()
        },
        ClientSettings {
            listener: ListenerPolicy::FixedLoopback { port: ports[2] },
            preferred_listen_port: ports[2],
            peer_connection_limit: 103,
            upload_slots: 3,
            ..ClientSettings::default()
        },
    ];
    for (index, settings) in attempts.iter().enumerate() {
        application
            .dispatch(RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: format!("rapid-settings-{index}"),
                expected_revision: None,
                command: Command::UpdateClientSettings {
                    patch: settings.clone().into(),
                },
            })
            .await
            .expect("accept rapid settings generation");
    }
    let final_settings = attempts.last().expect("final settings").clone();
    let final_runtime = wait_for_client_settings(&application, |runtime| {
        runtime.configured == final_settings
            && runtime.effective_listener
                == Some(crate::EffectiveListenerSettings::from_settings(
                    &final_settings,
                ))
            && runtime.effective_peer_connection_limit == 103
            && runtime.effective_upload_slots == 3
            && runtime.transport_application == crate::ClientSettingsApplicationState::Applied
            && runtime.port_mapping_application == crate::ClientSettingsApplicationState::Applied
            && runtime.peer_connections_application
                == crate::ClientSettingsApplicationState::Applied
            && runtime.upload_slots_application == crate::ClientSettingsApplicationState::Applied
    })
    .await;
    assert!(matches!(
        final_runtime.listener_status,
        ListenerStatus::Listening { port, .. } if port == ports[2]
    ));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        client_settings_runtime(&application).await.configured,
        final_settings
    );
    assert_eq!(
        dht_ipv4_node_id(&dht_runtime(&application).await),
        dht_node_id
    );
    assert!(
        TcpStream::connect((Ipv4Addr::LOCALHOST, ports[0]))
            .await
            .is_err()
    );
    assert!(
        TcpStream::connect((Ipv4Addr::LOCALHOST, ports[1]))
            .await
            .is_err()
    );
    TcpStream::connect((Ipv4Addr::LOCALHOST, ports[2]))
        .await
        .expect("latest listener accepts");
    assert_eq!(
        application
            .session_network()
            .session_udp_snapshot()
            .task_high_water,
        3
    );
    application.shutdown().await.expect("joined shutdown");
    drop(application);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn live_peer_limit_decrease_cancels_to_absolute_bound_then_increases() {
    let root = test_root("live-peer-limit");
    let mut application = ApplicationService::open(config(&root))
        .await
        .expect("open peer-limit application");
    let budget = application.session_network().peer_budget();
    let mut permits = Vec::new();
    for index in 0..14 {
        let direction = if index % 2 == 0 {
            PeerBudgetDirection::Outgoing
        } else {
            PeerBudgetDirection::Incoming
        };
        let mut permit = budget.try_acquire(direction).expect("acquire test permit");
        if index < 7 {
            permit.mark_established();
        }
        permits.push(permit);
    }
    let expected_cancelled = permits[11..]
        .iter()
        .map(|permit| permit.generation())
        .collect::<Vec<_>>();
    let reduced = ClientSettings {
        peer_connection_limit: 1,
        ..ClientSettings::default()
    };
    application
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "decrease-live-peer-limit".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: reduced.clone().into(),
            },
        })
        .await
        .expect("decrease live peer limit");
    let cancelled = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let cancelled = permits
                .iter()
                .filter(|permit| permit.cancellation_token().is_cancelled())
                .map(|permit| permit.generation())
                .collect::<Vec<_>>();
            if cancelled.len() == 3 {
                break cancelled;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("peer cancellation requests");
    assert_eq!(cancelled, expected_cancelled);
    permits.retain(|permit| !permit.cancellation_token().is_cancelled());
    let runtime = wait_for_client_settings(&application, |runtime| {
        runtime.configured == reduced
            && runtime.effective_peer_connection_limit == 1
            && runtime.peer_connections_application
                == crate::ClientSettingsApplicationState::Applied
    })
    .await;
    assert_eq!(runtime.effective_peer_connection_limit, 1);
    assert_eq!(budget.snapshot().total, 11);

    let increased = ClientSettings {
        peer_connection_limit: 20,
        ..reduced
    };
    application
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "increase-live-peer-limit".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: increased.clone().into(),
            },
        })
        .await
        .expect("increase live peer limit");
    wait_for_client_settings(&application, |runtime| {
        runtime.configured == increased
            && runtime.effective_peer_connection_limit == 20
            && runtime.peer_connections_application
                == crate::ClientSettingsApplicationState::Applied
    })
    .await;
    let admitted = budget
        .try_acquire(PeerBudgetDirection::Outgoing)
        .expect("increased limit admits immediately");
    drop(admitted);
    drop(permits);
    application.shutdown().await.expect("joined shutdown");
    drop(application);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn live_encryption_policy_changes_without_restarting_the_listener() {
    let root = test_root("live-encryption-policy");
    let mut configuration = config(&root);
    configuration.initial_client_settings = ClientSettings {
        listener: ListenerPolicy::AutomaticLoopback,
        encryption: EncryptionPolicy::Allow,
        ..ClientSettings::default()
    };
    let mut application = ApplicationService::open(configuration)
        .await
        .expect("open encryption-policy application");
    let before = application
        .incoming_peer_snapshot()
        .expect("loopback listener snapshot")
        .listen_address;
    let policy = application.session_network().encryption();
    let required = ClientSettings {
        listener: ListenerPolicy::AutomaticLoopback,
        encryption: EncryptionPolicy::Required,
        ..ClientSettings::default()
    };
    application
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "require-mse-live".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: required.clone().into(),
            },
        })
        .await
        .expect("set encryption policy");
    let runtime = wait_for_client_settings(&application, |runtime| {
        runtime.configured == required
            && runtime.effective_encryption == EncryptionPolicy::Required
            && runtime.encryption_application == crate::ClientSettingsApplicationState::Applied
    })
    .await;
    assert_eq!(runtime.effective_encryption, EncryptionPolicy::Required);
    assert_eq!(
        policy.load(),
        rstorrent_engine::PeerEncryptionPolicy::Required
    );
    assert_eq!(
        application
            .incoming_peer_snapshot()
            .expect("retained listener snapshot")
            .listen_address,
        before
    );

    application.shutdown().await.expect("joined shutdown");
    drop(application);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn application_coordinates_local_network_endpoints_when_available() {
    let Some(local_address) = local_network_ipv4().await else {
        return;
    };
    let Some(preferred_port) = available_port_on(local_address).await else {
        return;
    };
    let root = test_root("coordinated-local-network-sockets");
    let router = UdpSocket::bind((local_address, 0))
        .await
        .expect("bind local-network DHT router");
    let router_address = router.local_addr().expect("DHT router address");
    let network = NetworkConfig::new(
        NetworkPolicy::Online,
        std::time::Duration::from_secs(5),
        std::time::Duration::from_secs(5),
    );
    let mut configuration = ApplicationConfig::new(
        root.join("profile"),
        "test".to_owned(),
        vec![ConfiguredStorageRoot::path(
            "downloads",
            root.join("payload"),
        )],
        network,
    );
    configuration.dht.bootstrap_nodes = vec![BootstrapNode::Address(router_address)];
    persist_client_settings(
        &configuration,
        ClientSettings {
            listener: ListenerPolicy::AutomaticLocalNetwork,
            preferred_listen_port: preferred_port,
            ..ClientSettings::default()
        },
    );
    let mut application = ApplicationService::open(configuration)
        .await
        .expect("open local-network application");
    let runtime = client_settings_runtime(&application).await;
    let ListenerStatus::Listening { address, port } = runtime.listener_status else {
        panic!("local-network TCP listener must be active");
    };
    let crate::SessionUdpStatus::Bound {
        address: udp_address,
        port: udp_port,
        coordinated_with_tcp,
    } = runtime.session_udp_status
    else {
        panic!("local-network session UDP endpoint must be active");
    };
    assert_eq!(address, local_address.to_string());
    assert_eq!(udp_address, Ipv4Addr::UNSPECIFIED.to_string());
    // Automatic binding may advance if the probed port is claimed before
    // the application opens its sockets; the live endpoints must still pair.
    assert_eq!(udp_port, port);
    assert!(coordinated_with_tcp);

    let observed_dht_source = answer_dht_query(&router).await;
    assert_eq!(
        observed_dht_source,
        SocketAddr::from((local_address, udp_port))
    );
    let tcp = TcpStream::connect((local_address, port))
        .await
        .expect("connect local-network TCP endpoint");
    drop(tcp);
    application.shutdown().await.expect("joined shutdown");
    drop(application);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn application_shutdown_persists_and_revalidates_warm_dht_node() {
    let root = test_root("dht-warm-restart");
    let router = UdpSocket::bind("127.0.0.1:0")
        .await
        .expect("bind DHT router");
    let router_address = router.local_addr().expect("DHT router address");
    let mut first_config = config(&root);
    first_config.dht.bootstrap_nodes = vec![BootstrapNode::Address(router_address)];
    let mut first = ApplicationService::open(first_config)
        .await
        .expect("open first application");
    answer_dht_query(&router).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    first.shutdown().await.expect("first shutdown");
    drop(first);

    let mut persisted = config(&root);
    persisted.dht.bootstrap_nodes.clear();
    let store = SessionStore::open(
        persisted
            .durable_profile_root()
            .expect("durable profile root"),
        &persisted.profile_id,
        &persisted.storage_roots,
    )
    .expect("open persisted store");
    let snapshot = store
        .load_dht_snapshot()
        .expect("load DHT snapshot")
        .expect("saved DHT snapshot");
    assert_eq!(snapshot.nodes_v4[0].address, dht_endpoint(router_address));
    drop(store);

    let mut second = ApplicationService::open(persisted)
        .await
        .expect("open second application");
    answer_dht_query(&router).await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    second.shutdown().await.expect("second shutdown");
    drop(second);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn application_shutdown_joins_terminal_dht_view_forwarding() {
    let root = test_root("dht-terminal-view");
    let mut application = ApplicationService::open(config(&root))
        .await
        .expect("open application");
    let subscription = application
        .subscribe(SubscriptionSpec {
            selector: ViewSelector::SessionDht,
            projection: ViewProjection::Dht,
            delivery: DeliveryPolicy {
                min_interval_millis: 0,
                max_queue_bytes: 256 * 1024,
            },
            diagnostics: None,
            catalog_page: None,
        })
        .expect("subscribe to DHT view");
    subscription
        .next_update()
        .await
        .expect("initial DHT snapshot");

    application.shutdown().await.expect("shutdown application");

    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let update = subscription
                .next_update()
                .await
                .expect("terminal DHT update");
            if let ViewUpdatePayload::Patch {
                patch: ViewPatch::SessionDht { inspection },
            } = update.payload
                && inspection.lifecycle == DhtLifecycleView::Inactive
            {
                assert_eq!(inspection.active_transactions, 0);
                assert_eq!(inspection.active_lookups, 0);
                assert!(inspection.lookups.is_empty());
                break;
            }
        }
        assert_eq!(subscription.next_update().await, None);
    })
    .await
    .expect("terminal DHT view timed out");
    drop(application);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn offline_policy_reports_network_blockage_without_torrent_error() {
    let root = test_root("network-offline");
    let torrent_id = "000102030405060708090a0b0c0d0e0f10111213";
    let mut application_config = config(&root);
    application_config.network.policy = NetworkPolicy::Offline;
    let mut service = ApplicationService::open(application_config)
        .await
        .expect("open offline service");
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
    summary.next_update().await.expect("initial summary");

    service
        .dispatch(add_request("offline-add", torrent_id))
        .await
        .expect("add while offline");

    let torrent = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        let mut observed = None;
        loop {
            let update = summary.next_update().await.expect("summary update");
            match update.payload {
                ViewUpdatePayload::Snapshot {
                    snapshot: ViewSnapshot::TorrentList { torrents, .. },
                } => observed = torrents.into_iter().next(),
                ViewUpdatePayload::Patch {
                    patch:
                        ViewPatch::TorrentList {
                            mut upsert,
                            updates,
                            ..
                        },
                } => {
                    if let Some(torrent) = upsert.pop() {
                        observed = Some(torrent);
                    }
                    if let Some(torrent) = observed.as_mut() {
                        for update in updates {
                            if update.torrent_id == torrent.torrent_id {
                                update.apply(torrent).expect("torrent list update");
                            }
                        }
                    }
                }
                _ => {}
            }
            if observed
                .as_ref()
                .is_some_and(|torrent| torrent.progress.reason == ProgressReason::NetworkDisabled)
            {
                break observed.expect("network-disabled torrent");
            }
        }
    })
    .await
    .expect("network-disabled progress");

    assert_eq!(torrent.state, TorrentState::AwaitingMetadata);
    assert!(torrent.error.is_none());
    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove offline test root");
}

#[tokio::test]
async fn application_incoming_bootstrap_is_disabled_or_exactly_fixed() {
    let disabled_root = test_root("incoming-disabled");
    let mut disabled = ApplicationService::open(config(&disabled_root))
        .await
        .expect("open disabled incoming service");
    assert!(disabled.incoming_peer_snapshot().is_none());
    assert_eq!(
        client_settings_runtime(&disabled).await.listener_status,
        ListenerStatus::Disabled
    );
    disabled
        .shutdown()
        .await
        .expect("shutdown disabled service");
    drop(disabled);
    fs::remove_dir_all(disabled_root).expect("remove disabled root");

    let ineligible_root = test_root("incoming-loopback-upnp-ineligible");
    let ineligible_config = config(&ineligible_root);
    persist_client_settings(
        &ineligible_config,
        ClientSettings {
            listener: ListenerPolicy::AutomaticLoopback,
            port_mapping: crate::PortMappingPolicy::Upnp,
            ..ClientSettings::default()
        },
    );
    let mut ineligible = ApplicationService::open(ineligible_config)
        .await
        .expect("open ineligible loopback mapping policy");
    assert_eq!(
        client_settings_runtime(&ineligible)
            .await
            .port_mapping_status,
        crate::PortMappingStatus::Ineligible
    );
    let mapping_disabled = ClientSettings {
        listener: ListenerPolicy::AutomaticLoopback,
        port_mapping: crate::PortMappingPolicy::Disabled,
        ..ClientSettings::default()
    };
    ineligible
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "disable-ineligible-live-mapping".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: mapping_disabled.clone().into(),
            },
        })
        .await
        .expect("disable mapping live");
    let disabled_mapping = wait_for_client_settings(&ineligible, |runtime| {
        runtime.configured == mapping_disabled
            && runtime.port_mapping_application == crate::ClientSettingsApplicationState::Applied
            && runtime.port_mapping_status == crate::PortMappingStatus::Disabled
    })
    .await;
    assert_eq!(
        disabled_mapping.effective_port_mapping,
        crate::PortMappingPolicy::Disabled
    );
    let mapping_enabled = ClientSettings {
        port_mapping: crate::PortMappingPolicy::Upnp,
        ..mapping_disabled
    };
    ineligible
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "reenable-ineligible-live-mapping".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: mapping_enabled.clone().into(),
            },
        })
        .await
        .expect("reenable mapping live");
    let enabled_mapping = wait_for_client_settings(&ineligible, |runtime| {
        runtime.configured == mapping_enabled
            && runtime.port_mapping_application == crate::ClientSettingsApplicationState::Applied
            && runtime.port_mapping_status == crate::PortMappingStatus::Ineligible
    })
    .await;
    assert_eq!(
        enabled_mapping.effective_port_mapping,
        crate::PortMappingPolicy::Upnp
    );
    ineligible
        .shutdown()
        .await
        .expect("shutdown ineligible app");
    drop(ineligible);
    fs::remove_dir_all(ineligible_root).expect("remove ineligible root");

    let fixed_root = test_root("incoming-fixed-conflict");
    let blocker = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind incoming port blocker");
    let port = blocker.local_addr().expect("blocker address").port();
    let mut configuration = config(&fixed_root);
    configuration.peer_budget_max_open_files_for_testing = Some(25);
    persist_client_settings(
        &configuration,
        ClientSettings {
            listener: ListenerPolicy::FixedLoopback { port },
            ..ClientSettings::default()
        },
    );
    let mut conflicted = ApplicationService::open(configuration.clone())
        .await
        .expect("fixed bind conflict keeps application available");
    let active_incoming = conflicted.incoming_peer_snapshot();
    let runtime = client_settings_runtime(&conflicted).await;
    let ipv6_listener = runtime
        .transport_families
        .iter()
        .find(|family| family.family == crate::TransportAddressFamily::Ipv6)
        .and_then(|family| family.tcp_endpoint.as_ref());
    assert_eq!(active_incoming.is_some(), ipv6_listener.is_some());
    if let Some(active_incoming) = active_incoming {
        assert!(active_incoming.listen_address.is_ipv6());
    }
    assert_eq!(runtime.effective_listener, None);
    assert!(matches!(
        runtime.transport_application,
        crate::ClientSettingsApplicationState::Degraded {
            reason: crate::ClientSettingsDegradedReason::TransportBindFailed,
            ..
        }
    ));
    assert!(matches!(
        runtime.listener_status,
        ListenerStatus::BindFailed {
            reason: ListenerBindFailureReason::AddressInUse,
            ref detail,
        } if !detail.is_empty() && detail.len() <= 512
    ));
    assert!(matches!(
        runtime.session_udp_status,
        crate::SessionUdpStatus::Bound {
            port: active_udp_port,
            coordinated_with_tcp: false,
            ..
        } if active_udp_port != 0
    ));
    let diagnostics = conflicted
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
        .expect("subscribe to bind diagnostics")
        .next_update()
        .await
        .expect("bind diagnostic snapshot");
    let diagnostics = serde_json::to_string(&diagnostics).expect("encode bind diagnostics");
    assert!(diagnostics.contains("incoming_listener_bind_failed"));
    assert!(diagnostics.contains("address_in_use"));

    // A blocked ephemeral port's successor may be excluded by Windows.
    // Probe an independent TCP/UDP port for repair instead of relying on
    // adjacent-port allocation; retain the blocker for the fixed retry.
    let repair_port = available_port_on(Ipv4Addr::LOCALHOST)
        .await
        .expect("find automatic listener repair port");
    let repaired = ClientSettings {
        listener: ListenerPolicy::AutomaticLoopback,
        preferred_listen_port: repair_port,
        port_mapping: crate::PortMappingPolicy::Disabled,
        peer_connection_limit: 321,
        upload_slots: 0,
        active_downloads: 3,
        upload_rate_limit: Default::default(),
        download_rate_limit: Default::default(),
        encryption: Default::default(),
        ipv6_enabled: true,
        tracker_https_server_authentication: Default::default(),
        ..ClientSettings::default()
    };
    let response = conflicted
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "repair-fixed-listener".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: repaired.clone().into(),
            },
        })
        .await
        .expect("repair listener settings through command path");
    assert!(matches!(response.outcome, ResponseOutcome::Success { .. }));
    let configured = wait_for_client_settings(&conflicted, |runtime| {
        runtime.configured == repaired
            && runtime.transport_application == crate::ClientSettingsApplicationState::Applied
            && runtime.peer_connections_application
                == crate::ClientSettingsApplicationState::Applied
            && runtime.upload_slots_application == crate::ClientSettingsApplicationState::Applied
    })
    .await;
    assert_eq!(configured.configured, repaired);
    assert_eq!(
        configured.effective_listener,
        Some(crate::EffectiveListenerSettings::from_settings(&repaired))
    );
    assert_eq!(configured.effective_peer_connection_limit, 5);
    assert_eq!(configured.effective_upload_slots, 0);
    let incoming = conflicted
        .incoming_peer_snapshot()
        .expect("automatic listener starts through live repair");
    assert_eq!(
        incoming.listen_address.ip(),
        "127.0.0.1".parse::<IpAddr>().unwrap()
    );
    assert_ne!(incoming.listen_address.port(), 0);
    assert_eq!(incoming.peer_budget.configured_limit, 321);
    assert_eq!(incoming.peer_budget.effective_limit, 5);
    assert_eq!(incoming.peer_budget.incoming_slack, 10);
    let automatic_port = incoming.listen_address.port();
    assert_ne!(automatic_port, port, "fixed port remains blocked");
    let fixed = ClientSettings {
        listener: ListenerPolicy::FixedLoopback { port },
        ..repaired.clone()
    };
    conflicted
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "select-blocked-fixed-listener".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: fixed.clone().into(),
            },
        })
        .await
        .expect("select blocked fixed port");
    let blocked_fixed = wait_for_client_settings(&conflicted, |runtime| {
        runtime.configured == fixed
            && matches!(
                runtime.transport_application,
                crate::ClientSettingsApplicationState::Degraded {
                    reason: crate::ClientSettingsDegradedReason::TransportBindFailed,
                    ..
                }
            )
    })
    .await;
    assert_eq!(
        blocked_fixed.effective_listener,
        Some(crate::EffectiveListenerSettings::from_settings(&repaired))
    );
    assert_eq!(
        blocked_fixed.listener_status,
        ListenerStatus::Listening {
            address: "127.0.0.1".to_owned(),
            port: automatic_port,
        }
    );
    assert!(
        TcpStream::connect((Ipv4Addr::LOCALHOST, automatic_port))
            .await
            .is_ok()
    );

    drop(blocker);
    conflicted
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "retry-released-fixed-listener".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: fixed.clone().into(),
            },
        })
        .await
        .expect("retry unchanged fixed settings");
    let runtime = wait_for_client_settings(&conflicted, |runtime| {
        runtime.configured == fixed
            && runtime.transport_application == crate::ClientSettingsApplicationState::Applied
            && matches!(
                runtime.listener_status,
                ListenerStatus::Listening {
                    port: active_port,
                    ..
                } if active_port == port
            )
    })
    .await;
    let incoming = conflicted
        .incoming_peer_snapshot()
        .expect("fixed listener starts after same-value retry");
    assert_eq!(incoming.listen_address.port(), port);
    assert_eq!(runtime.configured, fixed);
    assert_eq!(
        runtime.effective_listener,
        Some(crate::EffectiveListenerSettings::from_settings(&fixed))
    );
    assert_eq!(
        runtime.transport_application,
        crate::ClientSettingsApplicationState::Applied
    );
    assert_eq!(
        runtime.listener_status,
        ListenerStatus::Listening {
            address: "127.0.0.1".to_owned(),
            port,
        }
    );
    assert!(
        TcpStream::connect((Ipv4Addr::LOCALHOST, automatic_port))
            .await
            .is_err()
    );
    let fixed_future_preference = ClientSettings {
        preferred_listen_port: 6_882,
        ..fixed.clone()
    };
    let udp_generation = conflicted.session_network().session_udp_generation();
    conflicted
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "change-fixed-future-preference".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: fixed_future_preference.clone().into(),
            },
        })
        .await
        .expect("change fixed listener future preference");
    let runtime = wait_for_client_settings(&conflicted, |runtime| {
        runtime.configured == fixed_future_preference
            && runtime.transport_application == crate::ClientSettingsApplicationState::Applied
    })
    .await;
    assert_eq!(
        runtime.effective_listener,
        Some(crate::EffectiveListenerSettings::from_settings(
            &fixed_future_preference
        ))
    );
    assert!(matches!(
        runtime.listener_status,
        ListenerStatus::Listening { port: active, .. } if active == port
    ));
    assert_eq!(
        conflicted.session_network().session_udp_generation(),
        udp_generation,
        "fixed future preference must not churn transport"
    );
    conflicted
        .shutdown()
        .await
        .expect("shutdown live-reconfigured service");
    drop(conflicted);
    fs::remove_dir_all(fixed_root).expect("remove fixed-conflict root");
}

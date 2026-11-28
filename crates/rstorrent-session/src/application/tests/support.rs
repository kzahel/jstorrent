use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rstorrent_engine::{NetworkConfig, NetworkPolicy};
use rstorrent_protocol::metadata::{
    MetadataMessage, encode_extension_handshake, encode_metadata_data, parse_metadata_message,
};
use rstorrent_protocol::peer_wire::{
    EXTENSION_PROTOCOL_RESERVED_BIT, EXTENSION_PROTOCOL_RESERVED_INDEX, FrameDecoder,
    HANDSHAKE_LENGTH, PeerMessage, decode_handshake, encode_handshake,
    encode_handshake_with_reserved, encode_message,
};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};

use super::super::{ApplicationConfig, ApplicationService};
use crate::{
    AddTorrentBytesRequest, CONTROL_VERSION, ClientSettings, Command, CommandResult,
    ConfiguredStorageRoot, DeliveryPolicy, PeerView, RequestEnvelope, ResponseOutcome,
    SessionStore, SubscriptionSpec, TorrentState, ViewProjection, ViewSelector, ViewSnapshot,
    ViewUpdatePayload,
};

static NEXT_TEST: AtomicU64 = AtomicU64::new(0);

pub(super) fn test_root(label: &str) -> PathBuf {
    let sequence = NEXT_TEST.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "rstorrent-application-{label}-{}-{sequence}",
        std::process::id()
    ))
}

pub(super) fn default_config(root: &Path) -> ApplicationConfig {
    ApplicationConfig::new(
        root.join("profile"),
        "test".to_owned(),
        vec![ConfiguredStorageRoot::path(
            "downloads",
            root.join("payload"),
        )],
        NetworkConfig::new(
            NetworkPolicy::LoopbackOnly,
            std::time::Duration::from_secs(5),
            std::time::Duration::from_secs(5),
        ),
    )
}

pub(super) fn config(root: &Path) -> ApplicationConfig {
    let mut config = default_config(root);
    config.peer_transport_policy = rstorrent_engine::PeerTransportPolicy::TcpOnly;
    config
}

pub(super) fn persist_client_settings(config: &ApplicationConfig, settings: ClientSettings) {
    let mut store = SessionStore::open(
        config
            .durable_profile_root()
            .expect("test configuration is durable"),
        &config.profile_id,
        &config.storage_roots,
    )
    .expect("open settings fixture store");
    let response = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "configure-client-settings".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: settings.into(),
            },
        })
        .expect("configure client settings");
    assert!(matches!(response.outcome, ResponseOutcome::Success { .. }));
}

pub(super) fn add_request(request_id: &str, torrent_id: &str) -> RequestEnvelope {
    RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: request_id.to_owned(),
        expected_revision: None,
        command: Command::AddMagnet {
            magnet: format!("magnet:?xt=urn:btih:{torrent_id}&x.pe=127.0.0.1:1"),
            storage_root: "downloads".to_owned(),
            start_content: true,
            await_file_selection: false,
            skip_files: Vec::new(),
        },
    }
}

pub(super) fn add_store_torrent(
    store: &mut SessionStore,
    request_id: &str,
    info_hash: &str,
) -> String {
    let response = store
        .handle_durable(&add_request(request_id, info_hash))
        .expect("add fixture torrent");
    match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("fixture add response omitted its torrent owner"),
    }
}

pub(super) fn multi_file_info() -> Vec<u8> {
    let mut info = b"d5:filesld6:lengthi4e4:pathl5:a.bineed6:lengthi4e4:pathl5:b.bineee4:name5:multi12:piece lengthi4e6:pieces40:".to_vec();
    info.extend_from_slice(&[b'a'; 20]);
    info.extend_from_slice(&[b'b'; 20]);
    info.push(b'e');
    info
}

pub(super) fn single_file_info(name: &str, payload: &[u8], piece_length: usize) -> Vec<u8> {
    let hashes = payload
        .chunks(piece_length)
        .flat_map(|piece| Sha1::digest(piece).to_vec())
        .collect::<Vec<_>>();
    let mut info = format!(
        "d6:lengthi{}e4:name{}:{}12:piece lengthi{}e6:pieces{}:",
        payload.len(),
        name.len(),
        name,
        piece_length,
        hashes.len()
    )
    .into_bytes();
    info.extend_from_slice(&hashes);
    info.push(b'e');
    info
}

pub(super) fn torrent_bytes_request(
    request_id: &str,
    source: &[u8],
    start_content: bool,
) -> AddTorrentBytesRequest {
    AddTorrentBytesRequest {
        version: CONTROL_VERSION,
        request_id: request_id.to_owned(),
        expected_revision: None,
        storage_root: "downloads".to_owned(),
        start_content,
        await_file_selection: false,
        selection: crate::FileSelectionIntent::All,
        source_length: source.len() as u32,
    }
}

pub(super) async fn read_peer_message(
    stream: &mut tokio::net::TcpStream,
    decoder: &mut FrameDecoder,
    pending: &mut std::collections::VecDeque<PeerMessage>,
) -> PeerMessage {
    loop {
        if let Some(message) = pending.pop_front() {
            return message;
        }
        let mut bytes = [0_u8; 1024];
        let length = stream.read(&mut bytes).await.expect("read peer message");
        assert_ne!(length, 0, "peer closed before expected message");
        pending.extend(decoder.push(&bytes[..length]).expect("decode peer message"));
    }
}

pub(super) async fn wait_for_seed_registrations(service: &ApplicationService, expected: usize) {
    let mut last = None;
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            last = service.incoming_peer_snapshot();
            if last
                .as_ref()
                .is_some_and(|snapshot| snapshot.registrations == expected)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(
        outcome.is_ok(),
        "incoming seed registration count did not reach {expected}; last={last:?}"
    );
}

pub(super) async fn client_settings_runtime(
    service: &ApplicationService,
) -> crate::ClientSettingsRuntimeView {
    let subscription = service
        .subscribe(SubscriptionSpec {
            selector: ViewSelector::TorrentList,
            projection: ViewProjection::Summary,
            delivery: DeliveryPolicy {
                min_interval_millis: 0,
                max_queue_bytes: 8 * 1_024,
            },
            diagnostics: None,
            catalog_page: None,
        })
        .expect("subscribe to client settings");
    let update = subscription
        .next_update()
        .await
        .expect("initial client settings snapshot");
    let ViewUpdatePayload::Snapshot {
        snapshot: ViewSnapshot::TorrentList {
            client_settings, ..
        },
    } = update.payload
    else {
        panic!("expected torrent-list client settings snapshot");
    };
    client_settings
}

pub(super) async fn wait_for_client_settings(
    service: &ApplicationService,
    predicate: impl Fn(&crate::ClientSettingsRuntimeView) -> bool,
) -> crate::ClientSettingsRuntimeView {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let runtime = client_settings_runtime(service).await;
        if predicate(&runtime) {
            return runtime;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "client settings convergence deadline; last runtime: {runtime:#?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(super) async fn torrent_peer_views(
    service: &ApplicationService,
    torrent_id: &str,
) -> Vec<PeerView> {
    let subscription = service
        .subscribe(SubscriptionSpec {
            selector: ViewSelector::Torrent {
                torrent_id: torrent_id.to_owned(),
            },
            projection: ViewProjection::Peers,
            delivery: DeliveryPolicy {
                min_interval_millis: 0,
                max_queue_bytes: 4096,
            },
            diagnostics: None,
            catalog_page: None,
        })
        .expect("subscribe to torrent peers");
    let update = subscription
        .next_update()
        .await
        .expect("initial torrent peer snapshot");
    let ViewUpdatePayload::Snapshot {
        snapshot: ViewSnapshot::Peers { peers, .. },
    } = update.payload
    else {
        panic!("expected torrent peer snapshot");
    };
    peers
}

pub(super) async fn connect_application_seed(
    service: &ApplicationService,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
) -> (
    tokio::net::TcpStream,
    FrameDecoder,
    std::collections::VecDeque<PeerMessage>,
) {
    connect_application_seed_with_extensions(service, info_hash, peer_id, false).await
}

pub(super) async fn wait_for_active_route(service: &ApplicationService, expected: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = service
                .incoming_peer_snapshot()
                .expect("incoming service remains active");
            if snapshot.registrations == expected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("active route registration did not converge");
}

pub(super) async fn wait_for_incoming_close(stream: &mut tokio::net::TcpStream, label: &str) {
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut tail = [0; 128];
        loop {
            if stream
                .read(&mut tail)
                .await
                .expect("observe active incoming close")
                == 0
            {
                break;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{label} did not join the active incoming peer"));
}

pub(super) async fn connect_application_seed_with_extensions(
    service: &ApplicationService,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
    supports_extensions: bool,
) -> (
    tokio::net::TcpStream,
    FrameDecoder,
    std::collections::VecDeque<PeerMessage>,
) {
    connect_application_seed_with_expected_availability(
        service,
        info_hash,
        peer_id,
        supports_extensions,
        vec![0b1100_0000],
    )
    .await
}

pub(super) async fn connect_application_seed_with_expected_availability(
    service: &ApplicationService,
    info_hash: [u8; 20],
    peer_id: [u8; 20],
    supports_extensions: bool,
    expected_bitfield: Vec<u8>,
) -> (
    tokio::net::TcpStream,
    FrameDecoder,
    std::collections::VecDeque<PeerMessage>,
) {
    let address = service
        .incoming_peer_snapshot()
        .expect("incoming service enabled")
        .listen_address;
    let mut stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("connect application seed");
    let mut reserved = [0; 8];
    if supports_extensions {
        reserved[EXTENSION_PROTOCOL_RESERVED_INDEX] = EXTENSION_PROTOCOL_RESERVED_BIT;
    }
    stream
        .write_all(&encode_handshake_with_reserved(
            info_hash, peer_id, reserved,
        ))
        .await
        .expect("send seed handshake");
    let mut handshake = [0; HANDSHAKE_LENGTH];
    stream
        .read_exact(&mut handshake)
        .await
        .expect("read seed handshake");
    decode_handshake(&handshake, info_hash).expect("valid seed handshake");
    let mut decoder = FrameDecoder::new();
    let mut pending = std::collections::VecDeque::new();
    assert_eq!(
        read_peer_message(&mut stream, &mut decoder, &mut pending).await,
        PeerMessage::Bitfield(expected_bitfield)
    );
    if supports_extensions {
        assert!(matches!(
            read_peer_message(&mut stream, &mut decoder, &mut pending).await,
            PeerMessage::Extended { id: 0, .. }
        ));
    }
    (stream, decoder, pending)
}

pub(super) async fn spawn_metadata_peer(
    raw_info: Vec<u8>,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let (release, released) = tokio::sync::oneshot::channel();
    release.send(()).expect("release ordinary metadata peer");
    spawn_metadata_peer_after_release(raw_info, released).await
}

pub(super) async fn spawn_gated_metadata_peer(
    raw_info: Vec<u8>,
) -> (
    SocketAddr,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let (release, released) = tokio::sync::oneshot::channel();
    let (address, task) = spawn_metadata_peer_after_release(raw_info, released).await;
    (address, release, task)
}

async fn spawn_metadata_peer_after_release(
    raw_info: Vec<u8>,
    released: tokio::sync::oneshot::Receiver<()>,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind metadata peer");
    let address = listener.local_addr().expect("metadata peer address");
    let task = tokio::spawn(async move {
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
                *b"-RS-EPHEMERAL-000000",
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
        released.await.expect("release metadata response");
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
    (address, task)
}

pub(super) async fn serve_single_piece_peer(
    listener: TcpListener,
    info_hash: [u8; 20],
    payload: Vec<u8>,
    request_started: tokio::sync::oneshot::Sender<()>,
    payload_release: tokio::sync::oneshot::Receiver<()>,
) {
    let (mut stream, _) = listener.accept().await.expect("accept content peer");
    let mut handshake = [0; HANDSHAKE_LENGTH];
    stream
        .read_exact(&mut handshake)
        .await
        .expect("read content handshake");
    decode_handshake(&handshake, info_hash).expect("content handshake identity");
    stream
        .write_all(&encode_handshake(info_hash, *b"-RS-HTTP-IPV6-000000"))
        .await
        .expect("send content handshake");
    stream
        .write_all(&encode_message(&PeerMessage::Bitfield(vec![0x80])).expect("bitfield"))
        .await
        .expect("send content bitfield");
    let mut decoder = FrameDecoder::new();
    let mut pending = std::collections::VecDeque::new();
    let mut request_started = Some(request_started);
    let mut payload_release = Some(payload_release);
    loop {
        match read_peer_message(&mut stream, &mut decoder, &mut pending).await {
            PeerMessage::Interested => {
                stream
                    .write_all(&encode_message(&PeerMessage::Unchoke).expect("unchoke"))
                    .await
                    .expect("send unchoke");
            }
            PeerMessage::Request(request) => {
                assert_eq!(request.index, 0);
                let begin = usize::try_from(request.begin).expect("request begin");
                let length = usize::try_from(request.length).expect("request length");
                let end = begin.checked_add(length).expect("request end");
                if let Some(started) = request_started.take() {
                    let _ = started.send(());
                }
                if let Some(release) = payload_release.take() {
                    release.await.expect("release controlled peer payload");
                }
                stream
                    .write_all(
                        &encode_message(&PeerMessage::Piece {
                            index: 0,
                            begin: request.begin,
                            block: payload[begin..end].to_vec(),
                        })
                        .expect("piece"),
                    )
                    .await
                    .expect("send piece");
                if end == payload.len() {
                    return;
                }
            }
            PeerMessage::KeepAlive | PeerMessage::NotInterested => {}
            message => panic!("unexpected content message: {message:?}"),
        }
    }
}

pub(super) async fn available_port_on(address: Ipv4Addr) -> Option<u16> {
    for _ in 0..16 {
        let tcp = TcpListener::bind((address, 0)).await.ok()?;
        let port = tcp.local_addr().ok()?.port();
        if UdpSocket::bind((address, port)).await.is_ok() {
            return Some(port);
        }
    }
    None
}

pub(super) async fn wait_for_torrent_state(
    service: &mut ApplicationService,
    torrent_id: &str,
    expected: TorrentState,
    label: &str,
) {
    tokio::time::timeout(Duration::from_secs(5), async {
        for sequence in 0_u64.. {
            let response = service
                .dispatch(RequestEnvelope {
                    version: CONTROL_VERSION,
                    request_id: format!("{label}-snapshot-{sequence}"),
                    expected_revision: None,
                    command: Command::Snapshot,
                })
                .await
                .expect("poll torrent state");
            let ResponseOutcome::Success { snapshot } = response.outcome else {
                panic!("state poll must succeed");
            };
            let torrent = snapshot
                .torrents
                .iter()
                .find(|torrent| torrent.torrent_id == torrent_id)
                .expect("polled torrent");
            if torrent.state == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("torrent {torrent_id} did not reach {expected:?}"));
}

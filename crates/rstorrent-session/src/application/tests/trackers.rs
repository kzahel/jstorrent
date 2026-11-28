use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rstorrent_engine::{TorrentId, torrent_storage_paths};
use rstorrent_protocol::peer_wire::{PeerMessage, encode_message};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use super::super::ApplicationService;
use super::support::{
    available_port_on, config, connect_application_seed_with_expected_availability,
    multi_file_info, read_peer_message, serve_single_piece_peer, single_file_info,
    spawn_metadata_peer, test_root, torrent_peer_views, wait_for_active_route,
    wait_for_client_settings,
};
use crate::control::encode_info_hash;
use crate::{
    CONTROL_VERSION, CatalogPageRequest, ClientSettings, Command, CommandResult, DeliveryPolicy,
    DiagnosticFilter, DiagnosticProfile, DiagnosticSeverity, HttpsServerAuthenticationPolicy,
    ListenerPolicy, ProgressDisposition, ProgressReason, RequestEnvelope, ResponseOutcome,
    SessionStore, ShutdownOptions, ShutdownProgress, StorageState, SubscriptionSpec, TorrentState,
    TrackerConnectionFamilyView, TrackerSecurityView, TrackerView, ViewPatch, ViewProjection,
    ViewSelector, ViewSnapshot, ViewUpdatePayload,
};

async fn torrent_tracker_views(service: &ApplicationService, torrent_id: &str) -> Vec<TrackerView> {
    let subscription = service
        .subscribe(SubscriptionSpec {
            selector: ViewSelector::Torrent {
                torrent_id: torrent_id.to_owned(),
            },
            projection: ViewProjection::Trackers,
            delivery: DeliveryPolicy {
                min_interval_millis: 0,
                max_queue_bytes: 4096,
            },
            diagnostics: None,
            catalog_page: Some(CatalogPageRequest::default()),
        })
        .expect("subscribe to torrent trackers");
    let update = subscription
        .next_update()
        .await
        .expect("initial torrent tracker snapshot");
    let ViewUpdatePayload::Snapshot {
        snapshot: ViewSnapshot::Trackers { trackers, .. },
    } = update.payload
    else {
        panic!("expected torrent tracker snapshot");
    };
    trackers
}

async fn read_http_request<S>(stream: &mut S) -> String
where
    S: tokio::io::AsyncRead + Unpin,
{
    read_http_request_or_closed(stream)
        .await
        .expect("HTTP request ended before headers")
}

async fn read_http_request_or_closed<S>(stream: &mut S) -> Option<String>
where
    S: tokio::io::AsyncRead + Unpin,
{
    let mut request = Vec::new();
    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        let mut chunk = [0_u8; 1_024];
        let length = stream.read(&mut chunk).await.expect("read HTTP request");
        if length == 0 {
            return None;
        }
        request.extend_from_slice(&chunk[..length]);
        assert!(request.len() <= 16 * 1_024, "HTTP request is bounded");
    }
    Some(String::from_utf8(request).expect("HTTP request is ASCII"))
}

fn untrusted_tls_acceptor() -> tokio_rustls::TlsAcceptor {
    use base64::Engine as _;
    use std::sync::Arc;
    use tokio_rustls::rustls::ServerConfig;
    use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

    const CERT: &str = concat!(
        "MIIDETCCAfmgAwIBAgIUaGe1xp9QWaOq2j9MBVoYJQHxQjUwDQYJKoZIhvcNAQELBQAwGDEW",
        "MBQGA1UEAwwNd3JvbmcuZXhhbXBsZTAeFw0yNjA4MDUxODMxMDNaFw0zNjA4MDIxODMxMDNa",
        "MBgxFjAUBgNVBAMMDXdyb25nLmV4YW1wbGUwggEiMA0GCSqGSIb3DQEBAQUAA4IBDwAwggEK",
        "AoIBAQDfQV9T9lOopJtynnl+v0lzgusiA5zeYE20tSlD04EtdJ8SakjrEC1cbfGQN9azRSNA",
        "oVKdazKOQpGib+cwbXd4snw/CE2qKVZ6j5grp8QZvSqm8gjHwp3WwlfVbmOJPXLsSjvCU36j",
        "qI5s5VWfWiPAxDYklfUn4hz4aR5oabP+poMgsXxq411UEclqr+s6fv1TVPO95hT9CeTyNXtN",
        "1T1Wq1tVMLm3ULI7oGVLhdZJGEyLLdricnIda+YOZEeoUslfzuV3rQMQJyDRWdajNdpbPJL/",
        "nBzVTAaGpe+O+JIj0hP1jdDNzdODTJ6b0JfrngB9mDYKGw4tnaLz8i0Tcpc/AgMBAAGjUzBR",
        "MB0GA1UdDgQWBBQ5BQU9ptEzvoQqvmi6fnGKh3GdMDAfBgNVHSMEGDAWgBQ5BQU9ptEzvoQq",
        "vmi6fnGKh3GdMDAPBgNVHRMBAf8EBTADAQH/MA0GCSqGSIb3DQEBCwUAA4IBAQBfpwTOEGer",
        "XsgIPC5kVDTdQI0d5XmVuAbxCWQZCsRbrn65hW3E+uaWr2W7SMUAczYpWi3W/Q+YWXz/F19",
        "3IBVLUL7zohyQP06vYIsQUAgKpWDwPMHTtzLKAy2wtn50Y83CR/FMEXQpSFsFxZEO7rupEAL",
        "E3oA/jzaApcIuqMOJbGFcrsuRy3HVS6g+T1wabFZGts9XdXmHoXc6zXL8fxUVvdI4Sdl39co",
        "nd7TayWPpdy+pD//z0qsoTkHEuKwd9dgiIU2bg7kh7AilXQM9ncze4IxkZyQfM87YAb3bMG",
        "Nwrd/DjbA2yWPWUmGV4+laMESgYDrXRFemNrNgif1v4eM5"
    );
    const KEY: &str = concat!(
        "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQDfQV9T9lOopJtynnl+v0lz",
        "gusiA5zeYE20tSlD04EtdJ8SakjrEC1cbfGQN9azRSNAoVKdazKOQpGib+cwbXd4snw/CE2q",
        "KVZ6j5grp8QZvSqm8gjHwp3WwlfVbmOJPXLsSjvCU36jqI5s5VWfWiPAxDYklfUn4hz4aR5",
        "oabP+poMgsXxq411UEclqr+s6fv1TVPO95hT9CeTyNXtN1T1Wq1tVMLm3ULI7oGVLhdZJGE",
        "yLLdricnIda+YOZEeoUslfzuV3rQMQJyDRWdajNdpbPJL/nBzVTAaGpe+O+JIj0hP1jdDNzd",
        "ODTJ6b0JfrngB9mDYKGw4tnaLz8i0Tcpc/AgMBAAECggEASQLPgp1diZrfbVIPSJiVFE4d",
        "yF9nF0BmWTEfwBs0tSFc/kA8/YaqVv5rj+7662CyYSoA4xNSEr0JdJZlBGzgM9wnDtQP1hSz",
        "v9wi9y/jzUkUYElp/q4SQVAIOnfh3Fl4snaqaWg1057FiS5M3JK1e46PaFKUPIlRURnLhHkB",
        "EMdWNcCozrzihkLoJ5rTBQSGdmMFThGoF5MaK0MN4AxU1o0rWbI8GVnua4Cm4FuR3Eaqqsb",
        "b0mUl1JWykLo7FoO60tWCiD6mv5bhKNtkFpMMHBSWj9W9jX0n5pprsnfSYh0I8WHQKRBwqF",
        "KAxz3RDpo7LKS9RM1eqmos4FsW+L68IQKBgQD6TB/LeQa6kk45T5lJ6coABm1x66bves1L/",
        "8/PSE8XV3gBobSs4jG00bd9Mh1ulmEzd1oey62F5Dky/z4o6Fs/uj03dZjynsc0I9D3oykKB",
        "w7XkKdb7F5UYCVxAR818/bKZM1gbWqkWoo6pRA9bj8pNzvrRhbb8Rj959ZJtxOf4QKBgQDk",
        "V4Yg0u3pCtvlEp0x8+v4WbiQIrqgaJ6UwAAwpt4XS2yW6YU2x813McUXsqf3CiYCUurhxtZP",
        "q50llvXFZXKpzO8fekR5q7vgSFu9UrplCsDqkTcWqyGaGNuFBfr8TzSyc2zKkhrpWLn36sy/",
        "jxMgprk+uaQV2+CVdyHBQuWbHwKBgBLugRUl0VF5UXtaPvDtQv8ffVW5ikXg1vhhn/lAseL",
        "FFemhroXJEhNoLWXFzZ4Yt79pzqI3q6dN7NmjnrL/aC94ybqRJYFsawrRjrO8XpVIlWHOqi",
        "n0xenB3/MdL5woGMmUOEiL3h4STxRCeej7lsFqURjpkz8NjGNgDsBCnbRhAoGBALA0bje0LY",
        "0xKQE7fPyIO2bZbZgkhJm2QfGNvFfO3QFi3bgTGg5s3rwFNw+TeRQky7HtZH2337d5OfpA5",
        "QVfxL0NfNVwl5jAkml/zPNq/JVuV/Jq/vTKOFLerb+YHtdHE+ZFNgWX+5ZoNpH+qeOEuADx",
        "R3AE9386vrL4TJ8DTYWH AoGAb7l64MdxbuMZnzRpYMOg4n8aUQOD9QxX9WKtVwbcCfBskW",
        "p44v/NxFnLaJjqdg9zioAL8hL1PO1z0ya5mvAYkCV6ti80T8JZi144iV7yaciKXorCcvNqX",
        "ljY3cEmel5PhjJTLCn1+cVe/seZJwrrd5zP5Jlb+jvZxUQIzUmkAXw="
    );
    let cert = base64::engine::general_purpose::STANDARD
        .decode(CERT)
        .expect("certificate DER");
    let key = base64::engine::general_purpose::STANDARD
        .decode(KEY.replace(' ', ""))
        .expect("private key DER");
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(cert)],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)),
        )
        .expect("TLS server config");
    tokio_rustls::TlsAcceptor::from(Arc::new(config))
}

fn only_peers6_http_response(peer: SocketAddr) -> Vec<u8> {
    let IpAddr::V6(address) = peer.ip() else {
        panic!("fixture peer must be IPv6");
    };
    let mut body = b"d8:intervali900e6:peers618:".to_vec();
    body.extend_from_slice(&address.octets());
    body.extend_from_slice(&peer.port().to_be_bytes());
    body.push(b'e');
    let mut response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    response.extend_from_slice(&body);
    response
}

fn compact_ipv4_http_response(peer: SocketAddr) -> Vec<u8> {
    let IpAddr::V4(address) = peer.ip() else {
        panic!("fixture peer must be IPv4");
    };
    let mut body = b"d8:intervali900e5:peers6:".to_vec();
    body.extend_from_slice(&address.octets());
    body.extend_from_slice(&peer.port().to_be_bytes());
    body.push(b'e');
    let mut response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    response.extend_from_slice(&body);
    response
}

async fn serve_tracker_stream<S>(mut stream: S, peer: SocketAddr) -> Option<(String, bool)>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let request = read_http_request_or_closed(&mut stream).await?;
    let stopped = request.contains("&event=stopped ");
    stream
        .write_all(&only_peers6_http_response(peer))
        .await
        .expect("write tracker response");
    stream.shutdown().await.expect("close tracker response");
    Some((request, stopped))
}

fn percent_encode_magnet_value(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len() * 3);
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    encoded
}

async fn run_tracker_only_peers6_application_transfer(https: bool) {
    let root = test_root(if https {
        "https-tracker-ipv6-transfer"
    } else {
        "http-tracker-ipv6-transfer"
    });
    let payload = b"hash verified HTTP tracker IPv6 payload".to_vec();
    let raw_info = single_file_info("tracker-ipv6.bin", &payload, payload.len());
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let info_hash_hex = encode_info_hash(info_hash);

    let peer_listener = match TcpListener::bind("[::1]:0").await {
        Ok(listener) => listener,
        Err(_) => return,
    };
    let peer_address = peer_listener.local_addr().expect("IPv6 peer address");
    let (request_started_sender, request_started) = tokio::sync::oneshot::channel();
    let (payload_release, payload_release_receiver) = tokio::sync::oneshot::channel();
    let peer_task = tokio::spawn(serve_single_piece_peer(
        peer_listener,
        info_hash,
        payload.clone(),
        request_started_sender,
        payload_release_receiver,
    ));

    let tracker = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind HTTP tracker");
    let scheme = if https { "https" } else { "http" };
    let tracker_url = format!(
        "{scheme}://{}/announce?passkey=fixture",
        tracker.local_addr().expect("tracker address")
    );
    let tls_acceptor = https.then(untrusted_tls_acceptor);
    let (announce_sender, mut announce_receiver) = tokio::sync::mpsc::unbounded_channel::<String>();
    let tracker_task = tokio::spawn(async move {
        let mut requests = Vec::new();
        loop {
            let (stream, _) = tracker.accept().await.expect("accept tracker announce");
            let served = if let Some(acceptor) = tls_acceptor.as_ref() {
                let Ok(stream) = acceptor.accept(stream).await else {
                    continue;
                };
                serve_tracker_stream(stream, peer_address).await
            } else {
                serve_tracker_stream(stream, peer_address).await
            };
            let Some((request, stopped)) = served else {
                continue;
            };
            announce_sender
                .send(request.clone())
                .expect("report tracker request");
            requests.push(request);
            if stopped {
                return requests;
            }
        }
    });

    let configuration = config(&root);
    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &configuration.storage_roots,
    )
    .expect("open fixture store");
    let response = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-http-tracker-ipv6".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!(
                    "magnet:?xt=urn:btih:{info_hash_hex}&tr={}",
                    percent_encode_magnet_value(&tracker_url)
                ),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add tracker-only magnet");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("tracker-only add result"),
    };
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record verified metadata");
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "configure-tracker-ipv6-loopback".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: ClientSettings {
                    listener: ListenerPolicy::AutomaticLoopback,
                    tracker_https_server_authentication: if https {
                        HttpsServerAuthenticationPolicy::Disabled
                    } else {
                        HttpsServerAuthenticationPolicy::SystemTrust
                    },
                    ..ClientSettings::default()
                }
                .into(),
            },
        })
        .expect("persist loopback IPv6 and HTTPS policy");
    drop(store);

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open application");
    let first_announce = tokio::time::timeout(Duration::from_secs(2), announce_receiver.recv())
        .await
        .expect("first tracker announce deadline")
        .expect("tracker server ended before first announce");
    assert!(first_announce.contains("&event=started "));
    tokio::time::timeout(Duration::from_secs(2), request_started)
        .await
        .expect("outgoing payload request deadline")
        .expect("outgoing peer ended before payload request");
    let live_port = available_port_on(Ipv4Addr::LOCALHOST)
        .await
        .expect("find live listener port during download");
    let live_settings = ClientSettings {
        listener: ListenerPolicy::FixedLoopback { port: live_port },
        tracker_https_server_authentication: if https {
            HttpsServerAuthenticationPolicy::Disabled
        } else {
            HttpsServerAuthenticationPolicy::SystemTrust
        },
        ..ClientSettings::default()
    };
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: format!("live-listener-during-{scheme}-download"),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: live_settings.clone().into(),
            },
        })
        .await
        .expect("apply listener while outgoing download is active");
    wait_for_client_settings(&service, |runtime| {
        runtime.configured == live_settings
            && runtime.transport_application == crate::ClientSettingsApplicationState::Applied
    })
    .await;
    assert!(service.active_download().is_some());
    let active_control = service
        .active_download()
        .expect("active tracker transfer")
        .1
        .control
        .clone();
    let live_port_parameter = format!("&port={live_port}&");
    let routed_announce = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let request = announce_receiver
                .recv()
                .await
                .expect("tracker stopped before active route correction");
            if request.contains(&live_port_parameter) {
                break request;
            }
        }
    })
    .await
    .expect("active route corrective tracker announce");
    assert!(!routed_announce.contains("event=completed"));
    assert!(routed_announce.contains(&format!("&left={}&", payload.len())));
    payload_release
        .send(())
        .expect("release controlled outgoing payload");
    let snapshot = tokio::time::timeout(Duration::from_secs(5), async {
        let mut sequence = 0_u64;
        loop {
            let response = service
                .dispatch(RequestEnvelope {
                    version: CONTROL_VERSION,
                    request_id: format!("tracker-transfer-{sequence}"),
                    expected_revision: None,
                    command: Command::Snapshot,
                })
                .await
                .expect("snapshot transfer");
            let ResponseOutcome::Success { snapshot } = response.outcome else {
                panic!("snapshot should succeed");
            };
            if snapshot.torrents[0].state == TorrentState::Complete {
                return snapshot;
            }
            sequence = sequence.saturating_add(1);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let snapshot = match snapshot {
        Ok(snapshot) => snapshot,
        Err(_) => {
            let response = service
                .dispatch(RequestEnvelope {
                    version: CONTROL_VERSION,
                    request_id: "tracker-transfer-timeout".to_owned(),
                    expected_revision: None,
                    command: Command::Snapshot,
                })
                .await
                .expect("timeout snapshot");
            let ResponseOutcome::Success { snapshot } = response.outcome else {
                panic!("timeout snapshot should succeed");
            };
            let peers = torrent_peer_views(&service, &torrent_id).await;
            let trackers = torrent_tracker_views(&service, &torrent_id).await;
            panic!(
                "tracker IPv6 transfer deadline; torrent={:?}; peers={peers:?}; trackers={trackers:?}; peer_finished={}; tracker_finished={}",
                snapshot.torrents[0],
                peer_task.is_finished(),
                tracker_task.is_finished()
            );
        }
    };
    assert_eq!(snapshot.torrents[0].verified_piece_count, 1);
    assert!(!active_control.incoming_content_routable());
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            service
                .reap_finished()
                .await
                .expect("reap completed tracker transfer");
            if service.active_download().is_none() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("completed tracker transfer did not join");
    service
        .reconcile_admission()
        .await
        .expect("admit completed tracker seed");
    wait_for_active_route(&service, 1).await;
    let (mut completed_peer, mut completed_decoder, mut completed_pending) =
        connect_application_seed_with_expected_availability(
            &service,
            info_hash,
            *b"-RS-COMPLETED---0000",
            false,
            vec![0b1000_0000],
        )
        .await;
    completed_peer
        .write_all(&encode_message(&PeerMessage::Interested).expect("encode interest"))
        .await
        .expect("send completed interest");
    assert_eq!(
        read_peer_message(
            &mut completed_peer,
            &mut completed_decoder,
            &mut completed_pending,
        )
        .await,
        PeerMessage::Unchoke
    );
    completed_peer
        .write_all(
            &encode_message(&PeerMessage::Request(
                rstorrent_protocol::peer_wire::BlockRequest {
                    index: 0,
                    begin: 0,
                    length: u32::try_from(payload.len()).expect("completed request length"),
                },
            ))
            .expect("encode completed request"),
        )
        .await
        .expect("request completed payload");
    assert_eq!(
        read_peer_message(
            &mut completed_peer,
            &mut completed_decoder,
            &mut completed_pending,
        )
        .await,
        PeerMessage::Piece {
            index: 0,
            begin: 0,
            block: payload.clone(),
        }
    );
    let summary = service
        .subscribe(SubscriptionSpec {
            selector: crate::ViewSelector::Torrent {
                torrent_id: torrent_id.clone(),
            },
            projection: crate::ViewProjection::Summary,
            delivery: crate::DeliveryPolicy::default(),
            diagnostics: None,
            catalog_page: None,
        })
        .expect("subscribe completed ETA summary");
    let completed_view = summary.next_update().await.expect("completed ETA summary");
    let payload_bytes = payload.len().to_string();
    assert!(matches!(
        completed_view.payload,
        crate::ViewUpdatePayload::Snapshot {
            snapshot: crate::ViewSnapshot::Torrent {
                torrent: Some(ref torrent),
            },
        } if torrent.required_payload_bytes.as_deref() == Some(payload_bytes.as_str())
            && torrent.remaining_payload_bytes.as_deref() == Some("0")
            && torrent.eta_payload_download_rate_bytes == "0"
            && torrent.eta == crate::TorrentEtaView::Unavailable
    ));
    assert_eq!(
        fs::read(root.join("payload/tracker-ipv6.bin")).expect("direct payload"),
        payload
    );
    let trackers = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let trackers = torrent_tracker_views(&service, &torrent_id).await;
            if trackers
                .first()
                .is_some_and(|tracker| tracker.last_peer_count == Some(1))
            {
                break trackers;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("completed tracker view restores its peer count");
    assert_eq!(trackers.len(), 1);
    assert_eq!(trackers[0].last_peer_count, Some(1));
    assert_eq!(
        trackers[0].last_connection_family,
        Some(TrackerConnectionFamilyView::Ipv4)
    );
    assert_eq!(
        trackers[0].security,
        if https {
            TrackerSecurityView::EncryptedUnauthenticated
        } else {
            TrackerSecurityView::Unencrypted
        }
    );

    drop(completed_peer);
    service.shutdown().await.expect("shutdown application");
    drop(service);
    peer_task.await.expect("IPv6 peer task");
    let requests = tracker_task.await.expect("HTTP tracker task");
    assert!(
        requests
            .iter()
            .any(|request| request.contains("&event=started "))
    );
    assert!(
        requests
            .iter()
            .any(|request| request.contains("&event=stopped "))
    );
    assert!(
        requests
            .iter()
            .all(|request| request.starts_with("GET /announce?passkey=fixture&"))
    );
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn http_tracker_only_peers6_completes_hash_verified_application_transfer() {
    run_tracker_only_peers6_application_transfer(false).await;
}

#[tokio::test]
async fn unauthenticated_https_tracker_completes_hash_verified_application_transfer() {
    run_tracker_only_peers6_application_transfer(true).await;
}

#[tokio::test]
#[ignore = "opt-in pinned-libtorrent HTTPS interoperability harness"]
async fn authenticated_https_tracker_introduces_pinned_libtorrent_peer() {
    let tracker_url = std::env::var("RSTORRENT_INTEROP_TRACKER_URL")
        .expect("RSTORRENT_INTEROP_TRACKER_URL is required");
    assert!(tracker_url.starts_with("https://127.0.0.1:"));
    let info_hash = std::env::var("RSTORRENT_INTEROP_INFO_HASH")
        .expect("RSTORRENT_INTEROP_INFO_HASH is required");
    assert_eq!(info_hash.len(), 40);
    assert!(info_hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let root_pem = fs::read(
        std::env::var("RSTORRENT_INTEROP_ROOT_PEM")
            .expect("RSTORRENT_INTEROP_ROOT_PEM is required"),
    )
    .expect("read controlled root certificate");
    rstorrent_engine::install_test_platform_root(&root_pem)
        .expect("install one test-only platform root");
    let root = PathBuf::from(
        std::env::var("RSTORRENT_INTEROP_APPLICATION_ROOT")
            .expect("RSTORRENT_INTEROP_APPLICATION_ROOT is required"),
    );
    let mut service = ApplicationService::open(config(&root))
        .await
        .expect("open controlled application");
    let added = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "authenticated-https-interop-add".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!(
                    "magnet:?xt=urn:btih:{info_hash}&tr={}",
                    percent_encode_magnet_value(&tracker_url)
                ),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .await
        .expect("add authenticated HTTPS tracker magnet");
    let Some(CommandResult::AddTorrent { result }) = added.result else {
        panic!("authenticated HTTPS magnet should return its torrent ID");
    };
    let torrent_id = result.torrent_id;

    let snapshot = tokio::time::timeout(Duration::from_secs(45), async {
        for sequence in 0_u64.. {
            let response = service
                .dispatch(RequestEnvelope {
                    version: CONTROL_VERSION,
                    request_id: format!("authenticated-https-interop-snapshot-{sequence}"),
                    expected_revision: None,
                    command: Command::Snapshot,
                })
                .await
                .expect("snapshot authenticated transfer");
            let ResponseOutcome::Success { snapshot } = response.outcome else {
                panic!("snapshot should succeed");
            };
            if snapshot.torrents[0].state == TorrentState::Complete {
                return snapshot;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        unreachable!()
    })
    .await
    .expect("authenticated transfer deadline");
    assert!(snapshot.torrents[0].metadata_available);
    assert!(snapshot.torrents[0].verified_piece_count > 0);
    let trackers = torrent_tracker_views(&service, &torrent_id).await;
    assert_eq!(trackers.len(), 1);
    assert_eq!(
        trackers[0].security,
        TrackerSecurityView::EncryptedSystemTrust
    );
    assert_eq!(trackers[0].last_peer_count, Some(1));
    assert_eq!(trackers[0].last_error, None);

    let completion_receipt = PathBuf::from(
        std::env::var_os("RSTORRENT_INTEROP_COMPLETION_RECEIPT")
            .expect("completion receipt path is required"),
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        while !completion_receipt
            .try_exists()
            .expect("check tracker receipt")
        {
            service
                .reconcile_admission()
                .await
                .expect("reconcile completed transfer");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("tracker did not acknowledge the completed announce");

    service.shutdown().await.expect("shutdown application");
}

#[tokio::test]
async fn metadata_only_add_activates_tracker_until_metadata_is_verified() {
    let root = test_root("metadata-only-tracker");
    let raw_info = multi_file_info();
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let torrent_id = encode_info_hash(info_hash);
    let (peer, peer_task) = spawn_metadata_peer(raw_info).await;

    let tracker = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind metadata tracker");
    let tracker_url = format!(
        "http://{}/announce",
        tracker.local_addr().expect("tracker address")
    );
    let response = compact_ipv4_http_response(peer);
    let (announce_sender, mut announce_receiver) = tokio::sync::mpsc::unbounded_channel::<String>();
    let tracker_task = tokio::spawn(async move {
        loop {
            let (mut stream, _) = tracker.accept().await.expect("accept tracker announce");
            let request = read_http_request(&mut stream).await;
            stream
                .write_all(&response)
                .await
                .expect("write tracker response");
            stream.shutdown().await.expect("close tracker response");
            let stopped = request.contains("&event=stopped ");
            announce_sender
                .send(request)
                .expect("report tracker request");
            if stopped {
                break;
            }
        }
    });

    let mut service = ApplicationService::open(config(&root))
        .await
        .expect("open application");
    let response = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "metadata-only-tracker-add".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!(
                    "magnet:?xt=urn:btih:{torrent_id}&tr={}",
                    percent_encode_magnet_value(&tracker_url)
                ),
                storage_root: "downloads".to_owned(),
                start_content: false,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .await
        .expect("add metadata-only tracker magnet");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("metadata-only tracker add result"),
    };

    let started = tokio::time::timeout(Duration::from_secs(2), announce_receiver.recv())
        .await
        .expect("started announce deadline")
        .expect("tracker ended before started announce");
    assert!(started.contains("&event=started "), "{started}");

    let snapshot = tokio::time::timeout(Duration::from_secs(5), async {
        for sequence in 0_u64..500 {
            let response = service
                .dispatch(RequestEnvelope {
                    version: CONTROL_VERSION,
                    request_id: format!("metadata-only-tracker-snapshot-{sequence}"),
                    expected_revision: None,
                    command: Command::Snapshot,
                })
                .await
                .expect("metadata snapshot");
            let ResponseOutcome::Success { snapshot } = response.outcome else {
                panic!("snapshot should succeed");
            };
            if snapshot.torrents[0].metadata_available {
                return snapshot;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("metadata did not become available");
    })
    .await
    .expect("metadata-only tracker deadline");
    assert_eq!(snapshot.torrents[0].state, TorrentState::Paused);
    assert_eq!(snapshot.torrents[0].storage_state, StorageState::Available);

    let stopped = tokio::time::timeout(Duration::from_secs(2), announce_receiver.recv())
        .await
        .expect("stopped announce deadline")
        .expect("tracker ended before stopped announce");
    assert!(stopped.contains("&event=stopped "), "{stopped}");
    let trackers = torrent_tracker_views(&service, &torrent_id).await;
    assert_eq!(trackers.len(), 1);
    assert_eq!(trackers[0].total_attempts, 2);
    assert_eq!(
        trackers[0].last_connection_family,
        Some(TrackerConnectionFamilyView::Ipv4)
    );

    let owner = snapshot.torrents[0]
        .torrent_id
        .parse::<TorrentId>()
        .expect("opaque owner");
    let paths =
        torrent_storage_paths(&root.join("payload"), "multi", owner).expect("storage paths");
    assert!(!paths.content.exists());
    assert!(!paths.part.exists());

    peer_task.await.expect("metadata peer task");
    tracker_task.await.expect("metadata tracker task");
    service.shutdown().await.expect("shutdown application");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

/// Adds a magnet whose tracker answers `started` and never answers
/// `stopped`, shuts down with `budget` (cancelling hurry once `stopped`
/// arrives when `hurry_on_stopped` is set), then reopens the profile.
/// Returns the progress, the time spent in shutdown, and whether the
/// reopened profile still lists the torrent.
async fn shutdown_against_stalled_stopped_tracker(
    name: &str,
    budget: Duration,
    hurry_on_stopped: bool,
) -> (Vec<ShutdownProgress>, Duration, bool) {
    let root = test_root(name);
    let info_hash = [0x5d_u8; 20];
    let torrent_id = encode_info_hash(info_hash);
    let tracker = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stalled-stop tracker");
    let tracker_url = format!(
        "http://{}/announce",
        tracker.local_addr().expect("tracker address")
    );
    let (started_sender, started_receiver) = tokio::sync::oneshot::channel();
    let (stopped_sender, stopped_receiver) = tokio::sync::oneshot::channel();
    let tracker_task = tokio::spawn(async move {
        let mut started_sender = Some(started_sender);
        let mut stopped_sender = Some(stopped_sender);
        let mut held = Vec::new();
        loop {
            let (mut stream, _) = tracker.accept().await.expect("accept tracker announce");
            let request = read_http_request(&mut stream).await;
            if request.contains("&event=stopped ") {
                if let Some(sender) = stopped_sender.take() {
                    let _ = sender.send(());
                }
                // Hold the connection without answering.
                held.push(stream);
                continue;
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 26\r\nConnection: close\r\n\r\nd8:intervali900e5:peers0:e")
                .await
                .expect("write tracker response");
            stream.shutdown().await.expect("close tracker response");
            if let Some(sender) = started_sender.take() {
                let _ = sender.send(());
            }
        }
    });

    let mut service = ApplicationService::open(config(&root))
        .await
        .expect("open application");
    let response = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: format!("{name}-add"),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!(
                    "magnet:?xt=urn:btih:{torrent_id}&tr={}",
                    percent_encode_magnet_value(&tracker_url)
                ),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .await
        .expect("add stalled-stop tracker magnet");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("stalled-stop tracker add result"),
    };
    tokio::time::timeout(Duration::from_secs(5), started_receiver)
        .await
        .expect("started announce deadline")
        .expect("started announce report");
    // A stopped announce follows only a started announce the session has
    // seen succeed.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let trackers = torrent_tracker_views(&service, &torrent_id).await;
            if trackers
                .iter()
                .any(|tracker| tracker.last_success_at_millis.is_some())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("started announce recorded as successful");

    let progress = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink_progress = progress.clone();
    let hurry = CancellationToken::new();
    let hurry_trigger = hurry.clone();
    let hurry_task = tokio::spawn(async move {
        let stopped = stopped_receiver.await.is_ok();
        if stopped && hurry_on_stopped {
            hurry_trigger.cancel();
        }
        stopped
    });
    let started = std::time::Instant::now();
    tokio::time::timeout(
        Duration::from_secs(20),
        service.shutdown_with(ShutdownOptions {
            network_cleanup_budget: budget,
            hurry,
            progress: Some(Arc::new(move |event| {
                sink_progress.lock().unwrap().push(event);
            })),
        }),
    )
    .await
    .expect("bounded application shutdown returns")
    .expect("bounded application shutdown");
    let elapsed = started.elapsed();
    drop(service);
    tracker_task.abort();
    assert!(
        hurry_task.await.expect("stopped observer"),
        "shutdown must still send the stopped announce"
    );

    let mut reopened = ApplicationService::open(config(&root))
        .await
        .expect("reopen application");
    let response = reopened
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: format!("{name}-reopened-snapshot"),
            expected_revision: None,
            command: Command::Snapshot,
        })
        .await
        .expect("reopened snapshot");
    let ResponseOutcome::Success { snapshot } = response.outcome else {
        panic!("reopened snapshot should succeed");
    };
    let listed = snapshot
        .torrents
        .iter()
        .any(|torrent| torrent.torrent_id == torrent_id);
    reopened.shutdown().await.expect("shutdown reopened");
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test root");
    let progress = progress.lock().unwrap().clone();
    (progress, elapsed, listed)
}

#[tokio::test]
async fn shutdown_budget_bounds_a_stalled_stopped_announce() {
    let (progress, elapsed, listed) = shutdown_against_stalled_stopped_tracker(
        "stalled-stop-budget",
        Duration::from_millis(500),
        false,
    )
    .await;

    // Tracker stops get three quarters of the budget; the rest is kept
    // for port-mapping removal, which this profile does not have.
    assert!(elapsed >= Duration::from_millis(375), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    assert!(listed, "the torrent survives a bounded shutdown");
    assert_eq!(
        progress,
        [
            ShutdownProgress::StoppingTorrents { count: 1 },
            ShutdownProgress::NetworkCleanup {
                budget: Duration::from_millis(500)
            },
            ShutdownProgress::TrackerStopsCutShort { torrents: 1 },
            ShutdownProgress::NetworkStopped,
            ShutdownProgress::SavingState,
            ShutdownProgress::Finished,
        ]
    );
}

#[tokio::test]
async fn shutdown_hurry_ends_a_stalled_stopped_announce() {
    let (progress, elapsed, listed) = shutdown_against_stalled_stopped_tracker(
        "stalled-stop-hurry",
        Duration::from_secs(30),
        true,
    )
    .await;

    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    assert!(listed, "the torrent survives a hurried shutdown");
    assert!(progress.contains(&ShutdownProgress::TrackerStopsCutShort { torrents: 1 }));
    assert_eq!(progress.last(), Some(&ShutdownProgress::Finished));
}

#[tokio::test]
async fn tracker_retry_waiting_is_observed_without_another_command() {
    let root = test_root("tracker-retry-waiting");
    let info_hash = "000102030405060708090a0b0c0d0e0f10111213";
    let mut service = ApplicationService::open(config(&root))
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
    summary.next_update().await.expect("summary snapshot");
    let diagnostics = service
        .subscribe(SubscriptionSpec {
            selector: ViewSelector::TorrentList,
            projection: ViewProjection::Diagnostics,
            delivery: DeliveryPolicy {
                min_interval_millis: 0,
                max_queue_bytes: 256 * 1024,
            },
            diagnostics: Some(DiagnosticFilter {
                profile: DiagnosticProfile::Normal,
                minimum_severity: DiagnosticSeverity::Info,
                categories: Vec::new(),
            }),
            catalog_page: None,
        })
        .expect("diagnostics");
    diagnostics
        .next_update()
        .await
        .expect("diagnostic snapshot");

    let response = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "blocked-add".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!(
                    "magnet:?xt=urn:btih:{info_hash}&tr=udp%3A%2F%2F192.0.2.1%3A6969%2Fannounce"
                ),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .await
        .expect("add");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("tracker retry add result"),
    };

    let waiting = tokio::time::timeout(std::time::Duration::from_secs(2), async {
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
            if observed.as_ref().is_some_and(|torrent| {
                torrent.progress.disposition == ProgressDisposition::Waiting
                    && torrent.progress.reason == ProgressReason::WaitingForDiscovery
            }) {
                break;
            }
        }
    })
    .await;
    assert!(
        waiting.is_ok(),
        "tracker owner did not publish scheduled discovery waiting"
    );

    let diagnostic = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let update = diagnostics.next_update().await.expect("diagnostic update");
            if serde_json::to_string(&update)
                .expect("serialize diagnostic")
                .contains("tracker_retry_scheduled")
            {
                break;
            }
        }
    })
    .await;
    assert!(
        diagnostic.is_ok(),
        "missing scheduled tracker retry diagnostic"
    );
    let resume = service
        .load_resume_conservative(&torrent_id)
        .expect("resume state");
    assert!(resume.desired_running);
    assert_eq!(resume.state, TorrentState::AwaitingMetadata);

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

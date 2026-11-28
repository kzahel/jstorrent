use std::fs;
use std::sync::Arc;
use std::time::Duration;

use rstorrent_protocol::peer_wire::{
    BlockRequest, FrameDecoder, HANDSHAKE_LENGTH, PeerMessage, decode_handshake, encode_handshake,
    encode_message,
};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::super::ApplicationService;
use super::support::{add_store_torrent, config, single_file_info, test_root};
use crate::control::encode_info_hash;
use crate::{
    ApplicationCall, ApplicationCallResult, CONTROL_VERSION, Command, CommandResult,
    MediaRangeError, MediaResolveError, MediaUrlOutcome, RequestEnvelope, SessionStore,
    ViewSetOwner,
};

#[tokio::test]
async fn media_capability_reads_verified_direct_file_and_force_recheck_revokes_it() {
    let root = test_root("media-capability");
    let configuration = config(&root);
    let payload = b"verified media bytes";
    let raw_info = single_file_info("media.bin", payload, 7);
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let torrent_id = encode_info_hash(info_hash);
    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &configuration.storage_roots,
    )
    .expect("open setup store");
    let torrent_id = add_store_torrent(&mut store, "add-media", &torrent_id);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record media metadata");
    store
        .record_pieces(&torrent_id, &[0, 1, 2])
        .expect("record verified media pieces");
    store
        .mark_complete(&torrent_id)
        .expect("mark media complete");
    drop(store);
    fs::create_dir_all(root.join("payload")).expect("create payload root");
    fs::write(root.join("payload/media.bin"), payload).expect("write direct media file");

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open media application");
    service
        .configure_media_origin("http://127.0.0.1:43121")
        .expect("configure media origin");
    let owner = ViewSetOwner::trusted("media-test");
    let first = service
        .application_call(
            &owner,
            ApplicationCall::CreateMediaUrl {
                torrent_id: torrent_id.clone(),
                file_index: 0,
            },
        )
        .await
        .expect("create media URL");
    let ApplicationCallResult::MediaUrl { response } = first else {
        panic!("wrong media result")
    };
    let MediaUrlOutcome::Created { url, .. } = response.outcome else {
        panic!("verified direct file was unavailable")
    };
    let capability = url.rsplit('/').next().expect("capability path").to_owned();
    let mut lease = service
        .resolve_media_capability(&capability)
        .expect("resolve media capability");
    assert!(lease.is_live());
    assert_eq!(
        lease.read_range(9, 5).await.expect("read media range"),
        b"media"
    );
    drop(lease);

    let repeated = service
        .create_media_url(&torrent_id, 0)
        .await
        .expect("repeat media URL");
    let MediaUrlOutcome::Created {
        url: repeated_url, ..
    } = repeated.outcome
    else {
        panic!("repeated capability was unavailable")
    };
    assert_eq!(repeated_url, url);

    let active_leases = (0..4)
        .map(|_| {
            service
                .resolve_media_capability(&capability)
                .expect("admit bounded media request")
        })
        .collect::<Vec<_>>();
    assert!(matches!(
        service.resolve_media_capability(&capability),
        Err(MediaResolveError::Busy)
    ));

    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "recheck-media".to_owned(),
            expected_revision: None,
            command: Command::ForceRecheck {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("force media recheck");
    assert!(matches!(
        service.resolve_media_capability(&capability),
        Err(MediaResolveError::NotFound)
    ));
    assert!(
        active_leases
            .iter()
            .all(|lease| lease.cancellation().is_cancelled())
    );
    drop(active_leases);

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn active_media_waits_for_verified_range_and_pause_revokes_it() {
    let root = test_root("active-media-capability");
    let configuration = config(&root);
    let payload = (0..32_768)
        .map(|offset| ((offset * 19 + offset / 7) & 0xff) as u8)
        .collect::<Vec<_>>();
    let raw_info = single_file_info("active-media.bin", &payload, 16_384);
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let torrent_id = encode_info_hash(info_hash);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind active media peer");
    let address = listener.local_addr().expect("active media address");
    let release_first = Arc::new(tokio::sync::Notify::new());
    let peer_release = Arc::clone(&release_first);
    let peer_payload = payload.clone();
    let peer_task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept active media peer");
        let mut handshake = [0; HANDSHAKE_LENGTH];
        stream
            .read_exact(&mut handshake)
            .await
            .expect("read active media handshake");
        decode_handshake(&handshake, info_hash).expect("active media identity");
        stream
            .write_all(&encode_handshake(info_hash, [0x4d; 20]))
            .await
            .expect("write active media handshake");
        stream
            .write_all(&encode_message(&PeerMessage::Bitfield(vec![0xc0])).expect("bitfield"))
            .await
            .expect("write active media bitfield");
        stream
            .write_all(&encode_message(&PeerMessage::Unchoke).expect("unchoke"))
            .await
            .expect("write active media unchoke");
        let mut decoder = FrameDecoder::new();
        let mut input = [0_u8; 64 * 1024];
        let mut pending = Vec::<BlockRequest>::new();
        let mut released = false;
        loop {
            tokio::select! {
                _ = peer_release.notified(), if !released => {
                    released = true;
                    for request in pending.drain(..) {
                        let start = request.begin as usize;
                        let end = start + request.length as usize;
                        stream.write_all(&encode_message(&PeerMessage::Piece {
                            index: 0,
                            begin: request.begin,
                            block: peer_payload[start..end].to_vec(),
                        }).expect("piece response")).await.expect("write active media piece");
                    }
                }
                read = stream.read(&mut input) => {
                    let read = read.expect("read active media message");
                    if read == 0 {
                        break;
                    }
                    for message in decoder.push(&input[..read]).expect("decode active media message") {
                        if let PeerMessage::Request(request) = message
                            && request.index == 0
                        {
                            if released {
                                let start = request.begin as usize;
                                let end = start + request.length as usize;
                                stream.write_all(&encode_message(&PeerMessage::Piece {
                                    index: 0,
                                    begin: request.begin,
                                    block: peer_payload[start..end].to_vec(),
                                }).expect("piece response")).await.expect("write active media piece");
                            } else {
                                pending.push(request);
                            }
                        }
                    }
                }
            }
        }
    });

    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &configuration.storage_roots,
    )
    .expect("open active media store");
    let response = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-active-media".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{torrent_id}&x.pe={address}"),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add active media torrent");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("active media add result"),
    };
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record active media metadata");
    drop(store);

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open active media application");
    service
        .configure_media_origin("http://127.0.0.1:43121")
        .expect("configure active media origin");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let url = loop {
        let response = service
            .create_media_url(&torrent_id, 0)
            .await
            .expect("probe active media URL");
        if let MediaUrlOutcome::Created { url, .. } = response.outcome {
            break url;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "active media did not become streamable"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let capability = url
        .rsplit('/')
        .next()
        .expect("active capability")
        .to_owned();
    let mut first = service
        .resolve_media_capability(&capability)
        .expect("resolve active capability");
    let first_task = tokio::spawn(async move {
        first
            .wait_for_range(0, 8)
            .await
            .expect("wait for first active range");
        first
            .read_range(0, 8)
            .await
            .expect("read first active range")
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(!first_task.is_finished());
    release_first.notify_one();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), first_task)
            .await
            .expect("first active range timed out")
            .expect("join first active range"),
        payload[..8]
    );

    let mut second = service
        .resolve_media_capability(&capability)
        .expect("resolve second active capability");
    let second_task = tokio::spawn(async move { second.wait_for_range(16_384, 8).await });
    tokio::time::sleep(Duration::from_millis(25)).await;
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pause-active-media".to_owned(),
            expected_revision: None,
            command: Command::Pause {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("pause active media");
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), second_task)
            .await
            .expect("revoked active range timed out")
            .expect("join revoked active range"),
        Err(MediaRangeError::Revoked)
    ));
    tokio::time::timeout(Duration::from_secs(2), peer_task)
        .await
        .expect("active media peer did not close")
        .expect("join active media peer");
    service.shutdown().await.expect("shutdown active media");
    drop(service);
    fs::remove_dir_all(root).expect("remove active media root");
}

#[tokio::test]
async fn active_media_capability_hands_off_to_verified_direct_file() {
    let root = test_root("active-media-direct-handoff");
    let configuration = config(&root);
    let payload = (0..16_384)
        .map(|offset| ((offset * 23 + offset / 11) & 0xff) as u8)
        .collect::<Vec<_>>();
    let raw_info = single_file_info("handoff.bin", &payload, 16_384);
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let torrent_id = encode_info_hash(info_hash);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind handoff peer");
    let address = listener.local_addr().expect("handoff peer address");
    let release = Arc::new(tokio::sync::Notify::new());
    let peer_release = Arc::clone(&release);
    let peer_payload = payload.clone();
    let peer_task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept handoff peer");
        let mut handshake = [0; HANDSHAKE_LENGTH];
        stream
            .read_exact(&mut handshake)
            .await
            .expect("read handoff handshake");
        decode_handshake(&handshake, info_hash).expect("handoff peer identity");
        stream
            .write_all(&encode_handshake(info_hash, [0x5e; 20]))
            .await
            .expect("write handoff handshake");
        stream
            .write_all(&encode_message(&PeerMessage::Bitfield(vec![0x80])).expect("bitfield"))
            .await
            .expect("write handoff bitfield");
        stream
            .write_all(&encode_message(&PeerMessage::Unchoke).expect("unchoke"))
            .await
            .expect("write handoff unchoke");
        let mut decoder = FrameDecoder::new();
        let mut input = [0_u8; 64 * 1024];
        let mut pending = Vec::<BlockRequest>::new();
        let mut released = false;
        loop {
            tokio::select! {
                _ = peer_release.notified(), if !released => {
                    released = true;
                    for request in pending.drain(..) {
                        let start = request.begin as usize;
                        let end = start + request.length as usize;
                        stream.write_all(&encode_message(&PeerMessage::Piece {
                            index: 0,
                            begin: request.begin,
                            block: peer_payload[start..end].to_vec(),
                        }).expect("handoff piece response")).await.expect("write handoff piece");
                    }
                }
                read = stream.read(&mut input) => {
                    let read = read.expect("read handoff message");
                    if read == 0 {
                        break;
                    }
                    for message in decoder.push(&input[..read]).expect("decode handoff message") {
                        if let PeerMessage::Request(request) = message {
                            if released {
                                let start = request.begin as usize;
                                let end = start + request.length as usize;
                                stream.write_all(&encode_message(&PeerMessage::Piece {
                                    index: 0,
                                    begin: request.begin,
                                    block: peer_payload[start..end].to_vec(),
                                }).expect("handoff piece response")).await.expect("write handoff piece");
                            } else {
                                pending.push(request);
                            }
                        }
                    }
                }
            }
        }
    });

    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        &configuration.storage_roots,
    )
    .expect("open handoff store");
    let response = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-media-handoff".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{torrent_id}&x.pe={address}"),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add handoff torrent");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("media handoff add result"),
    };
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record handoff metadata");
    drop(store);

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open handoff application");
    service
        .configure_media_origin("http://127.0.0.1:43121")
        .expect("configure handoff media origin");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let url = loop {
        let response = service
            .create_media_url(&torrent_id, 0)
            .await
            .expect("probe handoff media URL");
        if let MediaUrlOutcome::Created { url, .. } = response.outcome {
            break url;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "handoff media did not become streamable"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let capability = url
        .rsplit('/')
        .next()
        .expect("handoff capability")
        .to_owned();
    let mut active = service
        .resolve_media_capability(&capability)
        .expect("resolve active handoff capability");
    let active_task = tokio::spawn(async move {
        active
            .wait_for_range(0, 64)
            .await
            .expect("wait for handoff range");
        tokio::time::sleep(Duration::from_millis(50)).await;
        active
            .read_range(0, 64)
            .await
            .expect("read active handoff range")
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(!active_task.is_finished());
    let waiting_resources = service.media_resource_snapshot();
    assert_eq!(waiting_resources.active_bodies, 1);
    assert_eq!(waiting_resources.active_streaming_leases, 1);
    assert_eq!(waiting_resources.streaming_lease_high_water, 1);
    release.notify_one();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), active_task)
            .await
            .expect("active handoff range timed out")
            .expect("join active handoff range"),
        payload[..64]
    );

    let completion_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while service
        .active_download_for(&torrent_id)
        .is_some_and(|active| !active.task.is_finished())
    {
        assert!(
            tokio::time::Instant::now() < completion_deadline,
            "handoff torrent did not complete"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    service
        .reap_finished()
        .await
        .expect("reap handoff download");
    let mut verified = service
        .resolve_media_capability(&capability)
        .expect("resolve verified handoff capability");
    assert!(verified.is_active());
    verified
        .wait_for_range(100, 64)
        .await
        .expect("handoff to verified reader");
    assert!(!verified.is_active());
    assert_eq!(
        verified
            .read_range(100, 64)
            .await
            .expect("read verified handoff range"),
        payload[100..164]
    );
    verified.touch_served(64);
    let completed_resources = service.media_resource_snapshot();
    assert_eq!(completed_resources.body_high_water, 1);
    assert_eq!(completed_resources.active_streaming_leases, 0);
    assert_eq!(completed_resources.active_streaming_reads, 0);
    assert_eq!(completed_resources.streaming_read_high_water, 0);
    assert_eq!(completed_resources.demanded_bytes_read, 128);
    assert_eq!(completed_resources.demanded_bytes_served, 64);
    assert_eq!(completed_resources.verified_handoffs, 2);
    drop(verified);
    assert_eq!(service.media_resource_snapshot().active_bodies, 0);
    tokio::time::timeout(Duration::from_secs(2), peer_task)
        .await
        .expect("handoff peer did not close")
        .expect("join handoff peer");
    service.shutdown().await.expect("shutdown handoff service");
    drop(service);
    fs::remove_dir_all(root).expect("remove handoff root");
}

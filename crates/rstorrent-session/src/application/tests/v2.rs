use std::collections::BTreeSet;
use std::fs;
use std::time::Duration;

use rstorrent_engine::peer::{PeerEndpoint, PeerObservation, PeerSource};
use rstorrent_engine::{TorrentId, torrent_storage_paths};
use rstorrent_protocol::content::TorrentContentProjection;
use rstorrent_protocol::identity::SwarmKey;
use rstorrent_protocol::merkle::{file_root_from_data, piece_root_from_data};
use rstorrent_protocol::metadata::{
    MetadataMessage, encode_extension_handshake, encode_metadata_data, parse_metadata_message,
};
use rstorrent_protocol::metainfo::DURABLE_METAINFO_LIMITS;
use rstorrent_protocol::peer_wire::{
    BlockRequest, EXTENSION_PROTOCOL_RESERVED_BIT, EXTENSION_PROTOCOL_RESERVED_INDEX, FrameDecoder,
    HANDSHAKE_LENGTH, PeerMessage, PeerProtocol, decode_handshake, encode_handshake,
    encode_handshake_with_reserved, encode_message,
};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::super::{ApplicationService, magnet_runtime_identity, runtime_identity};
use super::support::{
    config, connect_application_seed_with_expected_availability, persist_client_settings,
    read_peer_message, test_root, torrent_bytes_request, torrent_peer_views,
    wait_for_incoming_close, wait_for_seed_registrations, wait_for_torrent_state,
};
use crate::{
    CONTROL_VERSION, ClientSettings, Command, CommandResult, ListenerPolicy, MediaUrlOutcome,
    RequestEnvelope, ResponseOutcome, StoreError, TorrentState,
};

fn bencode_bytes(output: &mut Vec<u8>, value: &[u8]) {
    output.extend_from_slice(value.len().to_string().as_bytes());
    output.push(b':');
    output.extend_from_slice(value);
}

fn pure_v2_source_for_payload(payload: &[u8], piece_length: u32) -> Vec<u8> {
    let root = file_root_from_data(payload).expect("nonempty pure-v2 fixture");
    let mut info = format!(
        "d9:file treed1:ad0:d6:lengthi{}e11:pieces root32:",
        payload.len()
    )
    .into_bytes();
    info.extend_from_slice(&root);
    info.extend_from_slice(b"eee12:meta versioni2e4:name4:root12:piece lengthi");
    info.extend_from_slice(piece_length.to_string().as_bytes());
    info.extend_from_slice(b"ee");
    let mut source = b"d4:info".to_vec();
    source.extend_from_slice(&info);
    source.extend_from_slice(b"12:piece layersd");
    if payload.len() > piece_length as usize {
        bencode_bytes(&mut source, &root);
        let piece_roots = payload
            .chunks(piece_length as usize)
            .map(|piece| piece_root_from_data(piece, piece_length).expect("pure-v2 piece root"))
            .collect::<Vec<_>>();
        bencode_bytes(&mut source, &piece_roots.concat());
    }
    source.extend_from_slice(b"ee");
    source
}

fn pure_v2_source() -> Vec<u8> {
    pure_v2_source_for_payload(b"x", 16_384)
}

fn hybrid_source() -> Vec<u8> {
    let roots = [
        file_root_from_data(&[1]).expect("first hybrid file root"),
        file_root_from_data(&[2]).expect("second hybrid file root"),
    ];
    let mut first_v1_piece = vec![0; 16_384];
    first_v1_piece[0] = 1;
    let v1_piece_hashes = [
        <[u8; 20]>::from(Sha1::digest(&first_v1_piece)),
        <[u8; 20]>::from(Sha1::digest([2])),
    ];
    let mut tree = vec![b'd'];
    for (name, root) in [(b'a', roots[0]), (b'b', roots[1])] {
        bencode_bytes(&mut tree, &[name]);
        tree.extend_from_slice(b"d0:d6:lengthi1e11:pieces root32:");
        tree.extend_from_slice(&root);
        tree.extend_from_slice(b"ee");
    }
    tree.push(b'e');
    let mut info = b"d9:file tree".to_vec();
    info.extend_from_slice(&tree);
    info.extend_from_slice(
        concat!(
            "5:filesl",
            "d6:lengthi1e4:pathl1:aee",
            "d4:attr1:p6:lengthi16383ee",
            "d6:lengthi1e4:pathl1:bee",
            "e12:meta versioni2e4:name4:root12:piece lengthi16384e",
            "6:pieces40:"
        )
        .as_bytes(),
    );
    info.extend_from_slice(&v1_piece_hashes.concat());
    info.push(b'e');
    let mut source = b"d4:info".to_vec();
    source.extend_from_slice(&info);
    source.extend_from_slice(b"12:piece layersdee");
    source
}

#[tokio::test]
async fn pure_v2_paused_add_uses_full_identity_and_verbatim_restart_source() {
    let root = test_root("pure-v2-paused-add");
    let source = pure_v2_source();
    let mut service = ApplicationService::open(config(&root))
        .await
        .expect("open application");

    let response = service
        .add_torrent_bytes(
            torrent_bytes_request("pure-v2-paused", &source, false),
            source.clone(),
        )
        .await
        .expect("add pure-v2 source");
    assert!(matches!(response.outcome, ResponseOutcome::Success { .. }));
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("pure-v2 bytes add result"),
    };
    let resume = service
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("load pure-v2 row");
    assert!(resume.info_hashes.v1_hash().is_none());
    assert!(resume.info_hashes.v2_hash().is_some());
    assert_eq!(resume.metainfo_source.as_deref(), Some(source.as_slice()));
    assert_eq!(resume.state, TorrentState::Paused);
    service.shutdown().await.expect("shutdown application");
    drop(service);

    let mut reopened = ApplicationService::open(config(&root))
        .await
        .expect("reopen application");
    let resumed = reopened
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("restart pure-v2 row");
    assert_eq!(resumed.metainfo_source, Some(source));
    assert_eq!(resumed.state, TorrentState::Paused);
    reopened.shutdown().await.expect("shutdown reopened");
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn pure_v2_application_download_publishes_and_restarts_without_part_file() {
    let root = test_root("pure-v2-application-download");
    let configuration = config(&root);
    persist_client_settings(
        &configuration,
        ClientSettings {
            listener: ListenerPolicy::AutomaticLoopback,
            ..ClientSettings::default()
        },
    );
    let source = pure_v2_source();
    let projection =
        TorrentContentProjection::from_bytes_with_limits(&source, DURABLE_METAINFO_LIMITS)
            .expect("pure-v2 application fixture");
    let wire_hash = projection.content.swarm_key().into_bytes();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind pure-v2 application peer");
    let address = listener.local_addr().expect("pure-v2 peer address");
    let peer_task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept pure-v2 peer");
        let mut handshake = [0; HANDSHAKE_LENGTH];
        stream
            .read_exact(&mut handshake)
            .await
            .expect("read pure-v2 handshake");
        decode_handshake(&handshake, wire_hash).expect("pure-v2 wire identity");
        stream
            .write_all(&encode_handshake(wire_hash, *b"-RS-APP-V2-000000000"))
            .await
            .expect("send pure-v2 handshake");
        stream
            .write_all(&encode_message(&PeerMessage::Bitfield(vec![0x80])).unwrap())
            .await
            .expect("send pure-v2 availability");
        stream
            .write_all(&encode_message(&PeerMessage::Unchoke).unwrap())
            .await
            .expect("unchoke pure-v2 client");
        let mut decoder = FrameDecoder::new();
        let mut pending = std::collections::VecDeque::new();
        loop {
            match read_peer_message(&mut stream, &mut decoder, &mut pending).await {
                PeerMessage::Interested | PeerMessage::Extended { id: 0, .. } => {}
                PeerMessage::Request(request) => {
                    assert_eq!(request.index, 0);
                    assert_eq!(request.begin, 0);
                    assert_eq!(request.length, 1);
                    stream
                        .write_all(
                            &encode_message(&PeerMessage::Piece {
                                index: 0,
                                begin: 0,
                                block: b"x".to_vec(),
                            })
                            .unwrap(),
                        )
                        .await
                        .expect("send pure-v2 payload");
                }
                PeerMessage::Have(0) => break,
                message => panic!("unexpected pure-v2 client message {message:?}"),
            }
        }
    });
    let mut service = ApplicationService::open(configuration.clone())
        .await
        .expect("open application");
    let response = service
        .add_torrent_bytes(
            torrent_bytes_request("pure-v2-download", &source, true),
            source.clone(),
        )
        .await
        .expect("add running pure-v2 source");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("pure-v2 running add result"),
    };
    let runtime_peers = service
        .torrent_runtimes
        .get(&torrent_id)
        .expect("pure-v2 torrent runtime")
        .handle()
        .peers();
    runtime_peers
        .observe_discovered_peer(PeerObservation::dialable(
            PeerEndpoint::new(address).expect("pure-v2 peer endpoint"),
            PeerSource::Manual,
        ))
        .expect("observe pure-v2 application peer");
    wait_for_torrent_state(
        &mut service,
        &torrent_id,
        TorrentState::Complete,
        "pure-v2-complete",
    )
    .await;
    peer_task.await.expect("pure-v2 application peer task");
    let owner = torrent_id.parse::<TorrentId>().expect("pure-v2 owner");
    let paths =
        torrent_storage_paths(&root.join("payload"), "root", owner).expect("pure-v2 storage paths");
    assert_eq!(fs::read(paths.content.join("a")).unwrap(), b"x");
    assert!(!paths.part.exists());
    service.shutdown().await.expect("shutdown application");
    drop(service);

    let mut reopened = ApplicationService::open(configuration)
        .await
        .expect("reopen pure-v2 application");
    let resumed = reopened
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("reopen pure-v2 row");
    assert_eq!(resumed.state, TorrentState::Complete);
    assert_eq!(resumed.metainfo_source, Some(source));
    assert_eq!(resumed.accounting.total_downloaded, 1);
    assert!(!paths.part.exists());
    reopened
        .configure_media_origin("http://127.0.0.1:43121")
        .expect("configure v2 media origin");
    let media = reopened
        .create_media_url(&torrent_id, 0)
        .await
        .expect("create v2 media URL");
    let MediaUrlOutcome::Created { url, .. } = media.outcome else {
        panic!("verified v2 direct file was unavailable")
    };
    let capability = url.rsplit('/').next().expect("v2 capability path");
    let mut lease = reopened
        .resolve_media_capability(capability)
        .expect("resolve v2 media capability");
    assert_eq!(lease.read_range(0, 1).await.expect("read v2 media"), b"x");
    drop(lease);
    wait_for_seed_registrations(&reopened, 1).await;
    let (mut seed_peer, mut decoder, mut pending) =
        connect_application_seed_with_expected_availability(
            &reopened,
            wire_hash,
            *b"-RS-V2-SEED-00000000",
            false,
            vec![0x80],
        )
        .await;
    seed_peer
        .write_all(&encode_message(&PeerMessage::Interested).expect("encode interest"))
        .await
        .expect("send v2 seed interest");
    assert_eq!(
        read_peer_message(&mut seed_peer, &mut decoder, &mut pending).await,
        PeerMessage::Unchoke
    );
    seed_peer
        .write_all(
            &encode_message(&PeerMessage::Request(
                rstorrent_protocol::peer_wire::BlockRequest {
                    index: 0,
                    begin: 0,
                    length: 1,
                },
            ))
            .expect("encode v2 seed request"),
        )
        .await
        .expect("send v2 seed request");
    assert_eq!(
        read_peer_message(&mut seed_peer, &mut decoder, &mut pending).await,
        PeerMessage::Piece {
            index: 0,
            begin: 0,
            block: b"x".to_vec(),
        }
    );
    drop(seed_peer);
    reopened
        .maintain_accounting(true)
        .expect("checkpoint v2 lifetime upload");
    assert_eq!(
        reopened
            .store_mut()
            .unwrap()
            .load_resume(&torrent_id)
            .unwrap()
            .accounting
            .total_uploaded,
        1
    );
    reopened.shutdown().await.expect("shutdown reopened");
    drop(reopened);
    fs::remove_dir_all(root).expect("remove pure-v2 application root");
}

#[tokio::test]
async fn hybrid_selective_wanted_completion_restarts_without_full_seeding() {
    let root = test_root("hybrid-application-download");
    let configuration = config(&root);
    persist_client_settings(
        &configuration,
        ClientSettings {
            listener: ListenerPolicy::AutomaticLoopback,
            ..ClientSettings::default()
        },
    );
    let source = hybrid_source();
    let projection =
        TorrentContentProjection::from_bytes_with_limits(&source, DURABLE_METAINFO_LIMITS)
            .expect("hybrid application fixture");
    let hashes = projection.content.info_hashes();
    assert!(hashes.is_hybrid());
    let v1_swarm =
        rstorrent_protocol::identity::SwarmKey::V1(hashes.v1_hash().expect("hybrid v1 identity"));
    let v1_key = v1_swarm.into_bytes();
    let v2_swarm = hashes.v2_hash().expect("hybrid v2 identity").swarm_key();
    let v2_key = v2_swarm.into_bytes();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind hybrid application peer");
    let address = listener.local_addr().expect("hybrid peer address");
    let peer_task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept hybrid peer");
        let mut handshake = [0; HANDSHAKE_LENGTH];
        stream
            .read_exact(&mut handshake)
            .await
            .expect("read hybrid handshake");
        let request = decode_handshake(&handshake, v1_key).expect("hybrid v1 dial identity");
        assert!(request.supports_hybrid_v2());
        stream
            .write_all(&encode_handshake(v2_key, *b"-RS-APP-HYBRID-00000"))
            .await
            .expect("accept hybrid v2 upgrade");
        stream
            .write_all(&encode_message(&PeerMessage::Bitfield(vec![0xc0])).unwrap())
            .await
            .expect("send hybrid availability");
        stream
            .write_all(&encode_message(&PeerMessage::Unchoke).unwrap())
            .await
            .expect("unchoke hybrid client");
        let mut decoder = FrameDecoder::new();
        decoder.set_protocol(PeerProtocol::V2);
        let mut pending = std::collections::VecDeque::new();
        loop {
            match read_peer_message(&mut stream, &mut decoder, &mut pending).await {
                PeerMessage::Interested | PeerMessage::Extended { id: 0, .. } => {}
                PeerMessage::Request(request) => {
                    assert_eq!(
                        request,
                        BlockRequest {
                            index: 0,
                            begin: 0,
                            length: 1,
                        }
                    );
                    stream
                        .write_all(
                            &encode_message(&PeerMessage::Piece {
                                index: 0,
                                begin: 0,
                                block: vec![1],
                            })
                            .unwrap(),
                        )
                        .await
                        .expect("send selected hybrid payload");
                }
                PeerMessage::Have(0) => break,
                message => panic!("unexpected hybrid client message {message:?}"),
            }
        }
    });
    let mut service = ApplicationService::open(configuration.clone())
        .await
        .expect("open hybrid application");
    let mut request = torrent_bytes_request("hybrid-download", &source, true);
    request.selection = crate::FileSelectionIntent::WantedRanges {
        ranges: vec![crate::FileIndexRange {
            start: 0,
            end_exclusive: 1,
        }],
    };
    let response = service
        .add_torrent_bytes(request, source.clone())
        .await
        .expect("add running hybrid source");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("hybrid running add result"),
    };
    service
        .torrent_runtimes
        .get(&torrent_id)
        .expect("hybrid torrent runtime")
        .handle()
        .peers()
        .observe_discovered_peer(PeerObservation::dialable(
            PeerEndpoint::new(address).expect("hybrid peer endpoint"),
            PeerSource::Manual,
        ))
        .expect("observe hybrid application peer");
    wait_for_torrent_state(
        &mut service,
        &torrent_id,
        TorrentState::Complete,
        "hybrid-complete",
    )
    .await;
    peer_task.await.expect("hybrid application peer task");
    let owner = torrent_id.parse::<TorrentId>().expect("hybrid owner");
    let paths =
        torrent_storage_paths(&root.join("payload"), "root", owner).expect("hybrid storage paths");
    assert_eq!(fs::read(paths.content.join("a")).unwrap(), [1]);
    assert!(!paths.content.join("b").exists());
    assert!(!paths.part.exists());
    let snapshot = service.store_mut().expect("store").snapshot().unwrap();
    assert_eq!(snapshot.torrents.len(), 1);
    let resume = service
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("hybrid resume row");
    assert!(resume.info_hashes.is_hybrid());
    assert_eq!(resume.metainfo_source.as_deref(), Some(source.as_slice()));
    service
        .shutdown()
        .await
        .expect("shutdown hybrid application");
    drop(service);

    let mut reopened = ApplicationService::open(configuration)
        .await
        .expect("reopen hybrid application");
    let resumed = reopened
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("reopen hybrid row");
    assert_eq!(resumed.state, TorrentState::Complete);
    assert!(resumed.info_hashes.is_hybrid());
    assert_eq!(resumed.metainfo_source, Some(source));
    assert!(!paths.part.exists());
    tokio::task::yield_now().await;
    assert_eq!(
        reopened
            .incoming_peer_snapshot()
            .map_or(0, |snapshot| snapshot.registrations),
        0,
        "wanted completion must not advertise unavailable unwanted pieces"
    );
    reopened.shutdown().await.expect("shutdown reopened hybrid");
    drop(reopened);
    fs::remove_dir_all(root).expect("remove hybrid application root");
}

#[tokio::test]
async fn hybrid_reconciliation_restarts_survivor_with_both_identities() {
    let root = test_root("hybrid-runtime-reconciliation");
    let mut service = ApplicationService::open(config(&root))
        .await
        .expect("open hybrid reconciliation application");
    let source = hybrid_source();
    let projection =
        TorrentContentProjection::from_bytes_with_limits(&source, DURABLE_METAINFO_LIMITS)
            .expect("hybrid reconciliation fixture");
    let raw_info = source[projection.info_span.clone()].to_vec();
    let hashes = projection.content.info_hashes();
    let v1 = hashes.v1_hash().expect("hybrid v1 identity");
    let v2 = hashes.v2_hash().expect("hybrid v2 identity");
    let add = |request_id: &str, magnet: String| RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: request_id.to_owned(),
        expected_revision: None,
        command: Command::AddMagnet {
            magnet,
            storage_root: "downloads".to_owned(),
            start_content: true,
            await_file_selection: false,
            skip_files: Vec::new(),
        },
    };
    let first = service
        .dispatch(add(
            "hybrid-runtime-v1",
            format!("magnet:?xt=urn:btih:{v1}"),
        ))
        .await
        .expect("add first provisional hybrid owner");
    let first_id = match first.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("first provisional add result"),
    };
    let second = service
        .dispatch(add(
            "hybrid-runtime-v2",
            format!("magnet:?xt=urn:btmh:1220{v2}"),
        ))
        .await
        .expect("add second provisional hybrid owner");
    let second_id = match second.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("second provisional add result"),
    };
    assert_ne!(first_id, second_id);
    let reconciliation = service
        .store_mut()
        .expect("hybrid reconciliation store")
        .record_metadata(&second_id, &raw_info)
        .expect_err("second owner reconciles into first");
    assert!(matches!(
        reconciliation,
        StoreError::Reconciled {
            ref winner,
            ref loser,
        } if winner == &first_id && loser == &second_id
    ));

    service
        .reconcile_admission()
        .await
        .expect("restart reconciled survivor");
    let snapshot = service
        .store_mut()
        .expect("hybrid reconciliation store")
        .snapshot()
        .expect("hybrid reconciliation snapshot");
    assert_eq!(snapshot.torrents.len(), 1);
    assert_eq!(snapshot.torrents[0].torrent_id, first_id);
    assert!(!service.torrent_runtimes.contains_key(&second_id));
    let survivor = service
        .torrent_runtimes
        .get(&first_id)
        .expect("reconciled survivor runtime");
    assert!(survivor.handle().identity().info_hashes().is_hybrid());
    assert!(survivor.active_download().is_some());

    service
        .shutdown()
        .await
        .expect("shutdown hybrid reconciliation application");
    drop(service);
    fs::remove_dir_all(root).expect("remove hybrid reconciliation root");
}

#[test]
fn hybrid_magnet_runtime_preserves_its_entry_lane_after_metadata() {
    let source = hybrid_source();
    let projection =
        TorrentContentProjection::from_bytes_with_limits(&source, DURABLE_METAINFO_LIMITS)
            .expect("hybrid entry-lane fixture");
    let hashes = projection.content.info_hashes();
    let v1 = hashes.v1_hash().expect("hybrid v1 identity");
    let v2 = hashes.v2_hash().expect("hybrid v2 identity");
    let owner = TorrentId::new([0x56; 16]).expect("hybrid entry-lane owner");
    let default = runtime_identity(owner, hashes).expect("default hybrid identity");

    let v1_entry = magnet_runtime_identity(default, &format!("magnet:?xt=urn:btih:{v1}"))
        .expect("v1 hybrid entry lane");
    assert_eq!(v1_entry.swarm_key(), SwarmKey::V1(v1));
    assert_eq!(v1_entry.info_hashes(), hashes);

    let v2_entry = magnet_runtime_identity(default, &format!("magnet:?xt=urn:btmh:1220{v2}"))
        .expect("v2 hybrid entry lane");
    assert_eq!(v2_entry.swarm_key(), v2.swarm_key());
    assert_eq!(v2_entry.info_hashes(), hashes);
}

#[tokio::test]
async fn pure_v2_magnet_download_restarts_from_info_only_metadata() {
    let root = test_root("pure-v2-magnet-download");
    let configuration = config(&root);
    persist_client_settings(
        &configuration,
        ClientSettings {
            listener: ListenerPolicy::AutomaticLoopback,
            ..ClientSettings::default()
        },
    );
    let piece_length = 32 * 1024_u32;
    let payload = (0..2 * piece_length as usize)
        .map(|index| ((index * 19 + 7) % 251) as u8)
        .collect::<Vec<_>>();
    let source = pure_v2_source_for_payload(&payload, piece_length);
    let projection =
        TorrentContentProjection::from_bytes_with_limits(&source, DURABLE_METAINFO_LIMITS)
            .expect("pure-v2 magnet application fixture");
    let raw_info = source[projection.info_span.clone()].to_vec();
    let identity = projection
        .content
        .info_hashes()
        .v2_hash()
        .expect("pure-v2 magnet identity");
    let wire_hash = projection.content.swarm_key().into_bytes();
    let piece_roots = payload
        .chunks(piece_length as usize)
        .map(|piece| piece_root_from_data(piece, piece_length).expect("v2 magnet piece root"))
        .collect::<Vec<_>>();
    assert_eq!(piece_roots.len(), 2);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind pure-v2 magnet application peer");
    let address = listener.local_addr().expect("v2 magnet peer address");
    let peer_payload = payload.clone();
    let peer_info = raw_info.clone();
    let peer_task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept v2 magnet peer");
        let mut handshake = [0; HANDSHAKE_LENGTH];
        stream
            .read_exact(&mut handshake)
            .await
            .expect("read v2 magnet handshake");
        decode_handshake(&handshake, wire_hash).expect("v2 magnet wire identity");
        let mut reserved = [0; 8];
        reserved[EXTENSION_PROTOCOL_RESERVED_INDEX] = EXTENSION_PROTOCOL_RESERVED_BIT;
        stream
            .write_all(&encode_handshake_with_reserved(
                wire_hash,
                *b"-RS-APP-MAG-V2-00000",
                reserved,
            ))
            .await
            .expect("send v2 magnet handshake");
        stream
            .write_all(
                &encode_message(&PeerMessage::Extended {
                    id: 0,
                    payload: encode_extension_handshake(Some(peer_info.len())),
                })
                .expect("encode v2 metadata handshake"),
            )
            .await
            .expect("advertise v2 metadata");
        let mut decoder = FrameDecoder::new();
        decoder.set_protocol(PeerProtocol::V2);
        let mut pending = std::collections::VecDeque::new();
        loop {
            match read_peer_message(&mut stream, &mut decoder, &mut pending).await {
                PeerMessage::Extended { id: 0, .. } => {}
                PeerMessage::Extended { id: 1, payload } => {
                    assert!(matches!(
                        parse_metadata_message(&payload).expect("parse v2 metadata request"),
                        MetadataMessage::Request { piece: 0 }
                    ));
                    stream
                        .write_all(
                            &encode_message(&PeerMessage::Extended {
                                id: 1,
                                payload: encode_metadata_data(0, peer_info.len(), &peer_info)
                                    .expect("encode v2 metadata"),
                            })
                            .expect("encode v2 metadata response"),
                        )
                        .await
                        .expect("send v2 metadata");
                    stream
                        .write_all(
                            &encode_message(&PeerMessage::Bitfield(vec![0xc0]))
                                .expect("encode v2 magnet availability"),
                        )
                        .await
                        .expect("send v2 magnet availability");
                    stream
                        .write_all(
                            &encode_message(&PeerMessage::Unchoke)
                                .expect("encode v2 magnet unchoke"),
                        )
                        .await
                        .expect("unchoke v2 magnet client");
                    break;
                }
                message => panic!("unexpected v2 metadata message {message:?}"),
            }
        }
        let mut authenticated_hashes = false;
        let mut completed = BTreeSet::new();
        while completed.len() != 2 {
            match read_peer_message(&mut stream, &mut decoder, &mut pending).await {
                PeerMessage::HashRequest(request) => {
                    assert_eq!(request.base_layer, 1);
                    assert_eq!((request.index, request.count), (0, 2));
                    stream
                        .write_all(
                            &encode_message(&PeerMessage::Hashes(
                                rstorrent_protocol::v2_hashes::HashResponse {
                                    request,
                                    hashes: piece_roots.clone(),
                                },
                            ))
                            .expect("encode v2 piece roots"),
                        )
                        .await
                        .expect("send authenticated v2 piece roots");
                    authenticated_hashes = true;
                }
                PeerMessage::Request(request) => {
                    assert!(
                        authenticated_hashes,
                        "application payload must wait for authenticated piece roots"
                    );
                    let start =
                        request.index as usize * piece_length as usize + request.begin as usize;
                    let end = start + request.length as usize;
                    stream
                        .write_all(
                            &encode_message(&PeerMessage::Piece {
                                index: request.index,
                                begin: request.begin,
                                block: peer_payload[start..end].to_vec(),
                            })
                            .expect("encode v2 magnet payload"),
                        )
                        .await
                        .expect("send v2 magnet payload");
                }
                PeerMessage::Have(piece) => {
                    completed.insert(piece);
                }
                PeerMessage::Interested
                | PeerMessage::KeepAlive
                | PeerMessage::Extended { id: 0, .. } => {}
                message => panic!("unexpected v2 magnet content message {message:?}"),
            }
        }
    });
    let magnet = format!("magnet:?xt=urn:btmh:1220{identity}&x.pe={address}");
    let mut service = ApplicationService::open(configuration.clone())
        .await
        .expect("open v2 magnet application");
    let response = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-pure-v2-magnet".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: magnet.clone(),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .await
        .expect("add pure-v2 magnet");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("pure-v2 magnet add result"),
    };
    wait_for_torrent_state(
        &mut service,
        &torrent_id,
        TorrentState::Complete,
        "pure-v2-magnet-complete",
    )
    .await;
    peer_task.await.expect("pure-v2 magnet peer task");
    let resume = service
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("load completed v2 magnet");
    assert_eq!(resume.raw_info.as_deref(), Some(raw_info.as_slice()));
    assert_eq!(resume.metainfo_source, None);
    assert_eq!(resume.magnet, magnet);
    service.shutdown().await.expect("shutdown v2 magnet app");
    drop(service);

    let mut reopened = ApplicationService::open(configuration)
        .await
        .expect("reopen v2 magnet application");
    let resumed = reopened
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("restart info-only v2 magnet");
    assert_eq!(resumed.state, TorrentState::Complete);
    assert_eq!(resumed.raw_info, Some(raw_info));
    assert_eq!(resumed.metainfo_source, None);
    wait_for_seed_registrations(&reopened, 1).await;
    reopened
        .shutdown()
        .await
        .expect("shutdown reopened v2 magnet");
    drop(reopened);
    fs::remove_dir_all(root).expect("remove pure-v2 magnet application root");
}

#[tokio::test]
async fn pure_v2_active_generation_uploads_only_verified_piece_before_completion() {
    let root = test_root("pure-v2-active-upload");
    let configuration = config(&root);
    persist_client_settings(
        &configuration,
        ClientSettings {
            listener: ListenerPolicy::AutomaticLoopback,
            ..ClientSettings::default()
        },
    );
    let piece_length = 16_384_u32;
    let payload = (0..usize::try_from(piece_length).unwrap() + 17)
        .map(|index| ((index * 37 + 11) % 251) as u8)
        .collect::<Vec<_>>();
    let source = pure_v2_source_for_payload(&payload, piece_length);
    let projection =
        TorrentContentProjection::from_bytes_with_limits(&source, DURABLE_METAINFO_LIMITS)
            .expect("active pure-v2 fixture");
    assert_eq!(projection.content.piece_count(), 2);
    let wire_hash = projection.content.swarm_key().into_bytes();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind active pure-v2 source");
    let address = listener.local_addr().expect("active source address");
    let (first_verified, first_verified_rx) = tokio::sync::oneshot::channel();
    let (release_final, release_final_rx) = tokio::sync::oneshot::channel();
    let source_payload = payload.clone();
    let source_task = tokio::spawn(async move {
        let mut first_verified = Some(first_verified);
        let mut release_final_rx = Box::pin(release_final_rx);
        let mut final_requested = false;
        let mut final_released = false;
        let (mut stream, _) = listener.accept().await.expect("accept v2 downloader");
        let mut handshake = [0; HANDSHAKE_LENGTH];
        stream
            .read_exact(&mut handshake)
            .await
            .expect("read active v2 handshake");
        decode_handshake(&handshake, wire_hash).expect("active v2 wire identity");
        stream
            .write_all(&encode_handshake(wire_hash, *b"-RS-V2-SOURCE-000000"))
            .await
            .expect("send active v2 handshake");
        stream
            .write_all(&encode_message(&PeerMessage::Bitfield(vec![0xc0])).unwrap())
            .await
            .expect("advertise active v2 pieces");
        stream
            .write_all(&encode_message(&PeerMessage::Unchoke).unwrap())
            .await
            .expect("unchoke active v2 downloader");
        let mut decoder = FrameDecoder::new();
        let mut pending = std::collections::VecDeque::new();
        loop {
            tokio::select! {
                released = &mut release_final_rx, if !final_released => {
                    released.expect("release final v2 piece");
                    final_released = true;
                    if final_requested {
                        stream
                            .write_all(
                                &encode_message(&PeerMessage::Piece {
                                    index: 1,
                                    begin: 0,
                                    block: source_payload[piece_length as usize..].to_vec(),
                                })
                                .unwrap(),
                            )
                            .await
                            .expect("send released final v2 piece");
                        break;
                    }
                }
                message = read_peer_message(&mut stream, &mut decoder, &mut pending) => match message {
                    PeerMessage::Interested
                    | PeerMessage::KeepAlive
                    | PeerMessage::Have(0)
                    | PeerMessage::Extended { id: 0, .. } => {}
                    PeerMessage::Request(request) if request.index == 0 => {
                        assert_eq!(request.begin, 0);
                        assert_eq!(request.length, piece_length);
                        stream
                            .write_all(
                                &encode_message(&PeerMessage::Piece {
                                    index: 0,
                                    begin: 0,
                                    block: source_payload[..piece_length as usize].to_vec(),
                                })
                                .unwrap(),
                            )
                            .await
                            .expect("send first v2 piece");
                        if let Some(first_verified) = first_verified.take() {
                            first_verified
                                .send(())
                                .expect("report first delivered piece");
                        }
                    }
                    PeerMessage::Request(request) if request.index == 1 => {
                        assert_eq!(request.begin, 0);
                        assert_eq!(request.length, 17);
                        final_requested = true;
                        if final_released {
                            stream
                                .write_all(
                                    &encode_message(&PeerMessage::Piece {
                                        index: 1,
                                        begin: 0,
                                        block: source_payload[piece_length as usize..].to_vec(),
                                    })
                                    .unwrap(),
                                )
                                .await
                                .expect("send final v2 piece");
                            break;
                        }
                    }
                    message => panic!("unexpected active v2 source message {message:?}"),
                }
            }
        }
    });

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open active v2 application");
    let response = service
        .add_torrent_bytes(
            torrent_bytes_request("pure-v2-active-upload", &source, true),
            source,
        )
        .await
        .expect("add active pure-v2 source");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("active pure-v2 add result"),
    };
    service
        .torrent_runtimes
        .get(&torrent_id)
        .expect("active pure-v2 runtime")
        .handle()
        .peers()
        .observe_discovered_peer(PeerObservation::dialable(
            PeerEndpoint::new(address).expect("active source endpoint"),
            PeerSource::Manual,
        ))
        .expect("observe active pure-v2 source");
    if tokio::time::timeout(Duration::from_secs(5), first_verified_rx)
        .await
        .is_err()
    {
        let response = service
            .dispatch(RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: "pure-v2-active-delivery-timeout".to_owned(),
                expected_revision: None,
                command: Command::Snapshot,
            })
            .await
            .expect("snapshot timed-out pure-v2 delivery");
        let peers = torrent_peer_views(&service, &torrent_id).await;
        panic!(
            "first pure-v2 piece delivery deadline; source_finished={}; response={response:?}; peers={peers:?}",
            source_task.is_finished()
        );
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        for sequence in 0_u64.. {
            let response = service
                .dispatch(RequestEnvelope {
                    version: CONTROL_VERSION,
                    request_id: format!("pure-v2-active-verified-{sequence}"),
                    expected_revision: None,
                    command: Command::Snapshot,
                })
                .await
                .expect("snapshot active pure-v2 verification");
            let ResponseOutcome::Success { snapshot } = response.outcome else {
                panic!("active pure-v2 snapshot must succeed");
            };
            let torrent = snapshot
                .torrents
                .iter()
                .find(|torrent| torrent.torrent_id == torrent_id)
                .expect("active pure-v2 torrent");
            if torrent.verified_piece_count == 1 && torrent.state == TorrentState::Downloading {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("first pure-v2 piece verification deadline");
    wait_for_seed_registrations(&service, 1).await;

    let (mut active_peer, mut decoder, mut pending) =
        connect_application_seed_with_expected_availability(
            &service,
            wire_hash,
            *b"-RS-V2-ACTIVE-000000",
            false,
            vec![0x80],
        )
        .await;
    active_peer
        .write_all(&encode_message(&PeerMessage::Interested).unwrap())
        .await
        .expect("interest active pure-v2 upload");
    assert_eq!(
        read_peer_message(&mut active_peer, &mut decoder, &mut pending).await,
        PeerMessage::Interested
    );
    assert_eq!(
        read_peer_message(&mut active_peer, &mut decoder, &mut pending).await,
        PeerMessage::Unchoke
    );
    active_peer
        .write_all(
            &encode_message(&PeerMessage::Request(BlockRequest {
                index: 0,
                begin: 0,
                length: piece_length,
            }))
            .unwrap(),
        )
        .await
        .expect("request active pure-v2 piece");
    assert_eq!(
        read_peer_message(&mut active_peer, &mut decoder, &mut pending).await,
        PeerMessage::Piece {
            index: 0,
            begin: 0,
            block: payload[..piece_length as usize].to_vec(),
        }
    );
    let active_snapshot = service
        .incoming_peer_snapshot()
        .expect("active pure-v2 incoming snapshot");
    assert_eq!(active_snapshot.registrations, 1);
    assert_eq!(active_snapshot.established, 1);
    assert_eq!(active_snapshot.payload_bytes_sent, u64::from(piece_length));

    release_final.send(()).expect("release final pure-v2 piece");
    // Observe completion without driving application maintenance. This
    // forces the ordering where the final download snapshot precedes the
    // old generation's termination and completed-seed reconciliation.
    tokio::time::timeout(Duration::from_secs(5), async {
        while !service
            .active_download_for(&torrent_id)
            .expect("completed content generation awaits application maintenance")
            .task
            .is_finished()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("active pure-v2 generation termination deadline");
    source_task.await.expect("active pure-v2 source task");
    wait_for_incoming_close(&mut active_peer, "pure-v2 completion").await;
    assert_eq!(
        service
            .store_mut()
            .unwrap()
            .load_resume(&torrent_id)
            .unwrap()
            .state,
        TorrentState::Complete,
    );
    assert_eq!(service.incoming_peer_snapshot().unwrap().registrations, 0);
    // Real hosts run the maintenance owner. This directly owned test
    // service must drive it through a command after the task terminates;
    // merely polling incoming_peer_snapshot cannot install a new seed.
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pure-v2-completed-seed-reconcile".to_owned(),
            expected_revision: None,
            command: Command::Snapshot,
        })
        .await
        .expect("reap completed v2 generation and reconcile seed admission");
    assert!(service.active_download_for(&torrent_id).is_none());
    wait_for_seed_registrations(&service, 1).await;
    let owner = torrent_id
        .parse::<TorrentId>()
        .expect("active pure-v2 owner");
    let paths = torrent_storage_paths(&root.join("payload"), "root", owner)
        .expect("active pure-v2 storage paths");
    assert_eq!(fs::read(paths.content.join("a")).unwrap(), payload);
    assert!(!paths.part.exists());
    let terminal = service
        .incoming_peer_snapshot()
        .expect("completed pure-v2 incoming snapshot");
    assert_eq!(terminal.established, 0);
    assert_eq!(terminal.payload_bytes_sent, u64::from(piece_length));
    service
        .maintain_accounting(true)
        .expect("checkpoint active pure-v2 accounting");
    let accounting = service
        .store_mut()
        .unwrap()
        .load_resume(&torrent_id)
        .unwrap()
        .accounting;
    assert_eq!(accounting.total_downloaded, payload.len() as u64);
    assert_eq!(accounting.total_uploaded, u64::from(piece_length));
    service
        .shutdown()
        .await
        .expect("shutdown active v2 application");
    drop(service);
    fs::remove_dir_all(root).expect("remove active pure-v2 application root");
}

use std::fs;
use std::time::Duration;

use rstorrent_engine::{CheckerPhase, TorrentId};
use rstorrent_protocol::peer_wire::{
    FrameDecoder, HANDSHAKE_LENGTH, PeerMessage, decode_handshake, encode_handshake, encode_message,
};
use rusqlite::Connection;
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::super::ApplicationService;
use super::support::{
    add_store_torrent, config, read_peer_message, single_file_info, test_root,
    wait_for_torrent_state,
};
use crate::control::encode_info_hash;
use crate::{
    CONTROL_VERSION, Command, CommandResult, RemovalDataPolicy, RequestEnvelope, ResponseOutcome,
    SessionStore, StorageState, TorrentState,
};

fn owner_bytes(torrent_id: &str) -> [u8; 16] {
    torrent_id
        .parse::<TorrentId>()
        .expect("valid fixture torrent owner")
        .into_bytes()
}

#[tokio::test]
async fn unowned_existing_direct_file_is_checked() {
    let root = test_root("existing-direct-file-check");
    let configuration = config(&root);
    let payload = (0..32_768)
        .map(|offset| ((offset * 23 + offset / 17) & 0xff) as u8)
        .collect::<Vec<_>>();
    let raw_info = single_file_info("existing.bin", &payload, 16_384);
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
    let torrent_id = add_store_torrent(&mut store, "add-existing", &torrent_id);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record existing metadata");
    drop(store);
    let output = root.join("payload/existing.bin");
    fs::create_dir_all(output.parent().expect("payload parent")).expect("create payload root");
    fs::write(&output, &payload).expect("write existing direct file");

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open application with existing direct file");
    wait_for_torrent_state(
        &mut service,
        &torrent_id,
        TorrentState::Complete,
        "existing-direct-file-check",
    )
    .await;
    let resume = service
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("load adopted resume");
    assert_eq!(resume.storage_state, StorageState::Available);
    assert_eq!(resume.have.expect("adopted have").pieces(), &[true, true]);
    assert_eq!(resume.verification.requested(), 1);
    assert_eq!(resume.verification.completed(), 1);
    assert_eq!(fs::read(&output).expect("read adopted output"), payload);

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn complete_startup_and_force_recheck_rebuild_have_without_network() {
    let root = test_root("complete-force-recheck");
    let configuration = config(&root);
    let payload = (0..32_768)
        .map(|offset| ((offset * 31 + offset / 13) & 0xff) as u8)
        .collect::<Vec<_>>();
    let raw_info = single_file_info("complete.bin", &payload, 16_384);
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
    let torrent_id = add_store_torrent(&mut store, "add-complete-recheck", &torrent_id);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record complete metadata");
    store
        .record_pieces(&torrent_id, &[0, 1])
        .expect("record old complete have");
    store.mark_complete(&torrent_id).expect("mark complete");
    drop(store);
    let output = root.join("payload/complete.bin");
    fs::create_dir_all(output.parent().expect("payload parent")).expect("create payload root");
    fs::write(&output, &payload).expect("write complete direct file");

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open complete application");
    wait_for_torrent_state(
        &mut service,
        &torrent_id,
        TorrentState::Complete,
        "startup-recheck",
    )
    .await;
    assert_eq!(
        service
            .store_mut()
            .expect("store")
            .load_resume(&torrent_id)
            .expect("startup result")
            .have
            .expect("startup have")
            .pieces(),
        &[true, true]
    );
    let startup_verification = service
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("startup verification")
        .verification;
    assert_eq!(startup_verification.requested(), 0);
    assert_eq!(startup_verification.completed(), 0);

    let force = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "force-complete-recheck".to_owned(),
        expected_revision: None,
        command: Command::ForceRecheck {
            torrent_id: torrent_id.clone(),
        },
    };
    service
        .dispatch(force.clone())
        .await
        .expect("force recheck");
    wait_for_torrent_state(
        &mut service,
        &torrent_id,
        TorrentState::Complete,
        "forced-recheck",
    )
    .await;
    let revision = service
        .store_mut()
        .expect("store")
        .revision()
        .expect("completed revision");
    service.dispatch(force).await.expect("replay force recheck");
    assert_eq!(
        service
            .store_mut()
            .expect("store")
            .revision()
            .expect("replayed revision"),
        revision,
        "replaying one request must not start another generation"
    );
    assert_eq!(fs::read(&output).expect("read rechecked output"), payload);

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn force_recheck_recovers_a_completed_torrent_from_a_storage_quarantine() {
    let root = test_root("quarantine-force-recheck");
    let configuration = config(&root);
    let payload = (0..32_768)
        .map(|offset| ((offset * 17 + offset / 7) & 0xff) as u8)
        .collect::<Vec<_>>();
    let raw_info = single_file_info("quarantined.bin", &payload, 16_384);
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
    let torrent_id = add_store_torrent(&mut store, "add-quarantined", &torrent_id);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record metadata");
    store
        .record_pieces(&torrent_id, &[0, 1])
        .expect("record complete have");
    store.mark_complete(&torrent_id).expect("mark complete");
    store
        .mark_needs_repair(
            &torrent_id,
            "access seed verified content root: storage file acquisition was invalidated",
        )
        .expect("record field quarantine");
    drop(store);
    let output = root.join("payload/quarantined.bin");
    fs::create_dir_all(output.parent().expect("payload parent")).expect("create payload root");
    fs::write(&output, &payload).expect("write intact payload");

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open application");
    let snapshot = service
        .store_mut()
        .expect("store")
        .snapshot()
        .expect("snapshot");
    assert_eq!(snapshot.torrents[0].state, TorrentState::NeedsRepair);
    assert!(snapshot.torrents[0].force_recheck_available);

    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "recheck-quarantined".to_owned(),
            expected_revision: None,
            command: Command::ForceRecheck {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("force recheck quarantined torrent");
    wait_for_torrent_state(
        &mut service,
        &torrent_id,
        TorrentState::Complete,
        "quarantine-recheck",
    )
    .await;
    let resume = service
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("rechecked state");
    assert_eq!(resume.quarantine_reason, None);
    assert!(!resume.verification.is_pending());
    assert_eq!(resume.have.expect("rechecked have").pieces(), &[true, true]);
    assert_eq!(fs::read(&output).expect("read payload"), payload);

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn restarted_pending_recheck_repairs_a_corrupt_piece_from_the_saved_peer_hint() {
    let root = test_root("pending-recheck-repair");
    let configuration = config(&root);
    let piece_length = 16_384;
    let payload = (0..(2 * piece_length))
        .map(|offset| ((offset * 31 + offset / 13) & 0xff) as u8)
        .collect::<Vec<_>>();
    let raw_info = single_file_info("repair.bin", &payload, piece_length);
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let torrent_id = encode_info_hash(info_hash);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind recheck repair peer");
    let address = listener.local_addr().expect("recheck repair peer address");
    let peer_payload = payload.clone();
    let (request_started_sender, request_started_receiver) = tokio::sync::oneshot::channel();
    let (payload_release_sender, payload_release_receiver) = tokio::sync::oneshot::channel();
    let peer_task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept repair peer");
        let mut handshake = [0; HANDSHAKE_LENGTH];
        stream
            .read_exact(&mut handshake)
            .await
            .expect("read repair handshake");
        decode_handshake(&handshake, info_hash).expect("repair handshake identity");
        stream
            .write_all(&encode_handshake(info_hash, *b"-RS-RECHECK-REPAIR-0"))
            .await
            .expect("write repair handshake");
        stream
            .write_all(&encode_message(&PeerMessage::Bitfield(vec![0xc0])).expect("bitfield"))
            .await
            .expect("write repair bitfield");
        stream
            .write_all(&encode_message(&PeerMessage::Unchoke).expect("unchoke"))
            .await
            .expect("write repair unchoke");
        let mut decoder = FrameDecoder::new();
        let mut pending = std::collections::VecDeque::new();
        let mut uploaded = 0_usize;
        let mut request_started_sender = Some(request_started_sender);
        let mut payload_release_receiver = Some(payload_release_receiver);
        while uploaded < piece_length {
            match read_peer_message(&mut stream, &mut decoder, &mut pending).await {
                PeerMessage::Interested | PeerMessage::KeepAlive | PeerMessage::Bitfield(_) => {}
                PeerMessage::Request(request) => {
                    assert_eq!(request.index, 1, "only the corrupt piece is reacquired");
                    if let Some(sender) = request_started_sender.take() {
                        sender.send(()).expect("report repair request");
                    }
                    if let Some(receiver) = payload_release_receiver.take() {
                        receiver.await.expect("release repair payload");
                    }
                    let begin = usize::try_from(request.begin).expect("request begin");
                    let length = usize::try_from(request.length).expect("request length");
                    let start = piece_length.checked_add(begin).expect("payload start");
                    let end = start.checked_add(length).expect("payload end");
                    stream
                        .write_all(
                            &encode_message(&PeerMessage::Piece {
                                index: request.index,
                                begin: request.begin,
                                block: peer_payload[start..end].to_vec(),
                            })
                            .expect("piece response"),
                        )
                        .await
                        .expect("write repair piece");
                    uploaded += length;
                }
                message => panic!("unexpected repair peer message: {message:?}"),
            }
        }
        uploaded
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
            request_id: "add-pending-recheck-repair".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{torrent_id}&x.pe={address}"),
                storage_root: "downloads".to_owned(),
                start_content: true,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add repair torrent");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("repair add result"),
    };
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record repair metadata");
    store
        .record_pieces(&torrent_id, &[0, 1])
        .expect("record stale complete have");
    store.mark_complete(&torrent_id).expect("mark complete");
    store
        .begin_recheck(&torrent_id)
        .expect("begin pending recheck");
    drop(store);

    let output = root.join("payload/repair.bin");
    fs::create_dir_all(output.parent().expect("payload parent")).expect("create payload root");
    let mut corrupt = payload.clone();
    corrupt[piece_length] ^= 0xff;
    fs::write(&output, &corrupt).expect("write corrupt direct payload");

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("restart pending recheck");
    tokio::time::timeout(Duration::from_secs(5), request_started_receiver)
        .await
        .expect("repair request did not start")
        .expect("repair request sender dropped");
    let repair = service
        .load_resume_conservative(&torrent_id)
        .expect("load admitted repair");
    assert_eq!(repair.state, TorrentState::Downloading);
    assert!(repair.download_queue_position.is_some());
    service
        .reconcile_admission()
        .await
        .expect("reconcile active repair admission");
    assert!(service.active_download_for(&torrent_id).is_some());
    payload_release_sender
        .send(())
        .expect("release repair payload");
    wait_for_torrent_state(
        &mut service,
        &torrent_id,
        TorrentState::Complete,
        "pending-recheck-repair",
    )
    .await;
    assert_eq!(fs::read(&output).expect("read repaired payload"), payload);
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), peer_task)
            .await
            .expect("repair peer timed out")
            .expect("repair peer task"),
        piece_length
    );
    let resume = service
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("repaired resume");
    assert_eq!(resume.verification.requested(), 1);
    assert_eq!(resume.verification.completed(), 1);
    assert_eq!(resume.have.expect("repaired have").pieces(), &[true, true]);

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn complete_startup_structural_mismatch_runs_only_its_full_checker() {
    let root = test_root("complete-fast-resume-mismatch");
    let configuration = config(&root);
    let payload = (0..32_768)
        .map(|offset| ((offset * 17 + offset / 7) & 0xff) as u8)
        .collect::<Vec<_>>();
    let raw_info = single_file_info("mismatch.bin", &payload, 16_384);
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
    let torrent_id = add_store_torrent(&mut store, "add-complete-mismatch", &torrent_id);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record complete metadata");
    store
        .record_pieces(&torrent_id, &[0, 1])
        .expect("record old complete have");
    store.mark_complete(&torrent_id).expect("mark complete");
    drop(store);
    let output = root.join("payload/mismatch.bin");
    fs::create_dir_all(output.parent().expect("payload parent")).expect("create payload root");
    fs::write(&output, &payload[..payload.len() - 1]).expect("write short direct file");

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open mismatched application");
    for sequence in 0..200 {
        let _ = service
            .dispatch(RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: format!("reap-mismatch-{sequence}"),
                expected_revision: None,
                command: Command::Snapshot,
            })
            .await
            .expect("reap mismatch checker");
        let resume = service
            .store_mut()
            .expect("store")
            .load_resume(&torrent_id)
            .expect("mismatch resume");
        if resume.verification.completed() == 1 {
            assert_eq!(resume.verification.requested(), 1);
            assert_eq!(resume.have.expect("checked have").pieces(), &[false, false]);
            break;
        }
        tokio::task::yield_now().await;
        if sequence == 199 {
            panic!("mismatched complete torrent did not finish its checker");
        }
    }

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn startup_restarts_interrupted_check_even_with_paused_intent() {
    let root = test_root("paused-interrupted-recheck");
    let configuration = config(&root);
    let payload = (0..32_768)
        .map(|offset| ((offset * 23 + offset / 11) & 0xff) as u8)
        .collect::<Vec<_>>();
    let raw_info = single_file_info("paused-check.bin", &payload, 16_384);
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
    let torrent_id = add_store_torrent(&mut store, "add-paused-check", &torrent_id);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record metadata");
    store
        .record_pieces(&torrent_id, &[0, 1])
        .expect("record old have");
    store.mark_complete(&torrent_id).expect("mark complete");
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pause-interrupted-check".to_owned(),
            expected_revision: None,
            command: Command::Pause {
                torrent_id: torrent_id.clone(),
            },
        })
        .expect("persist paused intent");
    store
        .begin_recheck(&torrent_id)
        .expect("begin interrupted check");
    drop(store);
    let output = root.join("payload/paused-check.bin");
    fs::create_dir_all(output.parent().expect("payload parent")).expect("create payload root");
    fs::write(&output, &payload).expect("write direct payload");

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("restart application");
    wait_for_torrent_state(
        &mut service,
        &torrent_id,
        TorrentState::Paused,
        "paused-interrupted-check",
    )
    .await;
    let resume = service
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("completed resume");
    assert!(!resume.desired_running);
    assert_eq!(
        resume.have.expect("replacement have").pieces(),
        &[true, true]
    );

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn archive_joins_a_running_checker_instead_of_parking_it() {
    let root = test_root("archive-running-checker");
    let mut configuration = config(&root);
    configuration.storage_hash_delay_for_testing = Duration::from_millis(150);
    configuration.storage_hash_concurrency_for_testing = 1;
    let piece_length = 16_384;
    let payload = (0..(8 * piece_length))
        .map(|offset| ((offset * 31 + offset / 13) & 0xff) as u8)
        .collect::<Vec<_>>();
    let raw_info = single_file_info("archive-checker.bin", &payload, piece_length);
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
    let torrent_id = add_store_torrent(&mut store, "add-archive-checker", &torrent_id);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record metadata");
    store
        .record_pieces(&torrent_id, &(0..8).collect::<Vec<_>>())
        .expect("record old have");
    store.mark_complete(&torrent_id).expect("mark complete");
    store.begin_recheck(&torrent_id).expect("begin recheck");
    drop(store);
    let output = root.join("payload/archive-checker.bin");
    fs::create_dir_all(output.parent().expect("payload parent")).expect("create payload root");
    fs::write(&output, &payload).expect("write direct payload");

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open checking application");
    tokio::time::timeout(Duration::from_secs(2), async {
        while !service.active_download().is_some_and(|active| {
            active
                .1
                .control
                .checker_snapshot()
                .is_some_and(|progress| progress.active_hash_jobs == 1)
        }) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("checker hash did not start");

    let dispatch = |request_id: &str, command: Command| RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: request_id.to_owned(),
        expected_revision: None,
        command,
    };
    service
        .dispatch(dispatch(
            "archive-running-checker",
            Command::Archive {
                torrent_id: torrent_id.clone(),
            },
        ))
        .await
        .expect("archive checker");
    // The checker is joined, not parked, so it cannot hold the
    // verification slot while the torrent stays archived.
    assert!(service.active_download().is_none());
    let resume = service
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("archived resume");
    assert!(!resume.desired_running);
    assert!(resume.verification.is_pending());

    service
        .dispatch(dispatch(
            "restore-checker",
            Command::RestoreArchive {
                torrent_id: torrent_id.clone(),
            },
        ))
        .await
        .expect("restore checker");
    service
        .dispatch(dispatch(
            "resume-checker",
            Command::Resume {
                torrent_id: torrent_id.clone(),
            },
        ))
        .await
        .expect("resume checker");
    tokio::time::timeout(Duration::from_secs(2), async {
        while service.active_download().is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("pending verification did not restart after restore");

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn pause_and_resume_retain_the_active_checker_generation_and_cursor() {
    let root = test_root("pause-running-checker");
    let mut configuration = config(&root);
    configuration.storage_hash_delay_for_testing = Duration::from_millis(150);
    configuration.storage_hash_concurrency_for_testing = 1;
    let piece_length = 16_384;
    let payload = (0..(8 * piece_length))
        .map(|offset| ((offset * 31 + offset / 13) & 0xff) as u8)
        .collect::<Vec<_>>();
    let raw_info = single_file_info("pause-checker.bin", &payload, piece_length);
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
    let torrent_id = add_store_torrent(&mut store, "add-pause-checker", &torrent_id);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record metadata");
    store
        .record_pieces(&torrent_id, &(0..8).collect::<Vec<_>>())
        .expect("record old have");
    store.mark_complete(&torrent_id).expect("mark complete");
    store.begin_recheck(&torrent_id).expect("begin recheck");
    drop(store);
    let output = root.join("payload/pause-checker.bin");
    fs::create_dir_all(output.parent().expect("payload parent")).expect("create payload root");
    fs::write(&output, &payload).expect("write direct payload");

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open checking application");
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let active = service
                .active_download()
                .expect("checker remains active while waiting");
            if active
                .1
                .control
                .checker_snapshot()
                .is_some_and(|progress| progress.active_hash_jobs == 1)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("checker hash did not start");
    let control = service
        .active_download()
        .expect("active checker")
        .1
        .control
        .clone();
    let generation = control
        .checker_snapshot()
        .expect("checker progress")
        .generation;

    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pause-running-checker".to_owned(),
            expected_revision: None,
            command: Command::Pause {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("pause checker");
    tokio::time::timeout(Duration::from_secs(2), async {
        while control
            .checker_snapshot()
            .is_none_or(|progress| progress.phase != CheckerPhase::Paused)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("checker did not drain into paused phase");
    let paused = control.checker_snapshot().expect("paused checker");
    assert_eq!(paused.generation, generation);
    assert_eq!(paused.pieces_processed, 1);
    assert_eq!(paused.active_hash_jobs, 0);
    assert!(service.active_download().is_some());
    assert!(
        !service
            .active_download()
            .expect("retained task")
            .1
            .task
            .is_finished()
    );
    assert!(
        !service
            .store_mut()
            .expect("store")
            .load_resume(&torrent_id)
            .expect("paused resume")
            .desired_running
    );

    let download_request = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "download-file-resume-running-checker".to_owned(),
        expected_revision: None,
        command: Command::DownloadFiles {
            torrent_id: torrent_id.clone(),
            file_indices: vec![0],
        },
    };
    let download_response = service
        .dispatch(download_request.clone())
        .await
        .expect("resume checker");
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            service.reap_finished().await.expect("reap checker");
            if service.active_download().is_none() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("resumed checker did not finish");
    assert!(control.checker_snapshot().is_none());
    assert_eq!(control.snapshot().storage_hash_operations_started, 8);
    let resume = service
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("completed resume");
    assert!(resume.desired_running);
    assert_eq!(resume.have.expect("replacement have").pieces(), &[true; 8]);

    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pause-after-download-file".to_owned(),
            expected_revision: None,
            command: Command::Pause {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("pause after completed checker");
    assert_eq!(
        service
            .dispatch(download_request)
            .await
            .expect("replay download request"),
        download_response
    );
    assert!(service.active_download().is_none());
    assert!(
        !service
            .store_mut()
            .expect("store")
            .load_resume(&torrent_id)
            .expect("resume after replay")
            .desired_running
    );

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn paused_force_recheck_clears_corruption_without_starting_repair() {
    let root = test_root("paused-force-recheck");
    let configuration = config(&root);
    let payload = (0..32_768)
        .map(|offset| ((offset * 17 + offset / 7) & 0xff) as u8)
        .collect::<Vec<_>>();
    let raw_info = single_file_info("paused.bin", &payload, 16_384);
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
    let torrent_id = add_store_torrent(&mut store, "add-paused-recheck", &torrent_id);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record paused metadata");
    store
        .record_pieces(&torrent_id, &[0, 1])
        .expect("record stale complete have");
    store.mark_complete(&torrent_id).expect("mark complete");
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "pause-before-force".to_owned(),
            expected_revision: None,
            command: Command::Pause {
                torrent_id: torrent_id.clone(),
            },
        })
        .expect("persist paused intent");
    drop(store);
    let output = root.join("payload/paused.bin");
    fs::create_dir_all(output.parent().expect("payload parent")).expect("create payload root");
    let mut corrupt = payload.clone();
    corrupt[16_384] ^= 0xff;
    fs::write(&output, &corrupt).expect("write corrupt direct file");

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open paused application");
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "force-paused-recheck".to_owned(),
            expected_revision: None,
            command: Command::ForceRecheck {
                torrent_id: torrent_id.clone(),
            },
        })
        .await
        .expect("force paused recheck");
    wait_for_torrent_state(
        &mut service,
        &torrent_id,
        TorrentState::Paused,
        "paused-recheck",
    )
    .await;
    assert_eq!(
        service
            .store_mut()
            .expect("store")
            .load_resume(&torrent_id)
            .expect("paused result")
            .have
            .expect("paused have")
            .pieces(),
        &[true, false]
    );
    assert_eq!(
        fs::read(&output).expect("read unrepaired direct file"),
        corrupt,
        "paused intent must not admit repair writes"
    );

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn corrupt_metadata_enters_repair_before_storage() {
    let root = test_root("metadata-corruption");
    let configuration = config(&root);
    let raw_info = b"d6:lengthi4e4:name4:test12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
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
    let healthy_id = add_store_torrent(
        &mut store,
        "add-healthy-neighbor",
        "ffffffffffffffffffffffffffffffffffffffff",
    );
    let database = store
        .database_path()
        .expect("durable database path")
        .to_owned();
    drop(store);

    let connection = Connection::open(database).expect("open raw database");
    let torrent_owner = owner_bytes(&torrent_id);
    connection
        .execute(
            "UPDATE torrents SET raw_info = x'00' WHERE torrent_id = ?1",
            [torrent_owner.as_slice()],
        )
        .expect("corrupt raw metadata");
    drop(connection);

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open service with corrupt metadata");
    let response = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "snapshot".to_owned(),
            expected_revision: None,
            command: Command::Snapshot,
        })
        .await
        .expect("snapshot");
    let ResponseOutcome::Success { snapshot } = response.outcome else {
        panic!("snapshot should succeed");
    };
    assert_eq!(snapshot.torrents.len(), 2);
    assert_eq!(
        snapshot
            .torrents
            .iter()
            .find(|torrent| torrent.torrent_id == torrent_id)
            .expect("quarantined torrent")
            .state,
        TorrentState::NeedsRepair
    );
    assert_eq!(
        snapshot
            .torrents
            .iter()
            .find(|torrent| torrent.torrent_id == healthy_id)
            .expect("healthy torrent")
            .state,
        TorrentState::AwaitingMetadata
    );
    assert_eq!(
        fs::read_dir(root.join("payload"))
            .expect("read empty payload root")
            .count(),
        0
    );
    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn malformed_have_state_is_cleared_conservatively() {
    let root = test_root("have-corruption");
    let configuration = config(&root);
    let raw_info = b"d6:lengthi4e4:name4:test12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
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
    let database = store
        .database_path()
        .expect("durable database path")
        .to_owned();
    drop(store);

    let connection = Connection::open(database).expect("open raw database");
    let torrent_owner = owner_bytes(&torrent_id);
    let mut have: Vec<u8> = connection
        .query_row(
            "SELECT have_state FROM torrents WHERE torrent_id = ?1",
            [torrent_owner.as_slice()],
            |row| row.get(0),
        )
        .expect("read have state");
    *have.last_mut().expect("bitfield byte") = 1;
    connection
        .execute(
            "UPDATE torrents SET have_state = ?2 WHERE torrent_id = ?1",
            rusqlite::params![torrent_owner.as_slice(), have],
        )
        .expect("corrupt have padding");
    drop(connection);

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open service with malformed have state");
    let response = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "snapshot".to_owned(),
            expected_revision: None,
            command: Command::Snapshot,
        })
        .await
        .expect("snapshot");
    let ResponseOutcome::Success { snapshot } = response.outcome else {
        panic!("snapshot should succeed");
    };
    assert_eq!(snapshot.torrents[0].verified_piece_count, 0);
    assert_ne!(snapshot.torrents[0].state, TorrentState::NeedsRepair);
    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn unowned_existing_tree_rechecks_and_ignores_unrelated_file() {
    let root = test_root("storage-repair");
    let configuration = config(&root);
    let payload = b"data";
    let mut raw_info = b"d5:filesld6:lengthi4e4:pathl6:season7:episodeeee4:name4:root12:piece lengthi4e6:pieces20:".to_vec();
    raw_info.extend_from_slice(&Sha1::digest(payload));
    raw_info.push(b'e');
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let torrent_id = encode_info_hash(info_hash);
    let configured_root = configuration.storage_roots[0].clone();
    let mut store = SessionStore::open(
        configuration
            .durable_profile_root()
            .expect("durable profile root"),
        &configuration.profile_id,
        std::slice::from_ref(&configured_root),
    )
    .expect("open store");
    let torrent_id = add_store_torrent(&mut store, "add", &torrent_id);
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record metadata");
    drop(store);

    let crate::StorageRootLocation::Path(payload_root) = &configured_root.location else {
        unreachable!("test root is path-backed")
    };
    let incomplete_output = payload_root.join("root");
    fs::create_dir_all(&incomplete_output).expect("create incomplete output");
    fs::write(incomplete_output.join("preserve"), b"user artifact")
        .expect("write preserved artifact");
    fs::create_dir(incomplete_output.join("season")).expect("create existing season");
    fs::write(incomplete_output.join("season/episode"), payload).expect("write existing payload");
    fs::write(incomplete_output.join("season/notes"), b"episode notes")
        .expect("write unrelated nested file");

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open service with incomplete storage");
    wait_for_torrent_state(
        &mut service,
        &torrent_id,
        TorrentState::Complete,
        "existing-tree-payload",
    )
    .await;
    let resume = service
        .store_mut()
        .expect("store")
        .load_resume(&torrent_id)
        .expect("load adopted partial tree");
    assert_eq!(resume.storage_state, StorageState::Available);
    assert_eq!(resume.have.expect("adopted have").pieces(), &[true]);
    assert_eq!(resume.verification.requested(), 1);
    assert_eq!(resume.verification.completed(), 1);
    assert_eq!(
        fs::read(incomplete_output.join("preserve")).expect("read preserved incomplete artifact"),
        b"user artifact"
    );
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "remove-adopted-tree".to_owned(),
            expected_revision: None,
            command: Command::RemoveTorrent {
                torrent_id,
                data: RemovalDataPolicy::DeleteData,
            },
        })
        .await
        .expect("remove adopted tree");
    assert!(!incomplete_output.join("season/episode").exists());
    assert_eq!(
        fs::read(incomplete_output.join("season/notes"))
            .expect("preserve unrelated nested content after removal"),
        b"episode notes"
    );
    assert_eq!(
        fs::read(incomplete_output.join("preserve"))
            .expect("preserve unrelated destination content after removal"),
        b"user artifact"
    );
    service.shutdown().await.expect("shutdown");
    assert_eq!(
        fs::read(incomplete_output.join("preserve"))
            .expect("preserve unrelated destination content"),
        b"user artifact"
    );
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

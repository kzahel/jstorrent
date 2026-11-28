use std::fs;

use rstorrent_engine::torrent_storage_paths;
use rstorrent_protocol::peer_wire::{
    HANDSHAKE_LENGTH, PeerMessage, decode_handshake, encode_handshake, encode_message,
};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::super::ApplicationService;
use super::support::{config, multi_file_info, single_file_info, test_root, torrent_bytes_request};
use crate::control::encode_info_hash;
use crate::{
    CONTROL_VERSION, CatalogPageRequest, Command, CommandResult, FilePriority, OpenViewSetOptions,
    OpenViewSetRequest, RequestEnvelope, ResponseOutcome, SessionStore, TorrentState,
    ViewDeliveryPolicy, ViewPatch, ViewSetOwner, ViewSetUpdate, ViewSnapshot, ViewSpec,
};

#[tokio::test]
async fn disabling_file_selection_releases_the_queued_adds() {
    let root = test_root("pending-release-queue");
    let mut service = ApplicationService::open(config(&root))
        .await
        .expect("open application");
    let mut torrent_ids = Vec::new();
    for (request_id, raw_info) in [
        ("pending-current", multi_file_info()),
        ("pending-queued", single_file_info("queued", b"data", 4)),
    ] {
        let mut source = b"d4:info".to_vec();
        source.extend_from_slice(&raw_info);
        source.push(b'e');
        let mut request = torrent_bytes_request(request_id, &source, true);
        request.await_file_selection = true;
        let response = service
            .add_torrent_bytes(request, source)
            .await
            .expect("add pending torrent bytes");
        torrent_ids.push(match response.result {
            Some(CommandResult::AddTorrent { result }) => result.torrent_id,
            _ => panic!("pending torrent bytes add result"),
        });
    }
    let snapshot = service
        .store_mut()
        .expect("store")
        .snapshot()
        .expect("pending snapshot");
    let catalog_id = snapshot
        .torrents
        .iter()
        .find(|torrent| torrent.torrent_id == torrent_ids[0])
        .and_then(|torrent| torrent.file_catalog_id.clone())
        .expect("pending file catalog");
    let response = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "confirm-disable-future".to_owned(),
            expected_revision: None,
            command: Command::ConfirmPendingFileSelection {
                torrent_id: torrent_ids[0].clone(),
                catalog_id,
                base: crate::PendingFileSelectionBase::Current,
                overrides: Vec::new(),
                disable_future: true,
            },
        })
        .await
        .expect("confirm with disable future");
    assert!(matches!(response.outcome, ResponseOutcome::Success { .. }));

    let snapshot = service
        .store_mut()
        .expect("store")
        .snapshot()
        .expect("released snapshot");
    assert!(!snapshot.storage.show_file_selection);
    for torrent in &snapshot.torrents {
        assert!(!torrent.awaiting_file_selection);
        assert!(torrent.desired_running);
        assert!(torrent.download_queue_position.is_some());
    }
    service.shutdown().await.expect("shutdown application");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn download_files_publishes_normal_selection_from_skipped_default() {
    let root = test_root("download-files-view-selection");
    let raw_info = multi_file_info();
    let mut source = b"d4:info".to_vec();
    source.extend_from_slice(&raw_info);
    source.push(b'e');
    let mut service = ApplicationService::open(config(&root))
        .await
        .expect("open application");

    let mut request = torrent_bytes_request("pending-file-view", &source, true);
    request.await_file_selection = true;
    let response = service
        .add_torrent_bytes(request, source)
        .await
        .expect("add pending torrent bytes");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("pending torrent bytes add result"),
    };
    let catalog_id = service
        .store_mut()
        .expect("store")
        .snapshot()
        .expect("pending snapshot")
        .torrents[0]
        .file_catalog_id
        .clone()
        .expect("pending file catalog");
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "confirm-skipped-default".to_owned(),
            expected_revision: None,
            command: Command::ConfirmPendingFileSelection {
                torrent_id: torrent_id.clone(),
                catalog_id,
                base: crate::PendingFileSelectionBase::None,
                overrides: vec![crate::FileSelectionOverride {
                    range: crate::FileIndexRange {
                        start: 1,
                        end_exclusive: 2,
                    },
                    selected: true,
                }],
                disable_future: false,
            },
        })
        .await
        .expect("confirm one wanted file");

    let owner = ViewSetOwner::trusted("file-view-test");
    let opened = service
        .open_view_set(
            owner.clone(),
            OpenViewSetRequest {
                views: vec![ViewSpec::TorrentFiles {
                    view_id: "files".to_owned(),
                    torrent_id: torrent_id.clone(),
                    page: Some(CatalogPageRequest::default()),
                    delivery: ViewDeliveryPolicy::default(),
                }],
                options: OpenViewSetOptions::default(),
            },
        )
        .expect("open files view set");
    let initial = opened
        .initial
        .updates
        .iter()
        .find_map(|update| match update {
            ViewSetUpdate::Snapshot {
                snapshot: ViewSnapshot::Files { files, .. },
                ..
            } => Some(files),
            _ => None,
        })
        .expect("initial files snapshot");
    assert_eq!(
        initial[0].selection,
        Some(crate::FileSelectionView::Skipped)
    );
    assert_eq!(initial[1].selection, Some(crate::FileSelectionView::Normal));
    let view_set = service
        .view_set(&owner, &opened.view_set_id)
        .expect("files view set");

    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "download-skipped-file-view".to_owned(),
            expected_revision: None,
            command: Command::DownloadFiles {
                torrent_id,
                file_indices: vec![0],
            },
        })
        .await
        .expect("download skipped file");
    let update = view_set
        .next_updates(&opened.initial.cursor, 1_000)
        .await
        .expect("selection update");
    assert!(update.updates.iter().any(|update| matches!(
        update,
        ViewSetUpdate::Patch {
            patch: ViewPatch::Files { updates, .. },
            ..
        } if updates.iter().any(|update| {
            update.file_id == "0"
                && update.fields.iter().any(|field| matches!(
                    field,
                    crate::FileFieldUpdate::Selection {
                        value: Some(crate::FileSelectionView::Normal)
                    }
                ))
        })
    )));

    service.shutdown().await.expect("shutdown application");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn download_files_restarts_all_skipped_running_intent() {
    let root = test_root("download-files-generation");
    let configuration = config(&root);
    let raw_info = multi_file_info();
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let torrent_id = encode_info_hash(info_hash);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind content peer");
    let address = listener.local_addr().expect("content peer address");
    let (accepted_sender, mut accepted_receiver) = tokio::sync::mpsc::unbounded_channel();
    let (closed_sender, mut closed_receiver) = tokio::sync::mpsc::unbounded_channel();
    let peer_task = tokio::spawn(async move {
        for generation in 0..2 {
            let (mut stream, _) = listener.accept().await.expect("accept content peer");
            let mut handshake = [0; HANDSHAKE_LENGTH];
            stream
                .read_exact(&mut handshake)
                .await
                .expect("read content handshake");
            decode_handshake(&handshake, info_hash).expect("content handshake identity");
            stream
                .write_all(&encode_handshake(info_hash, *b"-RS-FILE-PRIO-000000"))
                .await
                .expect("send content handshake");
            stream
                .write_all(&encode_message(&PeerMessage::Bitfield(vec![0xc0])).expect("bitfield"))
                .await
                .expect("send content bitfield");
            accepted_sender
                .send(generation)
                .expect("report accepted generation");
            let mut buffer = [0; 128];
            loop {
                match stream.read(&mut buffer).await {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
                        ) =>
                    {
                        break;
                    }
                    Err(error) => panic!("wait for joined generation: {error}"),
                }
            }
            closed_sender
                .send(generation)
                .expect("report closed generation");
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
            request_id: "add-file-priority".to_owned(),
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
        _ => panic!("file-priority add result"),
    };
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record content metadata");
    let blocked_raw_info = single_file_info("blocked.bin", b"blocked", 7);
    let blocked_info_hash: [u8; 20] = Sha1::digest(&blocked_raw_info).into();
    let blocked_torrent_id = encode_info_hash(blocked_info_hash);
    let blocked_response = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "add-blocked-download-file".to_owned(),
            expected_revision: None,
            command: Command::AddMagnet {
                magnet: format!("magnet:?xt=urn:btih:{blocked_torrent_id}"),
                storage_root: "downloads".to_owned(),
                start_content: false,
                await_file_selection: false,
                skip_files: Vec::new(),
            },
        })
        .expect("add blocked content torrent");
    let blocked_torrent_id = match blocked_response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("blocked content add result"),
    };
    store
        .record_metadata(&blocked_torrent_id, &blocked_raw_info)
        .expect("record blocked content metadata");
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "skip-blocked-download-file".to_owned(),
            expected_revision: None,
            command: Command::SetFilePriority {
                torrent_id: blocked_torrent_id.clone(),
                file_indices: vec![0],
                priority: FilePriority::Skip,
            },
        })
        .expect("skip blocked content file");
    drop(store);

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open content service");
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(1), accepted_receiver.recv())
            .await
            .expect("first generation did not connect"),
        Some(0)
    );
    let revision_before_download = service
        .store_mut()
        .expect("access store before download command")
        .revision()
        .expect("load revision before download command");
    let blocked_before = service
        .load_resume_conservative(&blocked_torrent_id)
        .expect("load blocked torrent before command");
    let accepted = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "download-file-while-other-active".to_owned(),
            expected_revision: None,
            command: Command::DownloadFiles {
                torrent_id: blocked_torrent_id.clone(),
                file_indices: vec![0],
            },
        })
        .await
        .expect("accept queued download command");
    assert!(matches!(accepted.outcome, ResponseOutcome::Success { .. }));
    assert!(
        accepted.revision.parse::<u64>().expect("response revision") > revision_before_download
    );
    assert_eq!(
        service
            .store_mut()
            .expect("access store after busy command")
            .revision()
            .expect("load revision after busy command"),
        accepted.revision.parse::<u64>().expect("response revision")
    );
    let blocked_after = service
        .load_resume_conservative(&blocked_torrent_id)
        .expect("load blocked torrent after command");
    assert!(!blocked_before.desired_running);
    assert_eq!(blocked_before.skip_files, vec![0]);
    assert!(blocked_after.desired_running);
    assert!(blocked_after.skip_files.is_empty());
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "skip-every-file".to_owned(),
            expected_revision: None,
            command: Command::SetFilePriority {
                torrent_id: torrent_id.clone(),
                file_indices: vec![0, 1],
                priority: FilePriority::Skip,
            },
        })
        .await
        .expect("skip all files");
    let idle = service
        .load_resume_conservative(&torrent_id)
        .expect("load all-skipped state");
    assert!(idle.desired_running);
    assert_eq!(idle.state, TorrentState::Paused);
    assert_eq!(idle.skip_files, vec![0, 1]);
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(1), closed_receiver.recv())
            .await
            .expect("all-skipped generation did not become idle"),
        Some(0)
    );

    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "download-skipped-file".to_owned(),
            expected_revision: None,
            command: Command::DownloadFiles {
                torrent_id: torrent_id.clone(),
                file_indices: vec![1],
            },
        })
        .await
        .expect("restore normal file");
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(1), accepted_receiver.recv())
            .await
            .expect("replacement generation did not connect"),
        Some(1)
    );
    let paths = torrent_storage_paths(
        &root.join("payload"),
        "multi",
        torrent_id.parse().expect("opaque owner"),
    )
    .expect("plan storage paths");
    assert!(!paths.part.exists());
    service.shutdown().await.expect("shutdown");
    tokio::time::timeout(std::time::Duration::from_secs(1), peer_task)
        .await
        .expect("peer generations did not join")
        .expect("peer task");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn live_file_priority_updates_do_not_replace_the_peer_generation() {
    let root = test_root("file-priority-live-reconcile");
    let configuration = config(&root);
    let raw_info = multi_file_info();
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let torrent_id = encode_info_hash(info_hash);
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind content peer");
    let address = listener.local_addr().expect("content peer address");
    let (accepted_sender, mut accepted_receiver) = tokio::sync::mpsc::unbounded_channel();
    let (closed_sender, mut closed_receiver) = tokio::sync::mpsc::unbounded_channel();
    let peer_task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept content peer");
        let mut handshake = [0; HANDSHAKE_LENGTH];
        stream
            .read_exact(&mut handshake)
            .await
            .expect("read content handshake");
        decode_handshake(&handshake, info_hash).expect("content handshake identity");
        stream
            .write_all(&encode_handshake(info_hash, *b"-RS-FILE-LIVE-000000"))
            .await
            .expect("send content handshake");
        stream
            .write_all(&encode_message(&PeerMessage::Bitfield(vec![0xc0])).expect("bitfield"))
            .await
            .expect("send content bitfield");
        accepted_sender.send(()).expect("report accepted peer");
        let mut buffer = [0; 128];
        loop {
            match stream.read(&mut buffer).await {
                Ok(0) => break,
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
                    ) =>
                {
                    break;
                }
                Err(error) => panic!("wait for retained generation: {error}"),
            }
        }
        closed_sender.send(()).expect("report peer closure");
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
            request_id: "add-live-file-priority".to_owned(),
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
        _ => panic!("live file-priority add result"),
    };
    store
        .record_metadata(&torrent_id, &raw_info)
        .expect("record content metadata");
    drop(store);

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open content service");
    tokio::time::timeout(std::time::Duration::from_secs(1), accepted_receiver.recv())
        .await
        .expect("content generation did not connect")
        .expect("accepted peer signal");
    let verification_before = service
        .load_resume_conservative(&torrent_id)
        .expect("load initial verification")
        .verification;
    let control = service
        .active_download()
        .expect("active content generation")
        .1
        .control
        .clone();

    let raised = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "raise-one-live-file".to_owned(),
            expected_revision: None,
            command: Command::SetFilePriority {
                torrent_id: torrent_id.clone(),
                file_indices: vec![0],
                priority: FilePriority::High,
            },
        })
        .await
        .expect("raise one file");
    let raised_revision = raised.revision.parse::<u64>().expect("raise revision");
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while control.applied_file_selection_revision() < raised_revision {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("raised priority did not apply live");
    assert!(closed_receiver.try_recv().is_err());
    assert_eq!(
        service
            .load_resume_conservative(&torrent_id)
            .expect("load raised priority")
            .high_priority_files,
        vec![0]
    );

    let skipped = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "skip-one-live-file".to_owned(),
            expected_revision: None,
            command: Command::SetFilePriority {
                torrent_id: torrent_id.clone(),
                file_indices: vec![1],
                priority: FilePriority::Skip,
            },
        })
        .await
        .expect("skip one file");
    let skipped_revision = skipped.revision.parse::<u64>().expect("skip revision");
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while control.applied_file_selection_revision() < skipped_revision {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("skipped selection did not reconcile");
    assert!(closed_receiver.try_recv().is_err());

    let restored = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "download-one-live-file".to_owned(),
            expected_revision: None,
            command: Command::DownloadFiles {
                torrent_id: torrent_id.clone(),
                file_indices: vec![1],
            },
        })
        .await
        .expect("restore one file");
    let restored_revision = restored.revision.parse::<u64>().expect("restore revision");
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while control.applied_file_selection_revision() < restored_revision {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("restored selection did not reconcile");
    assert!(closed_receiver.try_recv().is_err());
    assert_eq!(
        service
            .load_resume_conservative(&torrent_id)
            .expect("load reconciled verification")
            .verification,
        verification_before
    );

    service.shutdown().await.expect("shutdown");
    tokio::time::timeout(std::time::Duration::from_secs(1), closed_receiver.recv())
        .await
        .expect("retained peer did not close on shutdown")
        .expect("peer closure signal");
    tokio::time::timeout(std::time::Duration::from_secs(1), peer_task)
        .await
        .expect("peer task did not join")
        .expect("peer task");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

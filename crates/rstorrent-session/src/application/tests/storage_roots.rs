use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use rstorrent_engine::{
    PlatformStorageFailure, PlatformStorageFailureKind, PlatformStorageOperation, StorageFileKey,
    StorageFileLocator, StorageFileReference, StorageFileRole, StorageObjectKind,
    StorageObservation, platform_storage_channel,
};
use sha1::{Digest, Sha1};

use super::super::{ApplicationError, ApplicationService, PathRootStartupPolicy};
use super::support::{
    add_store_torrent, config, default_config, single_file_info, test_root, wait_for_torrent_state,
};
use crate::{
    CONTROL_VERSION, Command, ConfiguredStorageRoot, RemovalDataPolicy, RequestEnvelope,
    SessionStore, TorrentState,
};

#[tokio::test]
async fn path_part_directory_requires_an_absolute_capability() {
    let root = test_root("relative-path-part-directory");
    let error = ApplicationService::open(
        default_config(&root).with_path_part_directory(PathBuf::from("relative-parts")),
    )
    .await
    .expect_err("reject relative part directory");

    assert!(matches!(
        error,
        ApplicationError::Configuration(message)
            if message == "path part directory must be absolute"
    ));
    assert!(!root.exists());
}

#[tokio::test]
async fn preserve_unavailable_policy_does_not_create_a_missing_path_root() {
    let root = test_root("preserve-missing-root");
    let payload = root.join("payload");
    let mut service = ApplicationService::open(
        default_config(&root)
            .with_path_root_startup_policy(PathRootStartupPolicy::PreserveUnavailable),
    )
    .await
    .expect("open application with unavailable storage");

    assert!(!payload.exists());
    let snapshot = service
        .store
        .lock()
        .expect("session store")
        .snapshot()
        .expect("service snapshot");
    assert_eq!(snapshot.storage.roots.len(), 1);
    assert_eq!(
        snapshot.storage.roots[0].availability,
        crate::StorageRootAvailability::Unavailable
    );

    service.shutdown().await.expect("shutdown application");
    assert!(!payload.exists());
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn platform_roots_install_and_repair_independently() {
    let root = test_root("platform-root-registry");
    let mut configuration = config(&root);
    configuration.storage_roots.clear();
    let (client, broker) = platform_storage_channel();
    configuration.platform_storage_client = Some(client);
    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open service without a platform root");

    let installs = tokio::spawn(async move {
        for expected_root in ["root_a", "root_b"] {
            let request = broker.next_request().await.expect("candidate probe");
            assert_eq!(request.root_id, expected_root);
            assert_eq!(request.operation, PlatformStorageOperation::Observe);
            assert!(request.path.is_empty());
            assert!(
                broker.complete_observation(
                    request.request_id,
                    StorageObservation::present(StorageObjectKind::Directory, None, None)
                        .expect("root observation"),
                )
            );
        }
        broker
    });
    let first = service
        .install_platform_storage_root("root_a", "Folder A", false)
        .await
        .expect("install first root");
    assert_eq!(
        first.availability,
        crate::StorageRootAvailability::Available
    );
    let second = service
        .install_platform_storage_root("root_b", "Folder B", true)
        .await
        .expect("install current root");
    assert_eq!(
        second.availability,
        crate::StorageRootAvailability::Available
    );
    let broker = installs.await.expect("join install provider");
    let storage = service.storage_snapshot().expect("installed roots");
    assert_eq!(storage.default_root.as_deref(), Some("root_b"));
    assert_eq!(storage.roots.len(), 2);

    let probe_broker = broker.clone();
    let revoke = tokio::spawn(async move {
        let first = probe_broker
            .next_request()
            .await
            .expect("first health probe");
        assert_eq!(first.root_id, "root_a");
        assert!(probe_broker.complete_error(
            first.request_id,
            PlatformStorageFailure::new(
                PlatformStorageFailureKind::GrantUnavailable,
                "test first grant revoked",
            ),
        ));
        let second = probe_broker
            .next_request()
            .await
            .expect("second health probe");
        assert_eq!(second.root_id, "root_b");
        assert!(
            probe_broker.complete_observation(
                second.request_id,
                StorageObservation::present(StorageObjectKind::Directory, None, None)
                    .expect("root observation"),
            )
        );
    });
    assert!(
        !service
            .probe_platform_storage_roots()
            .await
            .expect("probe independent roots")
    );
    revoke.await.expect("join revoke provider");
    let storage = service.storage_snapshot().expect("root availability");
    assert_eq!(storage.default_root.as_deref(), Some("root_b"));
    assert_eq!(
        storage
            .roots
            .iter()
            .find(|root| root.root_id == "root_a")
            .expect("first root")
            .availability,
        crate::StorageRootAvailability::Unavailable
    );
    assert_eq!(
        storage
            .roots
            .iter()
            .find(|root| root.root_id == "root_b")
            .expect("second root")
            .availability,
        crate::StorageRootAvailability::Available
    );

    let repair_broker = broker.clone();
    let repair = tokio::spawn(async move {
        let request = repair_broker.next_request().await.expect("repair probe");
        assert_eq!(request.root_id, "root_a");
        assert!(
            repair_broker.complete_observation(
                request.request_id,
                StorageObservation::present(StorageObjectKind::Directory, None, None)
                    .expect("root observation"),
            )
        );
    });
    let (repaired, restarts) = service
        .repair_platform_storage_root("root_a", "Repaired A")
        .await
        .expect("repair first root");
    repair.await.expect("join repair provider");
    assert!(restarts.is_empty());
    assert_eq!(repaired.label, "Repaired A");
    assert_eq!(
        repaired.availability,
        crate::StorageRootAvailability::Available
    );
    assert_eq!(
        service
            .storage_snapshot()
            .expect("repaired storage")
            .default_root
            .as_deref(),
        Some("root_b")
    );
    let (replayed, replay_restarts) = service
        .repair_platform_storage_root("root_a", "Repaired A")
        .await
        .expect("replay completed repair");
    assert_eq!(replayed, repaired);
    assert!(replay_restarts.is_empty());

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove root");
}

#[tokio::test]
async fn platform_root_requires_broker_health_and_transitions_on_grant_loss() {
    let root = test_root("platform-root-health");
    let mut configuration = config(&root);
    configuration.storage_roots = vec![ConfiguredStorageRoot::platform("downloads")];
    let (client, broker) = platform_storage_channel();
    configuration.platform_storage_client = Some(client);
    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open service");
    assert_eq!(
        service.storage_snapshot().expect("initial storage").roots[0].availability,
        crate::StorageRootAvailability::Unavailable
    );

    let provider = tokio::spawn(async move {
        let healthy = broker.next_request().await.expect("health request");
        assert_eq!(healthy.operation, PlatformStorageOperation::Observe);
        assert!(healthy.path.is_empty());
        assert!(
            broker.complete_observation(
                healthy.request_id,
                StorageObservation::present(StorageObjectKind::Directory, None, None)
                    .expect("root observation"),
            )
        );
        let revoked = broker
            .next_request()
            .await
            .expect("ordinary storage request");
        assert_eq!(revoked.operation, PlatformStorageOperation::Observe);
        assert!(broker.complete_error(
            revoked.request_id,
            PlatformStorageFailure::new(
                PlatformStorageFailureKind::GrantUnavailable,
                "test grant revoked",
            ),
        ));
    });
    assert!(
        service
            .probe_platform_storage_roots()
            .await
            .expect("healthy probe")
    );
    assert_eq!(
        service.storage_snapshot().expect("healthy storage").roots[0].availability,
        crate::StorageRootAvailability::Available
    );
    let reference = StorageFileReference::new(
        service.storage_file_pool.clone(),
        StorageFileKey {
            storage_id: "torrent".to_owned(),
            storage_generation: 1,
            role: StorageFileRole::Payload(0),
        },
        StorageFileLocator::Platform(rstorrent_engine::PlatformStorageTarget {
            root_id: "downloads".to_owned(),
            storage_id: "torrent".to_owned(),
            storage_generation: 1,
            role: StorageFileRole::Payload(0),
            path: vec!["payload.bin".to_owned()],
        }),
    );
    assert!(reference.observe().await.is_err());
    service.reap_finished().await.expect("reconcile root loss");
    assert_eq!(
        service.storage_snapshot().expect("revoked storage").roots[0].availability,
        crate::StorageRootAvailability::Unavailable
    );
    provider.await.expect("provider task");
    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove root");
}

/// Answers every platform probe with a healthy directory.
fn healthy_platform_provider(
    broker: Arc<rstorrent_engine::PlatformStorageBroker>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(request) = broker.next_request().await {
            assert_eq!(request.operation, PlatformStorageOperation::Observe);
            broker.complete_observation(
                request.request_id,
                StorageObservation::present(StorageObjectKind::Directory, None, None)
                    .expect("root observation"),
            );
        }
    })
}

#[tokio::test]
async fn detaching_platform_root_keeps_bound_torrents_and_replaces_default() {
    let root = test_root("platform-root-detach");
    let mut configuration = config(&root);
    configuration.storage_roots = vec![ConfiguredStorageRoot::platform("downloads")];
    let (client, broker) = platform_storage_channel();
    configuration.platform_storage_client = Some(client);
    let torrent_id = {
        let mut store = SessionStore::open(
            configuration
                .durable_profile_root()
                .expect("durable profile"),
            &configuration.profile_id,
            &configuration.storage_roots,
        )
        .expect("open fixture store");
        add_store_torrent(&mut store, "add", &"d".repeat(40))
    };
    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open service");
    let provider = healthy_platform_provider(broker);
    assert!(service.probe_platform_storage_roots().await.expect("probe"));
    service
        .install_platform_storage_root("root_b", "Folder B", false)
        .await
        .expect("install second root");
    assert_eq!(
        service
            .storage_snapshot()
            .expect("storage")
            .default_root
            .as_deref(),
        Some("downloads")
    );

    let detached = service
        .detach_platform_storage_root("downloads")
        .await
        .expect("detach referenced current root");
    assert!(!detached.removed);
    assert_eq!(detached.affected_torrent_ids, vec![torrent_id.clone()]);
    assert_eq!(detached.default_root.as_deref(), Some("root_b"));
    let storage = service.storage_snapshot().expect("detached storage");
    assert_eq!(storage.roots.len(), 2);
    let downloads = storage
        .roots
        .iter()
        .find(|root| root.root_id == "downloads")
        .expect("retained root");
    assert_eq!(
        downloads.availability,
        crate::StorageRootAvailability::Unavailable
    );
    let snapshot = service
        .store_mut()
        .expect("store")
        .snapshot()
        .expect("snapshot");
    let torrent = snapshot
        .torrents
        .iter()
        .find(|torrent| torrent.torrent_id == torrent_id)
        .expect("torrent remains bound");
    assert_eq!(torrent.storage_root, "downloads");
    assert!(service.active_download_for(&torrent_id).is_none());

    let removed = service
        .detach_platform_storage_root("root_b")
        .await
        .expect("detach unreferenced current root");
    assert!(removed.removed);
    assert!(removed.affected_torrent_ids.is_empty());
    assert_eq!(removed.default_root, None);
    let storage = service.storage_snapshot().expect("removed storage");
    assert_eq!(storage.roots.len(), 1);
    assert_eq!(storage.default_root, None);

    service.shutdown().await.expect("shutdown");
    provider.abort();
    drop(service);
    fs::remove_dir_all(root).expect("remove root");
}

#[tokio::test]
async fn detaching_platform_root_waits_for_pending_platform_removal() {
    let root = test_root("platform-root-detach-removal");
    let mut configuration = config(&root);
    configuration.storage_roots = vec![ConfiguredStorageRoot::platform("downloads")];
    let (client, broker) = platform_storage_channel();
    configuration.platform_storage_client = Some(client);
    let raw_info = single_file_info("seed.bin", b"abcdefg", 4);
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let torrent_id = {
        let mut store = SessionStore::open(
            configuration
                .durable_profile_root()
                .expect("durable profile"),
            &configuration.profile_id,
            &configuration.storage_roots,
        )
        .expect("open fixture store");
        let torrent_id = add_store_torrent(
            &mut store,
            "add",
            &crate::control::encode_info_hash(info_hash),
        );
        store
            .record_metadata(&torrent_id, &raw_info)
            .expect("record metadata");
        store
            .handle_durable(&RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: "remove".to_owned(),
                expected_revision: None,
                command: Command::RemoveTorrent {
                    torrent_id: torrent_id.clone(),
                    data: RemovalDataPolicy::DeleteData,
                },
            })
            .expect("begin removal");
        torrent_id
    };
    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open service");
    let provider = healthy_platform_provider(broker);
    assert!(service.probe_platform_storage_roots().await.expect("probe"));
    let error = service
        .detach_platform_storage_root("downloads")
        .await
        .expect_err("pending platform removal needs the root");
    assert!(matches!(error, ApplicationError::Busy(owner) if owner == torrent_id));
    assert_eq!(
        service
            .storage_snapshot()
            .expect("storage")
            .default_root
            .as_deref(),
        Some("downloads")
    );

    service.shutdown().await.expect("shutdown");
    provider.abort();
    drop(service);
    fs::remove_dir_all(root).expect("remove root");
}

#[tokio::test]
async fn platform_file_handoff_requires_verified_direct_content() {
    let root = test_root("platform-file-handoff");
    let payload = b"abcdefg";
    let raw_info = single_file_info("seed.bin", payload, 4);
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let info_hash_hex = crate::control::encode_info_hash(info_hash);
    let mut configuration = config(&root);
    configuration.storage_roots = vec![ConfiguredStorageRoot::platform("downloads")];
    let (client, broker) = platform_storage_channel();
    configuration.platform_storage_client = Some(client);
    let torrent_id = {
        let mut store = SessionStore::open(
            configuration
                .durable_profile_root()
                .expect("durable profile"),
            &configuration.profile_id,
            &configuration.storage_roots,
        )
        .expect("open fixture store");
        let torrent_id = add_store_torrent(&mut store, "add", &info_hash_hex);
        store
            .record_metadata(&torrent_id, &raw_info)
            .expect("record metadata");
        store
            .record_pieces(&torrent_id, &[0, 1])
            .expect("record verified pieces");
        store.mark_complete(&torrent_id).expect("record completion");
        torrent_id
    };

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open application");
    let provider = tokio::spawn(async move {
        let healthy = broker.next_request().await.expect("health request");
        assert_eq!(healthy.operation, PlatformStorageOperation::Observe);
        assert!(healthy.path.is_empty());
        assert!(
            broker.complete_observation(
                healthy.request_id,
                StorageObservation::present(StorageObjectKind::Directory, None, None)
                    .expect("root observation"),
            )
        );
    });
    assert!(
        service
            .probe_platform_storage_roots()
            .await
            .expect("healthy root")
    );
    provider.await.expect("provider task");
    let plan = service
        .platform_file_plan(&torrent_id, 0)
        .await
        .expect("direct platform file plan");
    assert_eq!(plan.torrent_id, torrent_id);
    assert_eq!(plan.storage_root, "downloads");
    assert_eq!(plan.components, ["seed.bin"]);
    assert_eq!(plan.length, payload.len() as u64);
    assert!(service.platform_file_plan(&torrent_id, 1).await.is_err());

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove root");
}

#[tokio::test]
async fn path_file_handoff_returns_the_direct_content_path() {
    let root = test_root("path-file-handoff");
    let payload = b"abcdefg";
    let raw_info = single_file_info("seed.bin", payload, 4);
    let info_hash: [u8; 20] = Sha1::digest(&raw_info).into();
    let info_hash_hex = crate::control::encode_info_hash(info_hash);
    let configuration = config(&root);
    fs::create_dir_all(root.join("payload")).expect("create payload root");
    let torrent_id = {
        let mut store = SessionStore::open(
            configuration
                .durable_profile_root()
                .expect("durable profile"),
            &configuration.profile_id,
            &configuration.storage_roots,
        )
        .expect("open fixture store");
        let torrent_id = add_store_torrent(&mut store, "add", &info_hash_hex);
        store
            .record_metadata(&torrent_id, &raw_info)
            .expect("record metadata");
        store
            .record_pieces(&torrent_id, &[0, 1])
            .expect("record verified pieces");
        store.mark_complete(&torrent_id).expect("record completion");
        torrent_id
    };
    fs::write(root.join("payload/seed.bin"), payload).expect("write direct payload");

    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open application");
    wait_for_torrent_state(
        &mut service,
        &torrent_id,
        TorrentState::Complete,
        "path-file-handoff",
    )
    .await;
    let plan = service
        .platform_file_plan(&torrent_id, 0)
        .await
        .expect("direct path file plan");
    assert_eq!(plan.torrent_id, torrent_id);
    assert_eq!(plan.storage_root, "downloads");
    assert_eq!(plan.components, ["seed.bin"]);
    assert_eq!(plan.length, payload.len() as u64);
    let internal = service
        .create_completed_media_capability(&torrent_id, 0)
        .await
        .expect("internal verified capability");
    assert_eq!(internal.length, payload.len() as u64);
    assert!(!internal.token.is_empty());
    let mut lease = service
        .resolve_media_capability(&internal.token)
        .expect("resolve internal capability");
    assert_eq!(
        lease
            .read_range(0, payload.len())
            .await
            .expect("read internal capability"),
        payload
    );

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove root");
}

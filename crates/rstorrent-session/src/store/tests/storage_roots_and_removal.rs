use std::fs;

use super::super::SessionStore;
use super::support::{add_request, added_torrent_id, configured_root, test_root};
use crate::{
    CONTROL_VERSION, Command, ErrorCode, RemovalDataPolicy, RemovalState, RequestEnvelope,
    ResponseOutcome,
};

#[test]
fn selected_roots_default_deduplicate_persist_and_block_referenced_removal() {
    let root = test_root("selected-roots");
    let payload = root.join("chosen-payload");
    fs::create_dir_all(&payload).expect("create chosen payload root");
    let payload = fs::canonicalize(&payload).expect("canonical payload root");
    let mut store = SessionStore::open(&root, "default", &[]).expect("open fresh profile");
    let fresh = store.snapshot().expect("fresh snapshot");
    assert!(fresh.storage.roots.is_empty());
    assert_eq!(fresh.storage.default_root, None);
    assert!(fresh.storage.show_add_options);

    let (revision, installed) = store
        .install_path_storage_root("root_00000000000000000000000000000000", "Chosen", &payload)
        .expect("install selected root");
    assert_eq!(revision, 1);
    assert_eq!(installed, "root_00000000000000000000000000000000");
    let selected = store.snapshot().expect("selected snapshot");
    assert_eq!(
        selected.storage.default_root.as_deref(),
        Some(installed.as_str())
    );
    assert_eq!(selected.storage.roots.len(), 1);
    assert_eq!(
        selected.storage.roots[0].availability,
        crate::StorageRootAvailability::Available
    );

    let (deduplicated_revision, deduplicated) = store
        .install_path_storage_root("root_11111111111111111111111111111111", "Alias", &payload)
        .expect("deduplicate selected root");
    assert_eq!(deduplicated_revision, revision);
    assert_eq!(deduplicated, installed);

    let mut add = add_request("add-selected-root");
    let Command::AddMagnet { storage_root, .. } = &mut add.command else {
        unreachable!("test request is add magnet")
    };
    *storage_root = installed.clone();
    store.handle_durable(&add).expect("bind torrent to root");
    let removal = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "remove-referenced-root".to_owned(),
            expected_revision: None,
            command: Command::RemoveStorageRoot {
                storage_root: installed.clone(),
            },
        })
        .expect("referenced removal response");
    assert!(matches!(
        removal.outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::StorageRootInUse,
                ..
            }
        }
    ));
    drop(store);

    let reopened = SessionStore::open(&root, "default", &[]).expect("reopen profile");
    let persisted = reopened.snapshot().expect("persisted root snapshot");
    assert_eq!(
        persisted.storage.default_root.as_deref(),
        Some(installed.as_str())
    );
    assert_eq!(persisted.torrents[0].storage_root, installed);
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn removing_unreferenced_default_root_promotes_next_root_or_none() {
    let root = test_root("remove-default-root");
    let mut store = SessionStore::open(&root, "default", &[]).expect("open fresh profile");
    let mut paths = Vec::new();
    for name in ["first", "second"] {
        let path = root.join(name);
        fs::create_dir_all(&path).expect("create payload root");
        paths.push(fs::canonicalize(&path).expect("canonical payload root"));
    }
    let (_, first) = store
        .install_path_storage_root("root_00000000000000000000000000000000", "First", &paths[0])
        .expect("install first root");
    let (_, second) = store
        .install_path_storage_root("root_11111111111111111111111111111111", "Second", &paths[1])
        .expect("install second root");
    let remove = |request_id: &str, storage_root: &str| RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: request_id.to_owned(),
        expected_revision: None,
        command: Command::RemoveStorageRoot {
            storage_root: storage_root.to_owned(),
        },
    };

    let removed = store
        .handle_durable(&remove("remove-default", &first))
        .expect("default removal response");
    assert!(matches!(removed.outcome, ResponseOutcome::Success { .. }));
    let promoted = store.snapshot().expect("promoted snapshot");
    assert_eq!(promoted.storage.roots.len(), 1);
    assert_eq!(
        promoted.storage.default_root.as_deref(),
        Some(second.as_str())
    );

    let removed = store
        .handle_durable(&remove("remove-last", &second))
        .expect("last removal response");
    assert!(matches!(removed.outcome, ResponseOutcome::Success { .. }));
    drop(store);

    let reopened = SessionStore::open(&root, "default", &[]).expect("reopen profile");
    let persisted = reopened.snapshot().expect("persisted snapshot");
    assert!(persisted.storage.roots.is_empty());
    assert_eq!(persisted.storage.default_root, None);
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn platform_roots_install_repair_and_change_default_without_rebinding() {
    let root = test_root("platform-root-registry");
    let mut store = SessionStore::open(&root, "default", &[]).expect("open fresh profile");
    assert_eq!(
        store
            .install_platform_storage_root("root_a", "Folder A", false)
            .expect("install first platform root"),
        1
    );
    assert_eq!(
        store
            .install_platform_storage_root("root_b", "Folder B", true)
            .expect("install current platform root"),
        2
    );
    let snapshot = store.snapshot().expect("platform root snapshot");
    assert_eq!(snapshot.storage.roots.len(), 2);
    assert_eq!(snapshot.storage.default_root.as_deref(), Some("root_b"));

    let mut add = add_request("add-platform-a");
    let Command::AddMagnet { storage_root, .. } = &mut add.command else {
        unreachable!("test request is add magnet")
    };
    *storage_root = "root_a".to_owned();
    store
        .handle_durable(&add)
        .expect("bind existing torrent to first root");
    assert_eq!(
        store
            .repair_platform_storage_root("root_a", "Repaired A")
            .expect("repair platform root label"),
        4
    );
    assert_eq!(
        store
            .install_platform_storage_root("root_b", "Folder B", true)
            .expect("idempotent current root"),
        4
    );
    let repaired = store.snapshot().expect("repaired snapshot");
    assert_eq!(repaired.storage.default_root.as_deref(), Some("root_b"));
    assert_eq!(
        repaired
            .storage
            .roots
            .iter()
            .find(|candidate| candidate.root_id == "root_a")
            .expect("first root")
            .label,
        "Repaired A"
    );
    assert_eq!(repaired.torrents[0].storage_root, "root_a");
    drop(store);

    let reopened = SessionStore::open(&root, "default", &[]).expect("reopen profile");
    let persisted = reopened.snapshot().expect("persisted platform roots");
    assert_eq!(persisted.storage.roots.len(), 2);
    assert_eq!(persisted.storage.default_root.as_deref(), Some("root_b"));
    assert_eq!(persisted.torrents[0].storage_root, "root_a");
    drop(reopened);
    fs::remove_dir_all(root).expect("remove platform root profile");
}

#[test]
fn missing_selected_root_reopens_unavailable_without_recreation() {
    let root = test_root("unavailable-root");
    let payload = root.join("removable-payload");
    fs::create_dir_all(&payload).expect("create selected root");
    let payload = fs::canonicalize(&payload).expect("canonical selected root");
    let mut store = SessionStore::open(&root, "default", &[]).expect("open fresh profile");
    store
        .install_path_storage_root(
            "root_22222222222222222222222222222222",
            "Removable",
            &payload,
        )
        .expect("install selected root");
    drop(store);
    fs::remove_dir(&payload).expect("make selected root unavailable");

    let reopened = SessionStore::open(&root, "default", &[]).expect("reopen profile");
    let snapshot = reopened.snapshot().expect("unavailable root snapshot");
    assert_eq!(snapshot.storage.roots.len(), 1);
    assert_eq!(
        snapshot.storage.roots[0].availability,
        crate::StorageRootAvailability::Unavailable
    );
    assert!(!payload.exists());
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn archive_and_removal_generations_are_durable_and_idempotent() {
    let root = test_root("retention");
    let configured = configured_root(&root);
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open");
    let added = store
        .handle_durable(&add_request("add-retention"))
        .expect("add torrent");
    let torrent_id = added_torrent_id(&added);

    let archive = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "archive".to_owned(),
        expected_revision: None,
        command: Command::Archive {
            torrent_id: torrent_id.clone(),
        },
    };
    store.handle_durable(&archive).expect("archive");
    let archived_revision = store.revision().expect("archived revision");
    assert!(store.snapshot().expect("snapshot").torrents[0].archived);
    store
        .handle_durable(&RequestEnvelope {
            request_id: "archive-again".to_owned(),
            ..archive.clone()
        })
        .expect("idempotent archive");
    assert_eq!(store.revision().expect("unchanged"), archived_revision);

    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "restore-archive".to_owned(),
            expected_revision: None,
            command: Command::RestoreArchive {
                torrent_id: torrent_id.clone(),
            },
        })
        .expect("restore archive");
    assert!(!store.snapshot().expect("snapshot").torrents[0].archived);

    let remove = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "remove".to_owned(),
        expected_revision: None,
        command: Command::RemoveTorrent {
            torrent_id: torrent_id.clone(),
            data: RemovalDataPolicy::DeleteData,
        },
    };
    let accepted = store.handle_durable(&remove).expect("request removal");
    let removal = store.load_removal(&torrent_id).expect("load removal");
    assert_eq!(removal.policy, RemovalDataPolicy::DeleteData);
    assert_eq!(removal.state, RemovalState::Pending);
    assert_eq!(
        store.snapshot().expect("snapshot").torrents[0].removal_state,
        Some(RemovalState::Pending)
    );
    assert!(matches!(
        store
            .handle_durable(&RequestEnvelope {
                request_id: "resume-removing".to_owned(),
                command: Command::Resume {
                    torrent_id: torrent_id.to_owned(),
                },
                ..remove.clone()
            })
            .expect("reject resume")
            .outcome,
        ResponseOutcome::Error { .. }
    ));

    store
        .set_removal_state(
            &torrent_id,
            &removal.operation_id,
            RemovalState::Failed,
            Some("provider unavailable"),
        )
        .expect("record failure");
    drop(store);
    let mut reopened = SessionStore::open(&root, "default", &[]).expect("reopen");
    let failed = reopened.load_removal(&torrent_id).expect("durable failure");
    assert_eq!(failed.state, RemovalState::Failed);
    assert_eq!(failed.error.as_deref(), Some("provider unavailable"));
    assert!(
        reopened
            .finalize_removal(&torrent_id, &failed.operation_id)
            .is_err()
    );

    reopened
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "remove-keep-after-failure".to_owned(),
            expected_revision: None,
            command: Command::RemoveTorrent {
                torrent_id: torrent_id.to_owned(),
                data: RemovalDataPolicy::Keep,
            },
        })
        .expect("rearm removal");
    let rearmed = reopened.load_removal(&torrent_id).expect("rearmed job");
    assert_ne!(rearmed.operation_id, removal.operation_id);
    assert_eq!(rearmed.policy, RemovalDataPolicy::Keep);
    assert!(
        reopened
            .finalize_removal(&torrent_id, &removal.operation_id)
            .is_err()
    );
    reopened
        .finalize_removal(&torrent_id, &rearmed.operation_id)
        .expect("finalize current generation");
    assert!(
        reopened
            .snapshot()
            .expect("empty snapshot")
            .torrents
            .is_empty()
    );
    assert_eq!(
        reopened.handle_durable(&remove).expect("receipt replay"),
        accepted
    );
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test profile");
}

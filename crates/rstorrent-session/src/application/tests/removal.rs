use std::collections::BTreeSet;
use std::fs;

use rstorrent_engine::torrent_storage_paths;
use sha1::{Digest, Sha1};

use super::super::{
    ApplicationService, DirectPayloadManifest, PlatformRemovalPath, delete_path_artifacts,
};
use super::support::{add_request, add_store_torrent, config, test_root};
use crate::{
    CONTROL_VERSION, Command, CommandResult, ConfiguredStorageRoot, RemovalDataPolicy,
    RemovalState, RequestEnvelope, SessionStore,
};

fn tree_cleanup_manifest(files: &[&[&str]]) -> DirectPayloadManifest {
    let files = files
        .iter()
        .map(|components| PlatformRemovalPath {
            components: components
                .iter()
                .map(|component| (*component).to_owned())
                .collect(),
        })
        .collect::<Vec<_>>();
    let mut directories = BTreeSet::from([Vec::new()]);
    for file in &files {
        for length in 1..file.components.len() {
            directories.insert(file.components[..length].to_vec());
        }
    }
    let mut directories = directories
        .into_iter()
        .map(|components| PlatformRemovalPath { components })
        .collect::<Vec<_>>();
    directories.sort_by_key(|directory| std::cmp::Reverse(directory.components.len()));
    DirectPayloadManifest {
        tree: true,
        files,
        directories,
    }
}

fn test_info_hashes() -> rstorrent_protocol::identity::InfoHashes {
    rstorrent_protocol::identity::InfoHashes::v1(rstorrent_protocol::identity::V1InfoHash::new(
        [0xab; 20],
    ))
}

fn file_cleanup_manifest() -> DirectPayloadManifest {
    DirectPayloadManifest {
        tree: false,
        files: vec![PlatformRemovalPath {
            components: Vec::new(),
        }],
        directories: Vec::new(),
    }
}

#[tokio::test]
async fn delete_data_removal_joins_and_deletes_only_exact_path_artifacts() {
    let root = test_root("remove-path");
    let config = config(&root);
    let raw_info = b"d6:lengthi4e4:name4:test12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
    let info_hash: [u8; 20] = Sha1::digest(raw_info).into();
    let info_hash_hex = crate::control::encode_info_hash(info_hash);
    let mut store = SessionStore::open(
        config.durable_profile_root().expect("durable profile root"),
        &config.profile_id,
        &config.storage_roots,
    )
    .expect("open setup store");
    let torrent_id = add_store_torrent(&mut store, "add-remove-path", &info_hash_hex);
    store
        .record_metadata(&torrent_id, raw_info)
        .expect("record metadata");
    drop(store);

    let payload = root.join("payload");
    let output = payload.join("test");
    let staging = payload.join(format!(".{torrent_id}.rstorrent-staging"));
    let part = payload.join(format!(".{torrent_id}.rstorrent-parts"));
    let sibling = payload.join("keep-me");
    fs::create_dir_all(&payload).expect("create payload root");
    fs::write(&output, b"payload").expect("write output");
    fs::write(&part, b"parts").expect("write part file");
    fs::write(&sibling, b"sibling").expect("write sibling");

    let mut service = ApplicationService::open(config)
        .await
        .expect("open service");
    let request = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "remove-with-data".to_owned(),
        expected_revision: None,
        command: Command::RemoveTorrent {
            torrent_id: torrent_id.clone(),
            data: RemovalDataPolicy::DeleteData,
        },
    };
    service.dispatch(request.clone()).await.expect("remove");
    assert!(!output.exists());
    assert!(!staging.exists());
    assert!(!part.exists());
    assert_eq!(fs::read(&sibling).expect("preserved sibling"), b"sibling");
    assert!(
        service
            .store_mut()
            .expect("store")
            .snapshot()
            .expect("snapshot")
            .torrents
            .is_empty()
    );
    service.dispatch(request).await.expect("idempotent replay");

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[test]
fn direct_single_file_cleanup_removes_exact_file_and_part() {
    let root = test_root("direct-single-cleanup");
    let payload = root.join("payload");
    let torrent_id = "t1-000102030405060708090a0b0c0d0e0f";
    let paths = torrent_storage_paths(
        &payload,
        "named.bin",
        torrent_id.parse().expect("torrent ID"),
    )
    .expect("direct paths");
    fs::create_dir_all(paths.content.parent().expect("content parent"))
        .expect("create content parent");
    fs::write(&paths.content, b"downloaded").expect("write direct content");
    fs::create_dir_all(paths.part.parent().expect("part parent")).expect("create part parent");
    fs::write(&paths.part, b"boundary").expect("write part");

    delete_path_artifacts(
        &payload,
        torrent_id,
        "named.bin",
        &file_cleanup_manifest(),
        test_info_hashes(),
    )
    .expect("delete exact direct artifacts");

    assert!(!paths.content.exists());
    assert!(!paths.part.exists());
    fs::remove_dir_all(root).expect("remove test root");
}

#[test]
fn direct_tree_cleanup_preserves_unrelated_descendants() {
    let root = test_root("direct-tree-cleanup");
    let payload = root.join("payload");
    let torrent_id = "t1-000102030405060708090a0b0c0d0e0f";
    let content = payload.join("named");
    fs::create_dir_all(content.join("season")).expect("create direct tree");
    fs::write(content.join("season/episode.bin"), b"downloaded").expect("write expected file");
    fs::create_dir_all(content.join("unrelated")).expect("create unrelated directory");
    fs::write(content.join("unrelated/sentinel"), b"preserve").expect("write sentinel");

    delete_path_artifacts(
        &payload,
        torrent_id,
        "named",
        &tree_cleanup_manifest(&[&["season", "episode.bin"]]),
        test_info_hashes(),
    )
    .expect("delete exact direct tree files");

    assert!(!content.join("season/episode.bin").exists());
    assert_eq!(
        fs::read(content.join("unrelated/sentinel")).unwrap(),
        b"preserve"
    );
    fs::remove_dir_all(root).expect("remove test root");
}

#[cfg(unix)]
#[test]
fn direct_cleanup_preflights_all_expected_files_before_mutation() {
    use std::os::unix::fs::symlink;

    let root = test_root("direct-cleanup-preflight");
    let payload = root.join("payload");
    let content = payload.join("named");
    let outside = root.join("outside.bin");
    let torrent_id = "t1-000102030405060708090a0b0c0d0e0f";
    fs::create_dir_all(&content).expect("create direct tree");
    fs::write(content.join("first.bin"), b"downloaded").expect("write first file");
    fs::write(&outside, b"foreign").expect("write outside file");
    symlink(&outside, content.join("linked.bin")).expect("create hostile expected link");

    let error = delete_path_artifacts(
        &payload,
        torrent_id,
        "named",
        &tree_cleanup_manifest(&[&["first.bin"], &["linked.bin"]]),
        test_info_hashes(),
    )
    .expect_err("expected-path link must fail closed");

    assert!(error.to_string().contains("unexpected type"));
    assert_eq!(fs::read(content.join("first.bin")).unwrap(), b"downloaded");
    assert_eq!(fs::read(outside).unwrap(), b"foreign");
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn delete_data_removal_does_not_adopt_legacy_hash_named_artifacts() {
    let root = test_root("remove-legacy-path");
    let config = config(&root);
    let raw_info = b"d5:filesld6:lengthi4e4:pathl8:file.bineee4:name5:named12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
    let info_hash: [u8; 20] = Sha1::digest(raw_info).into();
    let legacy_id = crate::control::encode_info_hash(info_hash);
    let mut store = SessionStore::open(
        config.durable_profile_root().expect("durable profile root"),
        &config.profile_id,
        &config.storage_roots,
    )
    .expect("open setup store");
    let torrent_id = add_store_torrent(&mut store, "add-remove-legacy-path", &legacy_id);
    drop(store);

    let payload = root.join("payload");
    let output = payload.join(&legacy_id);
    let staging = payload.join(format!(".{legacy_id}.rstorrent-staging"));
    let part = payload.join(format!(".{legacy_id}.rstorrent-parts"));
    fs::create_dir_all(&output).expect("create legacy output");
    fs::write(output.join("payload.bin"), b"payload").expect("write output");
    fs::create_dir_all(&staging).expect("create legacy staging");
    fs::write(staging.join("partial.bin"), b"partial").expect("write staging");
    fs::write(&part, b"parts").expect("write part file");

    let mut service = ApplicationService::open(config)
        .await
        .expect("open legacy service");
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "remove-legacy-with-data".to_owned(),
            expected_revision: None,
            command: Command::RemoveTorrent {
                torrent_id,
                data: RemovalDataPolicy::DeleteData,
            },
        })
        .await
        .expect("remove legacy torrent");
    assert!(output.exists());
    assert!(staging.exists());
    assert!(part.exists());
    assert!(
        service
            .store_mut()
            .expect("store")
            .snapshot()
            .expect("snapshot")
            .torrents
            .is_empty()
    );

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn keep_data_removal_preserves_path_artifacts() {
    let root = test_root("remove-keep");
    let info_hash = "000102030405060708090a0b0c0d0e0f10111213";
    let payload = root.join("payload");
    let output = payload.join(info_hash);
    let staging = payload.join(format!(".{info_hash}.rstorrent-staging"));
    let part = payload.join(format!(".{info_hash}.rstorrent-parts"));
    fs::create_dir_all(&output).expect("create output");
    fs::create_dir_all(&staging).expect("create staging");
    fs::write(output.join("payload.bin"), b"payload").expect("write output");
    fs::write(staging.join("partial.bin"), b"partial").expect("write staging");
    fs::write(&part, b"parts").expect("write part file");

    let mut service = ApplicationService::open(config(&root))
        .await
        .expect("open service");
    let response = service
        .dispatch(add_request("add-remove-keep", info_hash))
        .await
        .expect("add");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("keep-data add result"),
    };
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "remove-keep".to_owned(),
            expected_revision: None,
            command: Command::RemoveTorrent {
                torrent_id,
                data: RemovalDataPolicy::Keep,
            },
        })
        .await
        .expect("remove while keeping data");
    assert_eq!(
        fs::read(output.join("payload.bin")).expect("output"),
        b"payload"
    );
    assert_eq!(
        fs::read(staging.join("partial.bin")).expect("staging"),
        b"partial"
    );
    assert_eq!(fs::read(&part).expect("part"), b"parts");

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn failed_path_cleanup_stays_visible_and_retries_with_a_new_generation() {
    let root = test_root("remove-failure");
    let config = config(&root);
    let raw_info = b"d6:lengthi4e4:name4:test12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
    let info_hash: [u8; 20] = Sha1::digest(raw_info).into();
    let torrent_id = crate::control::encode_info_hash(info_hash);
    let mut store = SessionStore::open(
        config.durable_profile_root().expect("durable profile root"),
        &config.profile_id,
        &config.storage_roots,
    )
    .expect("open setup store");
    let torrent_id = add_store_torrent(&mut store, "add-remove-failure", &torrent_id);
    store
        .record_metadata(&torrent_id, raw_info)
        .expect("record metadata");
    drop(store);
    let part = root
        .join("payload")
        .join(format!(".{torrent_id}.rstorrent-parts"));
    fs::create_dir_all(&part).expect("create invalid part directory");

    let mut service = ApplicationService::open(config)
        .await
        .expect("open service");
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "remove-fails".to_owned(),
            expected_revision: None,
            command: Command::RemoveTorrent {
                torrent_id: torrent_id.clone(),
                data: RemovalDataPolicy::DeleteData,
            },
        })
        .await
        .expect("accept failed cleanup intent");
    let failed = service
        .store_mut()
        .expect("store")
        .snapshot()
        .expect("failed snapshot")
        .torrents
        .remove(0);
    assert_eq!(failed.removal_state, Some(RemovalState::Failed));
    assert!(failed.error.is_some());

    fs::remove_dir(&part).expect("repair invalid part path");
    fs::write(&part, b"part").expect("create valid part file");
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "remove-retry".to_owned(),
            expected_revision: None,
            command: Command::RemoveTorrent {
                torrent_id: torrent_id.clone(),
                data: RemovalDataPolicy::DeleteData,
            },
        })
        .await
        .expect("retry cleanup");
    assert!(!part.exists());
    assert!(
        service
            .store_mut()
            .expect("store")
            .snapshot()
            .expect("snapshot")
            .torrents
            .is_empty()
    );

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn startup_resumes_a_durable_pending_path_removal() {
    let root = test_root("remove-restart");
    let config = config(&root);
    let raw_info = b"d6:lengthi4e4:name4:test12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
    let info_hash: [u8; 20] = Sha1::digest(raw_info).into();
    let torrent_id = crate::control::encode_info_hash(info_hash);
    let mut store = SessionStore::open(
        config.durable_profile_root().expect("durable profile root"),
        &config.profile_id,
        &config.storage_roots,
    )
    .expect("open setup store");
    let torrent_id = add_store_torrent(&mut store, "add-remove-restart", &torrent_id);
    store
        .record_metadata(&torrent_id, raw_info)
        .expect("record metadata");
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "remove-before-restart".to_owned(),
            expected_revision: None,
            command: Command::RemoveTorrent {
                torrent_id: torrent_id.clone(),
                data: RemovalDataPolicy::DeleteData,
            },
        })
        .expect("persist pending removal");
    drop(store);
    let output = root.join("payload").join("test");
    fs::create_dir_all(output.parent().expect("output parent")).expect("create payload root");
    fs::write(&output, b"payload").expect("write interrupted output");

    let mut service = ApplicationService::open(config)
        .await
        .expect("resume application");
    assert!(!output.exists());
    assert!(
        service
            .store_mut()
            .expect("store")
            .snapshot()
            .expect("snapshot")
            .torrents
            .is_empty()
    );
    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn platform_removal_requires_matching_generation_confirmation() {
    let root = test_root("remove-platform");
    let mut config = config(&root);
    config.storage_roots = vec![ConfiguredStorageRoot::platform("downloads")];
    let raw_info = b"d6:lengthi4e4:name4:test12:piece lengthi4e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
    let info_hash: [u8; 20] = Sha1::digest(raw_info).into();
    let torrent_id = crate::control::encode_info_hash(info_hash);
    let mut store = SessionStore::open(
        config.durable_profile_root().expect("durable profile root"),
        &config.profile_id,
        &config.storage_roots,
    )
    .expect("open setup store");
    let torrent_id = add_store_torrent(&mut store, "add-remove-platform", &torrent_id);
    store
        .record_metadata(&torrent_id, raw_info)
        .expect("record metadata");
    drop(store);

    let mut service = ApplicationService::open(config.clone())
        .await
        .expect("open service");
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "remove-platform".to_owned(),
            expected_revision: None,
            command: Command::RemoveTorrent {
                torrent_id: torrent_id.clone(),
                data: RemovalDataPolicy::DeleteData,
            },
        })
        .await
        .expect("request platform removal");
    let initial_plan = service
        .platform_removal_plan(&torrent_id)
        .await
        .expect("platform plan");
    assert_eq!(initial_plan.name, "test");
    assert_eq!(initial_plan.storage_root, "downloads");
    assert!(
        service
            .confirm_platform_removal(&torrent_id, "stale-operation")
            .await
            .is_err()
    );
    assert_eq!(
        service
            .store_mut()
            .expect("store")
            .snapshot()
            .expect("snapshot")
            .torrents[0]
            .removal_state,
        Some(RemovalState::AwaitingPlatform)
    );
    service
        .fail_platform_removal(
            &torrent_id,
            &initial_plan.operation_id,
            "provider permission was revoked",
        )
        .await
        .expect("record platform failure");
    let failed = service
        .store_mut()
        .expect("store")
        .snapshot()
        .expect("failed snapshot")
        .torrents
        .remove(0);
    assert_eq!(failed.removal_state, Some(RemovalState::Failed));
    assert_eq!(
        failed.error.as_deref(),
        Some("provider permission was revoked")
    );
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "retry-platform-removal".to_owned(),
            expected_revision: None,
            command: Command::RemoveTorrent {
                torrent_id: torrent_id.clone(),
                data: RemovalDataPolicy::DeleteData,
            },
        })
        .await
        .expect("retry platform removal");
    let plan = service
        .platform_removal_plan(&torrent_id)
        .await
        .expect("retry platform plan");
    assert_ne!(plan.operation_id, initial_plan.operation_id);
    service
        .shutdown()
        .await
        .expect("shutdown before confirmation");
    drop(service);

    let mut service = ApplicationService::open(config)
        .await
        .expect("reopen awaiting platform removal");
    let resumed_plan = service
        .platform_removal_plan(&torrent_id)
        .await
        .expect("resume platform plan");
    assert_eq!(resumed_plan, plan);
    service
        .confirm_platform_removal(&torrent_id, &plan.operation_id)
        .await
        .expect("confirm current operation");
    assert!(
        service
            .store_mut()
            .expect("store")
            .snapshot()
            .expect("snapshot")
            .torrents
            .is_empty()
    );

    let metadata_pending = "000102030405060708090a0b0c0d0e0f10111213";
    let response = service
        .store_mut()
        .expect("store")
        .handle_durable(&add_request(
            "add-platform-without-metadata",
            metadata_pending,
        ))
        .expect("add metadata-pending platform torrent");
    let metadata_pending = match response.result.as_ref() {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id.clone(),
        _ => panic!("metadata-pending platform add result"),
    };
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "remove-platform-without-metadata".to_owned(),
            expected_revision: None,
            command: Command::RemoveTorrent {
                torrent_id: metadata_pending,
                data: RemovalDataPolicy::DeleteData,
            },
        })
        .await
        .expect("remove metadata-pending torrent");
    assert!(
        service
            .store_mut()
            .expect("store")
            .snapshot()
            .expect("snapshot")
            .torrents
            .is_empty()
    );

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

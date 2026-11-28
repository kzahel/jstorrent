use std::fs;

use sha1::{Digest, Sha1};

use super::super::SessionStore;
use super::support::{
    added_torrent_id, configured_root, multi_file_info, only_torrent_id, safety_command, test_root,
    torrent_bytes_request,
};
use crate::{Command, FilePriority, TorrentState};

#[test]
fn safety_corrupt_or_missing_bitmaps_fail_closed_without_repairing_data() {
    let root = test_root("safety-corrupt-bitmap");
    let mut store = SessionStore::open(&root, "default", &[configured_root(&root)]).unwrap();
    safety_command(
        &mut store,
        "add-corrupt",
        Command::AddMagnet {
            magnet: format!(
                "magnet:?xt=urn:btih:{}",
                crate::control::encode_info_hash(Sha1::digest(multi_file_info()).into())
            ),
            storage_root: "downloads".into(),
            start_content: false,
            await_file_selection: false,
            skip_files: vec![],
        },
    );
    let id = only_torrent_id(&store);
    store.record_metadata(&id, &multi_file_info()).unwrap();
    store
        .connection
        .execute("UPDATE file_state SET exceptions = X'00'", [])
        .unwrap();
    assert!(store.load_resume(&id).is_err());
    assert_eq!(
        store
            .connection
            .query_row("SELECT exceptions FROM file_state", [], |row| row
                .get::<_, Vec<u8>>(0))
            .unwrap(),
        [0]
    );
    store
        .connection
        .execute("UPDATE file_state SET exceptions = X'80'", [])
        .unwrap();
    assert!(
        store.load_resume(&id).is_err(),
        "indices must fit this torrent, not just the global maximum"
    );
    store
        .connection
        .execute(
            "UPDATE file_state SET exceptions = X'', metadata_fingerprint = NULL",
            [],
        )
        .unwrap();
    assert!(
        store.load_resume(&id).is_err(),
        "missing metadata identity must not silently permit all files"
    );
    store
        .connection
        .execute("DELETE FROM file_state", [])
        .unwrap();
    assert!(store.load_resume(&id).is_err());
    assert!(store.snapshot().is_err());
    drop(store);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn safety_magnet_capture_all_override_priority_and_restart() {
    let root = test_root("safety-magnet");
    let configured = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).unwrap();
    let raw_info = String::from_utf8(multi_file_info())
        .unwrap()
        .replace("a.bin", "a.exe")
        .into_bytes();
    let hash = crate::control::encode_info_hash(Sha1::digest(&raw_info).into());
    safety_command(
        &mut store,
        "safety-add",
        Command::AddMagnet {
            magnet: format!("magnet:?xt=urn:btih:{hash}&so=0"),
            storage_root: "downloads".into(),
            start_content: false,
            await_file_selection: true,
            skip_files: vec![],
        },
    );
    let id = only_torrent_id(&store);
    safety_command(
        &mut store,
        "safety-all",
        Command::DownloadAllPendingAdd {
            torrent_id: id.clone(),
            disable_future: true,
        },
    );
    let disabled = crate::FileSafetySettings {
        enabled: false,
        ..Default::default()
    };
    safety_command(
        &mut store,
        "safety-off-future",
        Command::UpdateFileSafetySettings { settings: disabled },
    );
    drop(store);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).unwrap();
    store.record_metadata(&id, &raw_info).unwrap();
    assert_eq!(store.load_resume(&id).unwrap().skip_files, [0]);
    assert_eq!(
        store.snapshot().unwrap().torrents[0]
            .safety_summary
            .as_ref()
            .unwrap()
            .blocked_file_count,
        1
    );
    safety_command(
        &mut store,
        "safety-pause",
        Command::Pause {
            torrent_id: id.clone(),
        },
    );
    let denied = safety_command(
        &mut store,
        "safety-legacy-download",
        Command::DownloadFiles {
            torrent_id: id.clone(),
            file_indices: vec![0],
        },
    );
    assert!(matches!(
        denied.outcome,
        crate::ResponseOutcome::Error { .. }
    ));
    safety_command(
        &mut store,
        "safety-high",
        Command::SetFilePriority {
            torrent_id: id.clone(),
            file_indices: vec![0],
            priority: FilePriority::High,
        },
    );
    assert_eq!(store.load_resume(&id).unwrap().skip_files, [0]);
    let command = Command::SetFileSafetyOverride {
        torrent_id: id.clone(),
        file_indices: vec![0],
        allowed: true,
    };
    let first = safety_command(&mut store, "safety-allow", command.clone());
    let replay = safety_command(&mut store, "safety-allow", command);
    assert_eq!(first, replay);
    let resume = store.load_resume(&id).unwrap();
    assert!(resume.skip_files.is_empty());
    assert_eq!(resume.high_priority_files, [0]);
    assert!(
        !resume.desired_running,
        "allowance never resumes paused intent"
    );
    assert!(
        resume.download_queue_position.is_some(),
        "allowance retains a promotion turn even with verified shared pieces"
    );
    drop(store);
    let mut store = SessionStore::open(&root, "default", &[configured]).unwrap();
    assert!(store.load_resume(&id).unwrap().skip_files.is_empty());
    assert_eq!(store.load_resume(&id).unwrap().high_priority_files, [0]);
    safety_command(
        &mut store,
        "safety-undo",
        Command::SetFileSafetyOverride {
            torrent_id: id.clone(),
            file_indices: vec![0],
            allowed: false,
        },
    );
    assert_eq!(store.load_resume(&id).unwrap().skip_files, [0]);
    assert!(
        !store
            .snapshot()
            .unwrap()
            .client_settings
            .file_safety
            .enabled
    );
    drop(store);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn safety_known_import_all_excluded_and_failed_override_are_atomic() {
    let root = test_root("safety-import");
    let mut store = SessionStore::open(&root, "default", &[configured_root(&root)]).unwrap();
    let raw_info = String::from_utf8(multi_file_info())
        .unwrap()
        .replace("a.bin", "a.exe")
        .replace("b.bin", "b.exe")
        .into_bytes();
    let source = [b"d4:info".as_slice(), &raw_info, b"e"].concat();
    let mut request = torrent_bytes_request("safety-import", &source);
    request.start_content = true;
    let response = store.handle_torrent_bytes(&request, source).unwrap();
    let id = added_torrent_id(&response);
    let resume = store.load_resume(&id).unwrap();
    assert_eq!(resume.skip_files, [0, 1]);
    assert_eq!(
        resume.state,
        TorrentState::Paused,
        "all excluded is never completed"
    );
    assert_eq!(
        store.snapshot().unwrap().torrents[0]
            .safety_summary
            .as_ref()
            .unwrap()
            .blocked_file_bytes,
        "8"
    );
    let before = store.snapshot().unwrap();
    let response = safety_command(
        &mut store,
        "bad-allow",
        Command::SetFileSafetyOverride {
            torrent_id: id,
            file_indices: vec![0, 2],
            allowed: true,
        },
    );
    assert!(matches!(
        response.outcome,
        crate::ResponseOutcome::Error { .. }
    ));
    assert_eq!(store.snapshot().unwrap(), before);
    drop(store);
    fs::remove_dir_all(root).unwrap();
}

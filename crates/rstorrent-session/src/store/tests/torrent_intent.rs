use std::fs;

use super::super::SessionStore;
use super::support::{
    add_hash_request, add_request, added_torrent_id, configured_root, queued_ids, test_root,
};
use crate::{CONTROL_VERSION, Command, ErrorCode, RequestEnvelope, ResponseOutcome};

#[test]
fn download_queue_is_durable_replayable_and_keeps_pause_position() {
    let root = test_root("download-queue");
    let configured = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("open");
    let mut ids = Vec::new();
    for value in 1..=3 {
        let added = store
            .handle_durable(&add_hash_request(&format!("add-{value}"), value))
            .expect("add queued torrent");
        ids.push(added_torrent_id(&added));
    }
    assert_eq!(queued_ids(&store), ids);

    for (request_id, command) in [
        (
            "pause-middle",
            Command::Pause {
                torrent_id: ids[1].clone(),
            },
        ),
        (
            "resume-middle",
            Command::Resume {
                torrent_id: ids[1].clone(),
            },
        ),
    ] {
        store
            .handle_durable(&RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: request_id.to_owned(),
                expected_revision: None,
                command,
            })
            .expect("change durable intent");
    }
    assert_eq!(queued_ids(&store), ids);

    let move_top = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "move-third-top".to_owned(),
        expected_revision: None,
        command: Command::MoveDownloadToTop {
            torrent_id: ids[2].clone(),
        },
    };
    let accepted = store.handle_durable(&move_top).expect("move to top");
    assert_eq!(
        queued_ids(&store),
        vec![ids[2].clone(), ids[0].clone(), ids[1].clone()]
    );
    assert_eq!(
        store.handle_durable(&move_top).expect("exact replay"),
        accepted
    );

    let conflict = store
        .handle_durable(&RequestEnvelope {
            command: Command::MoveDownloadToBottom {
                torrent_id: ids[2].clone(),
            },
            ..move_top.clone()
        })
        .expect("request conflict response");
    assert!(matches!(
        conflict.outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::RequestConflict,
                ..
            }
        }
    ));
    let stale = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "stale-queue-move".to_owned(),
            expected_revision: Some("0".to_owned()),
            command: Command::MoveDownloadToBottom {
                torrent_id: ids[2].clone(),
            },
        })
        .expect("stale response");
    assert!(matches!(
        stale.outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::StaleRevision,
                ..
            }
        }
    ));

    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "move-third-bottom".to_owned(),
            expected_revision: None,
            command: Command::MoveDownloadToBottom {
                torrent_id: ids[2].clone(),
            },
        })
        .expect("move to bottom");
    assert_eq!(queued_ids(&store), ids);
    drop(store);

    let reopened = SessionStore::open(&root, "default", &[configured]).expect("reopen");
    assert_eq!(queued_ids(&reopened), ids);
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn seed_stop_limits_persist_stop_and_keep_seeding_atomically() {
    let root = test_root("seed-stop-store");
    let configured = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("open");
    let added = store
        .handle_durable(&add_request("seed-stop-owner"))
        .expect("add torrent");
    let torrent_id = added_torrent_id(&added);
    let update = |request_id: &str, patch: crate::TorrentSettingsPatch| RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: request_id.to_owned(),
        expected_revision: None,
        command: Command::UpdateTorrentSettings {
            torrent_id: torrent_id.clone(),
            patch,
        },
    };
    let own = crate::TorrentSeedStopLimits {
        ratio_percent: crate::TorrentSeedStopLimit::Limited { value: 150 },
        time_seconds: crate::TorrentSeedStopLimit::Off,
    };
    let response = store
        .handle_durable(&update(
            "own-stop-limits",
            crate::TorrentSettingsPatch {
                seed_stop_ratio_percent: Some(own.ratio_percent),
                seed_stop_time_seconds: Some(own.time_seconds),
                ..Default::default()
            },
        ))
        .expect("set stop limits");
    assert!(matches!(response.outcome, ResponseOutcome::Success { .. }));
    assert_eq!(store.snapshot().unwrap().torrents[0].seed_stop_limits, own);
    let invalid = store
        .handle_durable(&update(
            "invalid-stop-limit",
            crate::TorrentSettingsPatch {
                seed_stop_time_seconds: Some(crate::TorrentSeedStopLimit::Limited {
                    value: u32::MAX,
                }),
                ..Default::default()
            },
        ))
        .expect("reject invalid limit");
    assert!(matches!(invalid.outcome, ResponseOutcome::Error { .. }));
    assert_eq!(store.snapshot().unwrap().torrents[0].seed_stop_limits, own);

    // Running torrents stop once; a paused one is not eligible.
    assert!(store.stop_at_seed_limit(&torrent_id).expect("stop"));
    assert!(
        !store
            .stop_at_seed_limit(&torrent_id)
            .expect("already stopped")
    );
    let stopped = &store.snapshot().unwrap().torrents[0];
    assert!(!stopped.desired_running && stopped.seed_limit_stopped);
    drop(store);

    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("reopen");
    assert!(store.snapshot().unwrap().torrents[0].seed_limit_stopped);
    store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "keep-seeding".to_owned(),
            expected_revision: None,
            command: Command::Resume {
                torrent_id: torrent_id.clone(),
            },
        })
        .expect("keep seeding");
    let kept = &store.snapshot().unwrap().torrents[0];
    assert!(kept.desired_running && !kept.seed_limit_stopped);
    assert_eq!(
        kept.seed_stop_limits,
        crate::TorrentSeedStopLimits {
            ratio_percent: crate::TorrentSeedStopLimit::Off,
            time_seconds: crate::TorrentSeedStopLimit::Off,
        }
    );

    // A user pause is never marked as a limit stop, and its resume keeps
    // the torrent's own limits.
    for (request_id, command) in [
        (
            "own-limits-again",
            Command::UpdateTorrentSettings {
                torrent_id: torrent_id.clone(),
                patch: crate::TorrentSettingsPatch {
                    seed_stop_ratio_percent: Some(own.ratio_percent),
                    ..Default::default()
                },
            },
        ),
        (
            "user-pause",
            Command::Pause {
                torrent_id: torrent_id.clone(),
            },
        ),
        (
            "user-resume",
            Command::Resume {
                torrent_id: torrent_id.clone(),
            },
        ),
    ] {
        store
            .handle_durable(&RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: request_id.to_owned(),
                expected_revision: None,
                command,
            })
            .expect(request_id);
    }
    let resumed = &store.snapshot().unwrap().torrents[0];
    assert!(resumed.desired_running && !resumed.seed_limit_stopped);
    assert_eq!(
        resumed.seed_stop_limits.ratio_percent,
        crate::TorrentSeedStopLimit::Limited { value: 150 }
    );

    // The catalog refuses a limit stop on a running torrent.
    assert!(
        store
            .connection
            .execute("UPDATE torrents SET seed_limit_stopped = 1", [])
            .is_err()
    );
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn deduplicates_mutations_and_rejects_conflicts_and_stale_revisions() {
    let root = test_root("receipts");
    let configured = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", &[configured]).expect("open session store");
    let request = add_request("add-1");
    let first = store.handle_durable(&request).expect("add");
    let torrent_id = added_torrent_id(&first);
    assert_eq!(first.revision, "1");
    assert_eq!(store.handle_durable(&request).expect("retry"), first);

    let mut conflict = request.clone();
    conflict.command = Command::Pause { torrent_id };
    assert!(matches!(
        store.handle_durable(&conflict).expect("conflict").outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::RequestConflict,
                ..
            }
        }
    ));

    let stale = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "pause-stale".to_owned(),
        expected_revision: Some("0".to_owned()),
        command: conflict.command,
    };
    assert!(matches!(
        store.handle_durable(&stale).expect("stale").outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::StaleRevision,
                ..
            }
        }
    ));
    assert_eq!(store.revision().expect("unchanged revision"), 1);
    drop(store);

    let mut reopened =
        SessionStore::open(&root, "default", &[]).expect("reopen without active root mapping");
    assert_eq!(
        reopened.handle_durable(&request).expect("durable retry"),
        first
    );
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn archive_persists_paused_intent_and_blocks_starting_until_restored() {
    let root = test_root("archive-paused");
    let configured = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("open");
    let added = store
        .handle_durable(&add_request("add-archive"))
        .expect("add torrent");
    let torrent_id = added_torrent_id(&added);
    assert!(
        store
            .load_resume(&torrent_id)
            .expect("resume")
            .desired_running
    );
    let request = |request_id: &str, command: Command| RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: request_id.to_owned(),
        expected_revision: None,
        command,
    };
    let id = || torrent_id.clone();

    store
        .handle_durable(&request("archive", Command::Archive { torrent_id: id() }))
        .expect("archive");
    let archived_revision = store.revision().expect("archived revision");
    let resume = store.load_resume(&torrent_id).expect("archived resume");
    assert!(!resume.desired_running);
    assert!(store.snapshot().expect("snapshot").torrents[0].archived);

    for (request_id, command) in [
        // DownloadFiles on an archived torrent with metadata is covered by
        // download_files_commits_one_replay_safe_wanted_and_running_revision.
        ("resume", Command::Resume { torrent_id: id() }),
        ("move-top", Command::MoveDownloadToTop { torrent_id: id() }),
    ] {
        let response = store
            .handle_durable(&request(request_id, command))
            .expect("durable response");
        assert!(
            matches!(
                response.outcome,
                ResponseOutcome::Error {
                    ref error,
                } if error.code == ErrorCode::InvalidTorrentState
                    && (error.message.contains("archived")
                        || error.message.contains("queue movement"))
            ),
            "{request_id} must be rejected while archived: {:?}",
            response.outcome
        );
    }
    assert_eq!(store.revision().expect("unchanged"), archived_revision);
    assert!(
        !store
            .load_resume(&torrent_id)
            .expect("resume")
            .desired_running
    );

    store
        .handle_durable(&request(
            "restore",
            Command::RestoreArchive { torrent_id: id() },
        ))
        .expect("restore");
    assert!(!store.snapshot().expect("snapshot").torrents[0].archived);
    assert!(
        !store
            .load_resume(&torrent_id)
            .expect("resume")
            .desired_running
    );
    store
        .handle_durable(&request("start", Command::Resume { torrent_id: id() }))
        .expect("start after restore");
    assert!(
        store
            .load_resume(&torrent_id)
            .expect("resume")
            .desired_running
    );
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn archive_rejects_pending_file_selection() {
    let root = test_root("archive-pending");
    let configured = configured_root(&root);
    let mut store = SessionStore::open(&root, "default", &[configured]).expect("open");
    let mut add = add_request("add-pending");
    if let Command::AddMagnet {
        await_file_selection,
        skip_files,
        ..
    } = &mut add.command
    {
        *await_file_selection = true;
        skip_files.clear();
    }
    let torrent_id = added_torrent_id(&store.handle_durable(&add).expect("add pending"));
    let revision = store.revision().expect("revision");
    let response = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "archive-pending".to_owned(),
            expected_revision: None,
            command: Command::Archive {
                torrent_id: torrent_id.clone(),
            },
        })
        .expect("durable response");
    assert!(matches!(
        response.outcome,
        ResponseOutcome::Error { ref error } if error.code == ErrorCode::InvalidTorrentState
    ));
    assert_eq!(store.revision().expect("unchanged"), revision);
    assert!(!store.snapshot().expect("snapshot").torrents[0].archived);
    drop(store);
    fs::remove_dir_all(root).expect("remove test profile");
}

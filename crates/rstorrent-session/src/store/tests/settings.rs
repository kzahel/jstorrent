use std::fs;

use rusqlite::Connection;

use super::super::{SessionStore, StoreError};
use super::support::{add_hash_request, added_torrent_id, configured_root, test_root};
use crate::{
    ActiveSeedLimit, CONTROL_VERSION, ClientSettings, Command, EncryptionPolicy, ErrorCode,
    HttpsServerAuthenticationPolicy, ListenerPolicy, PortMappingPolicy, RequestEnvelope,
    ResponseOutcome, TorrentTransferLimits, TransferRateLimit,
};

#[test]
fn reset_client_settings_is_atomic_replayable_and_preserves_profile_state() {
    let root = test_root("reset-client-settings");
    let configured = configured_root(&root);
    let reset_target = ClientSettings::fresh_profile_default();
    let mut store = SessionStore::open_with_initial_client_settings(
        &root,
        "default",
        std::slice::from_ref(&configured),
        &reset_target,
    )
    .expect("open profile");
    let added = store
        .handle_durable(&add_hash_request("add-reset-settings-target", 8))
        .expect("add torrent");
    let torrent_id = added_torrent_id(&added);

    let changed = ClientSettings {
        file_safety: Default::default(),
        listener: ListenerPolicy::FixedLoopback { port: 7_001 },
        preferred_listen_port: 7_002,
        port_mapping: PortMappingPolicy::Disabled,
        peer_connection_limit: 321,
        upload_slots: 4,
        active_downloads: 4,
        active_seeds: ActiveSeedLimit::Unlimited,
        share_ratio_limit_percent: 101,
        finished_download_ratio_limit_percent: 102,
        finished_time_limit_seconds: 103,
        seed_stop_ratio_percent: crate::SeedStopLimit::Off,
        seed_stop_time_seconds: crate::SeedStopLimit::Off,
        upload_rate_limit: TransferRateLimit::Limited {
            bytes_per_second: 4_096,
        },
        download_rate_limit: TransferRateLimit::Limited {
            bytes_per_second: 8_192,
        },
        encryption: EncryptionPolicy::Required,
        ipv6_enabled: false,
        dht_enabled: false,
        peer_exchange_enabled: false,
        tracker_https_server_authentication: HttpsServerAuthenticationPolicy::Disabled,
    };
    let changed_response = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "change-every-client-setting".to_owned(),
            expected_revision: Some("1".to_owned()),
            command: Command::UpdateClientSettings {
                patch: changed.clone().into(),
            },
        })
        .expect("change settings");
    assert_eq!(changed_response.revision, "2");
    assert_eq!(store.client_settings().unwrap(), changed);

    let reset = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "reset-every-client-setting".to_owned(),
        expected_revision: Some("2".to_owned()),
        command: Command::ResetClientSettings,
    };
    let reset_response = store.handle_durable(&reset).expect("reset settings");
    assert_eq!(reset_response.revision, "3");
    assert_eq!(store.client_settings().unwrap(), reset_target);
    assert_eq!(store.handle_durable(&reset).unwrap(), reset_response);

    let snapshot = store.snapshot().unwrap();
    assert_eq!(snapshot.torrents.len(), 1);
    assert_eq!(snapshot.torrents[0].torrent_id, torrent_id);
    assert_eq!(snapshot.storage.roots.len(), 1);
    assert_eq!(snapshot.storage.roots[0].root_id, configured.id);

    let no_op = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "reset-default-client-settings".to_owned(),
            expected_revision: Some("3".to_owned()),
            command: Command::ResetClientSettings,
        })
        .expect("reset settings no-op");
    assert_eq!(no_op.revision, "3");
    let stale = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "stale-reset-client-settings".to_owned(),
            expected_revision: Some("2".to_owned()),
            command: Command::ResetClientSettings,
        })
        .expect("reject stale reset");
    assert!(matches!(
        stale.outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::StaleRevision,
                ..
            }
        }
    ));

    drop(store);
    let reopened = SessionStore::open_with_initial_client_settings(
        &root,
        "default",
        &[configured],
        &reset_target,
    )
    .expect("reopen reset profile");
    assert_eq!(reopened.client_settings().unwrap(), reset_target);
    assert_eq!(reopened.snapshot().unwrap().torrents.len(), 1);
    drop(reopened);
    fs::remove_dir_all(root).expect("remove profile");
}

#[test]
fn settings_patches_preserve_omissions_and_reject_invalid_groups_atomically() {
    let root = test_root("settings-patch-semantics");
    let configured = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("open");
    let added = store
        .handle_durable(&add_hash_request("add-settings-patch-target", 8))
        .expect("add torrent");
    let torrent_id = added_torrent_id(&added);

    let client_request = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "update-client-settings-partial".to_owned(),
        expected_revision: Some("1".to_owned()),
        command: Command::UpdateClientSettings {
            patch: crate::ClientSettingsPatch {
                peer_connection_limit: Some(321),
                upload_slots: Some(4),
                ..crate::ClientSettingsPatch::default()
            },
        },
    };
    let client_accepted = store
        .handle_durable(&client_request)
        .expect("apply client patch");
    assert_eq!(client_accepted.revision, "2");
    assert_eq!(
        store.handle_durable(&client_request).unwrap(),
        client_accepted
    );
    let configured_client = store.client_settings().unwrap();
    assert_eq!(configured_client.peer_connection_limit, 321);
    assert_eq!(configured_client.upload_slots, 4);
    assert_eq!(
        configured_client.download_rate_limit,
        TransferRateLimit::Unlimited
    );

    let torrent_request = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "update-torrent-settings-partial".to_owned(),
        expected_revision: Some("2".to_owned()),
        command: Command::UpdateTorrentSettings {
            torrent_id: torrent_id.clone(),
            patch: crate::TorrentSettingsPatch {
                upload_rate_limit: Some(TransferRateLimit::Limited {
                    bytes_per_second: 24 * 1_024,
                }),
                download_rate_limit: None,
                ..Default::default()
            },
        },
    };
    let torrent_accepted = store
        .handle_durable(&torrent_request)
        .expect("apply torrent patch");
    assert_eq!(torrent_accepted.revision, "3");
    assert_eq!(
        store.handle_durable(&torrent_request).unwrap(),
        torrent_accepted
    );
    assert_eq!(
        store.snapshot().unwrap().torrents[0].transfer_limits,
        TorrentTransferLimits {
            upload: TransferRateLimit::Limited {
                bytes_per_second: 24 * 1_024,
            },
            download: TransferRateLimit::Unlimited,
        }
    );

    let no_op = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "update-client-settings-no-op".to_owned(),
            expected_revision: Some("3".to_owned()),
            command: Command::UpdateClientSettings {
                patch: crate::ClientSettingsPatch {
                    peer_connection_limit: Some(321),
                    ..crate::ClientSettingsPatch::default()
                },
            },
        })
        .expect("accept semantic no-op");
    assert_eq!(no_op.revision, "3");

    for (request_id, command) in [
        (
            "reject-empty-client-patch",
            Command::UpdateClientSettings {
                patch: crate::ClientSettingsPatch::default(),
            },
        ),
        (
            "reject-invalid-client-group",
            Command::UpdateClientSettings {
                patch: crate::ClientSettingsPatch {
                    peer_connection_limit: Some(500),
                    upload_rate_limit: Some(TransferRateLimit::Limited {
                        bytes_per_second: 1_023,
                    }),
                    ..crate::ClientSettingsPatch::default()
                },
            },
        ),
        (
            "reject-empty-torrent-patch",
            Command::UpdateTorrentSettings {
                torrent_id: torrent_id.clone(),
                patch: crate::TorrentSettingsPatch::default(),
            },
        ),
        (
            "reject-invalid-torrent-group",
            Command::UpdateTorrentSettings {
                torrent_id: torrent_id.clone(),
                patch: crate::TorrentSettingsPatch {
                    upload_rate_limit: Some(TransferRateLimit::Limited {
                        bytes_per_second: 48 * 1_024,
                    }),
                    download_rate_limit: Some(TransferRateLimit::Limited {
                        bytes_per_second: 1_023,
                    }),
                    ..Default::default()
                },
            },
        ),
    ] {
        let response = store
            .handle_durable(&RequestEnvelope {
                version: CONTROL_VERSION,
                request_id: request_id.to_owned(),
                expected_revision: Some("3".to_owned()),
                command,
            })
            .expect("return a structured rejection");
        assert!(matches!(
            response.outcome,
            ResponseOutcome::Error {
                error: crate::ErrorResponse {
                    code: ErrorCode::InvalidRequest,
                    ..
                }
            }
        ));
        assert_eq!(response.revision, "3");
    }
    assert_eq!(store.revision().unwrap(), 3);
    assert_eq!(store.client_settings().unwrap(), configured_client);
    assert_eq!(
        store.snapshot().unwrap().torrents[0].transfer_limits.upload,
        TransferRateLimit::Limited {
            bytes_per_second: 24 * 1_024,
        }
    );
    drop(store);
    fs::remove_dir_all(root).expect("remove profile");
}

#[test]
fn torrent_transfer_limits_are_atomic_replayable_and_durable() {
    let root = test_root("torrent-transfer-limits");
    let configured = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("open");
    let added = store
        .handle_durable(&add_hash_request("add-rate-target", 8))
        .expect("add torrent");
    let torrent_id = added_torrent_id(&added);
    let limits = TorrentTransferLimits {
        upload: TransferRateLimit::Limited {
            bytes_per_second: 24 * 1_024,
        },
        download: TransferRateLimit::Limited {
            bytes_per_second: u32::MAX,
        },
    };
    let request = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "set-torrent-transfer-limits".to_owned(),
        expected_revision: Some("1".to_owned()),
        command: Command::UpdateTorrentSettings {
            torrent_id: torrent_id.clone(),
            patch: limits.into(),
        },
    };
    let accepted = store.handle_durable(&request).expect("set torrent limits");
    assert_eq!(accepted.revision, "2");
    let ResponseOutcome::Success { snapshot } = &accepted.outcome else {
        panic!("torrent limit mutation must succeed");
    };
    assert_eq!(snapshot.torrents[0].transfer_limits, limits);
    assert_eq!(store.handle_durable(&request).expect("replay"), accepted);

    let no_op = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "torrent-transfer-limits-no-op".to_owned(),
            expected_revision: Some("2".to_owned()),
            command: Command::UpdateTorrentSettings {
                torrent_id: torrent_id.clone(),
                patch: limits.into(),
            },
        })
        .expect("no-op torrent limits");
    assert_eq!(no_op.revision, "2");
    let stale = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "torrent-transfer-limits-stale".to_owned(),
            expected_revision: Some("1".to_owned()),
            command: Command::UpdateTorrentSettings {
                torrent_id,
                patch: TorrentTransferLimits::default().into(),
            },
        })
        .expect("stale torrent limits");
    assert!(matches!(
        stale.outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::StaleRevision,
                ..
            }
        }
    ));
    let database_path = store.database_path().expect("database path").to_owned();
    drop(store);
    let reopened = SessionStore::open(&root, "default", &[configured]).expect("reopen");
    assert_eq!(
        reopened.snapshot().expect("restart snapshot").torrents[0].transfer_limits,
        limits
    );
    drop(reopened);
    assert!(database_path.exists());
    fs::remove_dir_all(root).expect("remove test profile");
}

#[test]
fn client_settings_are_atomic_replayable_and_profile_scoped() {
    let root = test_root("client-settings-command");
    let configured_root = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured_root)).expect("open");
    let configured = ClientSettings {
        listener: ListenerPolicy::FixedLoopback { port: 42_001 },
        preferred_listen_port: 6_881,
        port_mapping: crate::PortMappingPolicy::Disabled,
        peer_connection_limit: 321,
        upload_slots: 3,
        active_downloads: 3,
        upload_rate_limit: crate::TransferRateLimit::Limited {
            bytes_per_second: 64 * 1_024,
        },
        download_rate_limit: crate::TransferRateLimit::Limited {
            bytes_per_second: u32::MAX,
        },
        encryption: Default::default(),
        ipv6_enabled: true,
        tracker_https_server_authentication: Default::default(),
        ..ClientSettings::default()
    };
    let request = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "set-client-settings".to_owned(),
        expected_revision: Some("0".to_owned()),
        command: Command::UpdateClientSettings {
            patch: configured.clone().into(),
        },
    };
    let accepted = store.handle_durable(&request).expect("set settings");
    assert_eq!(accepted.revision, "1");
    let ResponseOutcome::Success { snapshot } = &accepted.outcome else {
        panic!("settings mutation must succeed");
    };
    assert_eq!(snapshot.client_settings, configured);
    assert_eq!(store.handle_durable(&request).expect("replay"), accepted);

    let conflict = store
        .handle_durable(&RequestEnvelope {
            command: Command::UpdateClientSettings {
                patch: ClientSettings::default().into(),
            },
            ..request.clone()
        })
        .expect("settings request conflict");
    assert!(matches!(
        conflict.outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::RequestConflict,
                ..
            }
        }
    ));

    let no_op = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "settings-no-op".to_owned(),
            expected_revision: Some("1".to_owned()),
            command: Command::UpdateClientSettings {
                patch: configured.clone().into(),
            },
        })
        .expect("no-op settings");
    assert_eq!(no_op.revision, "1");
    let stale = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "settings-stale".to_owned(),
            expected_revision: Some("0".to_owned()),
            command: Command::UpdateClientSettings {
                patch: ClientSettings::default().into(),
            },
        })
        .expect("stale settings");
    assert!(matches!(
        stale.outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::StaleRevision,
                ..
            }
        }
    ));
    let invalid_request_id = "invalid-settings".to_owned();
    let invalid = store
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: invalid_request_id.clone(),
            expected_revision: Some("1".to_owned()),
            command: Command::UpdateClientSettings {
                patch: ClientSettings {
                    peer_connection_limit: 0,
                    ..ClientSettings::default()
                }
                .into(),
            },
        })
        .expect("reject invalid settings");
    assert!(matches!(
        invalid.outcome,
        ResponseOutcome::Error {
            error: crate::ErrorResponse {
                code: ErrorCode::InvalidRequest,
                ..
            }
        }
    ));
    assert_eq!(store.revision().unwrap(), 1);
    assert_eq!(store.client_settings().unwrap(), configured);
    drop(store);

    let mut reopened = SessionStore::open(&root, "default", &[configured_root]).expect("reopen");
    assert_eq!(reopened.client_settings().unwrap(), configured);
    let reverted = reopened
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: invalid_request_id,
            expected_revision: Some("1".to_owned()),
            command: Command::UpdateClientSettings {
                patch: ClientSettings::default().into(),
            },
        })
        .expect("retry corrected settings request");
    assert_eq!(reverted.revision, "2");
    assert_eq!(
        reopened.client_settings().unwrap(),
        ClientSettings::default()
    );
    drop(reopened);

    let mut ephemeral =
        SessionStore::open_ephemeral("ephemeral", &[]).expect("open ephemeral store");
    let accepted = ephemeral
        .handle_durable(&RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "ephemeral-settings".to_owned(),
            expected_revision: None,
            command: Command::UpdateClientSettings {
                patch: ClientSettings {
                    peer_connection_limit: 199,
                    ..ClientSettings::default()
                }
                .into(),
            },
        })
        .expect("accept ephemeral settings");
    assert!(matches!(accepted.outcome, ResponseOutcome::Success { .. }));
    assert_eq!(ephemeral.revision().unwrap(), 1);
    assert_eq!(
        ephemeral.client_settings().unwrap(),
        ClientSettings {
            peer_connection_limit: 199,
            ..ClientSettings::default()
        }
    );
    fs::remove_dir_all(root).expect("remove profile");
}

#[test]
fn client_settings_storage_failure_rolls_back_group_revision_and_receipt() {
    let root = test_root("client-settings-rollback");
    let configured_root = configured_root(&root);
    let mut store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured_root)).expect("open");
    store
        .connection
        .execute_batch(
            "CREATE TRIGGER reject_client_settings
             BEFORE UPDATE ON client_settings
             BEGIN
                SELECT RAISE(ABORT, 'injected settings write failure');
             END;",
        )
        .expect("install failure trigger");
    let request = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "settings-write-failure".to_owned(),
        expected_revision: Some("0".to_owned()),
        command: Command::UpdateClientSettings {
            patch: ClientSettings {
                peer_connection_limit: 199,
                ..ClientSettings::default()
            }
            .into(),
        },
    };
    assert!(store.handle_durable(&request).is_err());
    assert_eq!(store.revision().unwrap(), 0);
    assert_eq!(store.client_settings().unwrap(), ClientSettings::default());

    store
        .connection
        .execute_batch("DROP TRIGGER reject_client_settings")
        .expect("remove failure trigger");
    let accepted = store
        .handle_durable(&request)
        .expect("retry unrecorded request");
    assert_eq!(accepted.revision, "1");
    drop(store);
    fs::remove_dir_all(root).expect("remove profile");
}

#[test]
fn corrupt_client_settings_prevent_profile_open() {
    let root = test_root("client-settings-corrupt-open");
    let configured = configured_root(&root);
    let store =
        SessionStore::open(&root, "default", std::slice::from_ref(&configured)).expect("open");
    let database_path = store.database_path().unwrap().to_owned();
    drop(store);

    let connection = Connection::open(database_path).expect("open raw database");
    connection
        .pragma_update(None, "ignore_check_constraints", true)
        .expect("disable constraints for corruption fixture");
    connection
        .execute(
            "UPDATE client_settings SET peer_connection_limit = -1 WHERE singleton = 1",
            [],
        )
        .expect("write corrupt setting");
    drop(connection);

    let error = match SessionStore::open(&root, "default", &[configured]) {
        Ok(_) => panic!("corrupt settings must prevent profile open"),
        Err(error) => error,
    };
    assert!(matches!(error, StoreError::DurableState(_)));
    fs::remove_dir_all(root).expect("remove profile");
}

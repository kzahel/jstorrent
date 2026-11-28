use std::fs;

use super::super::ApplicationService;
use super::support::{add_request, config, test_root, wait_for_client_settings};
use crate::{
    CONTROL_VERSION, ClientSettings, Command, CommandResult, DeliveryPolicy, ListenerPolicy,
    RequestEnvelope, ResponseOutcome, SubscriptionSpec, ViewPatch, ViewProjection, ViewSelector,
    ViewSnapshot, ViewUpdatePayload,
};

#[tokio::test]
async fn reset_client_settings_converges_to_configured_defaults_live() {
    let root = test_root("reset-client-settings-runtime");
    let configuration = config(&root).with_fresh_profile_defaults();
    let reset_target = configuration.initial_client_settings.clone();
    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open application");
    let added = service
        .dispatch(add_request("add-reset-runtime-target", &"ab".repeat(20)))
        .await
        .expect("add torrent before reset");
    let torrent_id = match added.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("reset fixture add result"),
    };
    let changed = ClientSettings {
        listener: ListenerPolicy::FixedLoopback { port: 7_101 },
        preferred_listen_port: 7_102,
        peer_connection_limit: 17,
        upload_slots: 0,
        active_downloads: 4,
        active_seeds: crate::ActiveSeedLimit::Unlimited,
        share_ratio_limit_percent: 101,
        finished_download_ratio_limit_percent: 102,
        finished_time_limit_seconds: 103,
        upload_rate_limit: crate::TransferRateLimit::Limited {
            bytes_per_second: 12 * 1_024,
        },
        download_rate_limit: crate::TransferRateLimit::Limited {
            bytes_per_second: 48 * 1_024,
        },
        encryption: crate::EncryptionPolicy::Required,
        ipv6_enabled: false,
        dht_enabled: false,
        peer_exchange_enabled: false,
        tracker_https_server_authentication: crate::HttpsServerAuthenticationPolicy::Disabled,
        ..ClientSettings::default()
    };
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "change-runtime-before-reset".to_owned(),
            expected_revision: Some("1".to_owned()),
            command: Command::UpdateClientSettings {
                patch: changed.clone().into(),
            },
        })
        .await
        .expect("change client settings");
    wait_for_client_settings(&service, |runtime| runtime.configured == changed).await;

    let response = service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "reset-runtime-client-settings".to_owned(),
            expected_revision: Some("2".to_owned()),
            command: Command::ResetClientSettings,
        })
        .await
        .expect("reset client settings");
    let ResponseOutcome::Success { snapshot } = response.outcome else {
        panic!("reset command must succeed");
    };
    assert_eq!(snapshot.client_settings, reset_target);
    assert_eq!(snapshot.torrents.len(), 1);
    assert_eq!(snapshot.torrents[0].torrent_id, torrent_id);
    assert_eq!(snapshot.storage.roots.len(), 1);

    let runtime = wait_for_client_settings(&service, |runtime| {
        runtime.configured == reset_target
            && runtime.transport_application == crate::ClientSettingsApplicationState::Applied
            && runtime.port_mapping_application == crate::ClientSettingsApplicationState::Applied
            && runtime.peer_connections_application
                == crate::ClientSettingsApplicationState::Applied
            && runtime.upload_slots_application == crate::ClientSettingsApplicationState::Applied
            && runtime.bandwidth_application == crate::ClientSettingsApplicationState::Applied
            && runtime.encryption_application == crate::ClientSettingsApplicationState::Applied
            && runtime.ipv6_application == crate::ClientSettingsApplicationState::Applied
            && runtime.dht_application == crate::ClientSettingsApplicationState::Applied
            && runtime.peer_exchange_application == crate::ClientSettingsApplicationState::Applied
            && runtime.tracker_https_authentication_application
                == crate::ClientSettingsApplicationState::Applied
    })
    .await;
    assert_eq!(runtime.configured, reset_target);

    service.shutdown().await.expect("shutdown application");
    drop(service);
    fs::remove_dir_all(root).expect("remove reset runtime root");
}

#[tokio::test]
async fn torrent_transfer_limits_apply_live_and_restore_with_the_registration() {
    let root = test_root("torrent-transfer-limit-runtime");
    let configuration = config(&root);
    let torrent_id = "ab".repeat(20);
    let mut service = ApplicationService::open(configuration.clone())
        .await
        .expect("open application");
    let response = service
        .dispatch(add_request("add-transfer-limit-runtime", &torrent_id))
        .await
        .expect("add torrent");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("transfer-limit add result"),
    };
    let limits = crate::TorrentTransferLimits {
        upload: crate::TransferRateLimit::Limited {
            bytes_per_second: 24 * 1_024,
        },
        download: crate::TransferRateLimit::Limited {
            bytes_per_second: 96 * 1_024,
        },
    };
    let initial_request = RequestEnvelope {
        version: CONTROL_VERSION,
        request_id: "update-transfer-limit-runtime".to_owned(),
        expected_revision: None,
        command: Command::UpdateTorrentSettings {
            torrent_id: torrent_id.clone(),
            patch: limits.into(),
        },
    };
    let response = service
        .dispatch(initial_request.clone())
        .await
        .expect("set live torrent limits");
    let ResponseOutcome::Success { snapshot } = response.outcome else {
        panic!("torrent limit command must succeed");
    };
    assert_eq!(snapshot.torrents[0].transfer_limits, limits);
    let active = service
        .torrent_runtimes
        .get(&torrent_id)
        .expect("torrent runtime")
        .peers()
        .transfer_rate_limits();
    assert_eq!(active.upload.bytes_per_second(), Some(24 * 1_024));
    assert_eq!(active.download.bytes_per_second(), Some(96 * 1_024));

    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "update-download-limit-runtime".to_owned(),
            expected_revision: None,
            command: Command::UpdateTorrentSettings {
                torrent_id: torrent_id.clone(),
                patch: crate::TorrentSettingsPatch {
                    upload_rate_limit: None,
                    download_rate_limit: Some(crate::TransferRateLimit::Limited {
                        bytes_per_second: 128 * 1_024,
                    }),
                    ..Default::default()
                },
            },
        })
        .await
        .expect("update only the live download limit");
    service
        .dispatch(initial_request)
        .await
        .expect("replay the older accepted request");
    let after_replay = service
        .torrent_runtimes
        .get(&torrent_id)
        .expect("torrent runtime after replay")
        .peers()
        .transfer_rate_limits();
    assert_eq!(after_replay.upload.bytes_per_second(), Some(24 * 1_024));
    assert_eq!(after_replay.download.bytes_per_second(), Some(128 * 1_024));
    let observed = wait_for_client_settings(&service, |runtime| {
        runtime.bandwidth.upload.registered_torrents == 1
            && runtime.bandwidth.download.registered_torrents == 1
    })
    .await;
    assert_eq!(observed.bandwidth.upload.active_waiters, 0);
    assert_eq!(observed.bandwidth.download.active_waiters, 0);
    assert_eq!(observed.bandwidth.upload.queued_requested_bytes, "0");
    service.shutdown().await.expect("shutdown application");
    drop(service);

    let mut reopened = ApplicationService::open(configuration)
        .await
        .expect("reopen application");
    let restored = reopened
        .torrent_runtimes
        .get(&torrent_id)
        .expect("restored torrent runtime")
        .peers()
        .transfer_rate_limits();
    assert_eq!(restored.upload.bytes_per_second(), Some(24 * 1_024));
    assert_eq!(restored.download.bytes_per_second(), Some(128 * 1_024));
    reopened
        .shutdown()
        .await
        .expect("shutdown reopened application");
    drop(reopened);
    fs::remove_dir_all(root).expect("remove test profile");
}

#[tokio::test]
async fn command_mutation_publishes_a_typed_view_patch() {
    let root = test_root("view-patch");
    let info_hash = "000102030405060708090a0b0c0d0e0f10111213";
    let mut service = ApplicationService::open(config(&root))
        .await
        .expect("open service");
    let subscription = service
        .subscribe(SubscriptionSpec {
            selector: ViewSelector::TorrentList,
            projection: ViewProjection::Summary,
            delivery: DeliveryPolicy {
                min_interval_millis: 0,
                max_queue_bytes: 8192,
            },
            diagnostics: None,
            catalog_page: None,
        })
        .expect("subscribe");
    assert!(matches!(
        subscription.next_update().await.expect("initial").payload,
        ViewUpdatePayload::Snapshot { .. }
    ));

    let response = service
        .dispatch(add_request("add", info_hash))
        .await
        .expect("add");
    let torrent_id = match response.result {
        Some(CommandResult::AddTorrent { result }) => result.torrent_id,
        _ => panic!("view-patch add result"),
    };
    let update = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        subscription.next_update(),
    )
    .await
    .expect("view update timed out")
    .expect("view update");
    let base_revision = update
        .base_revision
        .parse::<u64>()
        .expect("numeric patch base revision");
    let revision = update
        .revision
        .parse::<u64>()
        .expect("numeric patch revision");
    assert!(base_revision <= revision);
    let ViewUpdatePayload::Patch { patch } = update.payload else {
        panic!("mutation must publish a patch");
    };
    assert!(
        serde_json::to_string(&patch)
            .expect("serialize patch")
            .contains(&torrent_id)
    );

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

#[tokio::test]
async fn client_settings_mutation_publishes_configured_and_applying_state() {
    let root = test_root("client-settings-view-patch");
    let initial_settings = ClientSettings {
        ipv6_enabled: false,
        ..ClientSettings::default()
    };
    let mut configuration = config(&root);
    configuration.initial_client_settings = initial_settings.clone();
    let mut service = ApplicationService::open(configuration)
        .await
        .expect("open service");
    let subscription = service
        .subscribe(SubscriptionSpec {
            selector: ViewSelector::TorrentList,
            projection: ViewProjection::Summary,
            delivery: DeliveryPolicy {
                min_interval_millis: 0,
                max_queue_bytes: 4096,
            },
            diagnostics: None,
            catalog_page: None,
        })
        .expect("subscribe");
    let initial = subscription.next_update().await.expect("initial");
    let ViewUpdatePayload::Snapshot {
        snapshot:
            ViewSnapshot::TorrentList {
                client_settings: initial,
                ..
            },
    } = initial.payload
    else {
        panic!("expected settings snapshot");
    };
    assert_eq!(
        initial.transport_application,
        crate::ClientSettingsApplicationState::Applied
    );

    let configured = ClientSettings {
        listener: ListenerPolicy::AutomaticLoopback,
        preferred_listen_port: 6_881,
        port_mapping: crate::PortMappingPolicy::Disabled,
        peer_connection_limit: 321,
        upload_slots: 3,
        active_downloads: 3,
        upload_rate_limit: Default::default(),
        download_rate_limit: Default::default(),
        encryption: Default::default(),
        ipv6_enabled: true,
        tracker_https_server_authentication: Default::default(),
        ..ClientSettings::default()
    };
    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "set-client-settings-view".to_owned(),
            expected_revision: Some("0".to_owned()),
            command: Command::UpdateClientSettings {
                patch: configured.clone().into(),
            },
        })
        .await
        .expect("set settings");
    let update = subscription.next_update().await.expect("settings patch");
    let ViewUpdatePayload::Patch {
        patch:
            ViewPatch::TorrentList {
                client_settings: Some(runtime),
                ..
            },
    } = update.payload
    else {
        panic!("expected settings replacement patch");
    };
    assert_eq!(runtime.configured, configured);
    assert_eq!(
        runtime.effective_listener,
        Some(crate::EffectiveListenerSettings::from_settings(
            &initial_settings
        ))
    );
    assert_eq!(
        runtime.transport_application,
        crate::ClientSettingsApplicationState::Applying
    );

    service
        .dispatch(RequestEnvelope {
            version: CONTROL_VERSION,
            request_id: "revert-client-settings-view".to_owned(),
            expected_revision: Some("1".to_owned()),
            command: Command::UpdateClientSettings {
                patch: initial_settings.clone().into(),
            },
        })
        .await
        .expect("revert settings to active values");
    let update = subscription.next_update().await.expect("revert patch");
    let ViewUpdatePayload::Patch {
        patch:
            ViewPatch::TorrentList {
                client_settings: Some(runtime),
                ..
            },
    } = update.payload
    else {
        panic!("expected reverted settings replacement patch");
    };
    assert_eq!(runtime.configured, initial_settings);
    assert_eq!(
        runtime.effective_listener,
        Some(crate::EffectiveListenerSettings::from_settings(
            &initial_settings
        ))
    );
    assert_eq!(
        runtime.transport_application,
        crate::ClientSettingsApplicationState::Applying
    );

    service.shutdown().await.expect("shutdown");
    drop(service);
    fs::remove_dir_all(root).expect("remove test root");
}

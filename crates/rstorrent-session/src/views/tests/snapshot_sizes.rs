//! JSON byte accounting for large Android direct-view snapshots.

use std::net::{Ipv6Addr, SocketAddr};

use rstorrent_engine::peer::PeerSources;
use rstorrent_engine::swarm::ConnectionId;
use rstorrent_engine::{
    PeerConnectionDirection, PeerConnectionLifecycle, PeerConnectionObservation,
    PeerConnectionRole, PeerContentActivity, PeerRequestWindowPhase, PeerTransport,
    PeerUploadActivity, PeerUploadGrant,
};
use rstorrent_protocol::metainfo::{Metainfo, MetainfoFile, MetainfoMode};

use super::super::contract::MAX_SUBSCRIPTION_QUEUE_BYTES;
use super::support::*;
use crate::file_views::FileProgressModel;
use crate::{
    CatalogPageRequest, LibraryMediaQuery, MediaFileAvailability, StorageRootAvailability,
    StorageRootSnapshot, TorrentLifetimeView,
};

const FILE_ROWS: u32 = 1_024;
const CONNECTED_PEERS: u16 = 500;
const REGISTRY_ROWS: u16 = 1_000;
const SWARM_ROWS: u16 = 2_000;
const LIBRARY_ITEMS: u32 = 100;

#[tokio::test]
async fn large_direct_snapshots_fit_the_json_queue_ceiling() {
    let torrents_500 = torrent_list_bytes(500).await;
    let torrents_2000 = torrent_list_bytes(2_000).await;

    let mut durable = snapshot(70_000, FILE_ROWS);
    let torrent_id = durable.torrents[0].torrent_id.clone();
    let torrent_selector = ViewSelector::Torrent {
        torrent_id: torrent_id.clone(),
    };
    let catalog = catalog_metainfo(FILE_ROWS);
    let torrent = &mut durable.torrents[0];
    torrent.selectable_file_count = FILE_ROWS;
    torrent.selected_file_count = FILE_ROWS;
    torrent.selectable_file_bytes = catalog.total_length.to_string();
    torrent.selected_file_bytes = catalog.total_length.to_string();
    torrent.verified_piece_count = 50;
    let verified_pieces = (0..50).collect::<Vec<_>>();
    let hub = test_hub(&durable);
    let files = FileProgressModel::new_with_media(
        &catalog,
        &[],
        &verified_pieces,
        Some("/storage/emulated/0/Download".to_owned()),
        MediaFileAvailability::Available,
    )
    .expect("file and media catalog");
    let mut state = durable_torrent(&catalog.name, &files);
    state.verified = vec![IndexRange {
        start: 0,
        end_exclusive: 50,
    }];
    hub.replace_durable(&durable, &BTreeMap::from([(torrent_id.clone(), state)]))
        .expect("install file and media catalog");
    install_peers(&hub, &torrent_id);

    let files = snapshot_bytes(
        &hub,
        torrent_selector.clone(),
        ViewProjection::Files,
        Some(FILE_ROWS),
        FILE_ROWS as usize,
    )
    .await;
    let peers = snapshot_bytes(
        &hub,
        torrent_selector.clone(),
        ViewProjection::Peers,
        None,
        usize::from(CONNECTED_PEERS),
    )
    .await;
    let swarm = snapshot_bytes(
        &hub,
        torrent_selector,
        ViewProjection::Swarm,
        None,
        usize::from(SWARM_ROWS),
    )
    .await;
    let library = snapshot_bytes(
        &hub,
        ViewSelector::Library {
            query: LibraryMediaQuery::default(),
        },
        ViewProjection::LibraryMedia,
        Some(LIBRARY_ITEMS),
        LIBRARY_ITEMS as usize,
    )
    .await;

    assert_eq!(
        [torrents_500, torrents_2000, files, peers, swarm, library],
        [667_745, 2_661_245, 351_149, 764_248, 1_183_055, 57_423]
    );
}

fn test_hub(snapshot: &ServiceSnapshot) -> ViewHub {
    let hub = ViewHub::new(snapshot).expect("hub");
    // Use the full epoch width and keep the measured envelope deterministic.
    hub.inner.lock().expect("hub state").epoch = u64::MAX;
    hub
}

async fn snapshot_bytes(
    hub: &ViewHub,
    selector: ViewSelector,
    projection: ViewProjection,
    page_limit: Option<u32>,
    expected_rows: usize,
) -> usize {
    let subscription = hub
        .subscribe(SubscriptionSpec {
            selector,
            projection,
            delivery: DeliveryPolicy {
                min_interval_millis: 0,
                max_queue_bytes: MAX_SUBSCRIPTION_QUEUE_BYTES,
            },
            diagnostics: None,
            catalog_page: page_limit.map(|limit| CatalogPageRequest { offset: 0, limit }),
        })
        .unwrap_or_else(|error| panic!("{projection:?} ({expected_rows} rows): {error}"));
    let queued = subscription.stats().expect("snapshot queue stats");
    let update = subscription.next_update().await.expect("snapshot update");
    let rows = match &update.payload {
        ViewUpdatePayload::Snapshot { snapshot } => match snapshot {
            ViewSnapshot::TorrentList { torrents, .. } => torrents.len(),
            ViewSnapshot::Files { files, .. } => files.len(),
            ViewSnapshot::Peers { peers, .. } => peers.len(),
            ViewSnapshot::Swarm { peers, .. } => peers.len(),
            ViewSnapshot::LibraryMedia { items, .. } => items.len(),
            _ => panic!("unexpected snapshot for {projection:?}"),
        },
        _ => panic!("expected snapshot update for {projection:?}"),
    };
    assert_eq!(rows, expected_rows, "{projection:?} snapshot rows");
    let bytes = serde_json::to_vec(&update)
        .expect("serialize snapshot update")
        .len();
    assert_eq!(queued.queued_bytes, bytes);
    assert_eq!(queued.queue_high_water, bytes);
    assert!(bytes <= MAX_SUBSCRIPTION_QUEUE_BYTES as usize);
    println!("{projection:?} ({rows} rows): {bytes} / {MAX_SUBSCRIPTION_QUEUE_BYTES} JSON bytes");
    bytes
}

async fn torrent_list_bytes(rows: usize) -> usize {
    let mut durable = snapshot(70_000, 1);
    durable.storage.default_root = Some("downloads".to_owned());
    durable.storage.roots.push(StorageRootSnapshot {
        root_id: "downloads".to_owned(),
        label: "Downloads".to_owned(),
        display_path: Some("/storage/emulated/0/Download".to_owned()),
        availability: StorageRootAvailability::Available,
    });
    let template = durable.torrents.pop().expect("torrent template");
    let files = FileProgressModel::new(&catalog_metainfo(1), &[], &[], None).expect("file layout");
    let mut states = BTreeMap::new();
    for index in 0..rows {
        let mut torrent = template.clone();
        torrent.torrent_id = format!("t1-{index:032x}");
        torrent.protocol_identities.v1 = Some(format!("{index:040x}"));
        torrent.selectable_file_count = 1;
        torrent.selected_file_count = 1;
        torrent.selectable_file_bytes = files.total_length().to_string();
        torrent.selected_file_bytes = torrent.selectable_file_bytes.clone();
        let name = format!("Synthetic Documentary Collection {index:04} - Restored Edition 1080p");
        states.insert(torrent.torrent_id.clone(), durable_torrent(&name, &files));
        durable.torrents.push(torrent);
    }
    let hub = test_hub(&durable);
    hub.replace_durable(&durable, &states)
        .expect("install torrents");
    snapshot_bytes(
        &hub,
        ViewSelector::TorrentList,
        ViewProjection::Summary,
        None,
        rows,
    )
    .await
}

fn catalog_metainfo(rows: u32) -> Metainfo {
    const FILE_BYTES: u32 = 1024 * 1024;
    let name = "Synthetic Documentary Collection - Restored Edition".to_owned();
    let files = (0..rows)
        .map(|index| {
            let filename = if index < LIBRARY_ITEMS {
                format!(
                    "Documentary Collection S01E{:02} - Restored Feature.mkv",
                    index + 1
                )
            } else {
                format!("Production Notes and Reference Material {index:04}.txt")
            };
            MetainfoFile {
                path: vec![
                    "Volume 01 - Restored Features and Extras".to_owned(),
                    filename,
                ],
                length: u64::from(FILE_BYTES),
                offset: u64::from(index) * u64::from(FILE_BYTES),
                padding: false,
            }
        })
        .collect();
    Metainfo {
        info_hash: [7; 20],
        piece_hashes: vec![[8; 20]; rows as usize],
        piece_length: FILE_BYTES,
        total_length: u64::from(rows) * u64::from(FILE_BYTES),
        name,
        private: false,
        mode: MetainfoMode::MultiFile,
        files,
    }
}

fn durable_torrent(name: &str, files: &FileProgressModel) -> DurableTorrentViewState {
    DurableTorrentViewState {
        display_name: Some(name.to_owned()),
        source_display_name: None,
        source_size_bytes: None,
        private_torrent: false,
        checking_generation: None,
        verified: Vec::new(),
        files: Some(files.clone()),
        eta_geometry: None,
        trackers: TrackerViewModel::default(),
        total_size: files.total_length(),
        lifetime: TorrentLifetimeView {
            uploaded_payload_bytes: "1610612736".to_owned(),
            downloaded_payload_bytes: "1073741824".to_owned(),
            active_seconds: "7200".to_owned(),
            finished_seconds: "3600".to_owned(),
            seeding_seconds: "3300".to_owned(),
            share_ratio_hundredths: Some("150".to_owned()),
        },
        seeding: Default::default(),
    }
}

fn install_peers(hub: &ViewHub, torrent_id: &str) {
    let mut registry = PeerRegistry::new(PeerRegistryConfig {
        max_records: usize::from(REGISTRY_ROWS),
        ..PeerRegistryConfig::default()
    })
    .expect("swarm registry");
    let mut connections = Vec::new();
    let observed = Duration::from_secs(30);
    let mut sources = PeerSources::from_source(PeerSource::Tracker);
    sources.insert(PeerSource::Dht);
    let local_endpoint = "[2001:db8:10:20:30:40:50:60]:6881"
        .parse()
        .expect("local address");
    for index in 1..=REGISTRY_ROWS {
        let endpoint = PeerEndpoint::new(peer_address(index)).expect("peer address");
        let found = registry
            .observe(
                PeerObservation::dialable(endpoint, PeerSource::Tracker),
                observed,
            )
            .expect("tracker candidate");
        registry
            .observe(
                PeerObservation::dialable(endpoint, PeerSource::Dht),
                observed,
            )
            .expect("DHT candidate");
        if index <= CONNECTED_PEERS {
            connections.push(PeerConnectionObservation {
                connection_id: ConnectionId::new(u64::from(index)).expect("connection ID"),
                record_id: Some(found.record_id),
                endpoint: endpoint.address(),
                local_endpoint: Some(local_endpoint),
                sources,
                direction: PeerConnectionDirection::Outgoing,
                transport: PeerTransport::Utp,
                lifecycle: PeerConnectionLifecycle::Connected,
                role: PeerConnectionRole::Content,
                started_at: Duration::from_secs(1),
                lifecycle_changed_at: Duration::from_secs(2),
                peer_id: Some(
                    format!("-qB5200-{index:012}")
                        .into_bytes()
                        .try_into()
                        .expect("peer ID"),
                ),
                supports_extensions: Some(true),
                supports_ut_metadata: Some(true),
                mse_method: None,
                content: Some(PeerContentActivity {
                    choking: false,
                    wanted_piece_count: 1_024,
                    pending_requests: 12,
                    target_requests: 16,
                    queued_payload_bytes: 196_608,
                    useful_payload_bytes: 67_108_864,
                    observed_payload_rate: 1_048_576,
                    connected_age: Duration::from_secs(28),
                    last_useful_age: Some(Duration::from_millis(120)),
                    last_payload_age: Some(Duration::from_millis(100)),
                    request_timeout: Duration::from_secs(5),
                    oldest_request_age: Some(Duration::from_millis(180)),
                    request_window_phase: PeerRequestWindowPhase::Steady,
                }),
                upload: Some(PeerUploadActivity {
                    interested: true,
                    grant: PeerUploadGrant::Regular,
                    queued_requests: 8,
                    queued_bytes: 131_072,
                    read_active: true,
                    writer_bytes: 16_384,
                    payload_bytes: 16_777_216,
                    payload_rate: 262_144,
                }),
                close_reason: None,
            });
        }
    }
    hub.record_peer_connections(torrent_id, observed, &connections)
        .expect("peer connections");
    let swarm = registry.snapshot(PeerSelectionContext { now: observed });
    hub.record_peer_registry_state(torrent_id, true, &swarm)
        .expect("swarm rows");

    // The runtime accepts 1,000 registry rows. Expand only the test projection
    // to measure queue sizing at the requested 2,000-row stress point.
    let mut state = hub.inner.lock().expect("hub state");
    let swarm = &mut state.torrents.get_mut(torrent_id).expect("torrent").swarm;
    let additional = swarm
        .peers
        .values()
        .cloned()
        .zip((REGISTRY_ROWS + 1)..=SWARM_ROWS)
        .map(|(mut peer, index)| {
            peer.peer_record_id = index.to_string();
            peer.endpoint = peer_address(index).to_string();
            (peer.peer_record_id.clone(), peer)
        })
        .collect::<Vec<_>>();
    swarm.peers.extend(additional);
    swarm.maximum_records = u32::from(SWARM_ROWS);
    swarm.counts.total = u32::from(SWARM_ROWS);
    swarm.counts.eligible = u32::from(SWARM_ROWS);
}

fn peer_address(index: u16) -> SocketAddr {
    let address = Ipv6Addr::new(0x2001, 0xdb8, 0x1234, 0x5678, 0x9abc, 0xdef0, 0x1234, index);
    SocketAddr::from((address, 51_413))
}

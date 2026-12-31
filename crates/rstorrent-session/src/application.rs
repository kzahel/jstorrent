use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rstorrent_engine::dht::{DhtConfig, DhtError};
use rstorrent_engine::{
    ActiveFileError, ApplicationNetworkPrerequisite, ContentShape,
    DEFAULT_INCOMING_HANDSHAKE_TIMEOUT, DEFAULT_INCOMING_INACTIVITY_TIMEOUT,
    DEFAULT_INCOMING_KEEPALIVE_INTERVAL, DEFAULT_INCOMING_NO_REQUEST_TIMEOUT,
    DEFAULT_INCOMING_PEER_ACTIVITY_TIMEOUT, DEFAULT_PEER_ID, DEFAULT_STORAGE_FILE_LIMIT,
    DEFAULT_UPLOAD_READ_JOBS, DirectContentLayout, DiscoveryAdvertisementRegistration,
    DownloadCheckpointSink, DownloadControl, DownloadError, DownloadResourceLimits,
    ExternalMagnetMetadataDownloadConfig, FileSelectionUpdate, IncomingPeerError,
    IncomingPeerServiceSnapshot, NetworkConfig, NetworkPolicy, NetworkPrerequisiteHandle,
    NetworkPrerequisiteSnapshot, PeerTransportPolicy, PlatformStorageClient,
    PlatformStorageFailureKind, PlatformStorageSpec, ResumableMagnetDownloadConfig,
    ResumableMetainfoDownloadConfig, ResumeValidationIntent, SelectiveStorageError,
    SessionDownloadResourceSnapshot, SessionDownloadResources, SessionSocketError, SessionUdpError,
    StorageFileKey, StorageFileLocator, StorageFilePool, StorageFilePoolSnapshot,
    StorageFileReference, StorageFileRole, StorageObjectKind, TorrentId, TorrentIdentityContext,
    TorrentPrivacy, TrackerConfig, TrackerEndpoint, TrackerSource, TrackerTransport,
    VerifiedFileError, VerifiedFileReader, download_magnet_metadata_with_external_discovery,
    resume_magnet_with_control, resume_metainfo_with_control, torrent_storage_paths,
};
use rstorrent_protocol::content::{TorrentContent, TorrentContentProjection};
use rstorrent_protocol::identity::{InfoHashes, SwarmKey};
use rstorrent_protocol::magnet::{MAX_TRACKER_URL_LENGTH, Magnet, UdpTrackerUrl};
use rstorrent_protocol::metainfo::{
    BEP9_METAINFO_LIMITS, DURABLE_METAINFO_LIMITS, Metainfo, MetainfoError,
};
use rstorrent_protocol::storage_layout::{ContentLayout, FileSelection};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::accounting::{AccountingActivity, TorrentAccountingOwner};
use crate::auto_manager::{
    AdmissionAction, TorrentAdmissionKind, TorrentAdmissionState, TorrentAdmissionType,
    TorrentAutoManager,
};
use crate::control::{
    AddTorrentBytesRequest, AddTorrentDisposition, Command, CommandResult, ErrorCode, FilePriority,
    RemovalDataPolicy, RemovalState, RequestEnvelope, ResponseEnvelope, ResponseOutcome,
    StorageState, TorrentState, parse_revision, validate_request,
};
use crate::diagnostics::{DiagnosticSeverity, category};
use crate::download_manifest::{DownloadManifestQueue, DownloadManifestWriter};
use crate::file_views::FileProgressModel;
use crate::have::HaveState;
use crate::incoming_seeding::{IncomingSeedingError, SeedReconcileOutcome};
use crate::media::{
    MediaCapabilities, MediaFileAvailability, MediaOriginError, MediaRegistryError,
    MediaResolveError, MediaUrlResponse, VerifiedMediaSource,
};
use crate::product_state::ProductStateOwner;
use crate::seed_policy::{
    AUTO_MANAGE_INTERVAL_SECONDS, HARD_ACTIVE_TORRENT_LIMIT, InactivityState, SeedGoalInput,
    SeedGoalLimits, SeedRankInput, SeedStopLimits, SeedStopReason, assess_seed_goals,
    rate_is_inactive, seed_rank, seed_stop_reached,
};
use crate::session_network::{SessionNetworkConfig, SessionNetworkError, SessionNetworkRuntime};
use crate::settings::{StorageRootSnapshot, TorrentTransferLimits};
use crate::shutdown::{CleanupCutoff, ShutdownOptions, ShutdownProgress};
use crate::speed::{PreparedSpeedHistory, SessionSpeedRecorder, SpeedHistoryRuntime};
use crate::store::{
    ConfiguredStorageRoot, RemovalRecord, ResumeRecord, SessionStore, StorageRootLocation,
    StoreError, StoredStorageRoot, StoredTracker, StoredTrackerSource, StoredTrackerTransport,
    prepare_torrent_bytes,
};
use crate::torrent_runtime::{ActiveDownload, TorrentRuntime};
use crate::tracker_views::TrackerViewModel;

mod store_checkpoint;
mod torrent_list;
mod view_activity;

#[cfg(test)]
mod tests;

use store_checkpoint::StoreCheckpointSink;
use view_activity::ViewActivitySink;

fn parse_durable_metainfo(raw_info: &[u8]) -> Result<Metainfo, MetainfoError> {
    Metainfo::from_info_bytes_with_limits(raw_info, DURABLE_METAINFO_LIMITS)
}

fn parse_peer_metainfo(raw_info: &[u8]) -> Result<Metainfo, MetainfoError> {
    Metainfo::from_info_bytes_with_limits(raw_info, BEP9_METAINFO_LIMITS)
}

pub(crate) fn parse_resume_content(resume: &ResumeRecord) -> Result<TorrentContent, MetainfoError> {
    match (resume.info_hashes.v1_hash(), resume.info_hashes.v2_hash()) {
        (Some(_), None) => resume
            .raw_info
            .as_deref()
            .ok_or(MetainfoError::Unsupported("missing durable v1 info"))
            .and_then(parse_durable_metainfo)
            .map(TorrentContent::from_v1_metainfo),
        (None, Some(_)) => {
            if let Some(source) = resume.metainfo_source.as_deref() {
                let projection = TorrentContentProjection::from_bytes_with_limits(
                    source,
                    DURABLE_METAINFO_LIMITS,
                )?;
                if resume.raw_info.as_deref() != Some(&source[projection.info_span.clone()]) {
                    return Err(MetainfoError::Unsupported(
                        "stored v2 info does not match complete source",
                    ));
                }
                Ok(projection.content)
            } else {
                let raw_info = resume
                    .raw_info
                    .as_deref()
                    .ok_or(MetainfoError::Unsupported("missing durable v2 info"))?;
                TorrentContent::from_v2_info_bytes_with_limits(raw_info, DURABLE_METAINFO_LIMITS)
                    .map(|runtime| runtime.content)
            }
        }
        (Some(_), Some(_)) => {
            if let Some(source) = resume.metainfo_source.as_deref() {
                let projection = TorrentContentProjection::from_bytes_with_limits(
                    source,
                    DURABLE_METAINFO_LIMITS,
                )?;
                if resume.raw_info.as_deref() != Some(&source[projection.info_span.clone()]) {
                    return Err(MetainfoError::Unsupported(
                        "stored hybrid info does not match complete source",
                    ));
                }
                Ok(projection.content)
            } else {
                let raw_info = resume
                    .raw_info
                    .as_deref()
                    .ok_or(MetainfoError::Unsupported("missing durable hybrid info"))?;
                TorrentContent::from_hybrid_info_bytes_with_limits(
                    raw_info,
                    DURABLE_METAINFO_LIMITS,
                )
                .map(|runtime| runtime.content)
            }
        }
        (None, None) => Err(MetainfoError::Unsupported("missing torrent identity")),
    }
}

fn runtime_identity(
    torrent_id: TorrentId,
    info_hashes: InfoHashes,
) -> Result<TorrentIdentityContext, ApplicationError> {
    let swarm_key = match (info_hashes.v1_hash(), info_hashes.v2_hash()) {
        (Some(v1), None) => SwarmKey::V1(v1),
        (None, Some(v2)) => v2.swarm_key(),
        (Some(v1), Some(_)) => SwarmKey::V1(v1),
        (None, None) => {
            return Err(ApplicationError::Configuration(format!(
                "torrent {torrent_id} has no runtime identity"
            )));
        }
    };
    TorrentIdentityContext::new(torrent_id, info_hashes, swarm_key)
        .map_err(|error| ApplicationError::Configuration(error.to_string()))
}

fn magnet_runtime_identity(
    identity: TorrentIdentityContext,
    source: &str,
) -> Result<TorrentIdentityContext, ApplicationError> {
    let magnet = Magnet::parse(source)
        .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
    TorrentIdentityContext::new(
        identity.torrent_id(),
        identity.info_hashes(),
        magnet.identity.swarm_key(),
    )
    .map_err(|error| ApplicationError::Configuration(error.to_string()))
}

fn media_reader_unavailable_reason(error: &VerifiedFileError) -> MediaFileAvailability {
    match error {
        VerifiedFileError::InvalidFileIndex(_) => MediaFileAvailability::InvalidFile,
        VerifiedFileError::PaddingFile(_) => MediaFileAvailability::Padding,
        VerifiedFileError::UnverifiedFile(_) | VerifiedFileError::InvalidHaveLength { .. } => {
            MediaFileAvailability::Unverified
        }
        VerifiedFileError::UnexpectedArtifact(_)
        | VerifiedFileError::InvalidPlatformContentRoot
        | VerifiedFileError::ReadOwnerClosed
        | VerifiedFileError::Storage { .. }
        | VerifiedFileError::Io { .. } => MediaFileAvailability::StorageUnavailable,
        VerifiedFileError::InvalidRange { .. }
        | VerifiedFileError::ReadTooLarge { .. }
        | VerifiedFileError::ArithmeticOverflow
        | VerifiedFileError::Layout(_)
        | VerifiedFileError::ArtifactLayout(_)
        | VerifiedFileError::StoragePlan(_)
        | VerifiedFileError::TaskJoin(_) => MediaFileAvailability::Incomplete,
    }
}

fn active_media_reader_unavailable_reason(error: &ActiveFileError) -> MediaFileAvailability {
    match error {
        ActiveFileError::InvalidFileIndex(_) => MediaFileAvailability::InvalidFile,
        ActiveFileError::PaddingFile(_) => MediaFileAvailability::Padding,
        ActiveFileError::UnselectedFile(_) => MediaFileAvailability::Unverified,
        ActiveFileError::Closed | ActiveFileError::Unavailable | ActiveFileError::Storage(_) => {
            MediaFileAvailability::StorageUnavailable
        }
        ActiveFileError::InvalidRange { .. }
        | ActiveFileError::ReadTooLarge { .. }
        | ActiveFileError::ArithmeticOverflow => MediaFileAvailability::Incomplete,
    }
}

fn operational_trackers(
    trackers: &[StoredTracker],
) -> Result<Vec<TrackerConfig>, ApplicationError> {
    trackers
        .iter()
        .filter_map(|tracker| {
            if tracker.url.len() > MAX_TRACKER_URL_LENGTH
                || !tracker.url.is_ascii()
                || tracker
                    .url
                    .bytes()
                    .any(|byte| byte.is_ascii_control() || byte == b' ')
                || tracker.url.contains('#')
            {
                return None;
            }
            let endpoint = match tracker.transport {
                StoredTrackerTransport::Udp => {
                    TrackerEndpoint::Udp(UdpTrackerUrl::from_metainfo_url(&tracker.url)?)
                }
                StoredTrackerTransport::Http | StoredTrackerTransport::Https => {
                    TrackerEndpoint::from_http_url(&tracker.url)?
                }
            };
            if !matches!(
                (tracker.transport, endpoint.transport()),
                (StoredTrackerTransport::Udp, TrackerTransport::Udp)
                    | (StoredTrackerTransport::Http, TrackerTransport::Http)
                    | (StoredTrackerTransport::Https, TrackerTransport::Https)
            ) {
                return None;
            }
            Ok(TrackerConfig {
                url: tracker.url.clone(),
                endpoint,
                tier: tracker.tier,
                position: tracker.position,
                source: match tracker.source {
                    StoredTrackerSource::Magnet => TrackerSource::Magnet,
                    StoredTrackerSource::Metainfo => TrackerSource::Metainfo,
                },
            })
            .into()
        })
        .collect()
}

fn allocate_application_peer_id() -> Result<[u8; 20], ApplicationError> {
    let mut peer_id = DEFAULT_PEER_ID;
    getrandom::fill(&mut peer_id[8..])
        .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
    Ok(peer_id)
}

fn prerequisite_view(
    prerequisite: ApplicationNetworkPrerequisite,
) -> crate::ApplicationNetworkPrerequisiteView {
    match prerequisite {
        ApplicationNetworkPrerequisite::Allowed => {
            crate::ApplicationNetworkPrerequisiteView::Allowed
        }
        ApplicationNetworkPrerequisite::WaitingForUnmeteredNetwork => {
            crate::ApplicationNetworkPrerequisiteView::WaitingForUnmeteredNetwork
        }
    }
}

fn application_network_runtime_view(
    requested: NetworkPrerequisiteSnapshot,
    effective: NetworkPrerequisiteSnapshot,
    state: crate::ApplicationNetworkRuntimeState,
    degraded_detail: Option<String>,
) -> crate::ApplicationNetworkRuntimeView {
    crate::ApplicationNetworkRuntimeView {
        requested_generation: requested.generation.to_string(),
        requested_prerequisite: prerequisite_view(requested.prerequisite),
        effective_generation: effective.generation.to_string(),
        effective_prerequisite: prerequisite_view(effective.prerequisite),
        state,
        degraded_detail,
    }
}
use crate::views::{
    DhtInspectionView, DurableTorrentViewState, ProgressInputs, SubscriptionError,
    SubscriptionSpec, TorrentEtaRuntime, VIEW_SET_REAPER_INTERVAL_MILLIS, ViewHub,
    ViewSetLeaseReaper, ViewSubscription, ranges_from_pieces,
};
use crate::{
    OpenViewSetRequest, OpenViewSetResponse, UpdateViewSetRequest, ViewSet, ViewSetError,
    ViewSetOwner,
};

fn torrent_wants_discovery(torrent: &crate::control::TorrentSnapshot) -> bool {
    torrent.desired_running && !torrent.archived && torrent.removal_state.is_none()
}

#[derive(Clone, Debug)]
pub struct ApplicationConfig {
    pub persistence: ApplicationPersistence,
    pub profile_id: String,
    pub storage_roots: Vec<ConfiguredStorageRoot>,
    pub path_root_startup_policy: PathRootStartupPolicy,
    /// Optional caller-owned directory for path-backed selective part files.
    /// Platform-capability roots retain their adapter-owned part placement.
    pub path_part_directory: Option<PathBuf>,
    pub network: NetworkConfig,
    pub initial_network_prerequisite: ApplicationNetworkPrerequisite,
    pub initial_client_settings: crate::ClientSettings,
    /// Desktop applies the quiet network defaults (incoming listener and port
    /// mapping off) once per profile before starting sockets.
    pub reset_unconfirmed_network_features: bool,
    /// An older desktop build already applied the quiet network defaults and
    /// recorded that outside the catalog; record it without changing settings.
    pub legacy_network_defaults_applied: bool,
    /// Keep DHT dormant for an idle desktop library, independently of preference.
    pub defer_idle_dht: bool,
    pub peer_transport_policy: PeerTransportPolicy,
    pub download_resource_limits: DownloadResourceLimits,
    /// Maximum number of payload descriptors retained by this platform.
    pub storage_file_limit: usize,
    /// Optional platform ceiling applied after the persisted configured limit.
    pub active_download_cap: Option<u16>,
    pub dht: DhtConfig,
    pub upload_read_jobs: usize,
    pub incoming_handshake_timeout: Duration,
    pub incoming_peer_activity_timeout: Duration,
    pub incoming_keepalive_interval: Duration,
    pub incoming_no_request_timeout: Duration,
    pub incoming_inactivity_timeout: Duration,
    pub view_set_lease: Duration,
    pub view_set_reaper_interval: Duration,
    #[doc(hidden)]
    pub peer_budget_max_open_files_for_testing: Option<usize>,
    #[doc(hidden)]
    pub storage_write_delay_for_testing: Duration,
    #[doc(hidden)]
    pub storage_hash_delay_for_testing: Duration,
    #[doc(hidden)]
    pub storage_write_concurrency_for_testing: usize,
    #[doc(hidden)]
    pub storage_hash_concurrency_for_testing: usize,
    #[doc(hidden)]
    pub checkpoint_sync_delay_for_testing: Duration,
    #[doc(hidden)]
    pub checkpoint_commit_delay_for_testing: Duration,
    #[doc(hidden)]
    pub checkpoint_stage_trace_for_testing: bool,
    #[doc(hidden)]
    pub platform_storage_client: Option<PlatformStorageClient>,
    /// Optional platform-owned installation product state. Headless and
    /// stateless configurations omit this owner.
    pub product_state: Option<ProductStateOwner>,
    /// What the host reports about itself in the API hello.
    pub product: Option<ProductIdentity>,
}

/// Host product facts that do not depend on the profile. The service adds
/// the profile ID and location when it reports them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProductIdentity {
    /// `desktop`, `headless`, `android`, `crostini` or `gateway`.
    pub kind: String,
    pub version: String,
    pub build_id: String,
    pub target: String,
    pub identifier: Option<String>,
}

impl ProductIdentity {
    /// Identity with the source build ID and target this binary was built with.
    pub fn for_this_build(kind: &str, version: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            version: version.to_owned(),
            build_id: source_build_id().to_owned(),
            target: build_target(),
            identifier: None,
        }
    }
}

/// Target triple of the supported release toolchains for this OS.
fn build_target() -> String {
    let arch = std::env::consts::ARCH;
    match std::env::consts::OS {
        "macos" => format!("{arch}-apple-darwin"),
        "windows" => format!("{arch}-pc-windows-msvc"),
        "android" => format!("{arch}-linux-android"),
        "linux" => format!("{arch}-unknown-linux-gnu"),
        os => format!("{arch}-{os}"),
    }
}

/// Source commit set by release pipelines, or `development` for local builds.
pub fn source_build_id() -> &'static str {
    option_env!("RSTORRENT_BUILD_ID").unwrap_or("development")
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ApplicationPersistence {
    Durable { profile_root: PathBuf },
    Ephemeral,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PathRootStartupPolicy {
    CreateMissing,
    PreserveUnavailable,
}

impl ApplicationPersistence {
    pub fn durable_profile_root(&self) -> Option<&Path> {
        match self {
            Self::Durable { profile_root } => Some(profile_root),
            Self::Ephemeral => None,
        }
    }

    fn diagnostic_name(&self) -> &'static str {
        match self {
            Self::Durable { .. } => "durable",
            Self::Ephemeral => "ephemeral",
        }
    }
}

impl ApplicationConfig {
    pub fn new(
        profile_root: PathBuf,
        profile_id: String,
        storage_roots: Vec<ConfiguredStorageRoot>,
        network: NetworkConfig,
    ) -> Self {
        Self::with_persistence(
            ApplicationPersistence::Durable { profile_root },
            profile_id,
            storage_roots,
            network,
        )
    }

    pub fn ephemeral(
        profile_id: String,
        storage_roots: Vec<ConfiguredStorageRoot>,
        network: NetworkConfig,
    ) -> Self {
        Self::with_persistence(
            ApplicationPersistence::Ephemeral,
            profile_id,
            storage_roots,
            network,
        )
    }

    fn with_persistence(
        persistence: ApplicationPersistence,
        profile_id: String,
        storage_roots: Vec<ConfiguredStorageRoot>,
        network: NetworkConfig,
    ) -> Self {
        let dht = DhtConfig::for_network(network.policy);
        Self {
            persistence,
            profile_id,
            storage_roots,
            path_root_startup_policy: PathRootStartupPolicy::CreateMissing,
            path_part_directory: None,
            network,
            initial_network_prerequisite: ApplicationNetworkPrerequisite::Allowed,
            initial_client_settings: crate::ClientSettings::default(),
            reset_unconfirmed_network_features: false,
            legacy_network_defaults_applied: false,
            defer_idle_dht: false,
            peer_transport_policy: PeerTransportPolicy::PreferUtp,
            download_resource_limits: DownloadResourceLimits::DESKTOP,
            storage_file_limit: DEFAULT_STORAGE_FILE_LIMIT,
            active_download_cap: None,
            dht,
            upload_read_jobs: DEFAULT_UPLOAD_READ_JOBS,
            incoming_handshake_timeout: DEFAULT_INCOMING_HANDSHAKE_TIMEOUT,
            incoming_peer_activity_timeout: DEFAULT_INCOMING_PEER_ACTIVITY_TIMEOUT,
            incoming_keepalive_interval: DEFAULT_INCOMING_KEEPALIVE_INTERVAL,
            incoming_no_request_timeout: DEFAULT_INCOMING_NO_REQUEST_TIMEOUT,
            incoming_inactivity_timeout: DEFAULT_INCOMING_INACTIVITY_TIMEOUT,
            view_set_lease: Duration::from_millis(crate::views::VIEW_SET_LEASE_MILLIS),
            view_set_reaper_interval: Duration::from_millis(VIEW_SET_REAPER_INTERVAL_MILLIS),
            peer_budget_max_open_files_for_testing: None,
            storage_write_delay_for_testing: Duration::ZERO,
            storage_hash_delay_for_testing: Duration::ZERO,
            storage_write_concurrency_for_testing: 4,
            storage_hash_concurrency_for_testing: 4,
            checkpoint_sync_delay_for_testing: Duration::ZERO,
            checkpoint_commit_delay_for_testing: Duration::ZERO,
            checkpoint_stage_trace_for_testing: false,
            platform_storage_client: None,
            product_state: None,
            product: None,
        }
    }

    pub fn with_product(mut self, product: ProductIdentity) -> Self {
        self.product = Some(product);
        self
    }

    pub fn durable_profile_root(&self) -> Option<&Path> {
        self.persistence.durable_profile_root()
    }

    pub fn with_fresh_profile_defaults(mut self) -> Self {
        self.initial_client_settings = match self.network.policy {
            NetworkPolicy::Online => crate::ClientSettings::fresh_profile_default(),
            NetworkPolicy::LoopbackOnly => crate::ClientSettings {
                listener: crate::ListenerPolicy::AutomaticLoopback,
                ..crate::ClientSettings::default()
            },
            NetworkPolicy::Offline => crate::ClientSettings::default(),
        };
        self
    }

    pub fn with_path_root_startup_policy(mut self, policy: PathRootStartupPolicy) -> Self {
        self.path_root_startup_policy = policy;
        self
    }

    pub fn with_path_part_directory(mut self, directory: PathBuf) -> Self {
        self.path_part_directory = Some(directory);
        self
    }

    pub const fn with_initial_network_prerequisite(
        mut self,
        prerequisite: ApplicationNetworkPrerequisite,
    ) -> Self {
        self.initial_network_prerequisite = prerequisite;
        self
    }
}

#[derive(Debug)]
enum ApplicationTaskReport {
    Metadata,
    Download,
}

enum ResumableDownloadConfig {
    Magnet(ResumableMagnetDownloadConfig),
    Metainfo(ResumableMetainfoDownloadConfig),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlatformRemovalPath {
    pub components: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlatformRemovalPlan {
    pub operation_id: String,
    pub torrent_id: String,
    pub storage_root: String,
    pub name: String,
    pub tree: bool,
    pub files: Vec<PlatformRemovalPath>,
    pub directories: Vec<PlatformRemovalPath>,
    /// Exact PlaysVideo sidecar names to delete: beside a single file, or
    /// inside the content directory of a tree, before pruning directories.
    pub download_manifests: Vec<String>,
}

/// Result of stopping use of a platform storage root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlatformStorageDetach {
    /// The catalog row was deleted because no torrent referenced it.
    pub removed: bool,
    /// Torrents bound to the root, now awaiting storage.
    pub affected_torrent_ids: Vec<String>,
    pub default_root: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlatformFilePlan {
    pub torrent_id: String,
    pub storage_root: String,
    pub components: Vec<String>,
    pub length: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompletedMediaCapability {
    pub token: String,
    pub length: u64,
}

#[derive(Debug)]
pub struct ApplicationService {
    pub(crate) host_updates: Option<Arc<dyn crate::HostUpdateControl>>,
    reset_config: ApplicationConfig,
    reset_incomplete: bool,
    store: Arc<Mutex<SessionStore>>,
    storage_roots: Arc<BTreeMap<String, StorageRootLocation>>,
    network: NetworkConfig,
    network_prerequisite: NetworkPrerequisiteHandle,
    effective_network_prerequisite: NetworkPrerequisiteSnapshot,
    session_network_config: SessionNetworkConfig,
    download_resource_limits: DownloadResourceLimits,
    session_download_resources: SessionDownloadResources,
    active_download_cap: Option<u16>,
    storage_write_delay_for_testing: Duration,
    storage_hash_delay_for_testing: Duration,
    storage_write_concurrency_for_testing: usize,
    storage_hash_concurrency_for_testing: usize,
    checkpoint_sync_delay_for_testing: Duration,
    checkpoint_commit_delay_for_testing: Duration,
    checkpoint_stage_trace_for_testing: bool,
    storage_file_pool: StorageFilePool,
    path_part_directory: Option<PathBuf>,
    media: MediaCapabilities,
    healthy_platform_roots: BTreeSet<String>,
    session_network: Option<SessionNetworkRuntime>,
    torrent_runtimes: BTreeMap<String, TorrentRuntime>,
    next_torrent_generation: u64,
    speed_recorder: Arc<SessionSpeedRecorder>,
    speed_history: Option<SpeedHistoryRuntime>,
    eta_runtime: Option<TorrentEtaRuntime>,
    views: ViewHub,
    subscriptions: ApplicationSubscriptions,
    view_set_reaper: Option<ViewSetLeaseReaper>,
    admission_wake: Arc<Notify>,
    admission_started_at: Instant,
    admission_inactivity: BTreeMap<String, AdmissionInactivityState>,
    admitted_seeds: BTreeSet<String>,
    accounting_wake: Arc<Notify>,
    accounting: TorrentAccountingOwner,
    discovery_wake: Arc<Notify>,
    maintenance_cancellation: CancellationToken,
    maintenance_started: bool,
    maintenance_task: Option<JoinHandle<()>>,
    product_milestone_drain: Option<ProductMilestoneDrain>,
    download_manifests: Option<DownloadManifestWriter>,
}

/// Direct view admission independent of the application command lock.
#[derive(Clone, Debug)]
pub struct ApplicationSubscriptions {
    views: Arc<Mutex<Option<ViewHub>>>,
}

impl ApplicationSubscriptions {
    pub fn subscribe(&self, spec: SubscriptionSpec) -> Result<ViewSubscription, SubscriptionError> {
        self.views
            .lock()
            .map_err(|_| SubscriptionError::Internal("subscription handle is poisoned".to_owned()))?
            .as_ref()
            .ok_or(SubscriptionError::Closed)?
            .subscribe(spec)
    }

    /// Permanently closes admission and retires active direct subscriptions.
    pub fn close(&self) {
        let mut current = self
            .views
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(views) = current.take() {
            views.close_all_subscriptions();
        }
    }

    fn replace_hub(&self, views: &ViewHub) {
        let mut current = self
            .views
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(current) = current.as_mut() {
            current.close_all_subscriptions();
            current.clone_from(views);
        } else {
            views.close_all_subscriptions();
        }
    }
}

#[derive(Debug)]
struct ProductMilestoneDrain {
    wake: Arc<Notify>,
    cancellation: CancellationToken,
    task: Option<JoinHandle<()>>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct ProductMilestoneDrainOutcome {
    applied: usize,
    dropped: u64,
}

impl ProductMilestoneDrain {
    fn start(
        store: Arc<Mutex<SessionStore>>,
        product_state: ProductStateOwner,
        views: ViewHub,
    ) -> Self {
        let wake = Arc::new(Notify::new());
        let cancellation = CancellationToken::new();
        let task_wake = wake.clone();
        let task_cancellation = cancellation.clone();
        let task = tokio::spawn(async move {
            let mut reported_drops = 0_u64;
            loop {
                let stopping = tokio::select! {
                    _ = task_cancellation.cancelled() => true,
                    _ = task_wake.notified() => false,
                };
                let drain_store = store.clone();
                let drain_product_state = product_state.clone();
                match tokio::task::spawn_blocking(move || {
                    drain_product_milestones(&drain_store, &drain_product_state)
                })
                .await
                {
                    Ok(Ok(outcome)) => {
                        if outcome.applied > 0 {
                            let applied = outcome.applied.to_string();
                            let _ = views.record_diagnostic(
                                DiagnosticSeverity::Debug,
                                category::LIFECYCLE_SESSION,
                                "product_milestones_applied",
                                None,
                                "Durable product milestones were applied and acknowledged",
                                &[("applied", &applied)],
                            );
                        }
                        if outcome.dropped > reported_drops {
                            let dropped = outcome.dropped.to_string();
                            let _ = views.record_diagnostic(
                                DiagnosticSeverity::Warning,
                                category::LIFECYCLE_SESSION,
                                "product_milestone_dropped",
                                None,
                                "Product milestone outbox dropped derived counter work at its bound",
                                &[("dropped", &dropped)],
                            );
                            reported_drops = outcome.dropped;
                        }
                    }
                    Ok(Err(detail)) => {
                        let _ = views.record_diagnostic(
                            DiagnosticSeverity::Warning,
                            category::LIFECYCLE_SESSION,
                            "product_milestone_drain_failed",
                            None,
                            "Product milestone drain is degraded; torrent state remains authoritative",
                            &[("detail", &detail)],
                        );
                    }
                    Err(error) => {
                        let detail = error.to_string();
                        let _ = views.record_diagnostic(
                            DiagnosticSeverity::Warning,
                            category::LIFECYCLE_SESSION,
                            "product_milestone_drain_join_failed",
                            None,
                            "Product milestone drain worker failed; torrent state remains authoritative",
                            &[("detail", &detail)],
                        );
                    }
                }
                if stopping {
                    break;
                }
            }
        });
        let drain = Self {
            wake,
            cancellation,
            task: Some(task),
        };
        drain.notify();
        drain
    }

    fn notify(&self) {
        self.wake.notify_one();
    }

    async fn shutdown(&mut self) -> Result<(), String> {
        self.cancellation.cancel();
        self.wake.notify_waiters();
        match self.task.take() {
            Some(task) => task.await.map_err(|error| error.to_string()),
            None => Ok(()),
        }
    }
}

impl Drop for ProductMilestoneDrain {
    fn drop(&mut self) {
        self.cancellation.cancel();
        self.wake.notify_waiters();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn drain_product_milestones(
    store: &Arc<Mutex<SessionStore>>,
    product_state: &ProductStateOwner,
) -> Result<ProductMilestoneDrainOutcome, String> {
    let (milestones, dropped) = {
        let store = store
            .lock()
            .map_err(|_| "session store lock is poisoned".to_owned())?;
        (
            store
                .pending_product_milestones()
                .map_err(|error| error.to_string())?,
            store
                .dropped_product_milestone_count()
                .map_err(|error| error.to_string())?,
        )
    };
    let Some(last) = milestones.last() else {
        return Ok(ProductMilestoneDrainOutcome {
            applied: 0,
            dropped,
        });
    };
    product_state
        .apply_milestones(&milestones)
        .map_err(|error| error.to_string())?;
    let mut store = store
        .lock()
        .map_err(|_| "session store lock is poisoned".to_owned())?;
    store
        .acknowledge_product_milestones(last.source_epoch, last.sequence)
        .map_err(|error| error.to_string())?;
    Ok(ProductMilestoneDrainOutcome {
        applied: milestones.len(),
        dropped,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MaintenanceAction {
    Admission,
    Discovery,
    Accounting,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct AdmissionInactivityState {
    generation: u64,
    selected_finished: bool,
    state: InactivityState,
}

impl ApplicationService {
    pub async fn open(config: ApplicationConfig) -> Result<Self, ApplicationError> {
        let reset_config = config.clone();
        if config.network.peer_connect_timeout.is_zero() {
            return Err(ApplicationError::Configuration(
                "peer connect timeout must be nonzero".to_owned(),
            ));
        }
        if config.network.utp_fallback_timeout.is_zero() {
            return Err(ApplicationError::Configuration(
                "uTP fallback timeout must be nonzero".to_owned(),
            ));
        }
        if config.network.outgoing_handshake_timeout.is_zero() {
            return Err(ApplicationError::Configuration(
                "outgoing handshake timeout must be nonzero".to_owned(),
            ));
        }
        if config.network.peer_io_timeout.is_zero() {
            return Err(ApplicationError::Configuration(
                "peer I/O timeout must be nonzero".to_owned(),
            ));
        }
        let network = if config.network.peer_id == DEFAULT_PEER_ID {
            config.network.with_peer_id(allocate_application_peer_id()?)
        } else {
            config.network
        };
        let network_prerequisite =
            NetworkPrerequisiteHandle::new(config.initial_network_prerequisite);
        if config.view_set_lease.is_zero()
            || config.view_set_reaper_interval.is_zero()
            || config.view_set_reaper_interval > config.view_set_lease
        {
            return Err(ApplicationError::Configuration(
                "view-set lease timing must be nonzero and the reaper interval cannot exceed the lease"
                    .to_owned(),
            ));
        }
        if config.storage_write_delay_for_testing > Duration::from_secs(10)
            || config.storage_hash_delay_for_testing > Duration::from_secs(10)
            || config.checkpoint_sync_delay_for_testing > Duration::from_secs(60)
            || config.checkpoint_commit_delay_for_testing > Duration::from_secs(60)
        {
            return Err(ApplicationError::Configuration(
                "test storage delay exceeds its fixed maximum".to_owned(),
            ));
        }
        if !(1..=8).contains(&config.storage_write_concurrency_for_testing)
            || !(1..=8).contains(&config.storage_hash_concurrency_for_testing)
        {
            return Err(ApplicationError::Configuration(
                "test storage concurrency must be between 1 and 8".to_owned(),
            ));
        }
        if config
            .path_part_directory
            .as_ref()
            .is_some_and(|directory| !directory.is_absolute())
        {
            return Err(ApplicationError::Configuration(
                "path part directory must be absolute".to_owned(),
            ));
        }
        let mut configured_root_ids = BTreeMap::new();
        for root in &config.storage_roots {
            if configured_root_ids
                .insert(root.id.clone(), root.location.clone())
                .is_some()
            {
                return Err(ApplicationError::Configuration(format!(
                    "storage root {} is duplicated",
                    root.id
                )));
            }
            if config.path_root_startup_policy == PathRootStartupPolicy::CreateMissing
                && let StorageRootLocation::Path(path) = &root.location
            {
                std::fs::create_dir_all(path).map_err(|source| ApplicationError::Io {
                    operation: "create configured storage root",
                    source,
                })?;
            }
        }
        let mut store = match &config.persistence {
            ApplicationPersistence::Durable { profile_root } => {
                SessionStore::open_with_initial_client_settings(
                    profile_root,
                    &config.profile_id,
                    &config.storage_roots,
                    &config.initial_client_settings,
                )?
            }
            ApplicationPersistence::Ephemeral => {
                SessionStore::open_ephemeral_with_initial_client_settings(
                    &config.profile_id,
                    &config.storage_roots,
                    &config.initial_client_settings,
                )?
            }
        };
        if config.reset_unconfirmed_network_features {
            store.apply_quiet_network_defaults_once(config.legacy_network_defaults_applied)?;
        }
        let profile_reset_report = store.pending_profile_reset_report()?;
        let mut snapshot = store.snapshot()?;
        let active_client_settings = snapshot.client_settings.clone();
        let stored_storage_roots = store.storage_roots()?;
        let healthy_platform_roots = BTreeSet::new();
        let storage_roots = available_storage_roots(stored_storage_roots, &healthy_platform_roots);
        apply_runtime_storage_availability(&mut snapshot, &storage_roots);
        let (initial_dht_snapshot, dht_state_warning) = match store.load_dht_snapshot() {
            Ok(snapshot) => (snapshot, None),
            Err(error) => (None, Some(error.to_string())),
        };
        let speed = match &config.persistence {
            ApplicationPersistence::Durable { profile_root } => {
                PreparedSpeedHistory::open_durable(profile_root)
            }
            ApplicationPersistence::Ephemeral => PreparedSpeedHistory::open_ephemeral()
                .map_err(|error| ApplicationError::Persistence(error.to_string()))?,
        };
        let speed_recorder = speed.recorder.clone();
        let admission_wake = Arc::new(Notify::new());
        let accounting_wake = Arc::new(Notify::new());
        let accounting = TorrentAccountingOwner::new(accounting_wake.clone());
        let discovery_wake = Arc::new(Notify::new());
        let storage_file_pool =
            StorageFilePool::new(config.storage_file_limit, config.platform_storage_client)
                .map_err(|error| ApplicationError::Configuration(error.to_owned()))?;
        storage_file_pool
            .set_mark_internet_origin(active_client_settings.file_safety.mark_internet_origin);
        storage_file_pool.set_platform_health_wake(admission_wake.clone());
        let initial_network_prerequisite = network_prerequisite.load();
        let session_network_config = SessionNetworkConfig {
            settings: active_client_settings.clone(),
            defer_idle_dht: config.defer_idle_dht,
            discovery_demand: snapshot.torrents.iter().any(torrent_wants_discovery),
            network,
            network_cancellation: network_prerequisite
                .cancellation_token(initial_network_prerequisite),
            dht: config.dht,
            initial_dht_snapshot,
            byte_metric_sink: speed_recorder.clone(),
            upload_read_jobs: config.upload_read_jobs,
            incoming_handshake_timeout: config.incoming_handshake_timeout,
            incoming_peer_activity_timeout: config.incoming_peer_activity_timeout,
            incoming_keepalive_interval: config.incoming_keepalive_interval,
            incoming_no_request_timeout: config.incoming_no_request_timeout,
            incoming_inactivity_timeout: config.incoming_inactivity_timeout,
            peer_budget_max_open_files_for_testing: config.peer_budget_max_open_files_for_testing,
            peer_transport_policy: config.peer_transport_policy,
        };
        let mut session_network = if initial_network_prerequisite.is_allowed() {
            Some(SessionNetworkRuntime::start(session_network_config.clone()).await?)
        } else {
            None
        };
        let initial_dht_view = session_network.as_ref().map_or_else(
            || DhtInspectionView::suspended(network.policy),
            SessionNetworkRuntime::initial_dht_view,
        );
        let initial_settings_view = session_network.as_ref().map_or_else(
            || crate::ClientSettingsRuntimeView::from_configured(active_client_settings.clone()),
            SessionNetworkRuntime::initial_settings_view,
        );
        let views = ViewHub::new_with_runtime_views(
            &snapshot,
            config.view_set_lease,
            speed.history.clone(),
            initial_dht_view,
            initial_settings_view,
        )?;
        let initial_network_state = if initial_network_prerequisite.is_allowed() {
            crate::ApplicationNetworkRuntimeState::Allowed
        } else {
            crate::ApplicationNetworkRuntimeState::Blocked
        };
        views.set_application_network_runtime(application_network_runtime_view(
            initial_network_prerequisite,
            initial_network_prerequisite,
            initial_network_state,
            None,
        ))?;
        views.set_waiting_for_unmetered_network(!initial_network_prerequisite.is_allowed())?;
        if let Some(session_network) = session_network.as_mut() {
            session_network.attach_views(views.clone());
        }
        let eta_runtime = TorrentEtaRuntime::start(views.clone());
        let speed_history = speed.start(views.clone());
        let view_set_reaper =
            ViewSetLeaseReaper::start(views.clone(), config.view_set_reaper_interval);
        let session_download_resources = SessionDownloadResources::new(
            config.download_resource_limits,
            config.storage_write_concurrency_for_testing,
            config.storage_hash_concurrency_for_testing,
        );
        let mut torrent_runtimes = BTreeMap::new();
        let mut next_torrent_generation = 1_u64;
        if let Some(session_network) = session_network.as_ref() {
            let advertised_endpoint = session_network.advertised_endpoint();
            for torrent in &snapshot.torrents {
                let generation = next_torrent_generation;
                next_torrent_generation =
                    next_torrent_generation.checked_add(1).ok_or_else(|| {
                        ApplicationError::Configuration(
                            "torrent runtime generation overflow".to_owned(),
                        )
                    })?;
                let (torrent_id, info_hashes) = store.load_identities(&torrent.torrent_id)?;
                let durable_accounting = store.load_accounting(&torrent_id)?;
                accounting
                    .register(torrent_id, generation, durable_accounting)
                    .map_err(|error| ApplicationError::Persistence(error.to_string()))?;
                let runtime = TorrentRuntime::new(
                    runtime_identity(torrent_id, info_hashes)?,
                    generation,
                    views.clone(),
                    advertised_endpoint.clone(),
                    session_network
                        .register_torrent_bandwidth(torrent.transfer_limits.into_engine())
                        .map_err(|error| ApplicationError::Configuration(error.to_string()))?,
                    accounting.clone(),
                )
                .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
                torrent_runtimes.insert(torrent.torrent_id.clone(), runtime);
            }
        }
        let store = Arc::new(Mutex::new(store));
        let product_milestone_drain = config
            .product_state
            .clone()
            .map(|owner| ProductMilestoneDrain::start(store.clone(), owner, views.clone()));
        let storage_roots = Arc::new(storage_roots);
        // Startup reconciliation: the writer begins by re-examining every
        // torrent, so downloads from before this feature get a sidecar.
        let download_manifests = DownloadManifestWriter::start(
            store.clone(),
            storage_roots.clone(),
            storage_file_pool.clone(),
            views.clone(),
        );
        let mut service = Self {
            host_updates: None,
            reset_config,
            reset_incomplete: false,
            store,
            storage_roots,
            network,
            network_prerequisite,
            effective_network_prerequisite: initial_network_prerequisite,
            session_network_config,
            download_resource_limits: config.download_resource_limits,
            session_download_resources,
            active_download_cap: config.active_download_cap,
            storage_write_delay_for_testing: config.storage_write_delay_for_testing,
            storage_hash_delay_for_testing: config.storage_hash_delay_for_testing,
            storage_write_concurrency_for_testing: config.storage_write_concurrency_for_testing,
            storage_hash_concurrency_for_testing: config.storage_hash_concurrency_for_testing,
            checkpoint_sync_delay_for_testing: config.checkpoint_sync_delay_for_testing,
            checkpoint_commit_delay_for_testing: config.checkpoint_commit_delay_for_testing,
            checkpoint_stage_trace_for_testing: config.checkpoint_stage_trace_for_testing,
            storage_file_pool,
            path_part_directory: config.path_part_directory,
            media: MediaCapabilities::new(),
            healthy_platform_roots,
            session_network,
            torrent_runtimes,
            next_torrent_generation,
            speed_recorder,
            speed_history: Some(speed_history),
            eta_runtime: Some(eta_runtime),
            subscriptions: ApplicationSubscriptions {
                views: Arc::new(Mutex::new(Some(views.clone()))),
            },
            views,
            view_set_reaper: Some(view_set_reaper),
            admission_wake,
            admission_started_at: Instant::now(),
            admission_inactivity: BTreeMap::new(),
            admitted_seeds: BTreeSet::new(),
            accounting_wake,
            accounting,
            discovery_wake,
            maintenance_cancellation: CancellationToken::new(),
            maintenance_started: false,
            maintenance_task: None,
            product_milestone_drain,
            download_manifests: Some(download_manifests),
        };
        service.views.record_diagnostic(
            DiagnosticSeverity::Info,
            category::LIFECYCLE_SESSION,
            "application_opened",
            None,
            "Application profile opened",
            &[
                ("profile", &config.profile_id),
                ("network_policy", network.policy.as_str()),
                ("persistence_mode", config.persistence.diagnostic_name()),
            ],
        )?;
        if let Some(report) = profile_reset_report {
            let previous_schema_version = report.previous_schema_version.to_string();
            let discarded_categories = report.discarded_categories.join(",");
            let database_basenames = report.database_basenames_considered.join(",");
            let external_payload_modified = report.external_payload_modified.to_string();
            service.views.record_diagnostic(
                DiagnosticSeverity::Warning,
                category::LIFECYCLE_SESSION,
                "profile_catalog_reset",
                None,
                "Disposable incubation session catalog was reset to the current format epoch",
                &[
                    ("previous_schema", &previous_schema_version),
                    ("discarded", &discarded_categories),
                    ("database_files", &database_basenames),
                    ("external_payload_modified", &external_payload_modified),
                ],
            )?;
            service.store_mut()?.acknowledge_profile_reset_report()?;
        }
        if let Some(detail) = dht_state_warning {
            service.views.record_diagnostic(
                DiagnosticSeverity::Warning,
                category::DISCOVERY_DHT,
                "dht_state_rejected",
                None,
                "Saved DHT state was rejected; using cold bootstrap",
                &[("detail", &detail)],
            )?;
        }
        service.refresh_views()?;
        service.restore_removals().await?;
        if initial_network_prerequisite.is_allowed() {
            service.restore_running().await?;
            service.reconcile_incoming_catalog().await?;
            // Completed-seed structural validation may discover one torrent that
            // needs the existing checker. Admit that durable generation before
            // returning the restored session.
            service.reconcile_admission().await?;
            service.reconcile_discovery_catalog().await?;
        }
        service.refresh_views()?;
        if let Some(session_network) = service.session_network.as_mut() {
            session_network.start_reachability(service.views.clone());
        }
        Ok(service)
    }

    fn session_network(&self) -> &SessionNetworkRuntime {
        self.session_network
            .as_ref()
            .expect("session network exists before application shutdown")
    }

    #[must_use]
    pub fn network_prerequisite_handle(&self) -> NetworkPrerequisiteHandle {
        self.network_prerequisite.clone()
    }

    #[must_use]
    pub fn network_prerequisite_snapshot(&self) -> NetworkPrerequisiteSnapshot {
        self.network_prerequisite.load()
    }

    #[must_use]
    pub const fn effective_network_prerequisite(&self) -> NetworkPrerequisiteSnapshot {
        self.effective_network_prerequisite
    }

    /// Converges the long-lived network owners to the newest atomic
    /// application prerequisite generation. Durable torrent intent is not
    /// changed while network ownership is suspended.
    pub async fn reconcile_network_prerequisite(&mut self) -> Result<(), ApplicationError> {
        loop {
            let requested = self.network_prerequisite.load();
            let converged = requested == self.effective_network_prerequisite
                && requested.is_allowed() == self.session_network.is_some();
            if !converged {
                let transition_state = if requested.is_allowed() {
                    crate::ApplicationNetworkRuntimeState::Starting
                } else {
                    crate::ApplicationNetworkRuntimeState::Blocking
                };
                self.views
                    .set_application_network_runtime(application_network_runtime_view(
                        requested,
                        self.effective_network_prerequisite,
                        transition_state,
                        None,
                    ))?;
                self.views
                    .set_waiting_for_unmetered_network(!requested.is_allowed())?;
                let result = if requested.is_allowed() {
                    self.start_network_generation(requested).await
                } else {
                    self.stop_network_generation(requested).await
                };
                if let Err(error) = result {
                    self.views.set_application_network_runtime(
                        application_network_runtime_view(
                            requested,
                            self.effective_network_prerequisite,
                            crate::ApplicationNetworkRuntimeState::Degraded,
                            Some(error.to_string()),
                        ),
                    )?;
                    return Err(error);
                }
            }
            if self.network_prerequisite.load() == requested {
                return Ok(());
            }
        }
    }

    async fn stop_network_generation(
        &mut self,
        requested: NetworkPrerequisiteSnapshot,
    ) -> Result<(), ApplicationError> {
        if let Some(session_network) = self.session_network.as_mut() {
            session_network.begin_shutdown();
        }
        let active_ids = self.active_download_ids();
        for torrent_id in &active_ids {
            if let Some(active) = self.active_download_for(torrent_id) {
                active.control.cancel();
            }
        }

        let terminal = match self.session_network.take() {
            Some(session_network) => Some(
                session_network
                    .shutdown_for_network_prerequisite(&self.views)
                    .await,
            ),
            None => None,
        };
        let mut convergence_error = None;
        for torrent_id in active_ids {
            let Some(active) = self.take_active_download(&torrent_id) else {
                continue;
            };
            let eta_generation = active.eta_generation;
            match active.task.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) if convergence_error.is_none() => convergence_error = Some(error),
                Err(error) if error.is_cancelled() => {}
                Err(error) if convergence_error.is_none() => {
                    convergence_error = Some(error.to_string());
                }
                Ok(Err(_)) | Err(_) => {}
            }
            active.control.release_session_resources();
            if let Err(error) = self
                .views
                .deactivate_eta_generation(&torrent_id, eta_generation)
                && convergence_error.is_none()
            {
                convergence_error = Some(format!("torrent ETA deactivation: {error}"));
            }
        }
        for runtime in self.torrent_runtimes.values_mut() {
            if let Err(error) = runtime.handle().forget_seed_registration()
                && convergence_error.is_none()
            {
                convergence_error = Some(format!("torrent seed registration: {error}"));
            }
            if let Err(error) = runtime.publish_inactive()
                && convergence_error.is_none()
            {
                convergence_error = Some(format!("torrent peer state: {error}"));
            }
            runtime.deactivate_peer_events();
        }
        self.torrent_runtimes.clear();

        if let Some(terminal) = terminal {
            if let Some(snapshot) = terminal.dht_snapshot {
                self.session_network_config.initial_dht_snapshot = Some(snapshot.clone());
                self.store_mut()?.save_dht_snapshot(snapshot)?;
            }
            if let Some(error) = terminal.dht_error {
                convergence_error.get_or_insert_with(|| error.to_string());
            }
            if let Some(error) = terminal.join_error {
                convergence_error.get_or_insert(error);
            }
        }
        let settings = self.store_mut()?.snapshot()?.client_settings;
        self.session_network_config.settings = settings.clone();
        self.views.replace_network_runtime_views(
            DhtInspectionView::suspended(self.network.policy),
            crate::ClientSettingsRuntimeView::from_configured(settings),
        )?;
        self.effective_network_prerequisite = requested;
        self.views
            .set_application_network_runtime(application_network_runtime_view(
                requested,
                requested,
                crate::ApplicationNetworkRuntimeState::Blocked,
                None,
            ))?;
        self.refresh_views()?;
        self.views.record_diagnostic(
            DiagnosticSeverity::Info,
            category::LIFECYCLE_SESSION,
            "application_network_prerequisite_blocked",
            None,
            "Application network owners stopped for the live prerequisite",
            &[("generation", &requested.generation.to_string())],
        )?;
        if let Some(error) = convergence_error {
            return Err(ApplicationError::Join(error));
        }
        Ok(())
    }

    async fn start_network_generation(
        &mut self,
        requested: NetworkPrerequisiteSnapshot,
    ) -> Result<(), ApplicationError> {
        if self.session_network.is_some() {
            self.effective_network_prerequisite = requested;
            return Ok(());
        }
        let snapshot = self.store_mut()?.snapshot()?;
        self.session_network_config.settings = snapshot.client_settings.clone();
        self.session_network_config.discovery_demand =
            snapshot.torrents.iter().any(torrent_wants_discovery);
        let mut candidate_config = self.session_network_config.clone();
        candidate_config.network_cancellation =
            self.network_prerequisite.cancellation_token(requested);
        let mut candidate = SessionNetworkRuntime::start(candidate_config).await?;
        if self.network_prerequisite.load() != requested {
            let terminal = candidate
                .shutdown_for_network_prerequisite(&self.views)
                .await;
            if let Some(snapshot) = terminal.dht_snapshot {
                self.session_network_config.initial_dht_snapshot = Some(snapshot);
            }
            if let Some(error) = terminal.dht_error {
                return Err(error.into());
            }
            if let Some(error) = terminal.join_error {
                return Err(ApplicationError::Join(error));
            }
            return Ok(());
        }

        self.views.replace_network_runtime_views(
            candidate.initial_dht_view(),
            candidate.initial_settings_view(),
        )?;
        candidate.attach_views(self.views.clone());
        candidate.start_reachability(self.views.clone());
        self.session_network = Some(candidate);
        self.effective_network_prerequisite = requested;
        self.views
            .set_application_network_runtime(application_network_runtime_view(
                requested,
                requested,
                crate::ApplicationNetworkRuntimeState::Allowed,
                None,
            ))?;

        for torrent in snapshot.torrents {
            self.ensure_torrent_runtime(&torrent.torrent_id)?
                .peers()
                .set_transfer_rate_limits(torrent.transfer_limits.into_engine());
        }
        self.restore_running().await?;
        self.reconcile_incoming_catalog().await?;
        self.reconcile_discovery_catalog().await?;
        self.refresh_views()?;
        self.admission_wake.notify_waiters();
        self.discovery_wake.notify_waiters();
        self.views.record_diagnostic(
            DiagnosticSeverity::Info,
            category::LIFECYCLE_SESSION,
            "application_network_prerequisite_allowed",
            None,
            "Application network owners restarted for the live prerequisite",
            &[("generation", &requested.generation.to_string())],
        )?;
        Ok(())
    }

    pub fn configure_media_origin(&mut self, origin: &str) -> Result<(), MediaOriginError> {
        self.media.set_origin(origin)
    }

    pub fn configure_media_origin_for_local_http_host(
        &mut self,
        origin: &str,
        exact_host: &str,
    ) -> Result<(), MediaOriginError> {
        self.media
            .set_origin_for_local_http_host(origin, exact_host)
    }

    pub fn configure_media_origin_for_private_lan_http(
        &mut self,
        origin: &str,
        exact_socket: std::net::SocketAddr,
    ) -> Result<(), MediaOriginError> {
        self.media
            .set_origin_for_private_lan_http(origin, exact_socket)
    }

    pub fn resolve_media_capability(
        &mut self,
        capability: &str,
    ) -> Result<crate::MediaCapabilityLease, MediaResolveError> {
        self.media.resolve(capability)
    }

    pub fn media_resource_snapshot(&self) -> crate::MediaResourceSnapshot {
        self.media.resource_snapshot()
    }

    pub async fn create_media_url(
        &mut self,
        torrent_id: &str,
        file_index: u32,
    ) -> Result<MediaUrlResponse, ApplicationError> {
        let torrent_id = torrent_id.to_ascii_lowercase();
        if torrent_id.parse::<TorrentId>().is_err() {
            return Ok(MediaUrlResponse::unavailable(
                torrent_id,
                file_index,
                MediaFileAvailability::MetadataUnavailable,
            ));
        }
        let (resume, removing) = {
            let store = self.store_mut()?;
            let resume = match store.load_resume(&torrent_id) {
                Ok(resume) => resume,
                Err(StoreError::UnknownTorrent(_)) | Err(StoreError::Have(_)) => {
                    return Ok(MediaUrlResponse::unavailable(
                        torrent_id,
                        file_index,
                        MediaFileAvailability::MetadataUnavailable,
                    ));
                }
                Err(error) => return Err(error.into()),
            };
            let removing =
                store.snapshot()?.torrents.iter().any(|torrent| {
                    torrent.torrent_id == torrent_id && torrent.removal_state.is_some()
                });
            (resume, removing)
        };
        if removing {
            return Ok(MediaUrlResponse::unavailable(
                torrent_id,
                file_index,
                MediaFileAvailability::Removing,
            ));
        }
        if resume.verification.is_pending() || resume.state == TorrentState::Checking {
            return Ok(MediaUrlResponse::unavailable(
                torrent_id,
                file_index,
                MediaFileAvailability::Checking,
            ));
        }
        if resume.raw_info.is_none() {
            return Ok(MediaUrlResponse::unavailable(
                torrent_id,
                file_index,
                MediaFileAvailability::MetadataUnavailable,
            ));
        }
        let content = match parse_resume_content(&resume) {
            Ok(content) => content,
            Err(_) => {
                return Ok(MediaUrlResponse::unavailable(
                    torrent_id,
                    file_index,
                    MediaFileAvailability::MetadataUnavailable,
                ));
            }
        };
        let file_index_usize = usize::try_from(file_index).map_err(|_| {
            ApplicationError::Configuration("media file index overflows usize".to_owned())
        })?;
        let layout = ContentLayout::from_content(&content);
        let Some(file) = layout.files().get(file_index_usize) else {
            return Ok(MediaUrlResponse::unavailable(
                torrent_id,
                file_index,
                MediaFileAvailability::InvalidFile,
            ));
        };
        if file.padding {
            return Ok(MediaUrlResponse::unavailable(
                torrent_id,
                file_index,
                MediaFileAvailability::Padding,
            ));
        }
        if file.length == 0 && self.active_download_for(&torrent_id).is_some() {
            return Ok(MediaUrlResponse::unavailable(
                torrent_id,
                file_index,
                MediaFileAvailability::Unverified,
            ));
        }
        if let Some(active) = self.active_download_for(&torrent_id) {
            let control = active.control.clone();
            let reader = match control.active_file_reader(file_index_usize) {
                Ok(reader) => reader,
                Err(error) => {
                    return Ok(MediaUrlResponse::unavailable(
                        torrent_id,
                        file_index,
                        active_media_reader_unavailable_reason(&error),
                    ));
                }
            };
            let Some(storage_root) = self.storage_roots.get(&resume.storage_root) else {
                return Ok(MediaUrlResponse::unavailable(
                    torrent_id,
                    file_index,
                    MediaFileAvailability::StorageUnavailable,
                ));
            };
            let verified = match storage_root {
                StorageRootLocation::Path(root) => Some(VerifiedMediaSource::path(
                    root.clone(),
                    content.clone(),
                    file_index_usize,
                    self.storage_file_pool.clone(),
                    resume.torrent_id,
                    self.media.read_jobs(),
                )),
                StorageRootLocation::PlatformCapability => Some(VerifiedMediaSource::platform(
                    PlatformStorageSpec {
                        pool: self.storage_file_pool.clone(),
                        root_id: resume.storage_root.clone(),
                        storage_id: torrent_id.clone(),
                        content_shape: ContentShape::from_content(&content),
                        content_name: content.name().to_owned(),
                        storage_generation: 1,
                    },
                    content.clone(),
                    file_index_usize,
                    self.media.read_jobs(),
                )),
            };
            let outcome = match self.media.create_active(
                torrent_id.clone(),
                file_index,
                reader,
                control,
                verified,
            ) {
                Ok(outcome) => outcome,
                Err(MediaRegistryError::ServerUnavailable) => {
                    return Ok(MediaUrlResponse::unavailable(
                        torrent_id,
                        file_index,
                        MediaFileAvailability::ServerUnavailable,
                    ));
                }
                Err(MediaRegistryError::ResourceLimit) => {
                    return Ok(MediaUrlResponse::unavailable(
                        torrent_id,
                        file_index,
                        MediaFileAvailability::ResourceLimit,
                    ));
                }
                Err(MediaRegistryError::Random(error)) => {
                    return Err(ApplicationError::Configuration(format!(
                        "allocate media capability: {error}"
                    )));
                }
            };
            return Ok(MediaUrlResponse {
                torrent_id,
                file_index,
                outcome,
            });
        }
        if matches!(
            resume.state,
            TorrentState::NeedsRepair | TorrentState::Error
        ) {
            return Ok(MediaUrlResponse::unavailable(
                torrent_id,
                file_index,
                MediaFileAvailability::Incomplete,
            ));
        }
        let Some(have) = resume.have.as_ref() else {
            return Ok(MediaUrlResponse::unavailable(
                torrent_id,
                file_index,
                MediaFileAvailability::Unverified,
            ));
        };
        let Some(storage_root) = self.storage_roots.get(&resume.storage_root) else {
            return Ok(MediaUrlResponse::unavailable(
                torrent_id,
                file_index,
                MediaFileAvailability::StorageUnavailable,
            ));
        };
        let read_jobs = self.media.read_jobs();
        let reader = match storage_root {
            StorageRootLocation::Path(root) => {
                VerifiedFileReader::open_verified_content_with_pool(
                    root,
                    &content,
                    have.pieces(),
                    file_index_usize,
                    self.storage_file_pool.clone(),
                    resume.torrent_id,
                    read_jobs,
                )
                .await
            }
            StorageRootLocation::PlatformCapability => {
                VerifiedFileReader::open_verified_content_with_platform(
                    &PlatformStorageSpec {
                        pool: self.storage_file_pool.clone(),
                        root_id: resume.storage_root,
                        storage_id: torrent_id.clone(),
                        content_shape: ContentShape::from_content(&content),
                        content_name: content.name().to_owned(),
                        storage_generation: 1,
                    },
                    &content,
                    have.pieces(),
                    file_index_usize,
                    read_jobs,
                )
                .await
            }
        };
        let reader = match reader {
            Ok(reader) => reader,
            Err(error) => {
                return Ok(MediaUrlResponse::unavailable(
                    torrent_id,
                    file_index,
                    media_reader_unavailable_reason(&error),
                ));
            }
        };
        let outcome = match self.media.create(torrent_id.clone(), file_index, reader) {
            Ok(outcome) => outcome,
            Err(MediaRegistryError::ServerUnavailable) => {
                return Ok(MediaUrlResponse::unavailable(
                    torrent_id,
                    file_index,
                    MediaFileAvailability::ServerUnavailable,
                ));
            }
            Err(MediaRegistryError::ResourceLimit) => {
                return Ok(MediaUrlResponse::unavailable(
                    torrent_id,
                    file_index,
                    MediaFileAvailability::ResourceLimit,
                ));
            }
            Err(MediaRegistryError::Random(error)) => {
                return Err(ApplicationError::Configuration(format!(
                    "allocate media capability: {error}"
                )));
            }
        };
        Ok(MediaUrlResponse {
            torrent_id,
            file_index,
            outcome,
        })
    }

    #[cfg(test)]
    fn active_download(&self) -> Option<(&str, &ActiveDownload)> {
        self.torrent_runtimes
            .iter()
            .find_map(|(torrent_id, runtime)| {
                runtime
                    .active_download()
                    .map(|active| (torrent_id.as_str(), active))
            })
    }

    fn active_download_for(&self, torrent_id: &str) -> Option<&ActiveDownload> {
        self.torrent_runtimes
            .get(torrent_id)
            .and_then(TorrentRuntime::active_download)
    }

    fn active_download_ids(&self) -> Vec<String> {
        self.torrent_runtimes
            .iter()
            .filter(|(_, runtime)| runtime.active_download().is_some())
            .map(|(torrent_id, _)| torrent_id.clone())
            .collect()
    }

    fn ensure_torrent_runtime(
        &mut self,
        torrent_id: &str,
    ) -> Result<&mut TorrentRuntime, ApplicationError> {
        if !self.torrent_runtimes.contains_key(torrent_id) {
            let generation = self.next_torrent_generation;
            self.next_torrent_generation =
                self.next_torrent_generation.checked_add(1).ok_or_else(|| {
                    ApplicationError::Configuration(
                        "torrent runtime generation overflow".to_owned(),
                    )
                })?;
            let (owner, info_hashes) = self.store_mut()?.load_identities(torrent_id)?;
            let durable_accounting = self.store_mut()?.load_accounting(&owner)?;
            self.accounting
                .register(owner, generation, durable_accounting)
                .map_err(|error| ApplicationError::Persistence(error.to_string()))?;
            let runtime = TorrentRuntime::new(
                runtime_identity(owner, info_hashes)?,
                generation,
                self.views.clone(),
                self.session_network().advertised_endpoint(),
                self.session_network()
                    .register_torrent_bandwidth(TorrentTransferLimits::default().into_engine())
                    .map_err(|error| ApplicationError::Configuration(error.to_string()))?,
                self.accounting.clone(),
            )
            .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
            self.torrent_runtimes.insert(torrent_id.to_owned(), runtime);
        }
        Ok(self
            .torrent_runtimes
            .get_mut(torrent_id)
            .expect("torrent runtime exists after insertion"))
    }

    fn install_active_download(
        &mut self,
        torrent_id: &str,
        active: ActiveDownload,
    ) -> Result<(), ApplicationError> {
        self.ensure_torrent_runtime(torrent_id)?
            .set_active_download(active);
        Ok(())
    }

    fn take_active_download(&mut self, torrent_id: &str) -> Option<ActiveDownload> {
        self.torrent_runtimes
            .get_mut(torrent_id)
            .and_then(TorrentRuntime::take_active_download)
    }

    pub async fn dispatch(
        &mut self,
        request: RequestEnvelope,
    ) -> Result<ResponseEnvelope, ApplicationError> {
        if let Some(updates) = &self.host_updates {
            if updates.committed() {
                return Ok(ResponseEnvelope::error(
                    request.request_id,
                    self.revision().unwrap_or_default(),
                    ErrorCode::InvalidRequest,
                    "JSTorrent is restarting for an update; retry after reconnecting",
                ));
            }
            if !matches!(&request.command, Command::Snapshot) {
                updates.interacted();
            }
        }
        self.reap_finished().await?;
        if self.reset_incomplete && !matches!(&request.command, Command::ClearAppData) {
            return Ok(ResponseEnvelope::error(
                request.request_id,
                self.store_mut()?.revision()?,
                ErrorCode::InvalidRequest,
                "app data clear is incomplete; retry the clear action".to_owned(),
            ));
        }
        if matches!(&request.command, Command::ClearAppData) {
            if let Err((code, message)) = validate_request(&request) {
                return Ok(ResponseEnvelope::error(
                    request.request_id,
                    self.store_mut()?.revision()?,
                    code,
                    message,
                ));
            }
            let revision = self.store_mut()?.revision()?;
            if request
                .expected_revision
                .as_deref()
                .map(parse_revision)
                .transpose()
                .expect("validated revision")
                .is_some_and(|expected| expected != revision)
            {
                return Ok(ResponseEnvelope::error(
                    request.request_id,
                    revision,
                    ErrorCode::StaleRevision,
                    "app data changed before clear".to_owned(),
                ));
            }
            let snapshot = self.store_mut()?.snapshot()?;
            if !snapshot.torrents.is_empty() {
                return Ok(ResponseEnvelope::error(
                    request.request_id,
                    self.store_mut()?.revision()?,
                    ErrorCode::InvalidTorrentState,
                    "remove every torrent before clearing app data".to_owned(),
                ));
            }
            if self.reset_config.platform_storage_client.is_some() {
                return Ok(ResponseEnvelope::error(
                    request.request_id,
                    self.store_mut()?.revision()?,
                    ErrorCode::InvalidRequest,
                    "platform storage must use its platform-owned clear workflow".to_owned(),
                ));
            }
            self.clear_private_profile().await?;
            let (revision, snapshot) = {
                let store = self.store_mut()?;
                (store.revision()?, store.snapshot()?)
            };
            let mut response = ResponseEnvelope::success(request.request_id, revision, snapshot);
            self.apply_runtime_storage_to_response(&mut response);
            return Ok(response);
        }
        let command = request.command.clone();
        let file_priority_changed = match &command {
            Command::SetFilePriority {
                torrent_id,
                file_indices,
                priority,
            } => self
                .store_mut()?
                .load_resume(&torrent_id.to_ascii_lowercase())
                .map(|resume| {
                    file_indices.iter().any(|file_index| {
                        let current = if resume.skip_files.binary_search(file_index).is_ok() {
                            FilePriority::Skip
                        } else if resume.high_priority_files.binary_search(file_index).is_ok() {
                            FilePriority::High
                        } else {
                            FilePriority::Normal
                        };
                        current != *priority
                    })
                })
                .unwrap_or(true),
            Command::SetFilePriorityRanges { .. } | Command::SetFileSafetyOverride { .. } => true,
            Command::DownloadFiles {
                torrent_id,
                file_indices,
            } => self
                .store_mut()?
                .load_resume(&torrent_id.to_ascii_lowercase())
                .map(|resume| {
                    file_indices.iter().any(|file_index| {
                        resume.skip_files.binary_search(file_index).is_ok()
                            || resume.high_priority_files.binary_search(file_index).is_ok()
                    })
                })
                .unwrap_or(true),
            _ => false,
        };
        let download_files_fence = match &command {
            Command::DownloadFiles { torrent_id, .. } if file_priority_changed => {
                let torrent_id = torrent_id.to_ascii_lowercase();
                let active = self.active_download_for(&torrent_id).is_some();
                let state = self
                    .store_mut()?
                    .load_resume(&torrent_id)
                    .ok()
                    .map(|resume| resume.state);
                (active && state == Some(TorrentState::Paused)).then_some(torrent_id)
            }
            _ => None,
        };
        let add_magnet_owner = match &command {
            Command::AddMagnet { magnet, .. } => {
                let target = rstorrent_protocol::magnet::Magnet::parse(magnet)
                    .ok()
                    .map(|magnet| magnet.identity);
                match target {
                    Some(target) => self
                        .store_mut()?
                        .find_owner(target)?
                        .map(|owner| owner.to_string()),
                    None => None,
                }
            }
            _ => None,
        };
        let add_magnet_duplicate = add_magnet_owner.is_some();
        let selected_root = match &command {
            Command::AddMagnet { storage_root, .. } if !add_magnet_duplicate => {
                Some(storage_root.clone())
            }
            Command::SetDefaultStorageRoot { storage_root } => Some(storage_root.clone()),
            Command::ConfirmPendingFileSelection { torrent_id, .. }
            | Command::DownloadAllPendingAdd { torrent_id, .. } => self
                .store_mut()?
                .load_resume(&torrent_id.to_ascii_lowercase())
                .ok()
                .map(|resume| resume.storage_root),
            _ => None,
        };
        if let Some(storage_root) = selected_root.as_deref()
            && !self.storage_roots.contains_key(storage_root)
        {
            let snapshot = self.store_mut()?.snapshot()?;
            let known = snapshot
                .storage
                .roots
                .iter()
                .any(|root| root.root_id == storage_root);
            return Ok(ResponseEnvelope::error(
                request.request_id,
                self.store_mut()?.revision()?,
                if known {
                    ErrorCode::StorageNeedsRepair
                } else {
                    ErrorCode::UnknownStorageRoot
                },
                if known {
                    format!("storage root {storage_root} is unavailable and needs repair")
                } else {
                    format!("storage root {storage_root} is not configured")
                },
            ));
        }
        // Disabling file selection also releases the rest of the add queue in
        // the same transaction; remember it so each release reaches runtime.
        let queued_selection = match &command {
            Command::ConfirmPendingFileSelection {
                torrent_id,
                disable_future: true,
                ..
            }
            | Command::DownloadAllPendingAdd {
                torrent_id,
                disable_future: true,
            } => self
                .store_mut()?
                .snapshot()?
                .torrents
                .into_iter()
                .filter(|torrent| {
                    torrent.awaiting_file_selection
                        && !torrent.torrent_id.eq_ignore_ascii_case(torrent_id)
                })
                .map(|torrent| torrent.torrent_id)
                .collect(),
            _ => Vec::new(),
        };
        let incoming_fence = match &command {
            Command::Pause { torrent_id }
            | Command::ForceRecheck { torrent_id }
            | Command::Archive { torrent_id }
            | Command::RemoveTorrent { torrent_id, .. }
            | Command::CancelPendingAdd { torrent_id } => Some(torrent_id.to_ascii_lowercase()),
            Command::AddMagnet { magnet, .. }
                if rstorrent_protocol::magnet::Magnet::parse(magnet)
                    .is_ok_and(|magnet| magnet.select_only.is_some()) =>
            {
                add_magnet_owner
                    .clone()
                    .filter(|torrent_id| self.torrent_runtimes.contains_key(torrent_id))
            }
            _ => None,
        };
        let media_fence = match &command {
            Command::Pause { torrent_id }
            | Command::ForceRecheck { torrent_id }
            | Command::Archive { torrent_id }
            | Command::RemoveTorrent { torrent_id, .. }
            | Command::CancelPendingAdd { torrent_id } => Some(torrent_id.to_ascii_lowercase()),
            _ => None,
        };
        if let Some(torrent_id) = media_fence.as_deref() {
            self.media.revoke_torrent(torrent_id);
        }
        if let Some(torrent_id) = incoming_fence.as_deref() {
            self.stop_discovery_torrent(torrent_id).await?;
            self.unregister_incoming(torrent_id).await?;
        }
        let force_recheck_fence = match &command {
            Command::ForceRecheck { torrent_id } => {
                let torrent_id = torrent_id.to_ascii_lowercase();
                (!self
                    .load_resume_conservative(&torrent_id)?
                    .verification
                    .is_pending())
                .then_some(torrent_id)
            }
            _ => None,
        };
        if let Some(torrent_id) = force_recheck_fence.as_deref() {
            self.join_active_content(torrent_id).await?;
        }
        if let Some(torrent_id) = download_files_fence.as_deref() {
            self.join_active_content(torrent_id).await?;
        }
        let revision_before = self.store_mut()?.revision()?;
        // Only a peer-hint export reads the session's reachability facts.
        let share_endpoints = match &command {
            Command::ExportMagnet {
                options: Some(options),
                ..
            } if options.peer_hint => self.session_network.as_ref().map(|network| {
                network
                    .advertised_endpoint()
                    .share_endpoint_facts(Instant::now())
            }),
            _ => None,
        };
        let durable_result = {
            let mut store = self.store_mut()?;
            store.handle_durable_with_share_endpoints(&request, share_endpoints.as_ref())
        };
        if durable_result.is_ok()
            && let Some(drain) = &self.product_milestone_drain
        {
            drain.notify();
        }
        let mut response = match durable_result {
            Ok(response) => response,
            Err(error) => {
                if error.is_resource_limit() {
                    let _ = self.views.record_diagnostic(
                        DiagnosticSeverity::Error,
                        category::STORAGE_IO,
                        "application_state_resource_limit",
                        None,
                        "Application state reached its configured resource limit",
                        &[],
                    );
                }
                if let Some(torrent_id) = incoming_fence.as_deref() {
                    self.reconcile_incoming_torrent(torrent_id).await?;
                    self.reconcile_discovery_torrent(torrent_id).await?;
                }
                if let Some(torrent_id) = force_recheck_fence.as_deref() {
                    self.start_if_possible(torrent_id).await?;
                }
                if let Some(torrent_id) = download_files_fence.as_deref() {
                    self.start_if_possible(torrent_id).await?;
                }
                return Err(error.into());
            }
        };
        self.apply_runtime_storage_to_response(&mut response);
        if !matches!(response.outcome, ResponseOutcome::Success { .. }) {
            if let Some(torrent_id) = incoming_fence.as_deref() {
                self.reconcile_incoming_torrent(torrent_id).await?;
                self.reconcile_discovery_torrent(torrent_id).await?;
            }
            if let Some(torrent_id) = force_recheck_fence.as_deref() {
                self.start_if_possible(torrent_id).await?;
            }
            if let Some(torrent_id) = download_files_fence.as_deref() {
                self.start_if_possible(torrent_id).await?;
            }
            return Ok(response);
        }
        if matches!(&command, Command::ExportMagnet { .. }) {
            return Ok(response);
        }
        let durable_mutation_applied = response.revision.parse::<u64>().map_err(|_| {
            ApplicationError::Configuration(
                "durable response contains an invalid revision".to_owned(),
            )
        })? > revision_before;
        self.refresh_views()?;

        let shutting_down = matches!(&command, Command::Shutdown);
        match command {
            Command::AddMagnet { .. } => {
                let add_result = response.result.as_ref().map(|result| match result {
                    CommandResult::AddTorrent { result } => result,
                    CommandResult::ExportMagnet { .. } => {
                        unreachable!("add-magnet response returned a magnet export")
                    }
                });
                let torrent_id = add_result
                    .map(|result| result.torrent_id.clone())
                    .ok_or_else(|| {
                        ApplicationError::Configuration(
                            "add-magnet response omitted its torrent owner".to_owned(),
                        )
                    })?;
                let disposition = add_result.map(|result| &result.disposition);
                match disposition {
                    Some(AddTorrentDisposition::Added) => {
                        self.views.record_diagnostic(
                            DiagnosticSeverity::Info,
                            category::LIFECYCLE_TORRENT,
                            "torrent_added",
                            Some(&torrent_id),
                            "Torrent added to the session",
                            &[],
                        )?;
                        self.start_if_possible(&torrent_id).await?;
                    }
                    Some(AddTorrentDisposition::SelectionExpanded { .. }) => {
                        self.pause(&torrent_id).await?;
                        self.refresh_views()?;
                        self.start_if_possible(&torrent_id).await?;
                    }
                    Some(AddTorrentDisposition::AlreadyPresent) | None => {
                        self.reconcile_incoming_torrent(&torrent_id).await?;
                        self.reconcile_discovery_torrent(&torrent_id).await?;
                    }
                }
            }
            Command::Resume { torrent_id } => {
                let torrent_id = torrent_id.to_ascii_lowercase();
                self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::LIFECYCLE_TORRENT,
                    "torrent_resumed",
                    Some(&torrent_id),
                    "Torrent resume requested",
                    &[],
                )?;
                self.start_if_possible(&torrent_id).await?;
                self.reconcile_incoming_torrent(&torrent_id).await?;
            }
            Command::Pause { torrent_id } => {
                let torrent_id = torrent_id.to_ascii_lowercase();
                self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::LIFECYCLE_TORRENT,
                    "torrent_paused",
                    Some(&torrent_id),
                    "Torrent pause requested",
                    &[],
                )?;
                self.pause(&torrent_id).await?;
            }
            Command::ForceRecheck { torrent_id } => {
                if !durable_mutation_applied {
                    let torrent_id = torrent_id.to_ascii_lowercase();
                    let pending = self
                        .load_resume_conservative(&torrent_id)?
                        .verification
                        .is_pending();
                    if pending {
                        self.start_recheck_if_possible(&torrent_id).await?;
                    } else {
                        self.start_if_possible(&torrent_id).await?;
                        self.reconcile_incoming_torrent(&torrent_id).await?;
                        self.reconcile_discovery_torrent(&torrent_id).await?;
                    }
                    return Ok(response);
                }
                let torrent_id = torrent_id.to_ascii_lowercase();
                self.refresh_views()?;
                self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::INTEGRITY_HASH,
                    "force_recheck_requested",
                    Some(&torrent_id),
                    "Managed content force recheck requested",
                    &[],
                )?;
                self.start_recheck_if_possible(&torrent_id).await?;
            }
            Command::SetFilePriority { torrent_id, .. }
            | Command::SetFilePriorityRanges { torrent_id, .. }
            | Command::SetFileSafetyOverride { torrent_id, .. } => {
                let torrent_id = torrent_id.to_ascii_lowercase();
                self.mark_download_manifest(&torrent_id);
                self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::STORAGE_IO,
                    "file_priority_changed",
                    Some(&torrent_id),
                    "Torrent file priority changed",
                    &[],
                )?;
                if file_priority_changed {
                    let active_control = self
                        .active_download_for(&torrent_id)
                        .map(|active| active.control.clone());
                    if let Some(control) = active_control {
                        let resume = self.load_resume_conservative(&torrent_id)?;
                        let skip_files = resume
                            .skip_files
                            .into_iter()
                            .map(|index| {
                                usize::try_from(index).map_err(|_| {
                                    ApplicationError::Configuration(
                                        "file selection index overflow".to_owned(),
                                    )
                                })
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        let high_priority_files = resume
                            .high_priority_files
                            .into_iter()
                            .map(|index| {
                                usize::try_from(index).map_err(|_| {
                                    ApplicationError::Configuration(
                                        "file priority index overflow".to_owned(),
                                    )
                                })
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        let revision = response.revision.parse::<u64>().map_err(|_| {
                            ApplicationError::Configuration(
                                "durable response contains an invalid revision".to_owned(),
                            )
                        })?;
                        control.update_file_selection(FileSelectionUpdate {
                            revision,
                            skip_files,
                            high_priority_files,
                        });
                    } else {
                        self.start_if_possible(&torrent_id).await?;
                    }
                }
            }
            Command::DownloadFiles { torrent_id, .. } => {
                let torrent_id = torrent_id.to_ascii_lowercase();
                self.mark_download_manifest(&torrent_id);
                self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::LIFECYCLE_TORRENT,
                    "file_download_requested",
                    Some(&torrent_id),
                    "Torrent files requested for download",
                    &[],
                )?;
                let (resume, revision, eligible) = {
                    let store = self.store_mut()?;
                    let resume = store.load_resume(&torrent_id)?;
                    let revision = store.revision()?;
                    let eligible = store.snapshot()?.torrents.iter().any(|torrent| {
                        torrent.torrent_id == torrent_id
                            && !torrent.archived
                            && torrent.removal_state.is_none()
                    });
                    (resume, revision, eligible)
                };
                if eligible && resume.desired_running {
                    if file_priority_changed {
                        let active_control = self
                            .active_download_for(&torrent_id)
                            .map(|active| active.control.clone());
                        if let Some(control) = active_control {
                            let skip_files = resume
                                .skip_files
                                .iter()
                                .copied()
                                .map(|index| {
                                    usize::try_from(index).map_err(|_| {
                                        ApplicationError::Configuration(
                                            "file selection index overflow".to_owned(),
                                        )
                                    })
                                })
                                .collect::<Result<Vec<_>, _>>()?;
                            let high_priority_files = resume
                                .high_priority_files
                                .iter()
                                .copied()
                                .map(|index| {
                                    usize::try_from(index).map_err(|_| {
                                        ApplicationError::Configuration(
                                            "file priority index overflow".to_owned(),
                                        )
                                    })
                                })
                                .collect::<Result<Vec<_>, _>>()?;
                            control.update_file_selection(FileSelectionUpdate {
                                revision,
                                skip_files,
                                high_priority_files,
                            });
                        }
                    }
                    self.start_if_possible(&torrent_id).await?;
                }
            }
            Command::ConfirmPendingFileSelection { torrent_id, .. }
            | Command::DownloadAllPendingAdd { torrent_id, .. } => {
                let torrent_id = torrent_id.to_ascii_lowercase();
                self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::LIFECYCLE_TORRENT,
                    "pending_file_selection_confirmed",
                    Some(&torrent_id),
                    "Add-time file selection confirmed",
                    &[],
                )?;
                let still_queued: std::collections::BTreeSet<_> = if queued_selection.is_empty() {
                    Default::default()
                } else {
                    self.store_mut()?
                        .snapshot()?
                        .torrents
                        .into_iter()
                        .filter(|torrent| torrent.awaiting_file_selection)
                        .map(|torrent| torrent.torrent_id)
                        .collect()
                };
                let released: Vec<_> = queued_selection
                    .into_iter()
                    .filter(|queued| !still_queued.contains(queued))
                    .collect();
                for queued in &released {
                    self.views.record_diagnostic(
                        DiagnosticSeverity::Info,
                        category::LIFECYCLE_TORRENT,
                        "pending_file_selection_released",
                        Some(queued),
                        "Queued add released when file selection was turned off",
                        &[],
                    )?;
                }
                self.start_if_possible(&torrent_id).await?;
                self.reconcile_incoming_torrent(&torrent_id).await?;
                for queued in &released {
                    self.reconcile_incoming_torrent(queued).await?;
                }
            }
            Command::Archive { torrent_id } => {
                let torrent_id = torrent_id.to_ascii_lowercase();
                self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::LIFECYCLE_TORRENT,
                    "torrent_archived",
                    Some(&torrent_id),
                    "Torrent archived",
                    &[],
                )?;
                // Archive persists paused intent. Unlike Pause, a running
                // checker is joined rather than parked: an archived torrent
                // cannot resume it, and a parked checker would hold the only
                // verification slot. Pending verification restarts on Resume.
                self.unregister_incoming(&torrent_id).await?;
                let joined = self.join_active_content(&torrent_id).await;
                let incoming = self.reconcile_incoming_torrent(&torrent_id).await;
                joined.and(incoming)?;
                self.reconcile_admission().await?;
            }
            Command::RestoreArchive { torrent_id } => {
                let torrent_id = torrent_id.to_ascii_lowercase();
                self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::LIFECYCLE_TORRENT,
                    "torrent_archive_restored",
                    Some(&torrent_id),
                    "Torrent restored from archive",
                    &[],
                )?;
                self.reconcile_incoming_torrent(&torrent_id).await?;
            }
            Command::RemoveTorrent { torrent_id, .. } => {
                let torrent_id = torrent_id.to_ascii_lowercase();
                self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::LIFECYCLE_TORRENT,
                    "torrent_removal_started",
                    Some(&torrent_id),
                    "Torrent removal started",
                    &[],
                )?;
                self.drive_removal(&torrent_id).await?;
            }
            Command::CancelPendingAdd { torrent_id } => {
                let torrent_id = torrent_id.to_ascii_lowercase();
                self.views.record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::LIFECYCLE_TORRENT,
                    "pending_add_cancelled",
                    Some(&torrent_id),
                    "Pending torrent add cancelled",
                    &[],
                )?;
                self.drive_removal(&torrent_id).await?;
            }
            Command::RemoveStorageRoot { storage_root } => {
                self.media.revoke_all();
                self.healthy_platform_roots.remove(&storage_root);
                self.reload_storage_roots()?;
            }
            Command::SetDefaultStorageRoot { .. }
            | Command::SetShowAddOptions { .. }
            | Command::SetShowFileSelection { .. } => {}
            Command::MoveDownloadToTop { .. } | Command::MoveDownloadToBottom { .. } => {}
            Command::UpdateClientSettings { .. }
            | Command::UpdateFileSafetySettings { .. }
            | Command::ResetClientSettings => {
                let settings = self.store_mut()?.snapshot()?.client_settings;
                self.storage_file_pool
                    .set_mark_internet_origin(settings.file_safety.mark_internet_origin);
                self.session_network_config.settings = settings.clone();
                if let Some(session_network) = self.session_network.as_mut() {
                    session_network.submit_settings(settings)?;
                } else {
                    self.views.replace_network_runtime_views(
                        DhtInspectionView::suspended(self.network.policy),
                        crate::ClientSettingsRuntimeView::from_configured(settings),
                    )?;
                }
            }
            Command::UpdateTorrentSettings { torrent_id, .. } => {
                let torrent_id = torrent_id.to_ascii_lowercase();
                let limits = self
                    .store_mut()?
                    .snapshot()?
                    .torrents
                    .into_iter()
                    .find(|torrent| torrent.torrent_id == torrent_id)
                    .map(|torrent| torrent.transfer_limits);
                if self.session_network.is_some()
                    && let Some(limits) = limits
                {
                    self.ensure_torrent_runtime(&torrent_id)?
                        .peers()
                        .set_transfer_rate_limits(limits.into_engine());
                }
            }
            Command::Shutdown => {
                self.shutdown().await?;
            }
            Command::ClearAppData => unreachable!("app data clear returned before store mutation"),
            Command::ExportMagnet { .. } | Command::Snapshot => {}
        }
        if !shutting_down {
            self.reconcile_admission().await?;
            self.reconcile_discovery_catalog().await?;
        }
        Ok(response)
    }

    pub async fn add_torrent_bytes(
        &mut self,
        request: AddTorrentBytesRequest,
        source: Vec<u8>,
    ) -> Result<ResponseEnvelope, ApplicationError> {
        if let Some(updates) = &self.host_updates {
            if updates.committed() {
                return Ok(ResponseEnvelope::error(
                    request.request_id,
                    self.revision().unwrap_or_default(),
                    ErrorCode::InvalidRequest,
                    "JSTorrent is restarting for an update; retry after reconnecting",
                ));
            }
            updates.interacted();
        }
        if self.reset_incomplete {
            return Err(ApplicationError::Configuration(
                "app data clear is incomplete; retry the clear action".to_owned(),
            ));
        }
        self.reap_finished().await?;
        let prepare_request = request.clone();
        let prepared = match tokio::task::spawn_blocking(move || {
            prepare_torrent_bytes(&prepare_request, source)
        })
        .await
        .map_err(|error| ApplicationError::Join(error.to_string()))?
        {
            Ok(prepared) => prepared,
            Err((code, message)) => {
                return Ok(ResponseEnvelope::error(
                    request.request_id,
                    self.store_mut()?.revision()?,
                    code,
                    message,
                ));
            }
        };
        let existing_owner = self.store_mut()?.find_owner(prepared.full_identity())?;
        let snapshot = self.store_mut()?.snapshot()?;
        let duplicate = existing_owner.is_some();
        if !duplicate && !self.storage_roots.contains_key(&request.storage_root) {
            let known = snapshot
                .storage
                .roots
                .iter()
                .any(|root| root.root_id == request.storage_root);
            return Ok(ResponseEnvelope::error(
                request.request_id,
                self.store_mut()?.revision()?,
                if known {
                    ErrorCode::StorageNeedsRepair
                } else {
                    ErrorCode::UnknownStorageRoot
                },
                if known {
                    format!(
                        "storage root {} is unavailable and needs repair",
                        request.storage_root
                    )
                } else {
                    format!("storage root {} is not configured", request.storage_root)
                },
            ));
        }
        let durable_result = self
            .store_mut()?
            .handle_prepared_torrent_bytes(&request, &prepared);
        if durable_result.is_ok()
            && let Some(drain) = &self.product_milestone_drain
        {
            drain.notify();
        }
        let mut response = match durable_result {
            Ok(response) => response,
            Err(error) => {
                if error.is_resource_limit() {
                    let _ = self.views.record_diagnostic(
                        DiagnosticSeverity::Error,
                        category::STORAGE_IO,
                        "application_state_resource_limit",
                        None,
                        "Application state reached its configured resource limit",
                        &[],
                    );
                }
                return Err(error.into());
            }
        };
        self.apply_runtime_storage_to_response(&mut response);
        if !matches!(response.outcome, ResponseOutcome::Success { .. }) {
            return Ok(response);
        }
        let add_result = response.result.as_ref().and_then(|result| match result {
            CommandResult::AddTorrent { result } => Some(result),
            CommandResult::ExportMagnet { .. } => None,
        });
        let torrent_id = add_result
            .map(|result| result.torrent_id.clone())
            .ok_or_else(|| {
                ApplicationError::Configuration(
                    "add-torrent-bytes response omitted its torrent owner".to_owned(),
                )
            })?;
        self.refresh_views()?;
        self.reconcile_discovery_catalog().await?;
        if matches!(
            add_result.map(|result| &result.disposition),
            Some(AddTorrentDisposition::Added)
        ) {
            self.views.record_diagnostic(
                DiagnosticSeverity::Info,
                category::LIFECYCLE_TORRENT,
                "torrent_bytes_added",
                Some(&torrent_id),
                "Torrent metainfo bytes added to the session",
                &[],
            )?;
            self.start_if_possible(&torrent_id).await?;
        }
        self.reconcile_discovery_torrent(&torrent_id).await?;
        Ok(response)
    }

    pub fn revision(&self) -> Result<u64, ApplicationError> {
        Ok(self.store_mut()?.revision()?)
    }

    fn apply_runtime_storage_to_response(&self, response: &mut ResponseEnvelope) {
        if let ResponseOutcome::Success { snapshot } = &mut response.outcome {
            apply_runtime_storage_availability(snapshot, &self.storage_roots);
        }
    }

    pub fn storage_snapshot(&self) -> Result<crate::StorageSettingsSnapshot, ApplicationError> {
        let mut snapshot = self.store_mut()?.snapshot()?;
        apply_runtime_storage_availability(&mut snapshot, &self.storage_roots);
        Ok(snapshot.storage)
    }

    /// Exercises every configured platform root through the bounded broker
    /// before making it eligible for torrent work.
    pub async fn probe_platform_storage_roots(&mut self) -> Result<bool, ApplicationError> {
        self.reap_finished().await?;
        let configured = self.store_mut()?.storage_roots()?;
        let platform_roots = configured
            .iter()
            .filter(|root| matches!(root.location, StorageRootLocation::PlatformCapability))
            .map(|root| root.id.clone())
            .collect::<Vec<_>>();
        let mut healthy = BTreeSet::new();
        let mut failures = BTreeMap::new();
        for root_id in &platform_roots {
            let storage_id = format!("root-health:{root_id}");
            let reference = StorageFileReference::new(
                self.storage_file_pool.clone(),
                StorageFileKey {
                    storage_id: storage_id.clone(),
                    storage_generation: 0,
                    role: StorageFileRole::ContentRoot,
                },
                StorageFileLocator::Platform(rstorrent_engine::PlatformStorageTarget {
                    root_id: root_id.clone(),
                    storage_id,
                    storage_generation: 0,
                    role: StorageFileRole::ContentRoot,
                    path: Vec::new(),
                }),
            );
            match reference.observe().await {
                Ok(observation)
                    if observation.exists
                        && observation.kind == Some(StorageObjectKind::Directory) =>
                {
                    healthy.insert(root_id.clone());
                }
                Ok(_) => {
                    failures.insert(
                        root_id.clone(),
                        "platform storage root is missing or not a directory".to_owned(),
                    );
                }
                Err(error) => {
                    failures.insert(root_id.clone(), error.to_string());
                }
            }
        }

        let lost = self
            .healthy_platform_roots
            .difference(&healthy)
            .cloned()
            .collect::<BTreeSet<_>>();
        let repaired = healthy
            .difference(&self.healthy_platform_roots)
            .cloned()
            .collect::<BTreeSet<_>>();
        if !repaired.is_empty() {
            let affected = self
                .store_mut()?
                .snapshot()?
                .torrents
                .into_iter()
                .filter(|torrent| repaired.contains(&torrent.storage_root))
                .map(|torrent| torrent.torrent_id)
                .collect::<Vec<_>>();
            for torrent_id in affected {
                self.storage_file_pool.invalidate_storage(&torrent_id);
            }
        }
        if !lost.is_empty() {
            let affected = self
                .store_mut()?
                .snapshot()?
                .torrents
                .into_iter()
                .filter(|torrent| lost.contains(&torrent.storage_root))
                .map(|torrent| torrent.torrent_id)
                .collect::<Vec<_>>();
            for torrent_id in affected {
                let resume = self.load_resume_conservative(&torrent_id)?;
                self.unregister_incoming(&torrent_id).await?;
                self.join_active_content(&torrent_id).await?;
                self.storage_file_pool.invalidate_storage(&torrent_id);
                let detail = failures
                    .get(&resume.storage_root)
                    .map_or("platform storage root is unavailable", String::as_str);
                self.store_mut()?
                    .mark_awaiting_storage(&torrent_id, Some(detail))?;
            }
        }

        self.healthy_platform_roots = healthy;
        self.storage_file_pool.take_platform_root_failures();
        self.set_storage_roots(available_storage_roots(
            configured,
            &self.healthy_platform_roots,
        ));
        for (root_id, detail) in &failures {
            self.views.record_diagnostic(
                DiagnosticSeverity::Warning,
                category::PLATFORM_ADAPTER,
                "platform_storage_root_unavailable",
                None,
                "Platform storage root is unavailable",
                &[("root", root_id), ("detail", detail)],
            )?;
        }
        self.reconcile_admission().await?;
        self.reconcile_incoming_catalog().await?;
        self.reconcile_discovery_catalog().await?;
        self.refresh_views()?;
        Ok(failures.is_empty())
    }

    async fn reconcile_platform_root_failures(&mut self) -> Result<(), ApplicationError> {
        if self.storage_file_pool.take_origin_marking_failures() != 0 {
            self.views.record_diagnostic(DiagnosticSeverity::Warning, category::STORAGE_IO, "internet_origin_marking_failed", None, "OS internet-origin marking failed; the destination may not support download labels", &[])?;
        }
        let failures = self.storage_file_pool.take_platform_root_failures();
        if failures.is_empty() {
            return Ok(());
        }
        let lost = failures
            .iter()
            .map(|(root_id, _)| root_id)
            .filter(|root_id| self.healthy_platform_roots.contains(*root_id))
            .cloned()
            .collect::<BTreeSet<_>>();
        if lost.is_empty() {
            return Ok(());
        }
        for root_id in &lost {
            self.healthy_platform_roots.remove(root_id);
        }
        let configured = self.store_mut()?.storage_roots()?;
        self.set_storage_roots(available_storage_roots(
            configured,
            &self.healthy_platform_roots,
        ));
        let affected = self
            .store_mut()?
            .snapshot()?
            .torrents
            .into_iter()
            .filter(|torrent| lost.contains(&torrent.storage_root))
            .map(|torrent| (torrent.torrent_id, torrent.storage_root))
            .collect::<Vec<_>>();
        for (torrent_id, root_id) in affected {
            self.unregister_incoming(&torrent_id).await?;
            self.join_active_content(&torrent_id).await?;
            self.storage_file_pool.invalidate_storage(&torrent_id);
            let detail = failures
                .iter()
                .find(|(failed_root, _)| failed_root == &root_id)
                .map(|(_, failure)| failure.to_string())
                .unwrap_or_else(|| "platform storage root is unavailable".to_owned());
            self.store_mut()?
                .mark_awaiting_storage(&torrent_id, Some(&detail))?;
        }
        for (root_id, failure) in failures {
            if !lost.contains(&root_id) {
                continue;
            }
            let detail = failure.to_string();
            self.views.record_diagnostic(
                DiagnosticSeverity::Warning,
                category::PLATFORM_ADAPTER,
                "platform_storage_root_lost",
                None,
                "Platform storage root became unavailable",
                &[("root", &root_id), ("detail", &detail)],
            )?;
        }
        self.refresh_views()?;
        self.reconcile_discovery_catalog().await?;
        Ok(())
    }

    pub fn incoming_peer_snapshot(&self) -> Option<IncomingPeerServiceSnapshot> {
        self.session_network
            .as_ref()
            .and_then(SessionNetworkRuntime::incoming_peer_snapshot)
    }

    pub fn utp_snapshot(&self) -> Option<rstorrent_engine::UtpServiceSnapshot> {
        self.session_network
            .as_ref()
            .and_then(SessionNetworkRuntime::utp_handle)
            .map(|handle| handle.snapshot())
    }

    pub fn session_udp_snapshot(&self) -> Option<rstorrent_engine::SessionUdpSnapshot> {
        self.session_network
            .as_ref()
            .map(SessionNetworkRuntime::session_udp_snapshot)
    }

    pub fn session_download_resource_snapshot(&self) -> SessionDownloadResourceSnapshot {
        self.session_download_resources.snapshot()
    }

    pub fn peer_budget_snapshot(&self) -> rstorrent_engine::PeerBudgetSnapshot {
        self.session_network
            .as_ref()
            .map(|network| network.peer_budget().snapshot())
            .unwrap_or(rstorrent_engine::PeerBudgetSnapshot {
                configured_limit: 0,
                effective_limit: 0,
                incoming_slack: 0,
                outgoing_connecting: 0,
                outgoing_established: 0,
                incoming_connecting: 0,
                incoming_established: 0,
                total: 0,
                total_high_water: 0,
            })
    }

    pub fn bandwidth_snapshot(&self) -> rstorrent_engine::SessionBandwidthSnapshot {
        self.session_network
            .as_ref()
            .map(SessionNetworkRuntime::bandwidth_snapshot)
            .unwrap_or_default()
    }

    fn accounting_activities(&self) -> Vec<AccountingActivity> {
        self.torrent_runtimes
            .values()
            .map(|runtime| {
                let active_download = runtime.active_download();
                let admitted_download =
                    active_download.is_some_and(|active| !active.control.checking_is_paused());
                let full_seed =
                    active_download.is_none() && runtime.handle().has_seed_registration();
                AccountingActivity {
                    torrent_id: runtime.handle().identity().torrent_id(),
                    generation: runtime.generation(),
                    active: admitted_download || full_seed,
                    finished: full_seed,
                    seeding: full_seed,
                }
            })
            .collect()
    }

    fn maintain_admission_inactivity(&mut self) -> Result<bool, ApplicationError> {
        let now_seconds = self.admission_started_at.elapsed().as_secs();
        let samples = self
            .torrent_runtimes
            .iter()
            .filter_map(|(torrent_id, runtime)| {
                let selected_finished = if runtime
                    .active_download()
                    .is_some_and(|active| active.control.checker_snapshot().is_none())
                {
                    false
                } else if runtime.handle().has_seed_registration() {
                    true
                } else {
                    return None;
                };
                let peers = runtime.peers().connection_snapshot();
                let upload_rate = peers.iter().fold(0_u64, |total, peer| {
                    total.saturating_add(peer.upload.map_or(0, |upload| upload.payload_rate))
                });
                let download_rate = peers.iter().fold(0_u64, |total, peer| {
                    total.saturating_add(
                        peer.content
                            .map_or(0, |content| content.observed_payload_rate)
                            .try_into()
                            .unwrap_or(u64::MAX),
                    )
                });
                Some((
                    torrent_id.clone(),
                    runtime.generation(),
                    selected_finished,
                    rate_is_inactive(selected_finished, upload_rate, download_rate),
                ))
            })
            .collect::<Vec<_>>();
        let active = samples
            .iter()
            .map(|(torrent_id, _, _, _)| torrent_id.clone())
            .collect::<BTreeSet<_>>();
        self.admission_inactivity
            .retain(|torrent_id, _| active.contains(torrent_id));

        let mut changed = false;
        for (torrent_id, generation, selected_finished, observed_inactive) in samples {
            let entry = self.admission_inactivity.entry(torrent_id).or_default();
            if entry.generation != generation || entry.selected_finished != selected_finished {
                *entry = AdmissionInactivityState {
                    generation,
                    selected_finished,
                    state: InactivityState::default(),
                };
            }
            changed |= entry
                .state
                .observe(now_seconds, observed_inactive)
                .map_err(|error| ApplicationError::Configuration(error.to_string()))?
                .is_some();
        }
        Ok(changed)
    }

    fn torrent_inactive(&self, torrent_id: &str, generation: u64) -> bool {
        self.admission_inactivity
            .get(torrent_id)
            .is_some_and(|entry| entry.generation == generation && entry.state.inactive())
    }

    fn maintain_accounting(&mut self, force: bool) -> Result<(), ApplicationError> {
        self.accounting
            .observe_activities(&self.accounting_activities())
            .map_err(|error| ApplicationError::Persistence(error.to_string()))?;
        self.flush_accounting(force)
    }

    fn flush_accounting(&mut self, force: bool) -> Result<(), ApplicationError> {
        let updates = self
            .accounting
            .prepare_flush(force)
            .map_err(|error| ApplicationError::Persistence(error.to_string()))?;
        if updates.is_empty() {
            return Ok(());
        }
        self.store_mut()?.replace_accounting_batch(&updates)?;
        self.accounting
            .acknowledge(&updates)
            .map_err(|error| ApplicationError::Persistence(error.to_string()))?;
        Ok(())
    }

    #[cfg(test)]
    fn accounting_high_water(
        &self,
    ) -> Result<crate::accounting::AccountingHighWater, ApplicationError> {
        self.accounting
            .high_water()
            .map_err(|error| ApplicationError::Persistence(error.to_string()))
    }

    pub async fn ensure_maintenance_owner(service: &Arc<tokio::sync::Mutex<Self>>) {
        let (admission_wake, discovery_wake, accounting_wake, cancellation) = {
            let mut service = service.lock().await;
            if service.maintenance_started {
                return;
            }
            service.maintenance_started = true;
            (
                service.admission_wake.clone(),
                service.discovery_wake.clone(),
                service.accounting_wake.clone(),
                service.maintenance_cancellation.clone(),
            )
        };
        let weak_service = Arc::downgrade(service);
        let task = tokio::spawn(async move {
            let mut accounting_tick = tokio::time::interval(Duration::from_secs(1));
            accounting_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut admission_tick =
                tokio::time::interval(Duration::from_secs(AUTO_MANAGE_INTERVAL_SECONDS));
            admission_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let action = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => break,
                    _ = admission_wake.notified() => MaintenanceAction::Admission,
                    _ = discovery_wake.notified() => MaintenanceAction::Discovery,
                    _ = accounting_wake.notified() => MaintenanceAction::Accounting,
                    _ = admission_tick.tick() => MaintenanceAction::Admission,
                    _ = accounting_tick.tick() => MaintenanceAction::Accounting,
                };
                let Some(service) = weak_service.upgrade() else {
                    break;
                };
                let mut service = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => break,
                    service = service.lock() => service,
                };
                let inactivity_changed = service.maintain_admission_inactivity();
                if matches!(inactivity_changed, Ok(true)) {
                    service.admission_wake.notify_one();
                }
                let result = inactivity_changed.and_then(|_| service.maintain_accounting(false));
                let result = if result.is_err() || service.session_network.is_none() {
                    result
                } else {
                    match action {
                        MaintenanceAction::Admission => service.reconcile_admission().await,
                        MaintenanceAction::Discovery => service.reconcile_discovery_catalog().await,
                        MaintenanceAction::Accounting => Ok(()),
                    }
                };
                let result = result.and_then(|()| service.maintain_accounting(false));
                if let Err(error) = result {
                    let detail = error.to_string();
                    let (code, message) = match action {
                        MaintenanceAction::Admission => (
                            "download_admission_reconcile_failed",
                            "Automatic download admission could not converge",
                        ),
                        MaintenanceAction::Discovery => (
                            "discovery_advertisement_reconcile_failed",
                            "Active-route advertisement could not converge",
                        ),
                        MaintenanceAction::Accounting => (
                            "torrent_accounting_checkpoint_failed",
                            "Durable torrent accounting could not checkpoint",
                        ),
                    };
                    let _ = service.views.record_diagnostic(
                        DiagnosticSeverity::Error,
                        category::LIFECYCLE_SESSION,
                        code,
                        None,
                        message,
                        &[("detail", &detail)],
                    );
                }
            }
        });
        service.lock().await.maintenance_task = Some(task);
    }

    #[doc(hidden)]
    pub async fn ensure_optional_maintenance_owner(
        service: &Arc<tokio::sync::Mutex<Option<Self>>>,
    ) {
        let (admission_wake, discovery_wake, accounting_wake, cancellation) = {
            let mut service = service.lock().await;
            let Some(service) = service.as_mut() else {
                return;
            };
            if service.maintenance_started {
                return;
            }
            service.maintenance_started = true;
            (
                service.admission_wake.clone(),
                service.discovery_wake.clone(),
                service.accounting_wake.clone(),
                service.maintenance_cancellation.clone(),
            )
        };
        let weak_service = Arc::downgrade(service);
        let task = tokio::spawn(async move {
            let mut accounting_tick = tokio::time::interval(Duration::from_secs(1));
            accounting_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut admission_tick =
                tokio::time::interval(Duration::from_secs(AUTO_MANAGE_INTERVAL_SECONDS));
            admission_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let action = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => break,
                    _ = admission_wake.notified() => MaintenanceAction::Admission,
                    _ = discovery_wake.notified() => MaintenanceAction::Discovery,
                    _ = accounting_wake.notified() => MaintenanceAction::Accounting,
                    _ = admission_tick.tick() => MaintenanceAction::Admission,
                    _ = accounting_tick.tick() => MaintenanceAction::Accounting,
                };
                let Some(service) = weak_service.upgrade() else {
                    break;
                };
                let mut service = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => break,
                    service = service.lock() => service,
                };
                let Some(service) = service.as_mut() else {
                    break;
                };
                let inactivity_changed = service.maintain_admission_inactivity();
                if matches!(inactivity_changed, Ok(true)) {
                    service.admission_wake.notify_one();
                }
                let result = inactivity_changed.and_then(|_| service.maintain_accounting(false));
                let result = if result.is_err() || service.session_network.is_none() {
                    result
                } else {
                    match action {
                        MaintenanceAction::Admission => service.reconcile_admission().await,
                        MaintenanceAction::Discovery => service.reconcile_discovery_catalog().await,
                        MaintenanceAction::Accounting => Ok(()),
                    }
                };
                let result = result.and_then(|()| service.maintain_accounting(false));
                if let Err(error) = result {
                    let detail = error.to_string();
                    let (code, message) = match action {
                        MaintenanceAction::Admission => (
                            "download_admission_reconcile_failed",
                            "Automatic download admission could not converge",
                        ),
                        MaintenanceAction::Discovery => (
                            "discovery_advertisement_reconcile_failed",
                            "Active-route advertisement could not converge",
                        ),
                        MaintenanceAction::Accounting => (
                            "torrent_accounting_checkpoint_failed",
                            "Durable torrent accounting could not checkpoint",
                        ),
                    };
                    let _ = service.views.record_diagnostic(
                        DiagnosticSeverity::Error,
                        category::LIFECYCLE_SESSION,
                        code,
                        None,
                        message,
                        &[("detail", &detail)],
                    );
                }
            }
        });
        let mut service = service.lock().await;
        if let Some(service) = service.as_mut() {
            service.maintenance_task = Some(task);
        } else {
            task.abort();
        }
    }

    /// Issues one opt-in interoperability diagnostic against the active or
    /// most recently deleted IPv6 pinhole without exposing its volatile ID.
    #[doc(hidden)]
    pub async fn ipv6_pinhole_packets_for_diagnostics(
        &self,
        deleted: bool,
    ) -> Option<crate::Ipv6PinholeDiagnosticResult> {
        self.session_network
            .as_ref()?
            .ipv6_pinhole_packets_for_diagnostics(deleted)
            .await
    }

    pub fn mse_dh_work_snapshot(&self) -> rstorrent_engine::MseDhWorkSnapshot {
        self.session_network
            .as_ref()
            .map(|network| network.mse_dh().snapshot())
            .unwrap_or(rstorrent_engine::MseDhWorkSnapshot {
                waiting: 0,
                active: 0,
                high_water: 0,
                tracked: 0,
                closed: true,
            })
    }

    pub fn suggested_storage_root_path(
        &self,
        repair_root: Option<&str>,
    ) -> Result<Option<PathBuf>, ApplicationError> {
        let store = self.store_mut()?;
        let snapshot = store.snapshot()?;
        let roots = store.storage_roots()?;
        if let Some(root_id) = repair_root {
            let root = snapshot
                .storage
                .roots
                .iter()
                .find(|root| root.root_id == root_id)
                .ok_or_else(|| {
                    ApplicationError::Configuration(format!(
                        "storage root {root_id} is not configured"
                    ))
                })?;
            if root.availability == crate::StorageRootAvailability::Available {
                return Err(ApplicationError::Configuration(
                    "an available root cannot be re-selected; torrent relocation is not implemented"
                        .to_owned(),
                ));
            }
        }
        let preferred = repair_root
            .map(str::to_owned)
            .or(snapshot.storage.default_root);
        let candidate = preferred
            .as_deref()
            .and_then(|root_id| roots.iter().find(|root| root.id == root_id))
            .or_else(|| {
                roots.iter().find(|root| {
                    matches!(&root.location, StorageRootLocation::Path(path) if path.is_dir())
                })
            });
        Ok(candidate.and_then(|root| match &root.location {
            StorageRootLocation::Path(path) if path.is_dir() => Some(path.clone()),
            StorageRootLocation::Path(path) => path
                .ancestors()
                .skip(1)
                .find(|ancestor| ancestor.is_dir())
                .map(Path::to_path_buf),
            StorageRootLocation::PlatformCapability => None,
        }))
    }

    pub fn install_path_storage_root(
        &mut self,
        selected_path: &Path,
    ) -> Result<StorageRootSnapshot, ApplicationError> {
        if self.reset_incomplete {
            return Err(ApplicationError::Configuration(
                "app data clear is incomplete; retry the clear action".to_owned(),
            ));
        }
        let path = validate_selected_directory(selected_path)?;
        let label = storage_root_label(&path);
        let root_id = self.allocate_storage_root_id()?;
        let (_, installed_id) = self
            .store_mut()?
            .install_path_storage_root(&root_id, &label, &path)?;
        self.reload_storage_roots()?;
        self.refresh_views()?;
        self.storage_snapshot()?
            .roots
            .into_iter()
            .find(|root| root.root_id == installed_id)
            .ok_or_else(|| {
                ApplicationError::Configuration(
                    "installed storage root is missing from the durable snapshot".to_owned(),
                )
            })
    }

    pub async fn install_platform_storage_root(
        &mut self,
        root_id: &str,
        label: &str,
        make_default: bool,
    ) -> Result<StorageRootSnapshot, ApplicationError> {
        self.probe_platform_storage_root_candidate(root_id).await?;
        self.store_mut()?
            .install_platform_storage_root(root_id, label, make_default)?;
        self.healthy_platform_roots.insert(root_id.to_owned());
        self.reload_storage_roots()?;
        self.refresh_views()?;
        self.storage_snapshot()?
            .roots
            .into_iter()
            .find(|root| root.root_id == root_id)
            .ok_or_else(|| {
                ApplicationError::Configuration(
                    "installed platform root is missing from the durable snapshot".to_owned(),
                )
            })
    }

    pub async fn repair_platform_storage_root(
        &mut self,
        root_id: &str,
        label: &str,
    ) -> Result<(StorageRootSnapshot, Vec<String>), ApplicationError> {
        let root = self
            .storage_snapshot()?
            .roots
            .into_iter()
            .find(|root| root.root_id == root_id)
            .ok_or_else(|| {
                ApplicationError::Configuration(format!("storage root {root_id} is not configured"))
            })?;
        if root.availability == crate::StorageRootAvailability::Available && root.label == label {
            return Ok((root, Vec::new()));
        }
        if root.availability == crate::StorageRootAvailability::Available {
            return Err(ApplicationError::Configuration(
                "an available platform root cannot be repaired".to_owned(),
            ));
        }
        let restarts = self.prepare_platform_storage_replacement(root_id).await?;
        self.probe_platform_storage_root_candidate(root_id).await?;
        self.store_mut()?
            .repair_platform_storage_root(root_id, label)?;
        self.healthy_platform_roots.insert(root_id.to_owned());
        self.reload_storage_roots()?;
        self.refresh_views()?;
        let root = self
            .storage_snapshot()?
            .roots
            .into_iter()
            .find(|root| root.root_id == root_id)
            .ok_or_else(|| {
                ApplicationError::Configuration(
                    "repaired platform root is missing from the durable snapshot".to_owned(),
                )
            })?;
        Ok((root, restarts))
    }

    /// Stops all torrent I/O under a platform root before the platform
    /// releases its grant. Torrents bound to it keep their binding and verified
    /// state and wait for the root to be repaired; an unreferenced root is
    /// deleted. A current root is replaced by the first other available root.
    pub async fn detach_platform_storage_root(
        &mut self,
        root_id: &str,
    ) -> Result<PlatformStorageDetach, ApplicationError> {
        self.reap_finished().await?;
        if !self.configured_platform_root(root_id)? {
            return Err(ApplicationError::Configuration(format!(
                "storage root {root_id} is not a platform capability"
            )));
        }
        // Platform deletion of a removed torrent's files needs the grant.
        if let Some(removal) = self
            .store_mut()?
            .load_removals()?
            .into_iter()
            .find(|removal| removal.storage_root == root_id)
        {
            return Err(ApplicationError::Busy(removal.torrent_id));
        }
        // Make the root unavailable first so admission cannot restart its
        // torrents while they are joined.
        self.healthy_platform_roots.remove(root_id);
        self.reload_storage_roots()?;
        let affected = self
            .store_mut()?
            .snapshot()?
            .torrents
            .into_iter()
            .filter(|torrent| torrent.storage_root == root_id)
            .map(|torrent| torrent.torrent_id)
            .collect::<Vec<_>>();
        for torrent_id in &affected {
            self.media.revoke_torrent(torrent_id);
            self.unregister_incoming(torrent_id).await?;
            self.join_active_content(torrent_id).await?;
            self.storage_file_pool.invalidate_storage(torrent_id);
            self.store_mut()?
                .mark_awaiting_storage(torrent_id, Some("download folder was removed"))?;
        }
        let replacement = self
            .storage_roots
            .keys()
            .find(|candidate| candidate.as_str() != root_id)
            .cloned();
        let removed = self
            .store_mut()?
            .detach_platform_storage_root(root_id, replacement.as_deref())?;
        self.storage_file_pool.clear_platform_root_failure(root_id);
        self.reload_storage_roots()?;
        self.views.record_diagnostic(
            DiagnosticSeverity::Info,
            category::PLATFORM_ADAPTER,
            "platform_storage_root_detached",
            None,
            "Platform storage root detached",
            &[
                ("root", root_id),
                ("removed", if removed { "true" } else { "false" }),
                ("torrents", &affected.len().to_string()),
            ],
        )?;
        self.reconcile_admission().await?;
        self.reconcile_incoming_catalog().await?;
        self.reconcile_discovery_catalog().await?;
        self.refresh_views()?;
        Ok(PlatformStorageDetach {
            removed,
            affected_torrent_ids: affected,
            default_root: self.storage_snapshot()?.default_root,
        })
    }

    async fn probe_platform_storage_root_candidate(
        &mut self,
        root_id: &str,
    ) -> Result<(), ApplicationError> {
        self.reap_finished().await?;
        let storage_id = format!("root-candidate:{root_id}");
        let reference = StorageFileReference::new(
            self.storage_file_pool.clone(),
            StorageFileKey {
                storage_id: storage_id.clone(),
                storage_generation: 0,
                role: StorageFileRole::ContentRoot,
            },
            StorageFileLocator::Platform(rstorrent_engine::PlatformStorageTarget {
                root_id: root_id.to_owned(),
                storage_id,
                storage_generation: 0,
                role: StorageFileRole::ContentRoot,
                path: Vec::new(),
            }),
        );
        let observation = reference.observe().await;
        self.storage_file_pool.clear_platform_root_failure(root_id);
        let observation =
            observation.map_err(|error| ApplicationError::Configuration(error.to_string()))?;
        if !observation.exists || observation.kind != Some(StorageObjectKind::Directory) {
            return Err(ApplicationError::Configuration(
                "selected platform storage root is missing or not a directory".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn repair_path_storage_root(
        &mut self,
        root_id: &str,
        selected_path: &Path,
    ) -> Result<StorageRootSnapshot, ApplicationError> {
        let snapshot = self.storage_snapshot()?;
        let root = snapshot
            .roots
            .iter()
            .find(|root| root.root_id == root_id)
            .ok_or_else(|| {
                ApplicationError::Configuration(format!("storage root {root_id} is not configured"))
            })?;
        if root.availability == crate::StorageRootAvailability::Available {
            return Err(ApplicationError::Configuration(
                "an available root cannot be re-selected; torrent relocation is not implemented"
                    .to_owned(),
            ));
        }
        for active_torrent in self.active_download_ids() {
            let resume = self.store_mut()?.load_resume(&active_torrent)?;
            if resume.storage_root == root_id {
                return Err(ApplicationError::Busy(active_torrent));
            }
        }
        let path = validate_selected_directory(selected_path)?;
        let label = storage_root_label(&path);
        self.store_mut()?
            .repair_path_storage_root(root_id, &label, &path)?;
        self.reload_storage_roots()?;
        self.refresh_views()?;
        self.storage_snapshot()?
            .roots
            .into_iter()
            .find(|root| root.root_id == root_id)
            .ok_or_else(|| {
                ApplicationError::Configuration(
                    "repaired storage root is missing from the durable snapshot".to_owned(),
                )
            })
    }

    pub fn allocate_storage_root_id(&self) -> Result<String, ApplicationError> {
        let existing = self
            .store_mut()?
            .storage_roots()?
            .into_iter()
            .map(|root| root.id)
            .collect::<std::collections::BTreeSet<_>>();
        for _ in 0..4 {
            let mut bytes = [0_u8; 16];
            getrandom::fill(&mut bytes)
                .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
            let mut id = String::with_capacity(37);
            id.push_str("root_");
            for byte in bytes {
                use std::fmt::Write as _;
                write!(&mut id, "{byte:02x}").expect("writing to String cannot fail");
            }
            if !existing.contains(&id) {
                return Ok(id);
            }
        }
        Err(ApplicationError::Configuration(
            "could not allocate a unique storage root ID".to_owned(),
        ))
    }

    fn reload_storage_roots(&mut self) -> Result<(), ApplicationError> {
        let roots = self.store_mut()?.storage_roots()?;
        self.set_storage_roots(available_storage_roots(roots, &self.healthy_platform_roots));
        Ok(())
    }

    fn set_storage_roots(&mut self, roots: BTreeMap<String, StorageRootLocation>) {
        self.storage_roots = Arc::new(roots);
        if let Some(manifests) = &self.download_manifests {
            manifests.set_storage_roots(self.storage_roots.clone());
        }
    }

    fn download_manifest_queue(&self) -> Option<DownloadManifestQueue> {
        self.download_manifests
            .as_ref()
            .map(DownloadManifestWriter::queue)
    }

    fn mark_download_manifest(&self, torrent_id: &str) {
        if let Some(manifests) = &self.download_manifests {
            manifests.queue().mark(torrent_id);
        }
    }

    fn configured_platform_root(&self, root_id: &str) -> Result<bool, ApplicationError> {
        Ok(self.store_mut()?.storage_roots()?.into_iter().any(|root| {
            root.id == root_id && matches!(root.location, StorageRootLocation::PlatformCapability)
        }))
    }

    pub fn set_host_update_control(&mut self, updates: Arc<dyn crate::HostUpdateControl>) {
        self.host_updates = Some(updates);
    }

    pub fn host_update_client_connected(&self, owner: &ViewSetOwner) {
        if let Some(updates) = &self.host_updates {
            updates.connected(owner.as_str());
        }
    }

    pub fn automatic_update_blocked(&self) -> bool {
        let media = self.media_resource_snapshot();
        media.active_bodies != 0
            || media.active_streaming_leases != 0
            || self.store.lock().map_or(true, |store| {
                store.has_pending_file_selection().unwrap_or(true)
            })
    }

    pub fn api_hello(&self) -> crate::ApiHello {
        let mut hello = crate::ApiHello::default();
        if self.host_updates.is_none() {
            hello
                .capabilities
                .retain(|capability| capability != crate::host_capabilities::DESKTOP_AUTO_UPDATES);
        }
        hello.limits.lease_millis = self.views.view_set_lease().as_millis().to_string();
        hello.product = self
            .reset_config
            .product
            .as_ref()
            .map(|product| crate::ApiProductInfo {
                kind: product.kind.clone(),
                version: product.version.clone(),
                build_id: product.build_id.clone(),
                target: product.target.clone(),
                identifier: product.identifier.clone(),
                profile_id: self.reset_config.profile_id.clone(),
                profile_location: self
                    .reset_config
                    .durable_profile_root()
                    .map(|root| root.display().to_string()),
            });
        hello
    }

    pub fn subscribe(&self, spec: SubscriptionSpec) -> Result<ViewSubscription, ApplicationError> {
        Ok(self.views.subscribe(spec)?)
    }

    pub fn subscription_handle(&self) -> ApplicationSubscriptions {
        self.subscriptions.clone()
    }

    pub fn open_view_set(
        &self,
        owner: ViewSetOwner,
        request: OpenViewSetRequest,
    ) -> Result<OpenViewSetResponse, ViewSetError> {
        self.views.open_view_set(owner, request)
    }

    pub fn update_view_set(
        &self,
        owner: &ViewSetOwner,
        view_set_id: &str,
        request: UpdateViewSetRequest,
    ) -> Result<(), ViewSetError> {
        self.views.update_view_set(owner, view_set_id, request)
    }

    pub fn view_set(
        &self,
        owner: &ViewSetOwner,
        view_set_id: &str,
    ) -> Result<ViewSet, ViewSetError> {
        self.views.view_set(owner, view_set_id)
    }

    pub fn close_view_set(
        &self,
        owner: &ViewSetOwner,
        view_set_id: &str,
    ) -> Result<(), ViewSetError> {
        self.views.close_view_set(owner, view_set_id)
    }

    pub fn close_view_sets(&self) {
        self.views.close_all_view_sets();
    }

    pub fn close_owner_view_sets(&self, owner: &ViewSetOwner) {
        if let Some(updates) = &self.host_updates {
            updates.disconnected(owner.as_str());
        }
        self.views.close_owner_view_sets(owner);
    }

    pub async fn platform_file_plan(
        &mut self,
        torrent_id: &str,
        file_index: u32,
    ) -> Result<PlatformFilePlan, ApplicationError> {
        self.reap_finished().await?;
        let torrent_id = torrent_id.to_ascii_lowercase();
        let resume = self.load_resume_conservative(&torrent_id)?;
        if resume.verification.is_pending()
            || matches!(
                resume.state,
                TorrentState::Checking | TorrentState::NeedsRepair | TorrentState::Error
            )
            || !self.storage_roots.contains_key(&resume.storage_root)
        {
            return Err(ApplicationError::Configuration(
                "torrent has no shareable verified platform file".to_owned(),
            ));
        }
        let content = parse_resume_content(&resume)
            .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
        let index = usize::try_from(file_index).map_err(|_| {
            ApplicationError::Configuration("file index exceeds this platform".to_owned())
        })?;
        let layout = ContentLayout::from_content(&content);
        let file = layout.files().get(index).ok_or_else(|| {
            ApplicationError::Configuration("file index is outside verified metadata".to_owned())
        })?;
        if file.padding {
            return Err(ApplicationError::Configuration(
                "padding files cannot be shared".to_owned(),
            ));
        }
        let have = resume.have.ok_or_else(|| {
            ApplicationError::Configuration("torrent has no verified piece state".to_owned())
        })?;
        let pieces = layout
            .file_piece_range(index)
            .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
        if pieces.is_some_and(|pieces| {
            pieces.into_iter().any(|piece| {
                !usize::try_from(piece)
                    .ok()
                    .and_then(|index| have.pieces().get(index))
                    .copied()
                    .unwrap_or(false)
            })
        }) {
            return Err(ApplicationError::Configuration(
                "file is not completely verified".to_owned(),
            ));
        }
        let artifact = DirectContentLayout::from_content(&content)
            .map_err(|error| ApplicationError::Configuration(error.to_string()))?
            .files
            .into_iter()
            .find(|artifact| artifact.file_index == index)
            .ok_or_else(|| {
                ApplicationError::Configuration("verified file layout is absent".to_owned())
            })?;
        Ok(PlatformFilePlan {
            torrent_id,
            storage_root: resume.storage_root,
            components: artifact.qualified_components,
            length: file.length,
        })
    }

    /// Create one opaque, in-memory verified-file authority without requiring
    /// an HTTP media origin. Remote transports keep this token inside the
    /// native owner and expose only their own circuit-bound signaling.
    pub async fn create_completed_media_capability(
        &mut self,
        torrent_id: &str,
        file_index: u32,
    ) -> Result<CompletedMediaCapability, ApplicationError> {
        let plan = self.platform_file_plan(torrent_id, file_index).await?;
        let resume = self.load_resume_conservative(&plan.torrent_id)?;
        let content = parse_resume_content(&resume)
            .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
        let index = usize::try_from(file_index).map_err(|_| {
            ApplicationError::Configuration("file index exceeds this platform".to_owned())
        })?;
        let have = resume.have.as_ref().ok_or_else(|| {
            ApplicationError::Configuration("torrent has no verified piece state".to_owned())
        })?;
        let storage_root = self
            .storage_roots
            .get(&resume.storage_root)
            .ok_or_else(|| {
                ApplicationError::Configuration("storage root is unavailable".to_owned())
            })?;
        let read_jobs = self.media.read_jobs();
        let reader = match storage_root {
            StorageRootLocation::Path(root) => {
                VerifiedFileReader::open_verified_content_with_pool(
                    root,
                    &content,
                    have.pieces(),
                    index,
                    self.storage_file_pool.clone(),
                    resume.torrent_id,
                    read_jobs,
                )
                .await
            }
            StorageRootLocation::PlatformCapability => {
                VerifiedFileReader::open_verified_content_with_platform(
                    &PlatformStorageSpec {
                        pool: self.storage_file_pool.clone(),
                        root_id: resume.storage_root,
                        storage_id: plan.torrent_id.clone(),
                        content_shape: ContentShape::from_content(&content),
                        content_name: content.name().to_owned(),
                        storage_generation: 1,
                    },
                    &content,
                    have.pieces(),
                    index,
                    read_jobs,
                )
                .await
            }
        }
        .map_err(|error| {
            ApplicationError::Configuration(format!("open verified direct file: {error}"))
        })?;
        let token = self
            .media
            .create_internal(plan.torrent_id, file_index, reader)
            .map_err(|error| match error {
                MediaRegistryError::ResourceLimit => {
                    ApplicationError::Configuration("direct-file capability limit".to_owned())
                }
                MediaRegistryError::Random(error) => ApplicationError::Configuration(format!(
                    "allocate direct-file capability: {error}"
                )),
                MediaRegistryError::ServerUnavailable => ApplicationError::Configuration(
                    "internal direct-file capability is unavailable".to_owned(),
                ),
            })?;
        Ok(CompletedMediaCapability {
            token,
            length: plan.length,
        })
    }

    pub fn storage_file_pool_snapshot(&self) -> StorageFilePoolSnapshot {
        self.storage_file_pool.snapshot()
    }

    pub async fn mark_storage_unavailable(
        &mut self,
        torrent_id: &str,
        message: &str,
    ) -> Result<(), ApplicationError> {
        self.reap_finished().await?;
        let torrent_id = torrent_id.to_ascii_lowercase();
        if self.active_download_for(&torrent_id).is_some() {
            return Err(ApplicationError::Busy(torrent_id));
        }
        self.load_resume_conservative(&torrent_id)?;
        self.store_mut()?
            .mark_awaiting_storage(&torrent_id, Some(message))?;
        self.storage_file_pool.invalidate_storage(&torrent_id);
        self.refresh_views()?;
        Ok(())
    }

    pub async fn prepare_platform_storage_replacement(
        &mut self,
        root_id: &str,
    ) -> Result<Vec<String>, ApplicationError> {
        self.reap_finished().await?;
        if !matches!(
            self.store_mut()?
                .storage_roots()?
                .into_iter()
                .find(|root| root.id == root_id)
                .map(|root| root.location),
            Some(StorageRootLocation::PlatformCapability),
        ) {
            return Err(ApplicationError::Configuration(format!(
                "storage root {root_id} is not a platform capability"
            )));
        }
        let mut restarts = Vec::new();
        for torrent_id in self.active_download_ids() {
            let resume = self.load_resume_conservative(&torrent_id)?;
            if resume.storage_root == root_id {
                restarts.push(torrent_id);
            }
        }
        for torrent_id in &restarts {
            self.pause(torrent_id).await?;
        }
        self.storage_file_pool.invalidate_all();
        self.healthy_platform_roots.remove(root_id);
        self.reload_storage_roots()?;
        self.refresh_views()?;
        Ok(restarts)
    }

    pub async fn platform_removal_plan(
        &mut self,
        torrent_id: &str,
    ) -> Result<PlatformRemovalPlan, ApplicationError> {
        self.reap_finished().await?;
        let torrent_id = torrent_id.to_ascii_lowercase();
        let removal = self.store_mut()?.load_removal(&torrent_id)?;
        if removal.policy != RemovalDataPolicy::DeleteData
            || removal.state != RemovalState::AwaitingPlatform
            || !self.configured_platform_root(&removal.storage_root)?
        {
            return Err(ApplicationError::Configuration(
                "torrent is not awaiting platform data removal".to_owned(),
            ));
        }
        let resume = self.load_resume_conservative(&torrent_id)?;
        let content = parse_resume_content(&resume)
            .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
        self.storage_file_pool.invalidate_storage(&torrent_id);
        let manifest = direct_payload_manifest(&content)?;
        Ok(PlatformRemovalPlan {
            operation_id: removal.operation_id,
            torrent_id,
            storage_root: removal.storage_root,
            name: content.name().to_owned(),
            tree: manifest.tree,
            files: manifest.files,
            directories: manifest.directories,
            download_manifests: crate::download_manifest::manifest_artifact_names(
                resume.info_hashes,
            ),
        })
    }

    pub async fn confirm_platform_removal(
        &mut self,
        torrent_id: &str,
        operation_id: &str,
    ) -> Result<(), ApplicationError> {
        self.reap_finished().await?;
        let torrent_id = torrent_id.to_ascii_lowercase();
        let removal = self.store_mut()?.load_removal(&torrent_id)?;
        if removal.state != RemovalState::AwaitingPlatform || removal.operation_id != operation_id {
            return Err(ApplicationError::Configuration(
                "platform removal confirmation is stale".to_owned(),
            ));
        }
        self.prepare_torrent_runtime_removal(&torrent_id)?;
        self.store_mut()?
            .finalize_removal(&torrent_id, operation_id)?;
        self.remove_torrent_runtime(&torrent_id, true)?;
        self.refresh_views()?;
        self.views.record_diagnostic(
            DiagnosticSeverity::Info,
            category::PLATFORM_ADAPTER,
            "torrent_removal_completed",
            Some(&torrent_id),
            "Torrent data and catalog entry removed from platform storage",
            &[],
        )?;
        Ok(())
    }

    pub async fn fail_platform_removal(
        &mut self,
        torrent_id: &str,
        operation_id: &str,
        message: &str,
    ) -> Result<(), ApplicationError> {
        self.reap_finished().await?;
        let torrent_id = torrent_id.to_ascii_lowercase();
        let removal = self.store_mut()?.load_removal(&torrent_id)?;
        if removal.state != RemovalState::AwaitingPlatform || removal.operation_id != operation_id {
            return Err(ApplicationError::Configuration(
                "platform removal failure is stale".to_owned(),
            ));
        }
        self.store_mut()?.set_removal_state(
            &torrent_id,
            operation_id,
            RemovalState::Failed,
            Some(message),
        )?;
        self.refresh_views()?;
        self.views.record_diagnostic(
            DiagnosticSeverity::Error,
            category::PLATFORM_ADAPTER,
            "torrent_removal_failed",
            Some(&torrent_id),
            "Platform torrent data could not be removed",
            &[("detail", message)],
        )?;
        Ok(())
    }

    pub async fn shutdown(&mut self) -> Result<(), ApplicationError> {
        self.shutdown_with(ShutdownOptions::default()).await
    }

    /// Stops every owner and persists final state. Tracker `stopped`
    /// announces and port-mapping removal share `options`'s network cleanup
    /// budget and end early when its hurry token is cancelled; work cut short
    /// is reported through progress, not returned as an error.
    pub async fn shutdown_with(
        &mut self,
        options: ShutdownOptions,
    ) -> Result<(), ApplicationError> {
        self.views.close_subscription_admission();
        let mut active_join_error = None;
        let mut shutdown_error = None;
        self.media.revoke_all();
        self.media.drain_reads().await;
        self.maintenance_cancellation.cancel();
        self.admission_wake.notify_waiters();
        self.accounting_wake.notify_waiters();
        if let Some(task) = self.maintenance_task.take()
            && let Err(error) = task.await
        {
            active_join_error = Some(format!("download admission owner: {error}"));
        }
        let mut stopped_activities = self.accounting_activities();
        for activity in &mut stopped_activities {
            activity.active = false;
            activity.finished = false;
            activity.seeding = false;
        }
        if let Err(error) = self.accounting.observe_activities(&stopped_activities) {
            shutdown_error = Some(ApplicationError::Persistence(error.to_string()));
        }
        if let Some(session_network) = self.session_network.as_mut() {
            session_network.begin_shutdown();
        }
        let active_ids = self.active_download_ids();
        options.report(ShutdownProgress::StoppingTorrents {
            count: active_ids.len(),
        });
        for torrent_id in &active_ids {
            if let Some(active) = self.active_download_for(torrent_id) {
                active.control.cancel();
            }
        }
        for torrent_id in active_ids {
            let Some(active) = self.take_active_download(&torrent_id) else {
                continue;
            };
            let eta_generation = active.eta_generation;
            match active.task.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) if active_join_error.is_none() => active_join_error = Some(error),
                Err(error) if error.is_cancelled() => {}
                Err(error) if active_join_error.is_none() => {
                    active_join_error = Some(error.to_string());
                }
                Ok(Err(_)) | Err(_) => {}
            }
            active.control.release_session_resources();
            if let Err(error) = self
                .views
                .deactivate_eta_generation(&torrent_id, eta_generation)
                && active_join_error.is_none()
            {
                active_join_error = Some(format!("torrent ETA deactivation: {error}"));
            }
        }
        // Persist transfer totals before network cleanup so that a process
        // ended during it loses at most the DHT routing snapshot. Incoming
        // uploads until the listener closes are flushed again below.
        if let Err(error) = self.flush_accounting(true) {
            shutdown_error = Some(error);
        }
        if let Some(session_network) = self.session_network.take() {
            options.report(ShutdownProgress::NetworkCleanup {
                budget: options.network_cleanup_budget,
            });
            let cutoff =
                CleanupCutoff::starting_now(options.network_cleanup_budget, options.hurry.clone());
            let terminal = session_network.shutdown(&self.views, &cutoff).await;
            if terminal.tracker_stops_cut_short > 0 {
                options.report(ShutdownProgress::TrackerStopsCutShort {
                    torrents: terminal.tracker_stops_cut_short,
                });
            }
            for detail in terminal.port_mappings_left {
                options.report(ShutdownProgress::PortMappingLeft { detail });
            }
            options.report(ShutdownProgress::NetworkStopped);
            if let Some(snapshot) = terminal.dht_snapshot
                && let Err(error) = self
                    .store_mut()
                    .and_then(|mut store| store.save_dht_snapshot(snapshot).map_err(Into::into))
            {
                shutdown_error = Some(error);
            }
            if let Some(error) = terminal.dht_error {
                shutdown_error = Some(error.into());
            }
            if let Some(error) = terminal.join_error
                && active_join_error.is_none()
            {
                active_join_error = Some(error);
            }
        }
        options.report(ShutdownProgress::SavingState);
        if let Err(error) = self.flush_accounting(true) {
            shutdown_error = Some(error);
        }
        for runtime in self.torrent_runtimes.values_mut() {
            if let Err(error) = runtime.handle().forget_seed_registration()
                && active_join_error.is_none()
            {
                active_join_error = Some(format!("torrent seed registration: {error}"));
            }
            if let Err(error) = runtime.publish_inactive()
                && active_join_error.is_none()
            {
                active_join_error = Some(format!("torrent peer state: {error}"));
            }
            runtime.deactivate_peer_events();
        }
        self.torrent_runtimes.clear();
        // Sidecar writes may need the platform storage broker.
        if let Some(mut manifests) = self.download_manifests.take()
            && let Err(error) = manifests.shutdown().await
            && active_join_error.is_none()
        {
            active_join_error = Some(format!("download manifest writer: {error}"));
        }
        if let Err(error) = self.storage_file_pool.shutdown().await
            && active_join_error.is_none()
        {
            active_join_error = Some(format!("storage file pool: {error}"));
        }
        if let Some(mut eta_runtime) = self.eta_runtime.take()
            && let Err(error) = eta_runtime.shutdown().await
            && active_join_error.is_none()
        {
            active_join_error = Some(format!("torrent ETA runtime: {error}"));
        }
        if let Some(speed_history) = self.speed_history.take()
            && let Err(error) = speed_history.shutdown().await
            && active_join_error.is_none()
        {
            active_join_error = Some(format!("speed history: {error}"));
        }
        if let Some(mut drain) = self.product_milestone_drain.take()
            && let Err(error) = drain.shutdown().await
            && active_join_error.is_none()
        {
            active_join_error = Some(format!("product milestone drain: {error}"));
        }
        let _ = self.views.record_diagnostic(
            DiagnosticSeverity::Info,
            category::LIFECYCLE_TORRENT,
            "application_shutdown",
            None,
            "Application shutdown completed",
            &[],
        );
        if let Some(mut reaper) = self.view_set_reaper.take()
            && let Err(error) = reaper.shutdown().await
            && active_join_error.is_none()
        {
            active_join_error = Some(format!("view-set lease reaper: {error}"));
        }
        self.views.finish_subscriptions();
        self.close_view_sets();
        options.report(ShutdownProgress::Finished);
        if let Some(error) = shutdown_error {
            return Err(error);
        }
        if let Some(error) = active_join_error {
            return Err(ApplicationError::Join(error));
        }
        Ok(())
    }

    async fn clear_private_profile(&mut self) -> Result<(), ApplicationError> {
        let mut config = self.reset_config.clone();
        let profile_root = config
            .durable_profile_root()
            .ok_or_else(|| {
                ApplicationError::Configuration(
                    "app data clear requires a durable profile".to_owned(),
                )
            })?
            .to_path_buf();
        crate::profile_reset::preflight_private_profile_clear(&profile_root)?;
        config.storage_roots.clear();
        let placeholder_config = ApplicationConfig::ephemeral(
            "reset-placeholder".to_owned(),
            Vec::new(),
            NetworkConfig::new(
                NetworkPolicy::Offline,
                Duration::from_secs(15),
                Duration::from_secs(60),
            ),
        );
        let placeholder = Self::open(placeholder_config).await?;
        if let Err(error) = self.shutdown().await {
            let mut placeholder = placeholder;
            let _ = placeholder.shutdown().await;
            return Err(error);
        }
        let old = self.replace_profile_service(placeholder);
        drop(old);
        self.reset_config = config.clone();
        self.reset_incomplete = true;
        crate::profile_reset::clear_private_profile(&profile_root)?;
        let fresh = Self::open(config).await?;
        let mut placeholder = self.replace_profile_service(fresh);
        placeholder.shutdown().await?;
        Ok(())
    }

    fn replace_profile_service(&mut self, mut replacement: Self) -> Self {
        // Both the temporary and fresh service have distinct projection epochs.
        replacement.subscriptions.clone_from(&self.subscriptions);
        replacement.subscriptions.replace_hub(&replacement.views);
        std::mem::replace(self, replacement)
    }

    fn store_mut(&self) -> Result<MutexGuard<'_, SessionStore>, ApplicationError> {
        self.store
            .lock()
            .map_err(|_| ApplicationError::StorePoisoned)
    }

    async fn restore_running(&mut self) -> Result<(), ApplicationError> {
        self.reconcile_admission().await
    }

    async fn restore_removals(&mut self) -> Result<(), ApplicationError> {
        let removals = self.store_mut()?.load_removals()?;
        for removal in removals {
            if removal.state == RemovalState::Pending {
                self.drive_removal(&removal.torrent_id).await?;
            }
        }
        Ok(())
    }

    async fn drive_removal(&mut self, torrent_id: &str) -> Result<(), ApplicationError> {
        let removal = match self.store_mut()?.load_removal(torrent_id) {
            Ok(removal) => removal,
            Err(StoreError::UnknownTorrent(_)) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        if removal.state != RemovalState::Pending {
            return Ok(());
        }
        if let Err(error) = self.pause(torrent_id).await {
            return self.fail_removal(&removal, &error.to_string());
        }
        // No sidecar write may land after the deletion below.
        if let Some(manifests) = &self.download_manifests {
            manifests.quiesce(torrent_id).await;
        }
        match removal.policy {
            RemovalDataPolicy::Keep => self.complete_removal(&removal),
            RemovalDataPolicy::DeleteData if removal.raw_info.is_none() => {
                self.complete_removal(&removal)
            }
            RemovalDataPolicy::DeleteData => {
                match self.storage_roots.get(&removal.storage_root).cloned() {
                    Some(StorageRootLocation::Path(root)) => {
                        self.storage_file_pool.invalidate_storage(torrent_id);
                        let deletion =
                            match self
                                .load_resume_conservative(torrent_id)
                                .and_then(|resume| {
                                    parse_resume_content(&resume)
                                        .map(|content| (resume.info_hashes, content))
                                        .map_err(|error| {
                                            ApplicationError::Configuration(error.to_string())
                                        })
                                }) {
                                Ok((info_hashes, content)) => direct_payload_manifest(&content)
                                    .map(|manifest| {
                                        (content.name().to_owned(), manifest, info_hashes)
                                    }),
                                Err(error) => {
                                    return self.fail_removal(&removal, &error.to_string());
                                }
                            };
                        let (content_name, manifest, info_hashes) = match deletion {
                            Ok(deletion) => deletion,
                            Err(error) => return self.fail_removal(&removal, &error.to_string()),
                        };
                        let owned_torrent_id = torrent_id.to_owned();
                        match tokio::task::spawn_blocking(move || {
                            delete_path_artifacts(
                                &root,
                                &owned_torrent_id,
                                &content_name,
                                &manifest,
                                info_hashes,
                            )
                        })
                        .await
                        {
                            Ok(Ok(())) => self.complete_removal(&removal),
                            Ok(Err(error)) => self.fail_removal(&removal, &error.to_string()),
                            Err(error) => self.fail_removal(
                                &removal,
                                &format!("data cleanup task failed: {error}"),
                            ),
                        }
                    }
                    Some(StorageRootLocation::PlatformCapability) => {
                        self.store_mut()?.set_removal_state(
                            torrent_id,
                            &removal.operation_id,
                            RemovalState::AwaitingPlatform,
                            None,
                        )?;
                        self.refresh_views()
                    }
                    None if self.configured_platform_root(&removal.storage_root)? => {
                        self.store_mut()?.set_removal_state(
                            torrent_id,
                            &removal.operation_id,
                            RemovalState::AwaitingPlatform,
                            None,
                        )?;
                        self.refresh_views()
                    }
                    None => self.fail_removal(
                        &removal,
                        "configured storage root is unavailable for removal",
                    ),
                }
            }
        }
    }

    fn complete_removal(&mut self, removal: &RemovalRecord) -> Result<(), ApplicationError> {
        self.prepare_torrent_runtime_removal(&removal.torrent_id)?;
        self.store_mut()?
            .finalize_removal(&removal.torrent_id, &removal.operation_id)?;
        self.remove_torrent_runtime(&removal.torrent_id, true)?;
        self.refresh_views()?;
        self.views.record_diagnostic(
            DiagnosticSeverity::Info,
            category::LIFECYCLE_TORRENT,
            "torrent_removal_completed",
            Some(&removal.torrent_id),
            "Torrent removed from the session",
            &[],
        )?;
        Ok(())
    }

    fn prepare_torrent_runtime_removal(
        &mut self,
        torrent_id: &str,
    ) -> Result<(), ApplicationError> {
        if self.active_download_for(torrent_id).is_some() {
            return Err(ApplicationError::Busy(torrent_id.to_owned()));
        }
        let Some(runtime) = self.torrent_runtimes.get(torrent_id) else {
            return Ok(());
        };
        if runtime.handle().has_seed_registration() {
            return Err(ApplicationError::Configuration(format!(
                "torrent {torrent_id} still owns an incoming seed registration"
            )));
        }
        runtime
            .publish_inactive()
            .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
        runtime.deactivate_peer_events();
        Ok(())
    }

    fn remove_torrent_runtime(
        &mut self,
        torrent_id: &str,
        discard_accounting: bool,
    ) -> Result<(), ApplicationError> {
        self.admitted_seeds.remove(torrent_id);
        self.admission_inactivity.remove(torrent_id);
        let Some(runtime) = self.torrent_runtimes.remove(torrent_id) else {
            return Ok(());
        };
        if discard_accounting {
            self.accounting
                .discard(runtime.handle().identity().torrent_id())
                .map_err(|error| ApplicationError::Persistence(error.to_string()))?;
        }
        Ok(())
    }

    fn fail_removal(&self, removal: &RemovalRecord, message: &str) -> Result<(), ApplicationError> {
        self.store_mut()?.set_removal_state(
            &removal.torrent_id,
            &removal.operation_id,
            RemovalState::Failed,
            Some(message),
        )?;
        self.refresh_views()?;
        self.views.record_diagnostic(
            DiagnosticSeverity::Error,
            category::STORAGE_IO,
            "torrent_removal_failed",
            Some(&removal.torrent_id),
            "Torrent data could not be removed",
            &[("detail", message)],
        )?;
        Ok(())
    }

    async fn start_if_possible(&mut self, torrent_id: &str) -> Result<(), ApplicationError> {
        let _ = torrent_id;
        self.reconcile_admission().await
    }

    async fn start_recheck_if_possible(
        &mut self,
        torrent_id: &str,
    ) -> Result<(), ApplicationError> {
        let _ = torrent_id;
        self.reconcile_admission().await
    }

    async fn reconcile_admission(&mut self) -> Result<(), ApplicationError> {
        self.reap_finished().await?;
        if self.session_network.is_none() {
            self.refresh_views()?;
            return Ok(());
        }
        self.maintain_admission_inactivity()?;
        self.maintain_accounting(false)?;
        let mut snapshot = self.store_mut()?.snapshot()?;
        if self.enforce_seed_stop_limits(&snapshot).await? {
            snapshot = self.store_mut()?.snapshot()?;
        }
        let effective_download_limit = snapshot
            .client_settings
            .active_downloads
            .min(self.active_download_cap.unwrap_or(u16::MAX));
        let effective_seed_limit = snapshot.client_settings.active_seeds.effective();
        let goal_limits = SeedGoalLimits {
            share_ratio_limit_percent: snapshot.client_settings.share_ratio_limit_percent,
            finished_download_ratio_limit_percent: snapshot
                .client_settings
                .finished_download_ratio_limit_percent,
            finished_time_limit_seconds: snapshot.client_settings.finished_time_limit_seconds,
        };
        let incoming_seeding = self.session_network().incoming_seeding();
        for torrent in &snapshot.torrents {
            self.ensure_torrent_runtime(&torrent.torrent_id)?;
        }
        let mut states = Vec::with_capacity(snapshot.torrents.len());
        let mut checking = Vec::new();
        let mut checking_to_resume = Vec::new();
        for torrent in &snapshot.torrents {
            let resume = match self.load_resume_conservative(&torrent.torrent_id) {
                Ok(resume) => resume,
                Err(error) => {
                    self.store_mut()?
                        .mark_needs_repair(&torrent.torrent_id, &error.to_string())?;
                    continue;
                }
            };
            let is_checking = resume.state == TorrentState::Checking;
            let active = self.active_download_for(&torrent.torrent_id).is_some();
            // Archived torrents are inactive: their pending verification waits
            // for Restore instead of occupying the single checker slot.
            if is_checking && !torrent.archived {
                checking.push((
                    resume.download_queue_position.unwrap_or(i64::MAX),
                    torrent.torrent_id.clone(),
                    active,
                ));
                if active && resume.desired_running {
                    checking_to_resume.push(
                        self.active_download_for(&torrent.torrent_id)
                            .expect("active checker exists")
                            .control
                            .clone(),
                    );
                }
            }
            let runtime = self
                .torrent_runtimes
                .get(&torrent.torrent_id)
                .expect("torrent runtime exists during admission");
            let generation = runtime.generation();
            // A completed selection that has been expanded is deliberately
            // put back on the download queue. It still needs one content
            // generation to promote already-verified boundary bytes from the
            // part file (or fetch newly required pieces) before it is a seed
            // again.
            let complete =
                resume.state == TorrentState::Complete && resume.download_queue_position.is_none();
            let active_seed = complete
                && runtime
                    .handle()
                    .has_current_seed_registration(&incoming_seeding);
            let active_generation = if active_seed || !is_checking && active {
                Some(generation)
            } else {
                None
            };
            let kind = if complete {
                let accounting = self
                    .accounting
                    .current(runtime.handle().identity().torrent_id(), generation)
                    .map_err(|error| ApplicationError::Persistence(error.to_string()))?;
                let total_size = parse_resume_content(&resume)
                    .map(|content| ContentLayout::from_content(&content).total_length())
                    .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
                let live_peers =
                    u32::try_from(runtime.peers().connection_snapshot().len()).unwrap_or(u32::MAX);
                let rank = seed_rank(
                    SeedRankInput {
                        selected_finished: true,
                        full_seed: true,
                        paused: !active_seed,
                        goals: SeedGoalInput {
                            total_uploaded: accounting.total_uploaded,
                            total_downloaded: accounting.total_downloaded,
                            total_size,
                            active_seconds: accounting.active_seconds,
                            finished_seconds: accounting.finished_seconds,
                        },
                        tracker_complete: accounting.tracker_complete,
                        tracker_incomplete: accounting.tracker_incomplete,
                        live_seeds: 0,
                        live_peers,
                    },
                    goal_limits,
                )
                .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
                TorrentAdmissionKind::Seed { rank }
            } else {
                TorrentAdmissionKind::Download {
                    // A pending-selection magnet without verified metadata needs
                    // one bounded download admission slot before it can present a
                    // catalog. Ordinary magnets retain their durable FIFO rank.
                    // Once pending metadata lands, the missing queue position makes
                    // it ineligible again until atomic confirmation appends it.
                    queue_position: resume.download_queue_position.or_else(|| {
                        (torrent.awaiting_file_selection && resume.raw_info.is_none())
                            .then_some(i64::MAX)
                    }),
                }
            };
            states.push(TorrentAdmissionState {
                torrent_id: torrent.torrent_id.clone(),
                desired_running: resume.desired_running || resume.raw_info.is_none(),
                checking: is_checking,
                blocked: torrent.archived
                    || torrent.removal_state.is_some()
                    || resume.state == TorrentState::AwaitingStorage
                    || matches!(
                        resume.state,
                        TorrentState::NeedsRepair | TorrentState::Error
                    ),
                kind,
                active_generation,
                inactive: active_generation
                    .is_some_and(|_| self.torrent_inactive(&torrent.torrent_id, generation)),
            });
        }

        for control in checking_to_resume {
            control.resume_checking();
        }

        checking.sort_unstable_by(|left, right| (left.0, &left.1).cmp(&(right.0, &right.1)));
        if !checking.iter().any(|(_, _, active)| *active)
            && let Some((_, torrent_id, _)) = checking.first()
        {
            self.start_if_possible_with_mode(torrent_id, true).await?;
        }

        let decisions = TorrentAutoManager::reconcile(
            &states,
            usize::from(effective_download_limit),
            usize::from(effective_seed_limit),
            HARD_ACTIVE_TORRENT_LIMIT,
        );
        for decision in &decisions {
            if !matches!(decision.action, AdmissionAction::Stop { .. }) {
                continue;
            }
            match decision.admission_type {
                TorrentAdmissionType::Download => {
                    self.join_active_content(&decision.torrent_id).await?;
                }
                TorrentAdmissionType::Seed => {
                    self.admitted_seeds.remove(&decision.torrent_id);
                    self.stop_discovery_torrent(&decision.torrent_id).await?;
                    self.unregister_incoming(&decision.torrent_id).await?;
                    if let Some(runtime) = self.torrent_runtimes.get(&decision.torrent_id) {
                        runtime
                            .publish_inactive()
                            .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
                    }
                    self.storage_file_pool
                        .invalidate_storage(&decision.torrent_id);
                    self.admission_inactivity.remove(&decision.torrent_id);
                }
            }
        }
        for decision in &decisions {
            if decision.admission_type != TorrentAdmissionType::Seed {
                continue;
            }
            match decision.action {
                AdmissionAction::Retain { .. } => {
                    self.admitted_seeds.insert(decision.torrent_id.clone());
                }
                AdmissionAction::Idle | AdmissionAction::Stop { .. } => {
                    self.admitted_seeds.remove(&decision.torrent_id);
                }
                AdmissionAction::Start => {}
            }
        }
        for decision in decisions {
            if decision.action != AdmissionAction::Start {
                continue;
            }
            match decision.admission_type {
                TorrentAdmissionType::Download => {
                    self.start_if_possible_with_mode(&decision.torrent_id, false)
                        .await?;
                }
                TorrentAdmissionType::Seed => {
                    self.admitted_seeds.insert(decision.torrent_id.clone());
                    if let Err(error) = self.reconcile_incoming_torrent(&decision.torrent_id).await
                    {
                        self.admitted_seeds.remove(&decision.torrent_id);
                        return Err(error);
                    }
                    let registered =
                        self.torrent_runtimes
                            .get(&decision.torrent_id)
                            .is_some_and(|runtime| {
                                runtime
                                    .handle()
                                    .has_current_seed_registration(&incoming_seeding)
                            });
                    if registered {
                        self.reconcile_discovery_torrent(&decision.torrent_id)
                            .await?;
                    } else {
                        self.admitted_seeds.remove(&decision.torrent_id);
                    }
                }
            }
        }
        self.refresh_views()?;
        Ok(())
    }

    async fn start_if_possible_with_mode(
        &mut self,
        torrent_id: &str,
        force_recheck: bool,
    ) -> Result<(), ApplicationError> {
        self.reap_finished().await?;
        self.unregister_incoming(torrent_id).await?;
        if let Some(active) = self.active_download_for(torrent_id) {
            active.control.resume_checking();
            return Ok(());
        }
        let runtime = self.ensure_torrent_runtime(torrent_id)?.handle();
        let torrent_peers = runtime.peers();
        let identity = runtime.identity();
        let resume = match self.load_resume_conservative(torrent_id) {
            Ok(resume) => resume,
            Err(error) => {
                self.store_mut()?
                    .mark_needs_repair(torrent_id, &error.to_string())?;
                return Ok(());
            }
        };
        if resume.state == TorrentState::NeedsRepair
            || (!force_recheck
                && resume.raw_info.is_some()
                && (!resume.desired_running || resume.state == TorrentState::Paused))
        {
            return Ok(());
        }
        if resume.raw_info.is_some() {
            let content = match parse_resume_content(&resume) {
                Ok(content) => content,
                Err(error) => {
                    self.store_mut()?
                        .mark_needs_repair(torrent_id, &error.to_string())?;
                    return Ok(());
                }
            };
            if resume.info_hashes != content.info_hashes() {
                self.store_mut()?.mark_needs_repair(
                    torrent_id,
                    "stored metadata does not match torrent identity",
                )?;
                return Ok(());
            }
        }
        let root = match self.storage_roots.get(&resume.storage_root).cloned() {
            Some(root) => root,
            None => {
                self.store_mut()?.mark_awaiting_storage(
                    torrent_id,
                    Some("configured storage root is unavailable"),
                )?;
                return Ok(());
            }
        };
        let platform_root = matches!(root, StorageRootLocation::PlatformCapability);
        let root_path = match &root {
            StorageRootLocation::Path(root) => root.clone(),
            StorageRootLocation::PlatformCapability => PathBuf::new(),
        };
        // Platform storage needs a resolved content manifest before opening
        // descriptors. Direct paths retain their metadata peer and reload the
        // same selection through the checkpoint before any payload is opened.
        if platform_root && resume.raw_info.is_none() {
            let identity = magnet_runtime_identity(identity, &resume.magnet)?;
            let checkpoints = self.checkpoint_sink(torrent_id);
            let (control, eta_generation) = self.download_control(torrent_id)?;
            let task_control = control.clone();
            let magnet = resume.magnet.clone();
            let continue_downloading = resume.desired_running;
            let root_id = resume.storage_root.clone();
            let storage_id = torrent_id.to_owned();
            let storage_pool = self.storage_file_pool.clone();
            let resource_limits = self.download_resource_limits;
            let network = self.network;
            let peer_budget = self.session_network().peer_budget();
            let mse_dh = self.session_network().mse_dh();
            let encryption = self.session_network().encryption();
            let peer_exchange = self.session_network().peer_exchange();
            let pure_v2 =
                resume.info_hashes.v1_hash().is_none() && resume.info_hashes.v2_hash().is_some();
            let operation = async move {
                let raw_info = download_magnet_metadata_with_external_discovery(
                    ExternalMagnetMetadataDownloadConfig {
                        identity,
                        magnet: magnet.clone(),
                        network,
                        peer_budget: peer_budget.clone(),
                        mse_dh: mse_dh.clone(),
                        encryption: encryption.clone(),
                        peer_exchange: peer_exchange.clone(),
                        torrent_peers: torrent_peers.clone(),
                        resource_limits,
                    },
                    task_control.clone(),
                )
                .await?;
                checkpoints
                    .metadata_verified(&raw_info)
                    .map_err(DownloadError::Checkpoint)?;
                if !continue_downloading {
                    return Ok(ApplicationTaskReport::Metadata);
                }
                let (skip_files, high_priority_files) = {
                    let store = checkpoints.store().map_err(DownloadError::Checkpoint)?;
                    let resume = store
                        .load_resume(&storage_id)
                        .map_err(|error| DownloadError::Checkpoint(error.to_string()))?;
                    if !resume.desired_running || resume.state == TorrentState::Paused {
                        return Ok(ApplicationTaskReport::Metadata);
                    }
                    let skip_files = resume
                        .skip_files
                        .into_iter()
                        .map(|index| {
                            usize::try_from(index).map_err(|_| {
                                DownloadError::Checkpoint(
                                    "file selection index overflow".to_owned(),
                                )
                            })
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    let high_priority_files = resume
                        .high_priority_files
                        .into_iter()
                        .map(|index| {
                            usize::try_from(index).map_err(|_| {
                                DownloadError::Checkpoint("file priority index overflow".to_owned())
                            })
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    (skip_files, high_priority_files)
                };
                let content = if pure_v2 {
                    TorrentContent::from_v2_info_bytes_with_limits(&raw_info, BEP9_METAINFO_LIMITS)
                        .map_err(DownloadError::Metainfo)?
                        .content
                } else {
                    TorrentContent::from_v1_metainfo(
                        parse_peer_metainfo(&raw_info).map_err(DownloadError::Metainfo)?,
                    )
                };
                if platform_root {
                    task_control.set_platform_storage(PlatformStorageSpec {
                        pool: storage_pool,
                        root_id,
                        storage_id,
                        content_shape: ContentShape::from_content(&content),
                        content_name: content.name().to_owned(),
                        storage_generation: 0,
                    });
                }
                resume_magnet_with_control(
                    ResumableMagnetDownloadConfig {
                        identity,
                        magnet,
                        storage_root: root_path,
                        network,
                        peer_budget,
                        mse_dh,
                        encryption,
                        peer_exchange,
                        torrent_peers: Some(torrent_peers),
                        resource_limits,
                        skip_files,
                        high_priority_files,
                        verified_info: Some(raw_info),
                        verified_pieces: Vec::new(),
                        resume_validation: ResumeValidationIntent::FastEligible,
                        download_missing: true,
                        dht: None,
                        trackers: Some(Vec::new()),
                    },
                    checkpoints,
                    task_control,
                )
                .await
                .map(|_| ApplicationTaskReport::Download)
            };
            let task = self.spawn_supervised_task(torrent_id, eta_generation, operation)?;
            self.install_active_download(
                torrent_id,
                ActiveDownload {
                    control,
                    task,
                    eta_generation,
                },
            )?;
            return Ok(());
        }
        if resume.raw_info.is_none() && !resume.desired_running {
            let checkpoints = self.checkpoint_sink(torrent_id);
            let (control, eta_generation) = self.download_control(torrent_id)?;
            let task_control = control.clone();
            let magnet = resume.magnet;
            let network = self.network;
            let resource_limits = self.download_resource_limits;
            let peer_budget = self.session_network().peer_budget();
            let mse_dh = self.session_network().mse_dh();
            let encryption = self.session_network().encryption();
            let peer_exchange = self.session_network().peer_exchange();
            let operation = async move {
                let raw_info = download_magnet_metadata_with_external_discovery(
                    ExternalMagnetMetadataDownloadConfig {
                        identity,
                        magnet,
                        network,
                        peer_budget,
                        mse_dh,
                        encryption,
                        peer_exchange,
                        torrent_peers,
                        resource_limits,
                    },
                    task_control,
                )
                .await?;
                checkpoints
                    .metadata_verified(&raw_info)
                    .map_err(DownloadError::Checkpoint)?;
                Ok(ApplicationTaskReport::Metadata)
            };
            let task = self.spawn_supervised_task(torrent_id, eta_generation, operation)?;
            self.install_active_download(
                torrent_id,
                ActiveDownload {
                    control,
                    task,
                    eta_generation,
                },
            )?;
            return Ok(());
        }
        let skip_files = resume
            .skip_files
            .iter()
            .map(|index| {
                usize::try_from(*index).map_err(|_| {
                    ApplicationError::Configuration("file selection index overflow".to_owned())
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let high_priority_files = resume
            .high_priority_files
            .iter()
            .map(|index| {
                usize::try_from(*index).map_err(|_| {
                    ApplicationError::Configuration("file priority index overflow".to_owned())
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let verified_pieces = resume
            .have
            .as_ref()
            .map_or_else(Vec::new, |have| have.pieces().to_vec());
        let resume_validation = if resume.verification.is_pending() {
            ResumeValidationIntent::Full
        } else {
            ResumeValidationIntent::FastEligible
        };
        let checkpoints: Arc<dyn DownloadCheckpointSink> = self.checkpoint_sink(torrent_id);
        let (control, eta_generation) = self.download_control(torrent_id)?;
        let parsed_content = resume
            .raw_info
            .as_ref()
            .map(|_| parse_resume_content(&resume))
            .transpose()
            .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
        if platform_root {
            let content = parsed_content
                .as_ref()
                .expect("platform content start requires verified metadata");
            control.set_platform_storage(PlatformStorageSpec {
                pool: self.storage_file_pool.clone(),
                root_id: resume.storage_root.clone(),
                storage_id: torrent_id.to_owned(),
                content_shape: ContentShape::from_content(content),
                content_name: content.name().to_owned(),
                storage_generation: 0,
            });
        }
        let common_peer_budget = self.session_network().peer_budget();
        let common_mse_dh = self.session_network().mse_dh();
        let common_encryption = self.session_network().encryption();
        let common_peer_exchange = self.session_network().peer_exchange();
        let has_v2_metainfo =
            resume.info_hashes.v2_hash().is_some() && resume.metainfo_source.is_some();
        let config = if has_v2_metainfo {
            ResumableDownloadConfig::Metainfo(ResumableMetainfoDownloadConfig {
                identity,
                metainfo_source: resume.metainfo_source.ok_or_else(|| {
                    ApplicationError::Configuration(
                        "v2 runtime requires complete metainfo source".to_owned(),
                    )
                })?,
                storage_root: root_path,
                network: self.network,
                peer_budget: common_peer_budget,
                mse_dh: common_mse_dh,
                encryption: common_encryption,
                peer_exchange: common_peer_exchange,
                torrent_peers: Some(torrent_peers),
                resource_limits: self.download_resource_limits,
                skip_files,
                high_priority_files,
                verified_pieces,
                resume_validation,
                download_missing: resume.desired_running,
                dht: None,
                trackers: Some(Vec::new()),
            })
        } else {
            let identity = magnet_runtime_identity(identity, &resume.magnet)?;
            ResumableDownloadConfig::Magnet(ResumableMagnetDownloadConfig {
                identity,
                magnet: resume.magnet,
                storage_root: root_path,
                network: self.network,
                peer_budget: common_peer_budget,
                mse_dh: common_mse_dh,
                encryption: common_encryption,
                peer_exchange: common_peer_exchange,
                torrent_peers: Some(torrent_peers),
                resource_limits: self.download_resource_limits,
                skip_files,
                high_priority_files,
                verified_info: resume.raw_info,
                verified_pieces,
                resume_validation,
                download_missing: resume.desired_running,
                dht: None,
                trackers: Some(Vec::new()),
            })
        };
        let task_control = control.clone();
        let operation = async move {
            match config {
                ResumableDownloadConfig::Magnet(config) => {
                    resume_magnet_with_control(config, checkpoints, task_control).await
                }
                ResumableDownloadConfig::Metainfo(config) => {
                    resume_metainfo_with_control(config, checkpoints, task_control).await
                }
            }
            .map(|_| ApplicationTaskReport::Download)
        };
        let task = self.spawn_supervised_task(torrent_id, eta_generation, operation)?;
        self.install_active_download(
            torrent_id,
            ActiveDownload {
                control,
                task,
                eta_generation,
            },
        )?;
        Ok(())
    }

    fn download_control(
        &self,
        torrent_id: &str,
    ) -> Result<(DownloadControl, u64), ApplicationError> {
        let eta_generation = self.views.reserve_eta_generation(torrent_id)?;
        let control = DownloadControl::new_with_cancellation(
            self.network_prerequisite
                .cancellation_token(self.effective_network_prerequisite),
        );
        let runtime = self
            .torrent_runtimes
            .get(torrent_id)
            .ok_or_else(|| ApplicationError::Configuration("torrent runtime is absent".into()))?
            .handle();
        let runtime_generation = runtime.generation();
        let storage_root = self.load_resume_conservative(torrent_id)?.storage_root;
        control.set_session_resources(self.session_download_resources.register(
            torrent_id,
            runtime_generation,
            &storage_root,
        ));
        control.set_storage_file_pool(self.storage_file_pool.clone());
        if let Some(directory) = self.path_part_directory.clone() {
            control.set_path_part_directory(directory);
        }
        control.set_incoming_peer_handle(self.session_network().incoming_peer_handle());
        if let Some(utp) = self.session_network().utp_handle() {
            control.set_utp_handle(utp);
        }
        control.set_incoming_route_wake(self.discovery_wake.clone());
        control.set_storage_write_delay(self.storage_write_delay_for_testing);
        control.set_storage_hash_delay(self.storage_hash_delay_for_testing);
        control
            .set_storage_execution_limits_for_testing(
                self.storage_write_concurrency_for_testing,
                self.storage_hash_concurrency_for_testing,
            )
            .expect("application configuration validated diagnostic storage limits");
        control.set_checkpoint_sync_delay_for_testing(self.checkpoint_sync_delay_for_testing);
        control.set_checkpoint_commit_delay_for_testing(self.checkpoint_commit_delay_for_testing);
        let activity = self.view_activity_sink(torrent_id, Some(eta_generation));
        control.set_activity_sink(activity.clone());
        control.set_mse_handshake_sink(activity);
        control.set_byte_metric_sink(
            runtime.accounting_metric_sink(Some(self.speed_recorder.clone())),
        );
        control.set_incoming_payload_metric_sink(runtime.accounting_metric_sink(None));
        Ok((control, eta_generation))
    }

    fn spawn_supervised_task<F>(
        &self,
        torrent_id: &str,
        eta_generation: u64,
        operation: F,
    ) -> Result<JoinHandle<Result<(), String>>, ApplicationError>
    where
        F: Future<Output = Result<ApplicationTaskReport, DownloadError>> + Send + 'static,
    {
        self.views.set_progress_inputs(
            torrent_id,
            ProgressInputs {
                task_active: true,
                ..ProgressInputs::default()
            },
        )?;
        self.views.record_diagnostic(
            DiagnosticSeverity::Info,
            category::LIFECYCLE_TORRENT,
            "engine_task_started",
            Some(torrent_id),
            "Engine task started",
            &[],
        )?;
        if let Err(error) =
            self.views
                .activate_eta_generation(torrent_id, eta_generation, Instant::now())
        {
            let _ = self
                .views
                .set_progress_inputs(torrent_id, ProgressInputs::default());
            return Err(error.into());
        }
        let store = self.store.clone();
        let storage_roots = self.storage_roots.clone();
        let admission_wake = self.admission_wake.clone();
        let views = self.views.clone();
        let torrent_id = torrent_id.to_owned();
        Ok(tokio::spawn(async move {
            let outcome = operation.await;
            let result = handle_task_outcome(&store, &storage_roots, &views, &torrent_id, outcome);
            admission_wake.notify_one();
            result
        }))
    }

    fn load_resume_conservative(&self, torrent_id: &str) -> Result<ResumeRecord, ApplicationError> {
        let mut store = self.store_mut()?;
        let mut resume = match store.load_resume(torrent_id) {
            Ok(resume) => resume,
            Err(StoreError::Have(_)) => {
                store.reset_have_from_metadata(torrent_id)?;
                store.load_resume(torrent_id)?
            }
            Err(error) => return Err(error.into()),
        };
        drop(store);
        if !self.storage_roots.contains_key(&resume.storage_root)
            && !matches!(
                resume.state,
                TorrentState::AwaitingMetadata | TorrentState::NeedsRepair
            )
        {
            resume.state = TorrentState::AwaitingStorage;
        }
        Ok(resume)
    }

    /// Stops every running finished torrent that has reached a seeding stop
    /// limit, durably and through the same path as a user pause. Returns
    /// whether any torrent stopped.
    async fn enforce_seed_stop_limits(
        &mut self,
        snapshot: &crate::ServiceSnapshot,
    ) -> Result<bool, ApplicationError> {
        let mut reached = Vec::new();
        for torrent in &snapshot.torrents {
            if torrent.state != TorrentState::Complete
                || torrent.download_queue_position.is_some()
                || !torrent.desired_running
                || torrent.archived
                || torrent.removal_state.is_some()
                || torrent.awaiting_file_selection
            {
                continue;
            }
            let limits = effective_seed_stop_limits(&snapshot.client_settings, torrent);
            if limits == SeedStopLimits::default() {
                continue;
            }
            let Some(runtime) = self.torrent_runtimes.get(&torrent.torrent_id) else {
                continue;
            };
            let accounting = self
                .accounting
                .current(
                    runtime.handle().identity().torrent_id(),
                    runtime.generation(),
                )
                .map_err(|error| ApplicationError::Persistence(error.to_string()))?;
            let resume = self.load_resume_conservative(&torrent.torrent_id)?;
            let total_size = parse_resume_content(&resume)
                .map(|content| ContentLayout::from_content(&content).total_length())
                .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
            let input = SeedGoalInput {
                total_uploaded: accounting.total_uploaded,
                total_downloaded: accounting.total_downloaded,
                total_size,
                active_seconds: accounting.active_seconds,
                finished_seconds: accounting.finished_seconds,
            };
            if let Some(reason) = seed_stop_reached(input, limits) {
                reached.push((torrent.torrent_id.clone(), reason));
            }
        }
        let mut stopped = false;
        for (torrent_id, reason) in reached {
            if !self.store_mut()?.stop_at_seed_limit(&torrent_id)? {
                continue;
            }
            stopped = true;
            self.views.record_diagnostic(
                DiagnosticSeverity::Info,
                category::LIFECYCLE_TORRENT,
                "torrent_seed_limit_reached",
                Some(&torrent_id),
                "Seeding stop limit reached; torrent stopped",
                &[(
                    "limit",
                    match reason {
                        SeedStopReason::ShareRatio => "share_ratio",
                        SeedStopReason::SeedingTime => "seeding_time",
                    },
                )],
            )?;
            self.pause(&torrent_id).await?;
        }
        Ok(stopped)
    }

    async fn pause(&mut self, torrent_id: &str) -> Result<(), ApplicationError> {
        self.unregister_incoming(torrent_id).await?;
        let checker_retained = self
            .active_download_for(torrent_id)
            .is_some_and(|active| active.control.pause_checking());
        let result = if checker_retained {
            Ok(())
        } else {
            self.join_active_content(torrent_id).await
        };
        let incoming = self.reconcile_incoming_torrent(torrent_id).await;
        result.and(incoming)
    }

    async fn join_active_content(&mut self, torrent_id: &str) -> Result<(), ApplicationError> {
        if self.active_download_for(torrent_id).is_none() {
            return Ok(());
        }
        self.views.set_stopping(torrent_id, true)?;
        let active = self
            .take_active_download(torrent_id)
            .expect("active download remains installed until it is taken");
        let eta_generation = active.eta_generation;
        active.control.cancel_when_safe();
        let result = match active.task.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(ApplicationError::Join(error)),
            Err(error) if error.is_cancelled() => Ok(()),
            Err(error) => Err(ApplicationError::Join(error.to_string())),
        };
        active.control.release_session_resources();
        let eta_result = self
            .views
            .deactivate_eta_generation(torrent_id, eta_generation)
            .map_err(ApplicationError::from);
        let stopping_result = self
            .views
            .set_stopping(torrent_id, false)
            .map_err(ApplicationError::from);
        result.and(eta_result).and(stopping_result)
    }

    async fn reap_finished(&mut self) -> Result<(), ApplicationError> {
        self.reconcile_platform_root_failures().await?;
        let reconciliations = self.store_mut()?.take_pending_reconciliations();
        for reconciliation in reconciliations {
            self.media.revoke_torrent(&reconciliation.loser);
            self.stop_discovery_torrent(&reconciliation.loser).await?;
            self.unregister_incoming(&reconciliation.loser).await?;
            let _joined = self.join_active_content(&reconciliation.loser).await;
            self.remove_torrent_runtime(&reconciliation.loser, true)?;
            self.stop_discovery_torrent(&reconciliation.winner).await?;
            self.unregister_incoming(&reconciliation.winner).await?;
            let _joined = self.join_active_content(&reconciliation.winner).await;
            self.remove_torrent_runtime(&reconciliation.winner, false)?;
            self.views.record_diagnostic(
                DiagnosticSeverity::Info,
                category::METADATA_EXCHANGE,
                "hybrid_owner_reconciled",
                Some(&reconciliation.winner),
                "Authenticated hybrid aliases reconciled into the older torrent owner",
                &[],
            )?;
        }
        let finished = self
            .torrent_runtimes
            .iter()
            .filter(|(_, runtime)| {
                runtime
                    .active_download()
                    .is_some_and(|active| active.task.is_finished())
            })
            .map(|(torrent_id, _)| torrent_id.clone())
            .collect::<Vec<_>>();
        let mut first_error = None;
        for torrent_id in finished {
            let active = self
                .take_active_download(&torrent_id)
                .expect("finished active task exists");
            let eta_generation = active.eta_generation;
            let result = match active.task.await {
                Ok(Ok(())) => {
                    if let Some(runtime) = self.torrent_runtimes.get(&torrent_id) {
                        runtime.handle().set_completed_storage_evidence(
                            active.control.take_completed_storage_evidence(),
                        );
                    }
                    Ok(())
                }
                Ok(Err(error)) => Err(ApplicationError::Join(error)),
                Err(error) if error.is_cancelled() => Ok(()),
                Err(error) => Err(ApplicationError::Join(error.to_string())),
            };
            active.control.release_session_resources();
            let eta_result = self
                .views
                .deactivate_eta_generation(&torrent_id, eta_generation)
                .map_err(ApplicationError::from);
            if let Err(error) = result.and(eta_result)
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    async fn unregister_incoming(&mut self, torrent_id: &str) -> Result<(), ApplicationError> {
        if self.session_network.is_none() {
            return Ok(());
        }
        let runtime = self
            .torrent_runtimes
            .get(torrent_id)
            .map(TorrentRuntime::handle);
        if let Some(runtime) = runtime {
            let incoming = self.session_network().incoming_seeding();
            runtime
                .unregister_seed(&incoming)
                .await
                .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
        }
        Ok(())
    }

    async fn reconcile_incoming_torrent(
        &mut self,
        torrent_id: &str,
    ) -> Result<(), ApplicationError> {
        if self.session_network.is_none() {
            return Ok(());
        }
        self.ensure_torrent_runtime(torrent_id)?;
        let runtime = self
            .torrent_runtimes
            .get(torrent_id)
            .expect("torrent runtime exists during seed reconciliation")
            .handle();
        let incoming = self.session_network().incoming_seeding();
        let prepared = {
            let store = self.store_mut()?;
            seed_reconcile_inputs(&store, &self.storage_roots, torrent_id)?
        };
        let Some(prepared) = prepared else {
            runtime
                .unregister_seed(&incoming)
                .await
                .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
            runtime
                .publish_inactive()
                .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
            return Ok(());
        };
        let active = self.active_download_for(torrent_id).is_some();
        let complete_admitted =
            prepared.0.state != TorrentState::Complete || self.admitted_seeds.contains(torrent_id);
        let outcome = runtime
            .reconcile_seed(
                &incoming,
                &prepared.0,
                prepared.1 && complete_admitted,
                prepared.2.as_ref(),
                active,
                &self.storage_file_pool,
            )
            .await
            .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
        if let Some(outcome) = outcome {
            record_seed_reconcile(&self.views, torrent_id, &outcome)?;
            let start_checker = apply_seed_reconcile_state(
                &self.store,
                &self.storage_roots,
                &self.views,
                torrent_id,
                &outcome,
            )
            .map_err(ApplicationError::Configuration)?;
            if start_checker {
                self.admission_wake.notify_one();
            }
        }
        Ok(())
    }

    async fn reconcile_incoming_catalog(&mut self) -> Result<(), ApplicationError> {
        if self.session_network.is_none() {
            return Ok(());
        }
        let torrent_ids = self
            .store_mut()?
            .snapshot()?
            .torrents
            .into_iter()
            .map(|torrent| torrent.torrent_id)
            .collect::<Vec<_>>();
        for torrent_id in torrent_ids {
            self.reconcile_incoming_torrent(&torrent_id).await?;
        }
        Ok(())
    }

    async fn reconcile_discovery_torrent(
        &mut self,
        torrent_id: &str,
    ) -> Result<(), ApplicationError> {
        if self.session_network.is_none() {
            return Ok(());
        }
        self.ensure_torrent_runtime(torrent_id)?;
        let (resume, catalog_eligible) = {
            let store = self.store_mut()?;
            let resume = match store.load_resume(torrent_id) {
                Ok(resume) => resume,
                Err(StoreError::UnknownTorrent(_)) => return Ok(()),
                Err(error) => return Err(error.into()),
            };
            let snapshot = store.snapshot()?;
            let eligible = snapshot.torrents.iter().any(|torrent| {
                torrent.torrent_id == torrent_id
                    && !torrent.archived
                    && torrent.removal_state.is_none()
            });
            (resume, eligible)
        };
        let runtime = self
            .torrent_runtimes
            .get(torrent_id)
            .expect("torrent runtime exists during discovery reconciliation");
        let complete = resume.state == TorrentState::Complete;
        if !catalog_eligible || complete && !self.admitted_seeds.contains(torrent_id) {
            return self.stop_discovery_torrent(torrent_id).await;
        }
        let handle = runtime.handle();
        let counters = handle.tracker_counters();
        let (privacy, left) = tracker_metadata_state(&resume)?;
        let admitted_download = !complete
            && resume.state != TorrentState::Checking
            && self.active_download_for(torrent_id).is_some();
        let active_incoming_routable = admitted_download
            && self
                .active_download_for(torrent_id)
                .is_some_and(|active| active.control.incoming_content_routable());
        counters.set_left(left);
        let registration = DiscoveryAdvertisementRegistration {
            generation: runtime.generation(),
            info_hash: handle.identity().swarm_key().into_bytes(),
            info_hashes: handle.identity().info_hashes(),
            trackers: operational_trackers(&resume.trackers)?,
            desired_running: if complete {
                resume.desired_running
            } else {
                admitted_download
            },
            complete,
            incoming_routable: handle.has_seed_registration() || active_incoming_routable,
            privacy,
            counters,
            peers: runtime.peers(),
            activity_sink: self.view_activity_sink(torrent_id, None),
        };
        self.session_network()
            .discovery_handle()
            .upsert(registration)
            .await
            .map_err(|error| {
                ApplicationError::Configuration(format!("discovery advertisement: {error}"))
            })
    }

    async fn reconcile_discovery_catalog(&mut self) -> Result<(), ApplicationError> {
        if self.session_network.is_none() {
            return Ok(());
        }
        let snapshot = self.store_mut()?.snapshot()?;
        let demand = snapshot.torrents.iter().any(torrent_wants_discovery);
        self.session_network_config.discovery_demand = demand;
        self.session_network().set_discovery_demand(demand);
        let torrent_ids = snapshot
            .torrents
            .into_iter()
            .map(|torrent| torrent.torrent_id)
            .collect::<Vec<_>>();
        for torrent_id in torrent_ids {
            self.reconcile_discovery_torrent(&torrent_id).await?;
        }
        Ok(())
    }

    async fn stop_discovery_torrent(&self, torrent_id: &str) -> Result<(), ApplicationError> {
        if self.session_network.is_none() {
            return Ok(());
        }
        let Some(runtime) = self.torrent_runtimes.get(torrent_id) else {
            return Ok(());
        };
        let info_hash = runtime.handle().identity().swarm_key().into_bytes();
        self.session_network()
            .discovery_handle()
            .remove(info_hash, runtime.generation())
            .await
            .map_err(|error| {
                ApplicationError::Configuration(format!("discovery advertisement: {error}"))
            })
    }

    fn refresh_views(&self) -> Result<(), ApplicationError> {
        let (snapshot, mut durable) = {
            let store = self.store_mut()?;
            durable_view_state(&store, &self.storage_roots)?
        };
        let goal_limits = SeedGoalLimits {
            share_ratio_limit_percent: snapshot.client_settings.share_ratio_limit_percent,
            finished_download_ratio_limit_percent: snapshot
                .client_settings
                .finished_download_ratio_limit_percent,
            finished_time_limit_seconds: snapshot.client_settings.finished_time_limit_seconds,
        };
        let mut active_seed_count = 0_usize;
        let mut inactive_seed_count = 0_usize;
        for torrent in &snapshot.torrents {
            let Some(state) = durable.get_mut(&torrent.torrent_id) else {
                continue;
            };
            let accounting = if let Some(runtime) = self.torrent_runtimes.get(&torrent.torrent_id) {
                self.accounting
                    .current(
                        runtime.handle().identity().torrent_id(),
                        runtime.generation(),
                    )
                    .map_err(|error| ApplicationError::Persistence(error.to_string()))?
            } else {
                continue;
            };
            state.lifetime = torrent_lifetime_view(accounting, state.total_size);
            if torrent.state != TorrentState::Complete || torrent.download_queue_position.is_some()
            {
                continue;
            }
            state.seeding.goal = Some(torrent_seed_goal_view(
                accounting,
                state.total_size,
                goal_limits,
            )?);
            state.seeding.admission = if self.admitted_seeds.contains(&torrent.torrent_id) {
                let inactive =
                    self.torrent_runtimes
                        .get(&torrent.torrent_id)
                        .is_some_and(|runtime| {
                            self.torrent_inactive(&torrent.torrent_id, runtime.generation())
                        });
                if inactive {
                    inactive_seed_count = inactive_seed_count.saturating_add(1);
                    crate::SeedAdmissionView::InactiveExempt
                } else {
                    active_seed_count = active_seed_count.saturating_add(1);
                    crate::SeedAdmissionView::Active
                }
            } else if torrent.desired_running
                && !torrent.archived
                && torrent.removal_state.is_none()
            {
                crate::SeedAdmissionView::Queued
            } else {
                crate::SeedAdmissionView::Ineligible
            };
        }
        self.views.replace_durable(&snapshot, &durable)?;
        let configured_limit = snapshot.client_settings.active_downloads;
        let effective_limit = configured_limit.min(self.active_download_cap.unwrap_or(u16::MAX));
        let clamp_reason = (effective_limit != configured_limit)
            .then_some(crate::ActiveDownloadsClampReason::PlatformLimit);
        let mut active_download_count = 0_usize;
        let mut checking_count = 0_usize;
        for torrent in &snapshot.torrents {
            if self.active_download_for(&torrent.torrent_id).is_none() {
                continue;
            }
            if torrent.state == TorrentState::Checking {
                checking_count = checking_count.saturating_add(1);
            } else {
                active_download_count = active_download_count.saturating_add(1);
            }
        }
        self.views.set_download_admission_state(
            effective_limit,
            clamp_reason,
            u16::try_from(active_download_count).unwrap_or(u16::MAX),
            u16::try_from(checking_count).unwrap_or(u16::MAX),
        )?;
        self.views.set_seed_admission_state(
            snapshot.client_settings.active_seeds,
            u16::try_from(active_seed_count).unwrap_or(u16::MAX),
            u16::try_from(inactive_seed_count).unwrap_or(u16::MAX),
        )?;
        self.views
            .set_waiting_for_unmetered_network(!self.network_prerequisite.load().is_allowed())?;
        Ok(())
    }

    fn checkpoint_sink(&self, torrent_id: &str) -> Arc<StoreCheckpointSink> {
        Arc::new(StoreCheckpointSink::new(
            self.store.clone(),
            self.storage_roots.clone(),
            torrent_id.to_owned(),
            self.views.clone(),
            self.download_manifest_queue(),
            self.product_milestone_drain
                .as_ref()
                .map(|drain| drain.wake.clone()),
        ))
    }

    fn view_activity_sink(
        &self,
        torrent_id: &str,
        eta_generation: Option<u64>,
    ) -> Arc<ViewActivitySink> {
        let runtime = self
            .torrent_runtimes
            .get(torrent_id)
            .expect("torrent runtime exists before its activity sink")
            .handle();
        Arc::new(ViewActivitySink::new(
            torrent_id.to_owned(),
            runtime.identity().torrent_id(),
            runtime.generation(),
            runtime.accounting(),
            eta_generation,
            self.views.clone(),
            self.checkpoint_stage_trace_for_testing,
        ))
    }
}

fn tracker_metadata_state(
    resume: &ResumeRecord,
) -> Result<(TorrentPrivacy, u64), ApplicationError> {
    if resume.raw_info.is_none() {
        return Ok((
            TorrentPrivacy::Unknown,
            rstorrent_engine::UNKNOWN_METADATA_LEFT_BYTES,
        ));
    }
    let Ok(content) = parse_resume_content(resume) else {
        // Discovery must not make startup less conservative than the storage
        // recovery path. Corrupt metadata has no trustworthy privacy or size
        // state, so retain tracker-only premetadata behavior and suppress DHT.
        return Ok((
            TorrentPrivacy::Unknown,
            rstorrent_engine::UNKNOWN_METADATA_LEFT_BYTES,
        ));
    };
    let privacy = if content.private() {
        TorrentPrivacy::Private
    } else {
        TorrentPrivacy::Public
    };
    if resume.state == TorrentState::Complete {
        return Ok((privacy, 0));
    }
    let layout = ContentLayout::from_content(&content);
    let skipped = resume
        .skip_files
        .iter()
        .map(|index| usize::try_from(*index))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ApplicationError::Configuration("file index overflow".to_owned()))?;
    let selection = FileSelection::new_content(&layout, &skipped)
        .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
    let verified = resume.have.as_ref().map(HaveState::pieces);
    let mut left = 0_u64;
    for piece_index in 0..layout.piece_count() {
        if verified.is_some_and(|pieces| pieces.get(piece_index).copied().unwrap_or(false)) {
            continue;
        }
        let piece_index = u32::try_from(piece_index)
            .map_err(|_| ApplicationError::Configuration("piece index overflow".to_owned()))?;
        for range in layout
            .request_ranges(piece_index, &selection)
            .map_err(|error| ApplicationError::Configuration(error.to_string()))?
        {
            left = left.saturating_add(u64::from(range.length));
        }
    }
    Ok((privacy, left))
}

impl Drop for ApplicationService {
    fn drop(&mut self) {
        self.media.revoke_all();
        self.maintenance_cancellation.cancel();
        if let Some(task) = self.maintenance_task.take() {
            task.abort();
        }
        for runtime in self.torrent_runtimes.values() {
            if let Some(active) = runtime.active_download() {
                active.control.cancel();
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct DirectPayloadManifest {
    tree: bool,
    files: Vec<PlatformRemovalPath>,
    directories: Vec<PlatformRemovalPath>,
}

#[derive(Debug)]
struct PreparedDirectPayloadRemoval {
    files: Vec<PathBuf>,
    directories: Vec<PathBuf>,
}

fn direct_payload_manifest(
    content: &TorrentContent,
) -> Result<DirectPayloadManifest, ApplicationError> {
    let layout = DirectContentLayout::from_content(content)
        .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
    let tree = layout.shape == ContentShape::Tree;
    let files = layout
        .files
        .into_iter()
        .filter(|file| !file.padding)
        .map(|file| PlatformRemovalPath {
            components: if tree { file.components } else { Vec::new() },
        })
        .collect::<Vec<_>>();
    let mut directories = BTreeSet::new();
    if tree {
        directories.insert(Vec::new());
        for file in &files {
            for length in 1..file.components.len() {
                directories.insert(file.components[..length].to_vec());
            }
        }
    }
    let mut directories = directories
        .into_iter()
        .map(|components| PlatformRemovalPath { components })
        .collect::<Vec<_>>();
    directories.sort_by(|left, right| {
        right
            .components
            .len()
            .cmp(&left.components.len())
            .then_with(|| left.components.cmp(&right.components))
    });
    Ok(DirectPayloadManifest {
        tree,
        files,
        directories,
    })
}

fn delete_path_artifacts(
    root: &Path,
    torrent_id: &str,
    content_name: &str,
    manifest: &DirectPayloadManifest,
    info_hashes: InfoHashes,
) -> Result<(), ApplicationError> {
    let torrent_id = torrent_id
        .parse::<TorrentId>()
        .map_err(|_| ApplicationError::Configuration("invalid torrent identity".to_owned()))?;
    let paths = torrent_storage_paths(root, content_name, torrent_id)
        .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
    let prepared_payload = preflight_direct_payload(&paths.content, manifest)?;
    let prepared_part = preflight_direct_file(&paths.part)?;
    // The PlaysVideo sidecar goes before the payload, so a multi-file
    // content directory is empty when it is pruned.
    let mut prepared_sidecars = Vec::new();
    if !manifest.tree || prepared_payload.is_some() {
        for path in crate::download_manifest::path_manifest_artifacts(
            root,
            content_name,
            manifest.tree,
            info_hashes,
        ) {
            // Only a regular file is a sidecar. A link or directory at that
            // name is left alone and never blocks removal of the payload.
            if std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_file())
            {
                prepared_sidecars.push(path);
            }
        }
    }
    for path in prepared_sidecars {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(ApplicationError::Io {
                    operation: "remove download manifest",
                    source,
                });
            }
        }
    }
    if let Some(payload) = prepared_payload {
        remove_preflighted_payload(payload)?;
    }
    if let Some(part) = prepared_part {
        std::fs::remove_file(part).map_err(|source| ApplicationError::Io {
            operation: "remove torrent part file",
            source,
        })?;
    }
    Ok(())
}
fn preflight_direct_payload(
    namespace: &Path,
    manifest: &DirectPayloadManifest,
) -> Result<Option<PreparedDirectPayloadRemoval>, ApplicationError> {
    let metadata = match std::fs::symlink_metadata(namespace) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ApplicationError::Io {
                operation: "inspect torrent data directory",
                source,
            });
        }
    };
    if metadata.file_type().is_symlink()
        || if manifest.tree {
            !metadata.is_dir()
        } else {
            !metadata.is_file()
        }
    {
        return Err(ApplicationError::Configuration(format!(
            "torrent data artifact has an unexpected type: {}",
            namespace.display()
        )));
    }
    if !manifest.tree {
        return Ok(Some(PreparedDirectPayloadRemoval {
            files: vec![namespace.to_path_buf()],
            directories: Vec::new(),
        }));
    }
    let mut exact_files = Vec::new();
    for file in &manifest.files {
        if let Some(path) = validate_exact_payload_file(namespace, &file.components)? {
            exact_files.push(path);
        }
    }
    let directories = manifest
        .directories
        .iter()
        .map(|directory| {
            directory
                .components
                .iter()
                .fold(namespace.to_path_buf(), |path, component| {
                    path.join(component)
                })
        })
        .collect();
    Ok(Some(PreparedDirectPayloadRemoval {
        files: exact_files,
        directories,
    }))
}

fn remove_preflighted_payload(
    prepared: PreparedDirectPayloadRemoval,
) -> Result<(), ApplicationError> {
    for path in prepared.files {
        std::fs::remove_file(path).map_err(|source| ApplicationError::Io {
            operation: "remove torrent payload file",
            source,
        })?;
    }
    for directory in prepared.directories {
        remove_empty_payload_directory(&directory)?;
    }
    Ok(())
}

fn resolve_expected_payload_path(
    namespace: &Path,
    components: &[String],
) -> Result<Option<PathBuf>, ApplicationError> {
    let mut path = namespace.to_path_buf();
    for (index, component) in components.iter().enumerate() {
        path.push(component);
        if index + 1 == components.len() {
            break;
        }
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(_) => {
                return Err(ApplicationError::Configuration(format!(
                    "torrent payload parent has an unexpected type: {}",
                    path.display()
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(ApplicationError::Io {
                    operation: "inspect torrent payload parent",
                    source,
                });
            }
        }
    }
    Ok(Some(path))
}

fn validate_exact_payload_file(
    namespace: &Path,
    components: &[String],
) -> Result<Option<PathBuf>, ApplicationError> {
    let Some(path) = resolve_expected_payload_path(namespace, components)? else {
        return Ok(None);
    };
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ApplicationError::Io {
                operation: "inspect torrent payload file",
                source,
            });
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(ApplicationError::Configuration(format!(
            "torrent payload file has an unexpected type: {}",
            path.display()
        )));
    }
    Ok(Some(path))
}

fn remove_empty_payload_directory(path: &Path) -> Result<(), ApplicationError> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(ApplicationError::Io {
                operation: "inspect torrent payload directory",
                source,
            });
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(ApplicationError::Configuration(format!(
            "torrent payload directory has an unexpected type: {}",
            path.display()
        )));
    }
    match std::fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(source) => Err(ApplicationError::Io {
            operation: "remove empty torrent payload directory",
            source,
        }),
    }
}

fn preflight_direct_file(path: &Path) -> Result<Option<PathBuf>, ApplicationError> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ApplicationError::Io {
                operation: "inspect torrent part file",
                source,
            });
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(ApplicationError::Configuration(format!(
            "torrent part-file path has an unexpected type: {}",
            path.display()
        )));
    }
    Ok(Some(path.to_path_buf()))
}

type SeedReconcileInputs = (ResumeRecord, bool, Option<StorageRootLocation>);

fn seed_reconcile_inputs(
    store: &SessionStore,
    storage_roots: &BTreeMap<String, StorageRootLocation>,
    torrent_id: &str,
) -> Result<Option<SeedReconcileInputs>, StoreError> {
    let resume = match store.load_resume(torrent_id) {
        Ok(resume) => resume,
        Err(StoreError::UnknownTorrent(_)) => return Ok(None),
        Err(error) => return Err(error),
    };
    let snapshot = store.snapshot()?;
    let catalog_eligible = snapshot.torrents.iter().any(|torrent| {
        torrent.torrent_id == torrent_id && !torrent.archived && torrent.removal_state.is_none()
    });
    let root = storage_roots.get(&resume.storage_root).cloned();
    Ok(Some((resume, catalog_eligible, root)))
}

fn record_seed_reconcile(
    views: &ViewHub,
    torrent_id: &str,
    outcome: &SeedReconcileOutcome,
) -> Result<(), SubscriptionError> {
    match outcome {
        SeedReconcileOutcome::Registered {
            validation,
            elapsed_millis,
        } => {
            let committed_pieces = validation.committed_pieces.to_string();
            let relevant_files = validation.relevant_files.to_string();
            let artifact_observations = validation.artifact_observations.to_string();
            let part_header_bytes = validation.part_header_bytes.to_string();
            let elapsed_millis = elapsed_millis.to_string();
            views.record_diagnostic(
                DiagnosticSeverity::Info,
                category::PEER_CONNECTION,
                "incoming_seed_fast_resume_accepted",
                Some(torrent_id),
                "Completed torrent structurally validated and registered for incoming seeding",
                &[
                    ("committed_pieces", &committed_pieces),
                    ("relevant_files", &relevant_files),
                    ("artifact_observations", &artifact_observations),
                    ("part_header_bytes", &part_header_bytes),
                    ("validation_elapsed_millis", &elapsed_millis),
                    ("payload_bytes_read", "0"),
                    ("hash_jobs", "0"),
                ],
            )
        }
        SeedReconcileOutcome::Unregistered => views.record_diagnostic(
            DiagnosticSeverity::Info,
            category::PEER_CONNECTION,
            "incoming_seed_unregistered",
            Some(torrent_id),
            "Torrent removed from incoming seeding",
            &[],
        ),
        SeedReconcileOutcome::Unavailable(detail) => views.record_diagnostic(
            DiagnosticSeverity::Warning,
            category::PEER_CONNECTION,
            "incoming_seed_unavailable",
            Some(torrent_id),
            "Completed torrent could not be registered for incoming seeding",
            &[("detail", detail)],
        ),
        SeedReconcileOutcome::NeedsFullCheck {
            reason,
            validation,
            elapsed_millis,
        } => {
            let reason = format!("{reason:?}");
            let committed_pieces = validation.committed_pieces.to_string();
            let artifact_observations = validation.artifact_observations.to_string();
            let elapsed_millis = elapsed_millis.to_string();
            views.record_diagnostic(
                DiagnosticSeverity::Warning,
                category::INTEGRITY_HASH,
                "incoming_seed_fast_resume_rejected",
                Some(torrent_id),
                "Completed torrent requires a torrent-local full check before seeding",
                &[
                    ("reason", &reason),
                    ("committed_pieces", &committed_pieces),
                    ("artifact_observations", &artifact_observations),
                    ("validation_elapsed_millis", &elapsed_millis),
                ],
            )
        }
        SeedReconcileOutcome::AwaitingStorage(detail) => views.record_diagnostic(
            DiagnosticSeverity::Warning,
            category::PLATFORM_ADAPTER,
            "incoming_seed_awaiting_storage",
            Some(torrent_id),
            "Completed torrent storage is currently unavailable for seeding",
            &[("detail", detail)],
        ),
        SeedReconcileOutcome::NeedsRepair(detail) => views.record_diagnostic(
            DiagnosticSeverity::Error,
            category::STORAGE_IO,
            "incoming_seed_storage_needs_repair",
            Some(torrent_id),
            "Completed torrent storage is malformed or ambiguously owned",
            &[("detail", detail)],
        ),
        SeedReconcileOutcome::AlreadyRegistered | SeedReconcileOutcome::Ineligible(_) => Ok(()),
    }
}

fn apply_seed_reconcile_state(
    store: &Arc<Mutex<SessionStore>>,
    storage_roots: &BTreeMap<String, StorageRootLocation>,
    views: &ViewHub,
    torrent_id: &str,
    outcome: &SeedReconcileOutcome,
) -> Result<bool, String> {
    let mut store = store
        .lock()
        .map_err(|_| "session store lock is poisoned".to_owned())?;
    let start_checker = match outcome {
        SeedReconcileOutcome::NeedsFullCheck { .. } => {
            store
                .begin_recheck(torrent_id)
                .map_err(|error| error.to_string())?;
            true
        }
        SeedReconcileOutcome::AwaitingStorage(detail) => {
            store
                .mark_awaiting_storage(torrent_id, Some(detail))
                .map_err(|error| error.to_string())?;
            false
        }
        SeedReconcileOutcome::NeedsRepair(detail) => {
            store
                .mark_needs_repair(torrent_id, detail)
                .map_err(|error| error.to_string())?;
            false
        }
        SeedReconcileOutcome::Registered { .. }
        | SeedReconcileOutcome::AlreadyRegistered
        | SeedReconcileOutcome::Unregistered
        | SeedReconcileOutcome::Ineligible(_)
        | SeedReconcileOutcome::Unavailable(_) => return Ok(false),
    };
    let (snapshot, durable) =
        durable_view_state(&store, storage_roots).map_err(|error| error.to_string())?;
    drop(store);
    views
        .replace_durable(&snapshot, &durable)
        .map_err(|error| error.to_string())?;
    Ok(start_checker)
}

fn handle_task_outcome(
    store: &Arc<Mutex<SessionStore>>,
    storage_roots: &BTreeMap<String, StorageRootLocation>,
    views: &ViewHub,
    torrent_id: &str,
    outcome: Result<ApplicationTaskReport, DownloadError>,
) -> Result<(), String> {
    views
        .clear_disk_runtime(torrent_id)
        .map_err(|error| error.to_string())?;
    views
        .clear_piece_runtime(torrent_id)
        .map_err(|error| error.to_string())?;
    match outcome {
        Ok(report) => {
            views
                .set_progress_inputs(torrent_id, ProgressInputs::default())
                .map_err(|error| error.to_string())?;
            let operation = match report {
                ApplicationTaskReport::Metadata => "metadata",
                ApplicationTaskReport::Download => "download",
            };
            views
                .record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::LIFECYCLE_TORRENT,
                    "engine_task_completed",
                    Some(torrent_id),
                    "Engine task completed",
                    &[("operation", operation)],
                )
                .map_err(|error| error.to_string())
        }
        Err(DownloadError::Cancelled) => {
            views
                .set_progress_inputs(torrent_id, ProgressInputs::default())
                .map_err(|error| error.to_string())?;
            views
                .record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::LIFECYCLE_TORRENT,
                    "engine_task_cancelled",
                    Some(torrent_id),
                    "Engine task stopped at a cancellation point",
                    &[],
                )
                .map_err(|error| error.to_string())
        }
        Err(DownloadError::NetworkDisabled) => {
            views
                .set_progress_inputs(
                    torrent_id,
                    ProgressInputs {
                        network_disabled: true,
                        ..ProgressInputs::default()
                    },
                )
                .map_err(|error| error.to_string())?;
            views
                .record_diagnostic(
                    DiagnosticSeverity::Info,
                    category::DISCOVERY_PEER,
                    "network_disabled",
                    Some(torrent_id),
                    "Outbound networking is disabled by application policy",
                    &[],
                )
                .map_err(|error| error.to_string())
        }
        Err(error) if is_discovery_exhaustion(&error) => {
            views
                .set_progress_inputs(
                    torrent_id,
                    ProgressInputs {
                        discovery_exhausted: true,
                        ..ProgressInputs::default()
                    },
                )
                .map_err(|error| error.to_string())?;
            let detail = error.to_string();
            if matches!(error, DownloadError::NoUsableTrackerAddress) {
                views
                    .record_diagnostic(
                        DiagnosticSeverity::Warning,
                        category::TRACKER_ANNOUNCE,
                        "tracker_address_rejected",
                        Some(torrent_id),
                        "Tracker supplied no address allowed by the current network policy",
                        &[("detail", &detail)],
                    )
                    .map_err(|error| error.to_string())?;
            }
            views
                .record_diagnostic(
                    DiagnosticSeverity::Warning,
                    category::DISCOVERY_PEER,
                    "discovery_exhausted",
                    Some(torrent_id),
                    "No enabled discovery source can currently supply an eligible peer",
                    &[("detail", &detail)],
                )
                .map_err(|error| error.to_string())
        }
        Err(DownloadError::SelectiveStorage(error))
            if active_storage_failure_is_awaiting(&error) =>
        {
            let failure_kind = error.platform_failure_kind();
            let detail = error.to_string();
            {
                let mut store = store
                    .lock()
                    .map_err(|_| "session store lock is poisoned".to_owned())?;
                store
                    .mark_awaiting_storage(torrent_id, Some(&detail))
                    .map_err(|error| error.to_string())?;
                let (snapshot, durable) =
                    durable_view_state(&store, storage_roots).map_err(|error| error.to_string())?;
                drop(store);
                views
                    .replace_durable(&snapshot, &durable)
                    .map_err(|error| error.to_string())?;
            }
            views
                .set_progress_inputs(torrent_id, ProgressInputs::default())
                .map_err(|error| error.to_string())?;
            views
                .record_diagnostic(
                    DiagnosticSeverity::Warning,
                    category::PLATFORM_ADAPTER,
                    if failure_kind == Some(PlatformStorageFailureKind::GrantUnavailable) {
                        "platform_storage_grant_unavailable"
                    } else {
                        "storage_temporarily_unavailable"
                    },
                    Some(torrent_id),
                    "Torrent storage is temporarily unavailable",
                    &[("detail", &detail)],
                )
                .map_err(|error| error.to_string())
        }
        Err(error) => {
            let cleanup_failed = matches!(&error, DownloadError::PeerCleanup { .. });
            let detail = error.to_string();
            {
                let mut store = store
                    .lock()
                    .map_err(|_| "session store lock is poisoned".to_owned())?;
                if matches!(error, DownloadError::SelectiveStorage(_)) {
                    store
                        .mark_needs_repair(torrent_id, &detail)
                        .map_err(|error| error.to_string())?;
                } else {
                    store
                        .mark_error(torrent_id, &detail)
                        .map_err(|error| error.to_string())?;
                }
                let (snapshot, durable) =
                    durable_view_state(&store, storage_roots).map_err(|error| error.to_string())?;
                drop(store);
                views
                    .replace_durable(&snapshot, &durable)
                    .map_err(|error| error.to_string())?;
            }
            views
                .set_progress_inputs(torrent_id, ProgressInputs::default())
                .map_err(|error| error.to_string())?;
            views
                .record_diagnostic(
                    DiagnosticSeverity::Error,
                    category::LIFECYCLE_TORRENT,
                    "engine_task_failed",
                    Some(torrent_id),
                    "Engine task failed",
                    &[("detail", &detail)],
                )
                .map_err(|error| error.to_string())?;
            if cleanup_failed { Err(detail) } else { Ok(()) }
        }
    }
}

fn active_storage_failure_is_awaiting(error: &SelectiveStorageError) -> bool {
    error.platform_failure_kind().is_some_and(|kind| {
        matches!(
            kind,
            PlatformStorageFailureKind::GrantUnavailable
                | PlatformStorageFailureKind::PermissionDenied
                | PlatformStorageFailureKind::ProviderRefused
                | PlatformStorageFailureKind::NonSeekable
                | PlatformStorageFailureKind::Cancelled
                | PlatformStorageFailureKind::DeadlineExceeded
        )
    }) || matches!(error, SelectiveStorageError::Io { .. })
}

fn is_discovery_exhaustion(error: &DownloadError) -> bool {
    matches!(
        error,
        DownloadError::NetworkPolicyDenied { .. }
            | DownloadError::UdpTracker(_)
            | DownloadError::NoUsablePeer
            | DownloadError::NoUsableTrackerAddress
            | DownloadError::UdpTrackerResponseTooLarge { .. }
            | DownloadError::UdpTrackerTimedOut { .. }
            | DownloadError::NetworkTimedOut { .. }
            | DownloadError::PeerClosed
            | DownloadError::PeerTimedOut { .. }
    )
}

fn available_storage_roots(
    roots: Vec<StoredStorageRoot>,
    healthy_platform_roots: &BTreeSet<String>,
) -> BTreeMap<String, StorageRootLocation> {
    roots
        .into_iter()
        .filter(|root| match &root.location {
            StorageRootLocation::Path(path) => path_root_is_available(path),
            StorageRootLocation::PlatformCapability => healthy_platform_roots.contains(&root.id),
        })
        .map(|root| (root.id, root.location))
        .collect()
}

fn path_root_is_available(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
        && std::fs::read_dir(path).is_ok()
}

fn apply_runtime_storage_availability(
    snapshot: &mut crate::ServiceSnapshot,
    storage_roots: &BTreeMap<String, StorageRootLocation>,
) {
    for root in &mut snapshot.storage.roots {
        root.availability = if storage_roots.contains_key(&root.root_id) {
            crate::StorageRootAvailability::Available
        } else {
            crate::StorageRootAvailability::Unavailable
        };
    }
    for torrent in &mut snapshot.torrents {
        if !storage_roots.contains_key(&torrent.storage_root)
            && torrent.metadata_available
            && torrent.state != TorrentState::NeedsRepair
        {
            torrent.state = TorrentState::AwaitingStorage;
            torrent.storage_state = StorageState::Unavailable;
            torrent.verified_piece_count = 0;
        }
    }
}

fn validate_selected_directory(path: &Path) -> Result<PathBuf, ApplicationError> {
    let path = std::fs::canonicalize(path).map_err(|source| ApplicationError::Io {
        operation: "resolve selected storage root",
        source,
    })?;
    if !path.is_dir() {
        return Err(ApplicationError::Configuration(
            "selected storage root is not a directory".to_owned(),
        ));
    }
    std::fs::read_dir(&path).map_err(|source| ApplicationError::Io {
        operation: "read selected storage root",
        source,
    })?;
    Ok(path)
}

fn storage_root_label(path: &Path) -> String {
    let mut label = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .or_else(|| path.to_str())
        .unwrap_or("Download folder")
        .to_owned();
    if label.len() > crate::control::MAX_ROOT_LABEL_LENGTH {
        label.truncate(label.floor_char_boundary(crate::control::MAX_ROOT_LABEL_LENGTH));
    }
    label
}

fn torrent_lifetime_view(
    accounting: crate::store::TorrentAccounting,
    total_size: u64,
) -> crate::TorrentLifetimeView {
    let downloaded_base = accounting.total_downloaded.max(total_size);
    crate::TorrentLifetimeView {
        uploaded_payload_bytes: accounting.total_uploaded.to_string(),
        downloaded_payload_bytes: accounting.total_downloaded.to_string(),
        active_seconds: accounting.active_seconds.to_string(),
        finished_seconds: accounting.finished_seconds.to_string(),
        seeding_seconds: accounting.seeding_seconds.to_string(),
        share_ratio_hundredths: (downloaded_base != 0).then(|| {
            (u128::from(accounting.total_uploaded) * 100 / u128::from(downloaded_base)).to_string()
        }),
    }
}

fn effective_seed_stop_limits(
    settings: &crate::ClientSettings,
    torrent: &crate::TorrentSnapshot,
) -> SeedStopLimits {
    SeedStopLimits {
        share_ratio_percent: torrent
            .seed_stop_limits
            .ratio_percent
            .resolve(settings.seed_stop_ratio_percent)
            .value(),
        seeding_seconds: torrent
            .seed_stop_limits
            .time_seconds
            .resolve(settings.seed_stop_time_seconds)
            .value(),
    }
}

fn seed_stop_view(torrent: &crate::TorrentSnapshot) -> Option<crate::SeedStopView> {
    let view = crate::SeedStopView {
        limits: torrent.seed_stop_limits,
        stopped: torrent.seed_limit_stopped,
    };
    (view != crate::SeedStopView::default()).then_some(view)
}

fn torrent_seed_goal_view(
    accounting: crate::store::TorrentAccounting,
    total_size: u64,
    limits: SeedGoalLimits,
) -> Result<crate::SeedGoalView, ApplicationError> {
    let goals = assess_seed_goals(
        SeedGoalInput {
            total_uploaded: accounting.total_uploaded,
            total_downloaded: accounting.total_downloaded,
            total_size,
            active_seconds: accounting.active_seconds,
            finished_seconds: accounting.finished_seconds,
        },
        limits,
    )
    .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
    Ok(crate::SeedGoalView {
        status: if goals.goal_unmet {
            crate::SeedGoalStatusView::Unmet
        } else {
            crate::SeedGoalStatusView::Met
        },
        share_ratio_met: goals.share_ratio_met,
        finished_download_ratio_met: goals.finished_download_ratio_met,
        finished_time_met: goals.finished_time_met,
    })
}

fn durable_view_state(
    store: &SessionStore,
    storage_roots: &BTreeMap<String, StorageRootLocation>,
) -> Result<
    (
        crate::ServiceSnapshot,
        BTreeMap<String, DurableTorrentViewState>,
    ),
    ApplicationError,
> {
    let mut snapshot = store.snapshot()?;
    apply_runtime_storage_availability(&mut snapshot, storage_roots);
    let tracker_https_authentication = store.client_settings()?.tracker_https_server_authentication;
    let goal_limits = SeedGoalLimits {
        share_ratio_limit_percent: snapshot.client_settings.share_ratio_limit_percent,
        finished_download_ratio_limit_percent: snapshot
            .client_settings
            .finished_download_ratio_limit_percent,
        finished_time_limit_seconds: snapshot.client_settings.finished_time_limit_seconds,
    };
    let mut durable = BTreeMap::new();
    for torrent in &snapshot.torrents {
        let Ok(resume) = store.load_resume(&torrent.torrent_id) else {
            durable.insert(
                torrent.torrent_id.clone(),
                DurableTorrentViewState {
                    display_name: None,
                    source_display_name: None,
                    source_size_bytes: None,
                    private_torrent: false,
                    checking_generation: None,
                    verified: Vec::new(),
                    files: None,
                    eta_geometry: None,
                    trackers: TrackerViewModel::default(),
                    total_size: 0,
                    lifetime: crate::TorrentLifetimeView::default(),
                    seeding: crate::TorrentSeedingView {
                        stop: seed_stop_view(torrent),
                        ..crate::TorrentSeedingView::default()
                    },
                },
            );
            continue;
        };
        let verified_pieces = resume.have.as_ref().map_or(&[][..], |have| have.pieces());
        let verified_indices = verified_pieces
            .iter()
            .enumerate()
            .filter(|(_, verified)| **verified)
            .map(|(index, _)| u32::try_from(index))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| ApplicationError::Configuration("piece index overflows u32".to_owned()))?;
        let content = resume
            .raw_info
            .as_ref()
            .and_then(|_| parse_resume_content(&resume).ok());
        let display_name = content.as_ref().map(|content| content.name().to_owned());
        // Only parsed, stored metainfo carries a trustworthy BEP 27 flag;
        // a magnet awaiting metadata or corrupt metadata reports public.
        let private_torrent = content.as_ref().is_some_and(|content| content.private());
        let source_magnet = Magnet::parse(&resume.magnet).ok();
        // The magnet's size claim only stands in until metadata exists.
        let source_size_bytes = source_magnet
            .as_ref()
            .filter(|_| resume.raw_info.is_none())
            .and_then(|magnet| magnet.exact_length);
        let source_display_name = source_magnet.and_then(|magnet| magnet.display_name);
        let files = if let Some(content) = content.as_ref() {
            let filesystem_content_base = filesystem_content_base(
                storage_roots.get(&resume.storage_root),
                &torrent.torrent_id,
                content.name(),
            )?;
            FileProgressModel::new_content_with_media(
                content,
                &resume.skip_files,
                &resume.high_priority_files,
                &verified_indices,
                filesystem_content_base,
                media_catalog_availability(torrent, &resume, storage_roots),
            )
            .ok()
            .map(|files| {
                files.with_safety(resume.safety_policy.clone(), resume.safety_allowed.clone())
            })
        } else {
            None
        };
        let trackers =
            TrackerViewModel::from_trackers(&resume.trackers, tracker_https_authentication);
        let eta_geometry = files
            .as_ref()
            .zip(resume.have.as_ref())
            .map(|(files, have)| files.required_payload_geometry(have.pieces()))
            .transpose()
            .map_err(|error| ApplicationError::Configuration(error.to_string()))?;
        let total_size = content
            .as_ref()
            .map(|content| ContentLayout::from_content(content).total_length())
            .unwrap_or(0);
        let seeding = if torrent.state == TorrentState::Complete {
            crate::TorrentSeedingView {
                admission: if torrent.download_queue_position.is_some() {
                    // A selection expansion can leave every newly wanted
                    // piece verified while its bytes still need promotion
                    // out of the part file. The download queue, not stale seed
                    // admission, owns that materialization generation.
                    crate::SeedAdmissionView::Ineligible
                } else if torrent.desired_running
                    && !torrent.archived
                    && torrent.removal_state.is_none()
                {
                    crate::SeedAdmissionView::Queued
                } else {
                    crate::SeedAdmissionView::Ineligible
                },
                goal: Some(torrent_seed_goal_view(
                    resume.accounting,
                    total_size,
                    goal_limits,
                )?),
                stop: seed_stop_view(torrent),
            }
        } else {
            crate::TorrentSeedingView {
                stop: seed_stop_view(torrent),
                ..crate::TorrentSeedingView::default()
            }
        };
        durable.insert(
            torrent.torrent_id.clone(),
            DurableTorrentViewState {
                display_name,
                source_display_name,
                source_size_bytes,
                private_torrent,
                checking_generation: resume
                    .verification
                    .is_pending()
                    .then_some(resume.verification.requested()),
                verified: ranges_from_pieces(verified_pieces),
                files,
                eta_geometry,
                trackers,
                total_size,
                lifetime: torrent_lifetime_view(resume.accounting, total_size),
                seeding,
            },
        );
    }
    Ok((snapshot, durable))
}

fn media_catalog_availability(
    torrent: &crate::TorrentSnapshot,
    resume: &ResumeRecord,
    storage_roots: &BTreeMap<String, StorageRootLocation>,
) -> MediaFileAvailability {
    if torrent.removal_state.is_some() {
        MediaFileAvailability::Removing
    } else if resume.verification.is_pending() || resume.state == TorrentState::Checking {
        MediaFileAvailability::Checking
    } else if !storage_roots.contains_key(&resume.storage_root) {
        MediaFileAvailability::StorageUnavailable
    } else if torrent.state == TorrentState::Downloading {
        MediaFileAvailability::Streamable
    } else if matches!(
        resume.state,
        TorrentState::NeedsRepair | TorrentState::Error
    ) {
        MediaFileAvailability::Incomplete
    } else {
        MediaFileAvailability::Available
    }
}

fn filesystem_content_base(
    storage_root: Option<&StorageRootLocation>,
    torrent_id: &str,
    content_name: &str,
) -> Result<Option<String>, ApplicationError> {
    let Some(StorageRootLocation::Path(root)) = storage_root else {
        return Ok(None);
    };
    let root = if root.is_absolute() {
        root.clone()
    } else {
        std::env::current_dir()
            .map_err(|source| ApplicationError::Io {
                operation: "resolve storage root",
                source,
            })?
            .join(root)
    };
    let torrent_id = torrent_id
        .parse::<TorrentId>()
        .map_err(|_| ApplicationError::Configuration("invalid torrent identity".to_owned()))?;
    let path = torrent_storage_paths(&root, content_name, torrent_id)
        .map_err(|error| ApplicationError::Configuration(error.to_string()))?
        .content;
    path.into_os_string()
        .into_string()
        .map(Some)
        .map_err(|_| ApplicationError::Configuration("storage path is not UTF-8".to_owned()))
}

#[derive(Debug)]
pub enum ApplicationError {
    Store(StoreError),
    Io {
        operation: &'static str,
        source: std::io::Error,
    },
    Configuration(String),
    Persistence(String),
    Busy(String),
    Join(String),
    StorePoisoned,
    Subscription(SubscriptionError),
    Dht(DhtError),
    Incoming(IncomingPeerError),
    SessionSocket(SessionSocketError),
    SessionUdp(SessionUdpError),
    Utp(rstorrent_engine::UtpRuntimeError),
    IncomingSeeding(String),
}

impl fmt::Display for ApplicationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => write!(formatter, "{error}"),
            Self::Io { operation, source } => write!(formatter, "{operation}: {source}"),
            Self::Configuration(message) => {
                write!(formatter, "application configuration: {message}")
            }
            Self::Persistence(message) => write!(formatter, "application persistence: {message}"),
            Self::Busy(torrent_id) => {
                write!(
                    formatter,
                    "torrent {torrent_id} already owns the download slot"
                )
            }
            Self::Join(message) => write!(formatter, "engine task join: {message}"),
            Self::StorePoisoned => write!(formatter, "session store lock is poisoned"),
            Self::Subscription(error) => write!(formatter, "{error}"),
            Self::Dht(error) => write!(formatter, "{error}"),
            Self::Incoming(error) => write!(formatter, "{error}"),
            Self::SessionSocket(error) => write!(formatter, "{error}"),
            Self::SessionUdp(error) => write!(formatter, "{error}"),
            Self::Utp(error) => write!(formatter, "{error}"),
            Self::IncomingSeeding(error) => write!(formatter, "incoming seeding: {error}"),
        }
    }
}

impl Error for ApplicationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Store(error) => Some(error),
            Self::Io { source, .. } => Some(source),
            Self::Subscription(error) => Some(error),
            Self::Dht(error) => Some(error),
            Self::Incoming(error) => Some(error),
            Self::SessionSocket(error) => Some(error),
            Self::SessionUdp(error) => Some(error),
            Self::Utp(error) => Some(error),
            _ => None,
        }
    }
}

impl From<StoreError> for ApplicationError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<DhtError> for ApplicationError {
    fn from(error: DhtError) -> Self {
        Self::Dht(error)
    }
}

impl From<IncomingPeerError> for ApplicationError {
    fn from(error: IncomingPeerError) -> Self {
        Self::Incoming(error)
    }
}

impl From<SessionSocketError> for ApplicationError {
    fn from(error: SessionSocketError) -> Self {
        Self::SessionSocket(error)
    }
}

impl From<SessionUdpError> for ApplicationError {
    fn from(error: SessionUdpError) -> Self {
        Self::SessionUdp(error)
    }
}

impl From<SessionNetworkError> for ApplicationError {
    fn from(error: SessionNetworkError) -> Self {
        match error {
            SessionNetworkError::Configuration(message) => Self::Configuration(message),
            SessionNetworkError::Discovery(error) => Self::Configuration(error.to_string()),
            SessionNetworkError::Dht(error) => Self::Dht(error),
            SessionNetworkError::Incoming(error) => Self::Incoming(error),
            SessionNetworkError::SessionSocket(error) => Self::SessionSocket(error),
            SessionNetworkError::SessionUdp(error) => Self::SessionUdp(error),
            SessionNetworkError::Utp(error) => Self::Utp(error),
        }
    }
}

impl From<IncomingSeedingError> for ApplicationError {
    fn from(error: IncomingSeedingError) -> Self {
        Self::IncomingSeeding(error.to_string())
    }
}

impl From<SubscriptionError> for ApplicationError {
    fn from(error: SubscriptionError) -> Self {
        Self::Subscription(error)
    }
}

pub fn application_error_response(
    request_id: String,
    revision: u64,
    error: &ApplicationError,
) -> ResponseEnvelope {
    let code = match error {
        ApplicationError::Busy(_) => ErrorCode::Busy,
        ApplicationError::Configuration(_) => ErrorCode::InvalidRequest,
        ApplicationError::Store(error) if error.is_resource_limit() => ErrorCode::ResourceLimit,
        ApplicationError::Store(StoreError::UnknownTorrent(_)) => ErrorCode::UnknownTorrent,
        ApplicationError::Store(StoreError::DurableState(_) | StoreError::Have(_)) => {
            ErrorCode::InvalidDurableState
        }
        _ => ErrorCode::Internal,
    };
    ResponseEnvelope::error(request_id, revision, code, error.to_string())
}

import { ContractError } from "../api/errors";
import type { TrackerSecurityView } from "../api/generated/v1";
import {
  MAX_U32,
  array,
  asRecord,
  boolean,
  boundedInteger,
  boundedString,
  decimal,
  oneOf,
  optionalBoolean,
  optionalDecimal,
  optionalInteger,
  optionalString,
  torrentId,
} from "./primitives";

export const MAX_SWARM_PEERS = 1_000;
const TRACKER_SECURITY_IS_ENCRYPTED = {
  unencrypted: false,
  encrypted_system_trust: true,
  encrypted_unauthenticated: true,
} satisfies Record<TrackerSecurityView, boolean>;
const TRACKER_SECURITY_MODES = Object.keys(TRACKER_SECURITY_IS_ENCRYPTED) as TrackerSecurityView[];

const PEER_FLAGS = [
  "incoming",
  "encrypted",
  "download_allowed",
  "download_choked",
  "upload_allowed",
  "upload_choked",
  "extension_protocol",
  "metadata_extension",
  "utp",
  "hole_punched",
  "on_parole",
  "optimistic_unchoke",
  "snubbed",
  "upload_only",
  "endgame",
  "seed",
] as const;

export function validateTrackerView(value: unknown): void {
  const tracker = asRecord(value, "tracker view");
  const id = boundedString(tracker.tracker_id, "tracker ID", 13);
  const url = boundedString(tracker.url, "tracker URL", 4_096);
  if (!/^\d{6}:\d{6}$/.test(id) || !/^(udp|http|https):\/\//.test(url)) {
    throw new ContractError("tracker identity or redacted URL is invalid");
  }
  oneOf(tracker.transport, "tracker transport", ["udp", "http", "https"]);
  const security = oneOf(tracker.security, "tracker security", TRACKER_SECURITY_MODES);
  if ((tracker.transport === "https") !== TRACKER_SECURITY_IS_ENCRYPTED[security]) {
    throw new ContractError("tracker transport and security are inconsistent");
  }
  oneOf(tracker.source, "tracker source", ["magnet", "metainfo"]);
  boundedInteger(tracker.tier, "tracker tier", 0, MAX_U32);
  oneOf(tracker.status, "tracker status", [
    "unsupported",
    "inactive",
    "disabled",
    "idle",
    "announcing",
    "retry_wait",
    "reannounce_wait",
  ]);
  if (tracker.announce_event !== null) {
    oneOf(tracker.announce_event, "tracker announce event", [
      "started",
      "update",
      "completed",
      "stopped",
    ]);
  }
  boundedInteger(tracker.total_attempts, "tracker attempts", 0, MAX_U32);
  boundedInteger(tracker.consecutive_failures, "tracker failures", 0, 127);
  if (tracker.last_connection_family !== null) {
    oneOf(tracker.last_connection_family, "tracker connection family", [
      "ipv4",
      "ipv6",
    ]);
  }
  ["last_peer_count", "seeders", "leechers", "interval_seconds"].forEach(
    (field) => optionalInteger(tracker[field], `tracker ${field}`, MAX_U32),
  );
  if (tracker.next_action !== null) {
    oneOf(tracker.next_action, "tracker next action", [
      "announce",
      "retry",
      "reannounce",
    ]);
  }
  [
    "next_action_at_millis",
    "last_success_at_millis",
    "last_failure_at_millis",
  ].forEach((field) => optionalDecimal(tracker[field], `tracker ${field}`));
  optionalString(tracker.last_error, "tracker last error", 256);
}

export function validatePeerView(value: unknown, owningTorrent: string): void {
  const peer = asRecord(value, "active peer");
  decimal(peer.connection_id, "peer connection ID");
  torrentId(peer.torrent_id);
  if (peer.torrent_id !== owningTorrent) {
    throw new ContractError("active peer belongs to another torrent");
  }
  optionalDecimal(peer.peer_record_id, "peer record ID");
  oneOf(peer.direction, "peer direction", ["incoming", "outgoing"]);
  oneOf(peer.transport, "peer transport", ["tcp", "utp"]);
  oneOf(peer.lifecycle, "peer lifecycle", [
    "transport_connecting",
    "protocol_handshaking",
    "connected",
    "disconnecting",
  ]);
  oneOf(peer.role, "peer role", ["metadata", "content"]);
  if (peer.peer_flags !== undefined) {
    const flags = array(peer.peer_flags, "peer flags");
    if (flags.length > PEER_FLAGS.length) {
      throw new ContractError("peer flags exceed their bound");
    }
    flags.forEach((flag) => oneOf(flag, "peer flag", PEER_FLAGS));
    if (new Set(flags).size !== flags.length) {
      throw new ContractError("peer flags contain duplicates");
    }
  }
  if (peer.mse_method !== undefined && peer.mse_method !== null) {
    oneOf(peer.mse_method, "peer MSE method", ["plaintext_payload", "rc4"]);
  }
  decimal(peer.lifecycle_age_millis, "peer lifecycle age");
  boundedString(peer.remote_endpoint, "peer remote endpoint", 128);
  optionalString(peer.local_endpoint, "peer local endpoint", 128);
  const sources = array(peer.sources, "peer sources");
  if (sources.length > 8) throw new ContractError("peer sources exceed their bound");
  sources.forEach((source) =>
    oneOf(source, "peer source", [
      "tracker",
      "peer_exchange",
      "dht",
      "local_discovery",
      "incoming",
      "manual",
      "magnet_hint",
      "cache",
    ]),
  );
  optionalString(peer.peer_id, "peer ID", 128);
  optionalString(peer.client_name, "peer client name", 128);
  [
    "supports_extensions",
    "supports_ut_metadata",
    "local_interested",
    "remote_interested",
    "remote_choking",
    "local_choking",
  ].forEach((field) => optionalBoolean(peer[field], `peer ${field}`));
  ["available_piece_count", "wanted_piece_count", "pending_requests", "target_requests"].forEach(
    (field) => optionalInteger(peer[field], `peer ${field}`, MAX_U32),
  );
  [
    "payload_download_rate_bytes",
    "payload_downloaded_bytes",
    "protocol_download_rate_bytes",
    "protocol_downloaded_bytes",
    "payload_upload_rate_bytes",
    "payload_uploaded_bytes",
    "queued_payload_bytes",
    "oldest_request_age_millis",
    "request_timeout_millis",
    "connected_age_millis",
    "last_useful_age_millis",
    "last_payload_age_millis",
  ].forEach((field) => optionalDecimal(peer[field], `peer ${field}`));
  if (peer.request_phase !== null) {
    oneOf(peer.request_phase, "peer request phase", [
      "slow_start",
      "steady",
      "stalled",
    ]);
  }
  if (peer.disconnect_reason !== null) {
    oneOf(peer.disconnect_reason, "peer disconnect reason", [
      "connect",
      "handshake",
      "protocol",
      "remote_closed",
    ]);
  }
  const capabilities = asRecord(peer.capabilities, "peer capabilities");
  [
    "local_endpoint",
    "client_name",
    "ut_metadata",
    "interest_directions",
    "local_choke",
    "piece_availability",
    "protocol_rates",
    "upload",
    "metadata_stage",
  ].forEach((field) =>
    oneOf(capabilities[field], `peer capability ${field}`, [
      "available",
      "unavailable",
      "unsupported",
    ]),
  );
}

export function validateSwarmCounts(value: unknown, expectedTotal?: number): number {
  const counts = asRecord(value, "swarm counts");
  const fields = [
    "total",
    "eligible",
    "not_connectable",
    "dialing",
    "connected",
    "backed_off",
    "failure_limited",
    "banned",
  ] as const;
  for (const field of fields) {
    boundedInteger(counts[field], `swarm ${field} count`, 0, MAX_SWARM_PEERS);
  }
  const total = boundedInteger(counts.total, "swarm total count", 0, MAX_SWARM_PEERS);
  const categorized = fields
    .slice(1)
    .reduce((sum, field) => sum + Number(counts[field]), 0);
  if (categorized !== total || (expectedTotal !== undefined && total !== expectedTotal)) {
    throw new ContractError("swarm counts are inconsistent");
  }
  return total;
}

export function validateSwarmPeerView(value: unknown, owningTorrent: string): void {
  const peer = asRecord(value, "swarm peer");
  decimal(peer.peer_record_id, "swarm peer record ID");
  torrentId(peer.torrent_id);
  if (peer.torrent_id !== owningTorrent) {
    throw new ContractError("swarm peer belongs to another torrent");
  }
  boundedString(peer.endpoint, "swarm peer endpoint", 128);
  const sources = array(peer.sources, "swarm peer sources");
  if (sources.length > 8 || new Set(sources).size !== sources.length) {
    throw new ContractError("swarm peer sources exceed their bound or contain duplicates");
  }
  sources.forEach((source) =>
    oneOf(source, "swarm peer source", [
      "tracker",
      "peer_exchange",
      "dht",
      "local_discovery",
      "incoming",
      "manual",
      "magnet_hint",
      "cache",
    ]),
  );
  oneOf(peer.state, "swarm peer state", [
    "eligible",
    "not_connectable",
    "dialing",
    "connected",
    "backed_off",
    "failure_limited",
    "banned",
  ]);
  boolean(peer.connectable, "swarm peer connectable");
  decimal(peer.first_observed_age_millis, "swarm peer first observed age");
  decimal(peer.last_observed_age_millis, "swarm peer last observed age");
  decimal(peer.payload_downloaded_bytes, "swarm peer downloaded payload");
  decimal(peer.payload_uploaded_bytes, "swarm peer uploaded payload");
  [
    "retry_in_millis",
    "last_dial_age_millis",
    "last_connected_age_millis",
    "last_failure_age_millis",
  ].forEach((field) => optionalDecimal(peer[field], `swarm peer ${field}`));
  ["dial_attempts", "consecutive_failures", "total_failures", "valid_pieces"].forEach(
    (field) => boundedInteger(peer[field], `swarm peer ${field}`, 0, MAX_U32),
  );
  boundedInteger(peer.hash_failures, "swarm peer hash failures", 0, 255);
  boundedInteger(peer.trust_points, "swarm peer trust points", -128, 127);
  boolean(peer.on_parole, "swarm peer parole state");
  if (peer.last_failure !== null) {
    oneOf(peer.last_failure, "swarm peer last failure", [
      "connect",
      "handshake",
      "protocol",
      "remote_closed",
    ]);
  }
}

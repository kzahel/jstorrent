import { describe, expect, it } from "vitest";

import schema from "../api/generated/v1.schema.json";
import { peerBatch } from "../test-support/peer-view";
import {
  ContractError,
  decodeApplicationServerFrame,
  decodeUpdateBatch,
} from "../validation";
import { reduceUpdateBatch } from "../view-set-reducer";

const TEST_TORRENT_ID = "t1-00000000000000000000000000000000";
const OTHER_TORRENT_ID = "t1-11111111111111111111111111111111";

describe("peer view validation", () => {
  it("accepts bounded active peers and rejects cross-torrent rows", () => {
    const batch = peerBatch(TEST_TORRENT_ID);
    expect(decodeUpdateBatch(JSON.stringify(batch)).updates).toHaveLength(1);
    batch.updates[0]!.snapshot.peers[0]!.torrent_id = OTHER_TORRENT_ID;
    expect(() => decodeUpdateBatch(JSON.stringify(batch))).toThrow(
      /another torrent/,
    );
  });

  it("accepts typed flags and rejects duplicate flag state", () => {
    const batch = peerBatch(TEST_TORRENT_ID);
    batch.updates[0]!.snapshot.peers[0]!.peer_flags = [
      "incoming",
      "extension_protocol",
      "utp",
    ];
    expect(decodeUpdateBatch(JSON.stringify(batch)).updates).toHaveLength(1);
    batch.updates[0]!.snapshot.peers[0]!.peer_flags = ["incoming", "incoming"];
    expect(() => decodeUpdateBatch(JSON.stringify(batch))).toThrow(
      /flags contain duplicates/,
    );
    batch.updates[0]!.snapshot.peers[0]!.peer_flags = Array(17).fill(
      "incoming",
    );
    expect(() => decodeUpdateBatch(JSON.stringify(batch))).toThrow(
      /flags exceed their bound/,
    );
    batch.updates[0]!.snapshot.peers[0]!.peer_flags = ["invented"];
    expect(() => decodeUpdateBatch(JSON.stringify(batch))).toThrow(
      ContractError,
    );
  });

  it("accepts known MSE methods and rejects invented methods", () => {
    const batch = peerBatch(TEST_TORRENT_ID);
    batch.updates[0]!.snapshot.peers[0]!.mse_method = "rc4";
    expect(decodeUpdateBatch(JSON.stringify(batch)).updates).toHaveLength(1);
    batch.updates[0]!.snapshot.peers[0]!.mse_method = "invented";
    expect(() => decodeUpdateBatch(JSON.stringify(batch))).toThrow(
      ContractError,
    );
  });
});

describe("swarm view validation", () => {
  it("accepts coherent bounded registry state and rejects oversized or inconsistent counts", () => {
    const batch = swarmBatch();
    expect(decodeUpdateBatch(JSON.stringify(batch)).updates).toHaveLength(1);
    batch.updates[0]!.snapshot.maximum_records = 1_001;
    expect(() => decodeUpdateBatch(JSON.stringify(batch))).toThrow(
      /record maximum must be an integer in range/,
    );
    const inconsistent = swarmBatch();
    inconsistent.updates[0]!.snapshot.counts.connected = 1;
    expect(() => decodeUpdateBatch(JSON.stringify(inconsistent))).toThrow(
      /counts are inconsistent/,
    );
    const malformed = swarmBatch();
    malformed.updates[0]!.snapshot.peers[0]!.payload_downloaded_bytes = "rounded";
    expect(() => decodeUpdateBatch(JSON.stringify(malformed))).toThrow(
      /downloaded payload must be a bounded canonical decimal/,
    );
  });
});

describe("tracker view validation", () => {
  it.each(["snapshot", "patch"] as const)("validates transport security in a tracker %s", (kind) => {
    for (const transport of schema.$defs.TrackerTransportView.enum) {
      for (const security of schema.$defs.TrackerSecurityView.enum) {
        const batch = trackerBatch();
        const { snapshot, view_id } = batch.updates[0]!;
        const [row] = snapshot.trackers;
        const tracker = {
          ...row,
          transport,
          security,
          url: `${transport}://tracker.example/announce`,
        };
        const update = kind === "snapshot"
          ? { type: kind, view_id, snapshot: { ...snapshot, trackers: [tracker] } }
          : {
              type: kind,
              view_id,
              patch: {
                type: "trackers",
                torrent_id: snapshot.torrent_id,
                upsert: [tracker],
                removed: [],
              },
            };
        const decode = () =>
          decodeUpdateBatch(JSON.stringify({ ...batch, updates: [update] }));
        if ((transport === "https") === (security !== "unencrypted")) {
          expect(decode().updates[0]).toMatchObject(update);
        } else {
          expect(decode).toThrow(/tracker transport and security are inconsistent/);
        }
      }
    }
  });

  it("applies an authenticated HTTPS tracker patch received over WebSocket", () => {
    const initial = trackerBatch();
    const { snapshot, view_id } = initial.updates[0]!;
    const tracker = snapshot.trackers[0]!;
    tracker.url = "https://tracker.example/announce";
    tracker.transport = "https";
    tracker.security = "encrypted_unauthenticated";
    const previous = reduceUpdateBatch(undefined, decodeUpdateBatch(JSON.stringify(initial)));

    const frame = decodeApplicationServerFrame(JSON.stringify({
      type: "view_batch",
      stream_id: "stream-1",
      batch: {
        ...initial,
        base_cursor: initial.cursor,
        cursor: "2",
        updates: [{
          type: "patch",
          view_id,
          patch: {
            type: "trackers",
            torrent_id: snapshot.torrent_id,
            upsert: [{ ...tracker, security: "encrypted_system_trust" }],
            removed: [],
          },
        }],
      },
    }));
    expect(frame.type === "view_batch" && reduceUpdateBatch(previous, frame.batch).views[view_id])
      .toMatchObject({ trackers: [{ tracker_id: tracker.tracker_id, security: "encrypted_system_trust" }] });
  });

  it("fills tracker timing an older host does not send with null", () => {
    // Desktop 0.3.0 and Android 1.0.28 predate these fields
    // (compat/captures, Tactical 359); absent there means unknown.
    const batch = trackerBatch();
    const tracker = batch.updates[0]!.snapshot.trackers[0]! as Record<string, unknown>;
    delete tracker.next_action_at_millis;
    delete tracker.last_success_at_millis;
    delete tracker.last_failure_at_millis;
    const update = decodeUpdateBatch(JSON.stringify(batch)).updates[0]!;
    expect(update.type === "snapshot" && update.snapshot.type === "trackers"
      ? update.snapshot.trackers[0]
      : null).toMatchObject({
      next_action_at_millis: null,
      last_success_at_millis: null,
      last_failure_at_millis: null,
    });
  });

  it("requires a canonical server clock and tracker instants", () => {
    for (const clock of ["-1", "1.5", "01", "184467440737095516160"]) {
      expect(() => decodeUpdateBatch(JSON.stringify({ ...trackerBatch(), server_now_millis: clock }))).toThrow(ContractError);
    }
    // Hosts before 0.3.1 send no clock (and no tracker instants): it defaults to 0.
    const legacy = trackerBatch() as Partial<ReturnType<typeof trackerBatch>>;
    delete legacy.server_now_millis;
    expect(decodeUpdateBatch(JSON.stringify(legacy)).server_now_millis).toBe("0");
    const batch = trackerBatch();
    batch.updates[0]!.snapshot.trackers[0]!.next_action_at_millis = "-1";
    expect(() => decodeUpdateBatch(JSON.stringify(batch))).toThrow(ContractError);
  });
  it("accepts bounded state and rejects an oversized retained error", () => {
    const batch = trackerBatch();
    expect(decodeUpdateBatch(JSON.stringify(batch)).updates).toHaveLength(1);
    batch.updates[0]!.snapshot.trackers[0]!.last_error = "x".repeat(257);
    expect(() => decodeUpdateBatch(JSON.stringify(batch))).toThrow(
      /last error exceeds 256 bytes/,
    );
  });
});

function trackerBatch() {
  return {
    api_version: 1,
    server_now_millis: "0",
    view_set_id: "vs_000102030405060708090a0b0c0d0e0f",
    epoch: "1",
    base_cursor: "0",
    cursor: "1",
    durable_revision: "1",
    updates: [
      {
        type: "snapshot" as const,
        view_id: "torrent-trackers",
        snapshot: {
          type: "trackers" as const,
          torrent_id: TEST_TORRENT_ID,
          state: "available",
          page: { offset: 0, limit: 1024, total: 1, next_offset: null },
          trackers: [
            {
              tracker_id: "000000:000000",
              url: "udp://tracker.example:6969",
              transport: "udp",
              security: "unencrypted",
              source: "magnet",
              tier: 0,
              status: "retry_wait",
              announce_event: null,
              total_attempts: 1,
              consecutive_failures: 1,
              last_connection_family: null,
              last_peer_count: null,
              seeders: null,
              leechers: null,
              interval_seconds: null,
              next_action: "retry",
              next_action_at_millis: "17000",
              last_success_at_millis: null,
              last_failure_at_millis: "100",
              last_error: "timeout",
            },
          ],
        },
      },
    ],
  };
}

function swarmBatch() {
  return {
    api_version: 1,
    server_now_millis: "0",
    view_set_id: "vs_000102030405060708090a0b0c0d0e0f",
    epoch: "1",
    base_cursor: "0",
    cursor: "1",
    durable_revision: "1",
    updates: [
      {
        type: "snapshot" as const,
        view_id: "torrent-swarm",
        snapshot: {
          type: "swarm" as const,
          torrent_id: TEST_TORRENT_ID,
          state: "active",
          captured_millis: "1000",
          maximum_records: 1000,
          counts: {
            total: 1,
            eligible: 1,
            not_connectable: 0,
            dialing: 0,
            connected: 0,
            backed_off: 0,
            failure_limited: 0,
            banned: 0,
          },
          peers: [
            {
              peer_record_id: "1",
              torrent_id: TEST_TORRENT_ID,
              endpoint: "127.0.0.1:6881",
              sources: ["tracker" as const],
              state: "eligible" as const,
              connectable: true,
              first_observed_age_millis: "5000",
              last_observed_age_millis: "100",
              retry_in_millis: null,
              dial_attempts: 1,
              consecutive_failures: 0,
              total_failures: 0,
              last_dial_age_millis: "1000",
              last_connected_age_millis: null,
              last_failure: null,
              last_failure_age_millis: null,
              payload_downloaded_bytes: "9007199254740993",
              payload_uploaded_bytes: "4503599627370497",
              trust_points: 0,
              hash_failures: 0,
              valid_pieces: 0,
              on_parole: false,
            },
          ],
        },
      },
    ],
  };
}

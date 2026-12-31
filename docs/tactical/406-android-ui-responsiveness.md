# 406 — Android UI responsiveness and load-bearing presentation boundaries

- **Status:** Complete
- **Topic:** `client-surfaces`
- **Testbeds:** Physical Pixel 7a (Android 17 / API 37) and headless Pixel 7 AVD (Android 15 / API 35)

## Motivation and desired outcome

Switching screens in the Android Compose app feels sluggish: screens take a
noticeable pause to render and ignore touch input immediately after navigation
(especially on Back and when returning to the Torrents tab).

Two read-only cross-model architectural audits of `clients/android/` and
`crates/rstorrent-android/` identified both immediate navigation defects and
load-bearing state/subscription/FFI boundaries that would undermine surface
optimizations and fail under large libraries:

1. **`NavHost` default 700 ms crossfade + pop input hole:** `ProductApp.kt`
   omits transition specs on `NavHost` (`navigation-compose:2.8.5`), which
   defaults to `fadeIn(tween(700))` / `fadeOut(tween(700))`. On a `pop`
   (including Back and returning to Torrents via `popBackStack`), the exiting
   screen keeps the higher z-index and absorbs touch input for the full 700 ms.
   Maintainer direction: **instant transitions everywhere**
   (`EnterTransition.None` / `ExitTransition.None`).
2. **Nav graph rebuilt and full app recomposed on every engine tick:**
   `ProductApp` collects the monolithic 45-field `ProductState` at the root and
   passes it into the `NavHost` builder lambda, invalidating
   `remember(route, startDestination, builder)` on every 100–500 ms tick.
3. **Hard subscription queue failures at scale (`SnapshotExceedsQueue`):**
   Rust accounts queue budgets in JSON bytes even over UniFFI. Android's
   current 256 KiB (`TorrentList`) and 512 KiB (`Peers`, `Swarm`, `Files`)
   limits reject snapshots at 500–2,000 torrents, 500 peers, and 2,000 swarm
   records.
4. **Rust FFI lock contention & ViewHub bugs:**
   - `AndroidApplicationClient::subscribe()` waits on `self.service.lock().await`,
     which slow async commands (SAF probes, torrent add/import/export, network
     reconciliation) hold across `.await`, even though `ViewHub` is already
     `Clone` and internally synchronized.
   - `hub.rs` vs `diff.rs` republishes unchanged `storage` and `clientSettings`
     on every torrent-list update.
   - Direct `DIAGNOSTICS` subscriptions disable coalescing and emit 1 event per
     100 ms interval (~51 s to drain 512 events).
5. **Kotlin presentation & service hot paths:**
   - `AndroidPresentationRepository` serializes all unrelated screens behind
     one `ownership: Mutex` and blocks on `job.join()`, lacks synchronous
     request ordering on several slots, lets `clearTorrent(A)` clobber
     `presentTorrent(B)`, wipes `libraryMedia = null` on every switch, and
     leaves `DIAGNOSTICS` always-on at 100 ms.
   - `ProductEngineService.onUpdate` runs `updateSafRootState()` (registry
     decode + `persistedUriPermissions` binder IPC) and unconditional
     `traceUpdate()` formatting on every view update from any stream.
   - `MainActivity` unbinding in `onStop` nulls `productService`, causing a
     blank "Starting…" flash and scroll-position reset on resume.
   - `LogsShell` renders 200 `ListItem`s eagerly in a scrolling `Column`;
     `TorrentsScreen`, `TrackersScreen`, `PeersScreen`, `PieceMap`, and
     `SpeedChart` repeat un-remembered sorts/filters/scans on the main thread.

## Scope

Fix the load-bearing FFI, presentation, state, navigation, and large-list
boundaries in four bounded slices, and prove responsiveness under synthetic
extreme-scale workloads on Pixel 7a:

- **Slice A — Rust FFI & `ViewHub` (`crates/rstorrent-session`, `crates/rstorrent-android`):**
  - Clone `ViewHub` onto `AndroidApplicationClient` at open time with a
    shutdown admission barrier and explicit subscription retirement so
    `subscribe()` never waits on `self.service.lock().await`.
  - Fix redundant `storage` / `clientSettings` publication in `hub.rs` /
    `diff.rs`.
  - Enable bounded batch coalescing for direct `DIAGNOSTICS` subscriptions so
    512-event bursts drain in bounded batches rather than 1 event per 100 ms.
  - Measure and verify snapshot JSON sizes for 500 & 2,000 torrents, 1,024
    files, 500 peers, 2,000 swarm rows, and 100 library items against the
    4 MiB contract ceiling.
- **Slice B — Kotlin Presentation, Reducer & Service Hot Paths:**
  - Raise Android subscription `DeliveryPolicy.maxQueueBytes` to measured safe
    budgets within 4 MiB.
  - Split `AndroidPresentationRepository` ownership per slot (`detail`,
    `pendingSelection`, `global`, `library`, `diagnostics`), allocate request
    epochs synchronously before async dispatch, check freshness after
    suspension, fix `clearTorrent` clobbering, isolate pending selection from
    detail files, cache the latest request-keyed Library page across switches,
    and support on-demand diagnostics leasing (retaining debug evidence mode
    for logcat smoke tests).
  - Restrict `updateSafRootState()` to storage-relevant updates, gate
    `traceUpdate()` formatting behind `BuildConfig.DEBUG`, and avoid spawning
    per-torrent pool-snapshot bursts for restored completed libraries.
  - Optimize `ProductStateReducer` (retire closed streams, preserve unchanged
    maps, ordered bounded diagnostic merge, batched piece-range updates,
    allocation-light field uniqueness checks).
- **Slice C — Instant Navigation, `ProductUiModel` & Screen-Level Scale:**
  - Set `EnterTransition.None` / `ExitTransition.None` across `NavHost` with
    `Modifier.fillMaxSize()` and a capture-free graph built once.
  - Add an activity-scoped `ProductUiModel` (`ViewModel`) that retains state
    across brief `onStop`/rebind (eliminating the "Starting…" flash and scroll
    reset), derives narrow `distinctUntilChanged` slices off the main thread
    (`shell`, `torrents`, `rates`, `detail`, `library`, `speed`, `dht`, `logs`),
    and moves torrent filtering/sorting off the main thread while preserving
    `ProductApp(stateOverride = ...)` for existing Compose tests.
  - Move primary navigation bar/rail cleanly so selection mode swaps in one
    frame; adopt lifecycle-aware route presentation leases (`settledPage` on
    detail tabs, `scrollToPage` on tab tap, on-demand Logs diagnostics).
  - Convert `LogsShell` to a keyed `LazyColumn`, eliminate duplicate file
    sorts, `remember` derived lists in detail/dialog screens, and optimize
    `PieceMap` and `SpeedChart`.
- **Slice D — Synthetic Extreme-Scale Stress Suite & Pixel 7a Verification:**
  - Deterministic synthetic stress generators: 500 & 2,000 torrents @ 250 ms
    churn, 1,024-row file page (10k-file torrent), 500 peers + 2,000 swarm
    records @ 250 ms, 250 trackers, 512 logs @ 100 ms bursts, 10,000 fragmented
    pieces @ 100 ms, 100-item library pages.
  - Recomposition-isolation assertions (0 recompositions on `TorrentsScreen`,
    `FilesScreen`, and Settings during rates/diagnostics/piece ticks).
  - Rapid screen-switch + immediate input-acceptance instrumentation tests on
    Pixel 7a, plus before/after `dumpsys gfxinfo framestats` frame-time
    measurements (p50/p90/p95/p99 and janky %).

## Non-goals (deferred to a follow-up tactical)

- Decomposing the non-UI responsibilities of `ProductEngineService.kt`
  (5,441 lines) and `MainActivity.kt` (1,640 lines).
- Changing desktop, web, or iOS UI surfaces.
- Raising the Android data-reset journal 500-torrent ceiling
  (`ProductDataReset.kt`).

## Invariants

- All existing Android JVM unit tests, Compose navigation tests
  (`ProductNavigationTest`), predictive-back tests
  (`ProductPredictiveBackTest`), and debug logcat evidence contracts
  (`view_update` / `diagnostic=` in `BuildConfig.DEBUG`) continue to pass.
- No view snapshot exceeds the 4 MiB contract ceiling; queue bounds stay
  explicit and bounded.
- Every subscription lease has an identifiable owner, cancellation, and
  observable termination; shutdown retires all subscriptions cleanly.
- `MediaLibraryScreen` never renders a stale page for a mismatched request.

## Validation & Evidence

- **Rust:** `cargo fmt --all -- --check`, `cargo clippy --workspace -- -D warnings`,
  `cargo test --workspace` (including `rstorrent-session` snapshot-size
  verification across all extreme-scale payloads).
- **Android JVM & Lint:** `./clients/android/build.sh debug` (dual-ABI
  `cargo ndk`, UniFFI bindgen, Android third-party notices verification,
  `assembleDebug`, 295/295 `testDebugUnitTest`) and
  `./clients/android/gradlew -p clients/android lintDebug`.
- **Headless API 35 emulator:** Full 103-test Android instrumented suite
  (`OK (103 tests)` in 74.4 s, including 47/47 `ProductNavigationTest`,
  `ProductPredictiveBackTest`, `ProductDataResetInstrumentationTest`, and 4/4
  `AndroidResponsivenessStressTest`).
- **Physical Pixel 7a (Android 17 / API 37):** Before/after live `dumpsys
  gfxinfo` rapid tab-switch captures, `ProductDataResetInstrumentationTest` +
  `ProductPredictiveBackTest` (`OK (3 tests)` in 3.2 s), and synthetic stress
  timings (`T406_STRESS_NAV`, `T406_STRESS_TABS`).
  - *Note on physical testbed Compose `ui-test`:* The Pixel 7a testbed runs
    three active remote-access `AccessibilityService`s, which keeps Compose's
    main-thread accessibility loop traversing `NodeCoordinator.rectCache`
    concurrently with `ui-test`'s off-main-thread `boundsInRoot` reads
    (production UI uses `rectCache` strictly on the main thread and `uiautomator
    dump` confirms exact bounds on-device). Clean-device instrumented
    qualification therefore runs on the API 35 emulator (103/103), paired with
    live `gfxinfo`, `uiautomator`, DataReset, PredictiveBack, and stress timing
    evidence on Pixel 7a.

### Rust snapshot payload measurements (`crates/rstorrent-session/src/views/tests/snapshot_sizes.rs`)

All extreme-scale snapshots fit cleanly inside the 4,194,304 B (4 MiB) queue
ceiling:

| View snapshot | Scale | Queued JSON bytes |
| --- | --- | --- |
| `TorrentList` | 500 torrents | 667,745 B |
| `TorrentList` | 2,000 torrents | 2,661,245 B |
| `TorrentFiles` | 1,024-row page (10,000-file torrent) | 351,149 B |
| `TorrentPeers` | 500 connected peers | 764,248 B |
| `TorrentSwarm` | 2,000 swarm records | 1,183,055 B |
| `LibraryMedia` | 100-item page | 57,423 B |

### Live `dumpsys gfxinfo` (Pixel 7a, 10 rapid `Library ↔ Torrents` taps, debug APK)

| Metric | Baseline (`5d300531`) | Post-T406 |
| --- | --- | --- |
| Total frames rendered | 299 | 302 |
| Janky frames | 17 (5.69% / 8.36% legacy) | 13 (4.30% / 4.30% legacy) |
| p50 / p90 | 6 ms / 8 ms | 6 ms / 7 ms |
| **p95** | **21 ms** | **7 ms** (3.0× lower) |
| **p99** | **57 ms** | **40 ms** |
| **High input latency** | **91** | **11** (8.3× reduction) |
| Slow UI thread | 16 | 9 |

### Synthetic extreme-scale stress suite (`AndroidResponsivenessStressTest`)

Workload: 2,000 torrents (250 ms churn), 10,000-file torrent (1,024-row page),
500 peers + 2,000 swarm records (250 ms), 250 trackers, 512 logs bursting at
100 ms, 10,000 fragmented pieces + 200 active (100 ms), 100-item library page:

- **Headless API 35 emulator (`OK (103 tests)`):**
  - `T406_STRESS_NAV` (20 route & detail-tab transitions, all ≤ 6 frames):
    detail tabs 30–99 ms; back pops 50–185 ms; immediate Add dialog tap after
    pop 85 ms; `Library ↔ Torrents` 139–263 ms.
  - `T406_STRESS_LISTS`: 5 filters + 3 sorts + deep row-1,251 scroll
    1,185 ms; 10k-file deep row-900 scroll + priority sheet 683 ms; 500-peer
    deep scroll 314 ms; 250-tracker deep scroll 246 ms; Pieces tab 31 ms;
    scrolled 512-log back pop 110 ms + immediate Add dialog tap 70 ms.
  - `T406_STRESS_TABS` (20 rapid `Library ↔ Torrents` switches under live
    churn): `avg_ms=127.93`, `max_ms=199.64`, `frames=154`,
    `frame_p50_ms=16.76`, `frame_p90_ms=16.97`, `frame_p95_ms=17.02`,
    `frame_p99_ms=17.30`, `janky_pct=1.30`, `dropped_reports=0`.
  - `unrelatedTicksDoNotRecomposeTorrentsOrSettings`: verified zero torrent-row
    or file-row slice recomputation across 60 rate/diagnostic/piece ticks.
- **Physical Pixel 7a (debug ART, measured with `compose-bom` 1.9/1.10 test
  check to avoid Compose 1.7 `ui-test` accessibility matrix race):**
  - `T406_STRESS_NAV`: all 20 route & detail-tab transitions completed within
    ≤ 6 Compose frames (detail tabs 215–319 ms, back pops 381–565 ms,
    immediate Add dialog tap 200 ms).
  - `T406_STRESS_TABS` (20 switches under 2,000-torrent live churn):
    `avg_ms=401.10`, `max_ms=483.62`, `frame_p50_ms=7.82`,
    `frame_p90_ms=62.30`, `frame_p95_ms=68.43`, `frame_p99_ms=87.31`,
    `dropped_reports=0`.

### Follow-ups identified

1. **Upgrade `androidx.compose:compose-bom`** from `2024.09.00` (Compose 1.7.0)
   to `2026.01.01` (Compose 1.10.2) in a dedicated dependency-update slice: an
   A/B warm `gfxinfo` check on Pixel 7a (10 rapid 250 ms `Library ↔ Torrents`
   taps, debug APK) improved p50 from 34 ms → 19 ms, p99 from 113 ms → 97 ms,
   and janky frames from 68.0% → 33.7%, and enables pausable lazy prefetch.
2. **Decompose `ProductEngineService.kt` and `MainActivity.kt`** non-UI
   responsibilities into cohesive managers in a follow-up tactical.
3. **Add Android Baseline Profiles** for release/Play builds so cold Compose
   measure/layout/draw paths are AOT-compiled ahead of first launch.

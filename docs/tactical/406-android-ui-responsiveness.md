# 406 — Android UI responsiveness and load-bearing presentation boundaries

- **Status:** In progress
- **Topic:** `client-surfaces`
- **Testbed:** Physical Pixel 7a (`33031JEHN17672`, Android 17 / API 37)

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
  `cargo test -p rstorrent-session -p rstorrent-android` (and full workspace
  check before landing).
- **Android JVM:** `./gradlew testDebugUnitTest lintDebug` (including new
  presentation concurrency and large-scale reducer stress tests).
- **Physical Pixel 7a (`33031JEHN17672`):** `ProductNavigationTest`,
  `ProductPredictiveBackTest`, new `AndroidResponsivenessStressTest`, and
  before/after `dumpsys gfxinfo` frame-time captures.

### Baseline measurements (Pixel 7a, pre-change `5d300531`)

_To be recorded before integrating Slices A–C._

### Post-change measurements (Pixel 7a)

_To be recorded after Slices A–D land in the integration worktree._

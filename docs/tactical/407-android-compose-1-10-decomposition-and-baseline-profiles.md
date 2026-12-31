# 407 — Android Compose 1.10 upgrade, service/activity decomposition, and Baseline Profiles

- **Status:** In progress
- **Topic:** `client-surfaces`
- **Testbeds:** Headless Pixel 7 AVD (Android 15 / API 35) and physical Pixel 7a (Android 17 / API 37)

## Motivation and desired outcome

Tactical [406](406-android-ui-responsiveness.md) fixed the load-bearing
navigation, FFI, presentation, and large-list bottlenecks in the Android app
and identified three high-value follow-ups:

1. **Compose BOM upgrade (`2024.09.00` → `2026.01.01`):** Compose 1.7.0 is
   over a year behind current Android runtimes. An A/B warm `gfxinfo` check on
   Pixel 7a during Tactical 406 showed `compose-bom:2026.01.01` (Compose
   1.10.2) cutting median frame time nearly in half (`34 ms → 19 ms`), p99 from
   `113 ms → 97 ms`, and janky frames from `68.0% → 33.7%` while enabling
   pausable composition in lazy prefetch.
2. **Decomposition of `MainActivity.kt` (1,662 lines) and
   `ProductEngineService.kt` (5,504 lines):** Both files accumulated unrelated
   non-UI responsibilities (data reset orchestration, external intake, SAF root
   and document management, media playback/sharing, torrent transfers,
   settings/network convergence, ActivityResult launchers, ServiceConnection
   lifecycle, and debug test harnesses), making review, maintenance, and unit
   testing harder than necessary.
3. **Android Baseline Profiles:** Release/Play builds currently ship without a
   compiled ART Baseline Profile (`assets/dexopt/baseline.prof`), leaving hot
   Compose startup, navigation, and scrolling paths JIT-interpreted until ART
   background dexopt runs.

## Scope

Execute in four bounded slices with cross-model reviews:

- **Slice 1 — Compose BOM Upgrade (`2024.09.00` → `2026.01.01`):**
  - Update `androidx.compose:compose-bom` to `2026.01.01` in
    `clients/android/app/build.gradle.kts` (`implementation` and
    `androidTestImplementation`).
  - Address any new Compose 1.10 / Material3 1.4 deprecations or lint warnings
    cleanly without altering user-visible design or contracts.
  - Verify Android third-party notice generation (`prepareDebugNotices`,
    `inspect-android-notices.py`, `scripts/test_android_notices.py`) stays
    green and within the 256-artifact bound.
- **Slice 2 — `MainActivity.kt` Decomposition:**
  - Extract cohesive collaborators out of `MainActivity.kt` (shrinking
    `MainActivity.kt` to a thin Activity lifecycle shell):
    - Intent/notification/external-view routing and test-launch argument state.
    - ActivityResult pickers and external launchers (SAF tree, `.torrent`,
      export/import, notification permissions, feedback/privacy/store/extension
      intents).
    - `ProductEngineService` binding, stopped-service reconnect, and catalog
      recovery connection management.
    - `ProductApp` surface wiring (`ProductSurfaceContent`).
  - Preserve every Activity lifecycle, saved-state, and diagnostic/test intent
    contract; add focused JVM unit tests for extracted pure routing/launch
    logic.
- **Slice 3 — `ProductEngineService.kt` Decomposition:**
  - Extract cohesive domain controllers out of `ProductEngineService.kt` while
    preserving `ProductEngineService`'s public/internal method surface and
    single ownership of `scope`, `state`, foreground/wake-lock lifecycle, and
    shutdown:
    - Data reset orchestration (`ProductDataResetController`).
    - External intent admission & submission (`ProductExternalIntakeManager`).
    - SAF storage roots & document request driving
      (`ProductSafStorageController`).
    - Completed file/media playback & magnet/share export
      (`ProductMediaAndShareController`).
    - Torrent add/import/export & torrent/file commands
      (`ProductTorrentTransferController`).
    - Client/torrent settings mutations, network prerequisites & notification
      eligibility (`ProductSettingsAndNetworkController`).
    - Test-only instrumentation hooks (`ProductServiceTestHarness`).
  - Add focused JVM unit tests where extracted helpers become cleanly testable.
- **Slice 4 — Android Baseline Profiles (built on top of integrated Slices 1–3):**
  - Add `androidx.profileinstaller:profileinstaller:1.4.1` and verify notice
    attribution and release manifest checks (`validate-android-release.py`).
  - Add a reproducible Baseline Profile generation path and generate real ART
    profile rules covering cold startup, primary destination switching
    (`Torrents ↔ Library`), torrent detail tabs, Settings, Logs, and large-list
    scrolling; check compiled-ready human-readable rules into
    `clients/android/app/src/main/baseline-prof.txt`.
  - Verify release/minified APK & AAB packaging includes non-empty
    `assets/dexopt/baseline.prof` and `assets/dexopt/baseline.profm`, extend
    release validation checks, and measure startup/frame improvement on
    Pixel 7a (minified non-debuggable build with vs without Baseline Profile).

## Non-goals

- Changing Rust engine/protocol behavior or desktop/web/iOS UI surfaces.
- Changing durable SQLite schemas, preference keys, or mixed-version contracts.
- Publishing a Play release (release signing and store upload remain separate).

## Invariants

- All 295+ Android JVM unit tests, lint checks, Android notice checks, and all
  103+ Android instrumented tests (including `ProductNavigationTest`,
  `ProductPredictiveBackTest`, `ProductDataResetInstrumentationTest`, and
  `AndroidResponsivenessStressTest`) pass.
- `ProductEngineService` and `MainActivity` preserve existing external/test
  intent contracts, foreground-service lifecycle safety, shutdown retirement,
  and debug logcat evidence contracts.
- Release signing guardrails (`requireReleaseSigning` on `preReleaseBuild`)
  remain strictly enforced; no diagnostic receivers enter release manifests.
- `assets/dexopt/baseline.prof` and `assets/dexopt/baseline.profm` are compiled
  from checked-in `baseline-prof.txt` during release builds without requiring
  an emulator at release time.

## Validation & Evidence

_To be recorded after Slices 1–4 integrate and complete emulator + Pixel 7a
verification._

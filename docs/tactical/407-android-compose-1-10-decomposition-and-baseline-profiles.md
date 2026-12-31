# 407 — Android Compose 1.10 upgrade, service/activity decomposition, and Baseline Profiles

- **Status:** Complete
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

### Slice outcomes & code structure

- **Slice 1 — Compose BOM `2026.01.01` (`a4012f0b`, `da2a4147`):** Upgraded
  `androidx.compose:compose-bom` from `2024.09.00` (Compose 1.7.0 / Material3
  1.3.0) to `2026.01.01` (Compose 1.10.2 / Material3 1.4.0). Migrated all five
  Material3 deprecations (`SecondaryScrollableTabRow`, `SwipeToDismissBox`
  `onDismiss`, `TooltipDefaults.rememberTooltipPositionProvider`) and all five
  new Compose 1.10 lint warnings (`LocalResources.current`, live
  `LocalWindowInfo.current.containerDpSize.width >= 600.dp` so resizing across
  600 dp on ChromeOS/split-screen swaps navigation rail/bar in place without
  recreating `MainActivity`).
- **Slice 2 — `MainActivity.kt` decomposition (`f15d28bb`):** Reduced
  `MainActivity.kt` from **1,662 to 278 lines** across nine plain
  collaborators (`MainActivityIntentRouter`, `ProductTestLaunchState`,
  `ProductPendingRequests`, `ProductServiceConnector`, `MainActivityPickers`,
  `MainActivityLaunchers`, `ProductNotificationAccess`, `ProductAppearance`,
  `ProductSurfaceContent`) plus 19 new JVM unit tests. Preserved ActivityResult
  registration order, saved-state keys, preference keys, intent extras, and
  evidence logs.
- **Slice 3 — `ProductEngineService.kt` decomposition (`7fdfbf26`):** Reduced
  `ProductEngineService.kt` from **5,504 to 1,324 lines** across eleven
  cohesive domain controllers/helpers (`ProductTorrentTransferController`,
  `ProductExternalIntakeManager`, `ProductSettingsAndNetworkController`,
  `ProductSafStorageController`, `ProductDataResetController`,
  `ProductServiceTestHarness`, `ProductMediaAndShareController`,
  `ProductCompanionController`, `ProductViewTrace`, `ProductServiceHost`,
  `ProductLifecyclePresentation`) plus 16 new JVM unit tests. Verified with
  `javap` that `ProductEngineService`'s public and protected ABI is unchanged.
- **Slice 4 — Android Baseline Profiles & `RstorrentApplication` `ContextImpl`
  fix (`3762ba2b`, `f6a1ba01`, plus live capture commit):**
  - Added `androidx.profileinstaller:profileinstaller:1.4.1`, a minified
    non-debuggable debug-signed `benchmark` buildType (`org.rstorrent.benchmark`,
    labeled `JSTorrent Bench`, `<profileable android:shell="true" />`),
    `scripts/generate-android-baseline-profile.sh` (with R8 retracing,
    Kotlin `$app_<variant>` → `$*` normalization, and seed preservation), and
    release APK/AAB ART profile checks in `scripts/validate-android-release.py`
    (`assets/dexopt/baseline.prof` + `baseline.profm` for APK;
    `BUNDLE-METADATA/com.android.tools.build.profiles/` for AAB; magic headers
    `pro\0` / `prm\0`).
  - Live benchmark APK testing on Pixel 7a uncovered a pre-existing crash where
    `RstorrentApplication.attachBaseContext` wrapped `base` in
    `ProductAppLanguage.LocaleContext`, breaking AOSP's
    `(ContextImpl) app.getBaseContext()` cast for manifest `BroadcastReceiver`s
    (including `ProfileInstallReceiver`). Fixed `RstorrentApplication` to keep
    `ContextImpl` as `baseContext` while overriding `getResources()` with
    `ProductAppLanguage.LocalizedResources`.
  - Captured **17,749 real ART HRF rules** on the headless API 35 emulator
    merged with preserved seeds into `clients/android/app/src/main/baseline-prof.txt`,
    compiling to **`8,114 B` `baseline.prof` (`pro\0`)** and **`1,126 B`
    `baseline.profm` (`prm\0`)** in `app-benchmark.apk`.

### Pixel 7a minified A/B benchmark (`org.rstorrent.benchmark`, non-debuggable R8 APK)

Cold first-session measurements on physical Pixel 7a (Android 17 / API 37),
comparing `cmd package compile -m verify` (no AOT) vs `ProfileInstaller` +
`cmd package compile -m speed-profile` (with captured Baseline Profile):

| Metric | Without Baseline Profile (`verify`) | With Baseline Profile (`speed-profile`) |
| --- | --- | --- |
| Cold startup `TotalTime` (5 runs, home screen) | 177 / 190 / 178 / 180 / 198 ms (median 180 ms) | 158 / 135 / 139 / 153 / 137 ms (median **139 ms**, 22.8% faster) |
| Cold startup `TotalTime` (5 runs, first-use screen) | 179 / 199 / 204 / 179 / 193 ms (median 193 ms) | 137 / 136 / 137 / 137 / 138 ms (median **137 ms**, 29.0% faster) |
| 10 rapid `Library ↔ Torrents` switches: p50 | 6 ms | **6 ms** |
| **p90** | 27 ms | **11 ms** (2.5× faster) |
| **p95** | 32 ms | **16 ms** (2.0× faster) |
| **p99** | 57 ms | **20 ms** (2.9× faster) |
| Janky frames | 12 / 123 (9.76% / 18.70% legacy) | **6 / 129 (4.65% / 4.65% legacy)** |
| Slow UI thread / Missed Vsync / Slow draw | 12 / 1 / 2 | **6 / 0 / 0** |

### Test & packaging verification

- **Android JVM & Lint:** `./clients/android/build.sh debug` (dual-ABI
  `cargo ndk`, UniFFI bindgen, notices verification, `assembleDebug`, **330/330**
  `testDebugUnitTest`), `./clients/android/gradlew -p clients/android lintDebug`
  (0 errors), and `:app:assembleBenchmark` (R8 minification, resource
  shrinking, `compileBenchmarkArtProfile`, `inspect-android-notices.py`:
  95 Maven artifacts / 207 Rust packages / 6 native libs; debug: 99 Maven
  artifacts / 207 Rust packages / 6 native libs).
- **Python validation tests:** `PYTHONPATH=scripts python3 -m unittest
  scripts/test_android_notices.py scripts/test_validate_android_release.py`
  (**20/20 passed**); `bash -n scripts/generate-android-baseline-profile.sh`.
- **Headless API 35 emulator:** Full **103/103** Android instrumented test
  suite passed after all four slices and the `RstorrentApplication`
  `ContextImpl` fix (including all 6 localization suites, 47/47
  `ProductNavigationTest`, `ExternalActivityLifecycleTest`,
  `ProductBackgroundLifecycleTest`, `ProductDataResetInstrumentationTest`,
  `ProductForegroundStartTest`, `ProductPredictiveBackTest`,
  `ProductServiceTimeoutTest`, and 4/4 `AndroidResponsivenessStressTest`).
- **Physical Pixel 7a:** `ProductDataResetInstrumentationTest`,
  `ProductPredictiveBackTest`, `ActualLocaleResourcesInstrumentationTest`, and
  `LocalizationInstrumentationTest` passed (**6/6** in 3.2 s), plus
  `ProfileInstallReceiver` broadcasts (`result=10/11/1`) and minified A/B
  startup/frame benchmarks above.

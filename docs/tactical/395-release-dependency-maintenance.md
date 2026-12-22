# 395 — Release dependency maintenance

Status: implemented; local and hosted runtime qualification passed.
Maintainer authorized 2026-11-16.

## Scope and decisions

Repair the blocked advisory and compatibility lanes. Upgrade quinn-proto to
its patched 0.11 line and rusqlite to 0.41 with patched bundled SQLite.
Retain durable database schemas, released fixtures, authentication protocol,
Android behavior and the 30-day client/host support window.

Separate maintenance-warning reviews (maximum 90 days) from vulnerability
exceptions (maximum 30 days). Keep the single, exact OPAQUE bigint exception;
do not add a SQLite exception. Bind its approval to the crypto sources,
evidence, selected backend features and dependency identities/checksums,
rather than unrelated lockfile bytes. Collect fresh audits for every check;
new findings, changed backend reachability and stale evidence still fail.

Retire unsupported known breaks and the obsolete Download all fallback.
Retry transient HTTP failures at most three times with bounded backoff;
retain pinned length/hash verification and delete partial downloads.

## Evidence and invariants

RustSec RUSTSEC-2026-0459 describes crafted database/WAL pairs leaking
uninitialized memory; libsqlite3-sys >=0.39 is patched. Upstream rusqlite
v0.41.0 changes statement column accessors to iterators and some callback
bounds. Study those changes against first-party uses; no upstream source or
fixtures are imported. RustSec RUSTSEC-2026-0523 and -0524 identify the
patched Quinn version. This work changes dependency selection, not engine
protocol/policy or storage schema, so no new engine owner/task is added.
The existing source trace in evidence/381-opaque-bigint-reachability.md owns
the OPAQUE exception; reassess its graph after updates before approval.

## Validation and stopping condition

Run review-guard and retry fault tests, exact-lock fresh Cargo/npm audits,
notice validation, Rust formatting/Clippy/workspace tests, released-store
fixtures, web typecheck/unit tests and compatibility checks. Build the Android
boundary; hosted CI supplies platform builds and remaining qualification.
Stop with committed changes and green exact-source checks, or report a
specific unresolved blocker. Publishing a release is outside this pass.

## Implemented and verified locally

- Workspace selects rusqlite 0.41.1 / libsqlite3-sys 0.39.1 (SQLite 3.54.1),
  quinn-proto 0.11.19, quinn-udp 0.5.16 and rustix 1.1.6. The standalone
  iOS probe receives the applicable Quinn/rustix fixes too. Preserve unrelated
  lock resolutions; updated crates may select existing Windows bindings.
- Source advisories: [SQLite](https://rustsec.org/advisories/RUSTSEC-2026-0459),
  [Quinn Retry](https://rustsec.org/advisories/RUSTSEC-2026-0524.html),
  [Quinn stream limits](https://rustsec.org/advisories/RUSTSEC-2026-0523.html),
  [Quinn UDP](https://rustsec.org/advisories/RUSTSEC-2026-0538.html) and
  [rustix](https://rustsec.org/advisories/RUSTSEC-2026-0486.html).
  No second vulnerability exception is introduced.
- Website Astro 7.4.12 and fast-xml-parser 5.12.0 remove the remaining npm
  findings. Reviewed primary advisories GHSA-mh32-jxcr-mh9f,
  GHSA-r3h5-4585-7x3w and GHSA-474x-hrwr-fgx4. No website is deployed.
- The [strict review receipt](evidence/395-dependency-review.json) records one
  exact, reviewed crypto-bigint finding and zero unexcepted vulnerabilities;
  the web, website and iOS probe audits are clean. Warning inventory is
  unchanged. The source/graph reassessment is appended to the original
  [reachability evidence](evidence/381-opaque-bigint-reachability.md).
- Formatting and warning-denying workspace Clippy pass. All 1,791 workspace
  tests pass (20 existing ignores), including populated released-store
  fixtures and migration/backup behavior. Both Android release library ABIs
  build. The iOS probe's four host tests and simulator compile check pass.
- Web typecheck/unit/build and website tests/check/build pass; website check
  reports zero errors/warnings. Five-target notices cover 659 Rust and 35 npm
  packages. Review-guard, native-download and compatibility-ledger tests pass.
  Real downloads verify all seven pinned source files and remove temporary
  data. Full native packaging and hosted exact-source CI remain separate.

Retirement checks now distinguish host and client roles for a shared source
commit; a surviving desktop-host capture cannot keep a retired extension
client's known break alive. No historical capture or delivery record is
removed. Download-all and strict-client cleanup follow the unchanged window.

## Delivery checkpoint

The original checkout contains unrelated Tactical 394 edits and an unpushed
remote browser-recovery commit. Keep those changes out of this maintenance
delivery. A detached integration checkout based on current upstream main
preserves its website/probe security fixes; the reviewed Astro 7.4.12 update
supersedes upstream 7.4.7. Validate this exact integrated source before push.
Publishing Latest or Stable is outside the authorized maintenance pass.

The first hosted run exposed a backport-test policy fixture missing its review
start date and an orphaned Download all waiting message after fallback removal.
The follow-up updates the fixture and removes that retired message from all
source catalogs, translation-review ledgers and generated catalogs. Localization
validation and the full backport guard suite join the recorded local checks.

## Upstream crypto follow-up

The November 16 crates.io registry check confirms stable opaque-ke 4.0.1 and
voprf 0.5.0 still select elliptic-curve 0.13. Newly published opaque-ke
5.0.0-pre.0 and voprf 0.6.0-pre.2 move to elliptic-curve 0.14.3, removing the
old bigint path. This supersedes the older historical statement that no
published prerelease can remove it. The current exception rationale explicitly
refers to stable releases. Do not adopt an authentication prerelease as part of
this maintenance pass: persisted records, old/new login and native/Wasm
compatibility require their own qualification before that migration.
Primary manifests: [OPAQUE](https://raw.githubusercontent.com/facebook/opaque-ke/main/Cargo.toml)
and [VOPRF](https://raw.githubusercontent.com/facebook/voprf/main/Cargo.toml).
The reviewed current crypto source/graph and context fingerprint are unchanged.

## Hosted qualification

Full [CI 43853541688](https://github.com/kzahel/jstorrent/actions/runs/43853541688)
qualifies runtime source at ae661c03: Rust/loopback and application lifecycle
checks, web/browser/contract tests, extension packaging, both Linux packages,
macOS and Windows packages, Android dual ABI/lint/JVM/owned SAF runtime, and
iOS simulator tests/device archive. Both previously failing Linux source-build
legs pass. [Fast CI](https://github.com/kzahel/jstorrent/actions/runs/43853541687)
and the maintenance [advisory review](https://github.com/kzahel/jstorrent/actions/runs/43850991983)
also pass. The subsequent records-only clarification changes no runtime source
or dependency resolution; fresh strict Cargo/npm review and distribution guards
pass locally, and its automatic CI rerun is tracked independently by GitHub.
No Latest or Stable release is published by this maintenance pass.

## December 22 advisory repair

The daily advisory review has failed since new findings arrived in December.
It stops at the first failing gate, the iOS probe, so later failures were
hidden. This repair changes locked dependencies only:

- Both Cargo lockfiles: serde_json 1.0.157 for
  [RUSTSEC-2026-0649](https://rustsec.org/advisories/RUSTSEC-2026-0649),
  [0650](https://rustsec.org/advisories/RUSTSEC-2026-0650) and
  [0659](https://rustsec.org/advisories/RUSTSEC-2026-0659); serde 1.0.230 and
  pin-project-lite 0.2.19 replace yanked versions.
- Workspace: ecdsa 0.17.1 replaces the yanked 0.17.0 and requires
  elliptic-curve 0.14.3. The security fix concerns P-521 digest conversion.
  JSTorrent uses P-256, where the full 32-byte digest is still used; the
  existing old-key/signature fixture covers that encoding.
- Web: Vite 8.1.7, ws 8.23.4 and parse5 8.1.1. Vite 8.1.7 is upstream's
  backport to the current line, preferred here over the 8.4 line because every
  changed web package also needs a reviewed AppImage source record.
- Website: semver 6.3.2/7.8.6, and an npm override to css-what 8.1.0. The
  latest svgo 4.1.0 still requires css-what 7, which has no patched release.
  css-what 8 is ESM-only, as are svgo and css-select. Remove the override when
  Astro's svgo accepts css-what 8.1 or later.

The warning inventory and its February 14 expiry are unchanged.

Local validation: warning-denying workspace Clippy, all 1,795 workspace tests
(20 existing ignores), five-target notices, web typecheck, 935 unit tests and
build, and website tests, check and build pass. Every changed web package has
a source record when compared with the retained 0.3.1 source carrier. svgo
output for the repository's SVGs and a selector-heavy sample is identical with
css-what 7.0.0 and 8.1.0.

### Remaining OPAQUE findings

Stable opaque-ke 4.0.1 and voprf 0.5.0 hold two findings that no lockfile
change can remove. The crypto-bigint exception expired on December 16, and
curve25519-dalek 4.1.3 gained RUSTSEC-2026-0620 with no patched 4.x release.
This supersedes the single-exception rule above: the policy now names exactly
two findings, each with its own identity, evidence, reason and 30-day limit.
The audit must report both, so a fixed, missing or additional finding fails.

The [bigint reassessment](evidence/381-opaque-bigint-reachability.md#december-22-reassessment)
finds the reviewed path unchanged. The
[dalek investigation](evidence/395-dalek-avx512-reachability.md) shows that
the affected backend requires nightly Rust, so the approval is also bound to
`rust-toolchain.toml`. Both exceptions expire on January 21, 2027. They were
prepared for the maintainer's decision and apply only if this change is
accepted. Neither replaces the OPAQUE 5 migration.

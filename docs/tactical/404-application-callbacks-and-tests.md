# Tactical 404 Application callbacks and tests

Completed on 2026-11-28.

Topic: code-organization-and-refactoring

`application.rs` has grown to 20,724 lines at `b7d6e5e8`. Its 12,760-line
inline test module spans multiple independent scenarios. Two engine callback
adapters add about 1,170 production lines to the same file as the application
lifecycle.

Move the checkpoint and activity adapters to private application modules.
Group existing tests by the behavior they exercise and share their existing
fixtures where several groups use them. Keep connection ownership, task
lifetimes, cancellation, storage and view updates, public contracts, and
resource limits as they are. Keep the store, Android service, and broader
application lifecycle refactors outside this slice.

`application.rs` is now 6,760 lines. Construction of both adapters stays in
`ApplicationService`, and its three checkpoint setup paths use the same
constructor. The 101 inline tests moved into private scenario modules. All
107 application tests are discoverable, including the six download-manifest
tests already in a child module.

## Validation

- `cargo fmt --all -- --check` passed.
- `cargo clippy --locked -p rstorrent-session -p rstorrent-gateway -p
  rstorrent-android --all-targets -- -D warnings` passed.
- `cargo test --locked -p rstorrent-session -p rstorrent-gateway -p
  rstorrent-android` passed with the repository's normal development profile.
  The gateway upload test timed out with optimization disabled, reproducibly
  on both the baseline and the refactor.
- `cargo test --locked -p rstorrent-session --lib -- --list` listed all 107
  application cases.
- The controlled `run_authenticated` harness selected the relocated test by
  its exact path. The transfer completed in each run. The refactor with either
  build profile and the baseline with optimization disabled all saw zero
  tracker rows where the test expected one.

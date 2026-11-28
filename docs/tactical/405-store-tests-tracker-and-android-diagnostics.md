# Tactical 405 Store tests, tracker interop, and Android diagnostics

Completed on 2026-11-28.

Topic: code-organization-and-refactoring

Group the inline `SessionStore` tests by behavior. Preserve the SQLite owner,
schema history, fixtures, and expected results. Diagnose the reproduced
HTTPS interoperability assertion and keep the checks for authenticated
tracker status and verified content. Move Android engine diagnostic routines
behind a focused private implementation while preserving the service scope,
readiness gate, log output, and debug access checks.

`store.rs` went from 13,084 to 7,116 lines. All 71 inline tests now live in
ten scenario modules with shared support beside them.

The tracker scenarios use the application ID returned by AddTorrent for
view lookup and completion checks. The authenticated case keeps the
application running until the controlled tracker acknowledges the completed
announce. The harness also verifies the stopped announce and payload bytes.

`ProductEngineService.kt` went from 5,897 to 5,441 lines. Its MSE work,
download and seed admission, IPv6, unmetered-network, and bandwidth evidence
routines moved to `ProductEngineDiagnostics`.

## Validation

- Rust formatting, strict Clippy for all `rstorrent-session` targets, and
  `cargo test --locked -p rstorrent-session` passed. The compiled test list
  contained all 71 store cases.
- Controlled libtorrent HTTP, HTTPS compatibility, and authenticated HTTPS
  scenarios passed. The authenticated scenario also passed three consecutive
  runs on its own.
- Android debug Kotlin compilation, all 228 JVM tests, and debug lint passed
  using freshly generated UniFFI bindings. The release compilation attempt
  stopped at the upload signing credential gate.

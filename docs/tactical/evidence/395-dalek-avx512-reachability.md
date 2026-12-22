# curve25519-dalek AVX-512 reachability investigation

Date: 2026-12-22. Finding: RUSTSEC-2026-0620, curve25519-dalek 4.1.3,
registry checksum
`97fb8b7c4503de7d6ae7b42ab72a5a59857b4c937ec27a3d4539dba95b5ab2be`.

## Finding and boundary

Dalek's AVX-512 backend can return a wrong result when multiplying an
attacker-chosen Edwards or Ristretto point. JSTorrent's OPAQUE login does
multiply peer-supplied Ristretto points, so the operation itself is in use.
The affected backend is not compiled into any JSTorrent build, because dalek
4.1.3 includes it only on a nightly Rust compiler and JSTorrent builds with
stable Rust 1.97.0. The serial and AVX2 backends used instead are unaffected
according to the [advisory](https://rustsec.org/advisories/RUSTSEC-2026-0620)
and the [upstream report](https://github.com/dalek-cryptography/curve25519-dalek/issues/934).

This is a source and build-configuration conclusion. No shipped binary was
disassembled. The package finding remains valid and stays in every report.

## Source trace

Paths are relative to the published crate. The extracted source is identical
to the registry archive, whose SHA-256 matches `Cargo.lock`.

- `build.rs` emits `cfg(nightly)` only when `rustc_version` reports the
  nightly channel. No Cargo feature or `curve25519_dalek_backend` value sets
  it. Selecting the `simd` backend on stable therefore means AVX2.
- `src/backend/vector/mod.rs` compiles the `ifma` module, which holds the
  AVX-512 field and point arithmetic, only under `cfg(nightly)`.
- `src/backend/mod.rs` compiles the `Avx512` backend variant, its CPU
  detection and every dispatch arm only under `cfg(nightly)`.
- Each algorithm in `src/backend/vector/scalar_mul/` generates its
  `avx512ifma,avx512vl` specialization only with the `nightly` condition.

CPU support alone cannot select this code on a stable build.

## JSTorrent toolchains

`rust-toolchain.toml` pins stable 1.97.0. Every workflow that builds Rust
installs the same version, and the Crostini baseline image sets
`RUSTUP_TOOLCHAIN=1.97.0`. No tracked Cargo configuration, workflow or script
selects nightly, sets `RUSTC_BOOTSTRAP` or passes a dalek backend flag. A
stable local build's dalek build-script output contains no `nightly` cfg.
That host is arm64, so it does not exercise the x86_64 backend selection.

## Remediation and limits

Only curve25519-dalek 5.1.0 and later are patched; there is no 4.x fix. Stable
opaque-ke 4.0.1 and voprf 0.5.0 require dalek 4. The first releases accepting
dalek 5 are opaque-ke 5.0.0-pre.0 and voprf 0.6.0-pre.2. They also remove the
crypto-bigint 0.5.5 finding, but changing them is the separately qualified
authentication migration that Tactical 395 deferred.

The exception is bound to this file, `rust-toolchain.toml`, the remote-crypto
source and the resolved crypto dependency closure. Changing any of them,
including the Rust toolchain, requires reassessment. A distributor who builds
JSTorrent with nightly Rust for x86_64 is outside this conclusion.

# Compatibility

Releases depend on gpui from crates.io; `master` tracks gpui `main`, and a nightly CI job tests it via `[patch.crates-io]`. Rows are added when a version is verified.

Minimum supported Rust version: **1.100**, tested on Linux in CI. gpui 0.3 declares no `rust-version`; its macros use `str::trim_prefix`, stable in 1.100. MSRV bumps are minor-version changes.

| gpui | date | status |
| --- | --- | --- |
| 0.3.0 (crates.io) | 2026-12-28 | tested (macOS 27, M1) |
| dae5f99 (git) | 2026-12-26 | tested (macOS 27, M1) |

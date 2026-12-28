# Compatibility

Releases depend on gpui from crates.io; `master` tracks gpui `main`, and a nightly CI job tests it via `[patch.crates-io]`. Rows are added when a version is verified.

Minimum supported Rust version: **1.89**, tested on macOS in CI. gpui 0.3 declares no `rust-version`; its crates use edition 2024 (1.85) and its macOS dependency tree needs 1.89 (`uuid`, `smol_str`). Linux builds pull in `oo7` (1.95), so Linux needs a newer toolchain. MSRV bumps are minor-version changes.

| gpui | date | status |
| --- | --- | --- |
| 0.3.0 (crates.io) | 2026-12-28 | tested (macOS 27, M1) |
| dae5f99 (git) | 2026-12-26 | tested (macOS 27, M1) |

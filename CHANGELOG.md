# Changelog

All notable changes are documented here. Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow [SemVer](https://semver.org/).

## [Unreleased]

### Added

- `gpui-benchkit init` adds the kit to an app: dev-dependencies, a `[[bench]]` table, a sample bench and a PR workflow. `--dry-run` prints the changes and writes nothing.
- The overlay shows process resident memory on Windows using the current working set.
- On Windows, `report` now records the computer model, GPU names and driver versions using PowerShell.

## [0.4.0] - 2026-12-29

### Added

- `gpui_benchkit_overlay` crate: a dev-only floating window showing a GPUI app's live FPS, frame-time split, scene counts and memory. The app window never redraws for it, and the overlay says so when the app window is inactive (gpui throttles it, by default to 30 Hz).
- `scene` feature: `SceneStats` and batch checks without the headless platform.
- `report` records `machine.gpu` (`name`, `driver`), queried from the OS; `null` with a stderr note when undetected. `compare` refuses a GPU mismatch (`--force` overrides) and only notes when either side lacks it.
- `doctor` Linux checks: missing Vulkan ICD or loader (warn: gpui falls back to OpenGL), and gpui_platform `x11`/`wayland` features that do not match the session or lack their system libraries (warn). Skipped on other hosts.

### Changed

- `compare` shows an optional metric (`bytes_per_frame`, input latency, `batches`) present only in NEW as a `new` row with base `—` and a note, instead of an error. It is not gated and does not affect the exit code. A scenario only in NEW is shown the same way instead of being ignored. A metric or scenario only in BASE is still an error.

## [0.3.0] - 2026-12-28

`report` reads 0.2 side files, but `compare` refuses a 0.2 baseline (no `batches`) against 0.3 results: rerun baselines with 0.3.

### Changed

- Breaking: minimum supported Rust is 1.100 (`rust-version`), the floor gpui 0.3's macros already need.
- `gpui_platform` is optional, enabled by `bench`; no more `unused dependency` warning.
- Breaking: `SceneStats` is now `#[non_exhaustive]` and gains public fields `batches` and `batches_by_kind`, so it can no longer be built with a struct literal outside the crate; later fields will not break callers.
- Breaking: `record::record`, `record::record_in` and `ScenarioRecord` are now crate-private; `bench_view` is the supported way to record.

### Fixed

- `report` finds `Cargo.lock` from the current directory (or `--lockfile`), defaults `--target` to `CARGO_TARGET_DIR`, and skips side files written for other workspaces.

### Added

- Benches run in Linux CI on software Vulkan (lavapipe); no display server needed.
- `examples/virtual-table`: a live-updating table benched end to end.
- `compare` gates `bytes_per_frame` (allocated bytes per frame, already in `report` rows) at `--threshold` with no noise floor; absent in both files is skipped, in one is an error, and negative or non-finite `allocs_per_frame` and `bytes_per_frame` are refused. `results.json` schema is unchanged.
- `compare --markdown` prints a GitHub-flavored table with a verdict header (refusals as a markdown note); verdicts and exit codes are unchanged.
- `gpui-benchkit --version` / `-V`.
- Composite GitHub Action (`action.yml`): runs `compare --markdown`, writes the job summary and keeps one sticky PR comment. See the README's "PRs" section.
- `check::batches_at_most(stats, max)`: fails a scene that needs more draw batches than `max`. `SceneStats` gains `batches` and `batches_by_kind`.
- Side files and `report` rows carry `batches`; `compare` gates it, and a scenario with `batches` in only one results file is an error.

## [0.2.0] - 2026-12-28

Upgrade both crates together: 0.2's `report` won't read benchmark data written by 0.1.

### Added

- `ScenarioSpec::budget_ms(ms)`: `report` exits 1 when a scenario's p95 frame time is over budget.
- `ScenarioSpec::scaling(series, entities)`: `report` prints ms per 1k entities and warns on superlinear growth (`--scaling-factor`, default 1.5).
- `Frame::input` with `input::{mouse_move, click, drag, scroll}` and `ScenarioSpec::inputs(min_response)`: measures input-to-frame work latency; input that never redraws fails the bench.

### Changed

- docs.rs builds with the `bench` feature; every public item is documented.

## [0.1.0] - 2026-12-28

First release.

### Added

- `bench_view`: virtual 60 Hz clock, pre/post validation, cadence proof; failed checks write no numbers.
- `gpui-benchkit report`: merges criterion output, side files and gpui's stderr report into versioned JSON.
- `gpui-benchkit compare`: exits 1 on regression.
- `gpui-benchkit doctor`: catches the missing `font-kit` trap (blank text, passing tests).

[Unreleased]: https://github.com/mhfen/gpui-benchkit/compare/v0.4.0...HEAD
[0.4.0]: https://github.com/mhfen/gpui-benchkit/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/mhfen/gpui-benchkit/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/mhfen/gpui-benchkit/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/mhfen/gpui-benchkit/releases/tag/v0.1.0

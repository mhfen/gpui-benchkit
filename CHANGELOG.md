# Changelog

All notable changes are documented here. Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow [SemVer](https://semver.org/).

## [Unreleased]

### Changed

- Breaking: `SceneStats` is now `#[non_exhaustive]` and gains public fields `batches` and `batches_by_kind`, so it can no longer be built with a struct literal outside the crate; later fields will not break callers.
- Breaking: `record::ScenarioRecord` is now `#[non_exhaustive]` and gains `batches`; `bench_view` is the supported way to record, so it can no longer be built outside the crate. Use `bench_view` instead of calling `record` directly.

### Added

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

[Unreleased]: https://github.com/mhfen/gpui-benchkit/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/mhfen/gpui-benchkit/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/mhfen/gpui-benchkit/releases/tag/v0.1.0

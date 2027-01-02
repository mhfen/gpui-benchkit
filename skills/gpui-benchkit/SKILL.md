---
name: gpui-benchkit
description: Use for any GPUI performance claim, regression check or benchmark. Runs validated headless bench scenarios and produces a results file with CPU, GPU, allocations and primitive counts. Triggers on "frame time", "perf regression", "is this faster", "bench_view", "gpui-benchkit".
---

# gpui-benchkit

Never quote a perf number without the results file it came from. A number with no `results.json` (and its `checks`) is a guess.

## Workflow

1. `gpui-benchkit doctor` (install with `cargo install gpui_benchkit_cli`). Fix errors first; a missing gpui_platform `font-kit` renders blank text while tests still pass. On Linux it also warns on a missing Vulkan ICD/loader (gpui falls back to OpenGL; `mesa-vulkan-drivers` gives lavapipe) and warns on `x11`/`wayland` feature mismatches.
   To add the kit to an app that has no bench yet, run `gpui-benchkit init [-p PACKAGE] [--dry-run]` first; it writes the dev-dependencies, `[[bench]]`, `benches/frame.rs` and the PR workflow.
2. Write a scenario with `gpui_benchkit::view::bench_view(cx, &spec, build, frame, validate)`. `validate` takes a `Validation` (`stats`, `phase`, `window`, `cx`, `cadence`, `inputs`) and must assert the scene is what you think you are measuring (primitive counts, entity counts). It runs before and after measurement; failure panics and writes no numbers. Declare update cadence with `ScenarioSpec::cadence` and feed `frame.tick(..)`; declare a per-frame budget with `.budget_ms(16.7)` (checked by `report --log` against gpui's dirty-to-draw p95, exit 1 when over); tag entity-count sweeps with `.scaling("series", entities)` and `report` warns when the marginal ms per 1k entities grows (`--scaling-factor`, default 1.5); for hover/click/drag declare `.inputs(min_response)` and queue `frame.input(input::mouse_move(..))` / `input_all(input::click(..))` (dispatched after the closure, so handlers may update the root view; `report` refuses input that never redrew; latency is work latency, not display latency); `ScenarioSpec` group and name must match the `#[gpui::bench]` group and input `Display`. See `crates/gpui_benchkit/benches/demo.rs`.
3. Run and keep the log: `mkdir -p target && cargo bench -p <crate> --bench <name> 2>&1 | tee target/bench.log`. The log is needed for GPU time and allocations.
4. `gpui-benchkit report --log target/bench.log`. Writes `target/benchkit/results.json`. Run it inside the workspace: gpui's revision comes from the nearest `Cargo.lock` above the cwd, or `--lockfile PATH`. `--target` defaults to `$CARGO_TARGET_DIR`, else `<workspace>/target`; side files from other workspaces are skipped (counted on stderr). It refuses failed, mixed or stale scenarios; do not work around that with `--allow-mixed` unless you know why.
5. Compare against a saved baseline: `gpui-benchkit compare BASE.json NEW.json`. Exit 0 no regression, 1 regression, 2 refused. An optional metric, or a scenario, only in NEW (e.g. added by a kit upgrade) is shown as `new` and not gated until the baseline has it. Use `--gpu` to gate GPU time too. `--markdown` prints a PR-ready table (same exit codes). To gate PRs, use the `mhfen/gpui-benchkit@<release tag>` GitHub Action (README, "PRs"): it bench-compares base vs head on one runner and posts a sticky comment.

Baseline and new runs must come from the same machine (including `machine.gpu`, queried from the OS by `report`; null when undetected, then `compare` only notes it) and gpui rev; `compare` refuses otherwise (`--force` overrides, and then say so).

## Pitfalls

- `cx.notify()` dirties every ancestor view. Wrap per-frame siblings that did not change in `.cached(...)`.
- Rounded or bordered quads become 5 scene primitives each (zed-industries/gpui#1205). Use plain quads for bulk markers. `check::quads_per_entity` catches this in `validate`.
- Batch count (draw calls) is what hurts integrated GPUs. Interleaving primitive kinds or atlas textures in paint order splits batches. `check::batches_at_most(v.stats, max)` in `validate` bounds it; `stats.batches_by_kind` shows what splits.
- `BoundsTree::insert` dominates CPU for many small primitives and its cost grows with overlap (zed-industries/gpui#1206). Many overlapping markers are expensive; do not blame your own code first.
- Missing gpui_platform `font-kit`: text is blank, tests pass, GPU numbers look great. Run `doctor`.
- Setup work inside the frame closure inflates CPU; wrap it in `frame.exclude.time(|| ...)`. Compare gates the excluded figure.

## Live view

For a running app, `gpui_benchkit_overlay` opens a dev-only window with live FPS, CPU draw versus wait + GPU + present, scene counts and memory. See its README.

## Reporting

State the scenario, `cpu_excl_mean_ms`, allocs and bytes per frame, primitive and batch counts and the path to `results.json`. GPU time, allocs and bytes are parsed from gpui's stderr (`"source": "stderr"`); say so when relying on them.

## Finding the cause

For a flagged scenario, see the README's "Profiling a regression": build with `CARGO_PROFILE_BENCH_DEBUG=true cargo bench --bench <bench> --no-run`, then run the printed executable with `--bench --profile-time 10 'Group/scenario/name'` under a sampling profiler, with `CARGO_TARGET_DIR` set to a scratch dir.

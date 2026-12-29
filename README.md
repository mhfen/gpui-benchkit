# gpui-benchkit

[![crates.io](https://img.shields.io/crates/v/gpui_benchkit.svg)](https://crates.io/crates/gpui_benchkit) [![docs.rs](https://docs.rs/gpui_benchkit/badge.svg)](https://docs.rs/gpui_benchkit) [![CI](https://github.com/mhfen/gpui-benchkit/actions/workflows/ci.yml/badge.svg)](https://github.com/mhfen/gpui-benchkit/actions/workflows/ci.yml)

Dev-time performance toolkit for [GPUI](https://github.com/zed-industries/gpui) apps. It wraps gpui's headless bench harness so every number comes with proof its scenario actually ran: a scenario that fails validation panics and writes no numbers.

- `gpui_benchkit` (library, [docs.rs](https://docs.rs/gpui_benchkit)): `bench_view`, `VirtualClock`, `Excluded`, `check::*`.
- `gpui-benchkit` (CLI): `report`, `compare`, `doctor`.
- `skills/gpui-benchkit/SKILL.md`: Claude Code skill for the workflow below.

Depends on gpui from crates.io (`0.3`). Apps that pin gpui by git rev add a `[patch.crates-io]` (below). Requires Rust 1.100+. Tested versions: [COMPATIBILITY.md](COMPATIBILITY.md).

Want the shape of a real app first? Copy [examples/virtual-table](examples/virtual-table): a virtualized, live-updating table benched end to end.

## Quickstart (demo bench)

```sh
git clone <this repo> && cd gpui-benchkit
mkdir -p target && cargo bench -p gpui_benchkit --features bench --bench demo 2>&1 | tee target/bench.log
cargo run -p gpui_benchkit_cli -- report --log target/bench.log
cargo run -p gpui_benchkit_cli -- compare target/benchkit/results.json target/benchkit/results.json
cargo run -p gpui_benchkit_cli -- doctor
```

The bench writes per-scenario side files to `target/benchkit/`; `report` merges them with criterion output and the gpui stderr log into `target/benchkit/results.json`. Save that file as your baseline and `compare` it against later runs.

## Install the CLI

```sh
cargo install gpui_benchkit_cli
```

This installs the `gpui-benchkit` binary. Run `report`, `compare` and `doctor` from your app's workspace root, where `target/` and `Cargo.lock` live. With a shared or relocated `CARGO_TARGET_DIR`, run from inside the workspace (or pass `--lockfile PATH`) and `--target` defaults to `$CARGO_TARGET_DIR` (where the benches write), else `<lockfile's workspace>/target`. Side files written for other workspaces are skipped; ones from before the `workspace` key are accepted.

## Adding it to your app

```toml
[dev-dependencies]
gpui_benchkit = { version = "0.3", features = ["bench"] }
gpui = { version = "0.3", features = ["bench-support"] }
gpui_platform = { version = "0.3", features = ["font-kit"] }

[[bench]]
name = "frame"
harness = false
```

If your app pins gpui by git rev, point the kit at the same gpui, or you get two incompatible copies:

```toml
[patch.crates-io]
gpui = { git = "https://github.com/zed-industries/gpui", rev = "<your rev>" }
gpui_platform = { git = "https://github.com/zed-industries/gpui", rev = "<your rev>" }
```

For gpui newer than the last kit release, depend on the kit's `master` (`git = "https://github.com/mhfen/gpui-benchkit"`); it tracks gpui `main`.

`font-kit` is required: without it text renders blank while tests still pass. Because the kit's own `gpui_platform` dependency enables it in your test and bench graphs, benches render text even where your app binary might not; `doctor` flags a feature split.

```rust
use gpui::BenchAppContext;
use gpui_benchkit::view::{bench_view, ScenarioSpec};

#[gpui::bench(inputs = vec![2_000usize, 10_000], input_name = "n", group = "App", fps = 250)]
fn grid(n: &usize, cx: &mut BenchAppContext) {
    let n = *n;
    let spec = ScenarioSpec::new("App", n.to_string());
    bench_view(
        cx,
        &spec,
        |_clock, _window, _cx| MyView::new(n),
        |view, frame, _window, _cx| view.tick(frame.clock.now()),
        |view, v| {
            let quads = v.stats.primitives["quads"];
            if quads < view.n as u64 {
                return Err(format!("only {quads} quads for {} entities", view.n));
            }
            Ok(())
        },
    );
}

gpui::bench_group! {
    name = benches;
    config = gpui::private::criterion::Criterion::default().sample_size(10).without_plots();
    targets = grid
}
gpui::bench_main!(benches);
```

Naming contract: the spec's group must equal `#[gpui::bench(group = ..)]` and its name the input's `Display` (here `n.to_string()`), because `report` finds criterion's `App/n/2000` data by `group/<input_name>/name`. A mismatch fails `report` with "no criterion data". Seeded inputs (`input/seed-N`) add a path level and are unsupported. Names containing `/`, `..`, `?"*<>:|^` or over 64 bytes panic in `ScenarioSpec::new`.

`validate` receives a `Validation { stats, phase, window, cx, cadence, inputs }` and runs before (`Phase::Pre`) and after (`Phase::Post`) measurement; `Err` panics with scenario and check name. A scene with no primitives always fails (`scene_nonempty`).

`v.stats` also carries `batches` and `batches_by_kind`: the draw batches gpui's `Scene::batches()` yields, which is what the renderers iterate (consecutive primitives of one kind, split per atlas texture for sprites). `check::batches_at_most(stats, max)` fails with the count and per-kind breakdown. It counts scene batches, not GPU calls: backend extras (path rasterization passes, instance-buffer growth) are not included. `report` carries `batches` and `compare` gates it like allocations; a scenario with `batches` in only one of the two results files is an error.

To prove an update cadence, declare it and feed the app's update tick from the frame closure:

```rust
let spec = ScenarioSpec::new("App", n.to_string()).cadence(1.0 / 6.0, 0.25);
// in the frame closure: frame.tick(app.update_tick());
```

The first measured tick is a baseline; the verdict needs `ceil(1 / tolerance)` push intervals. A declared cadence that fails in one invocation panics, and `report` refuses one whose merged total is unproven or never fed.

To measure interaction, declare inputs and queue events from the frame closure; the kit dispatches them after the closure returns, with the root view released:

```rust
let spec = ScenarioSpec::new("App", "hover").inputs(1.0); // every input frame must redraw
// in the frame closure:
frame.input(input::mouse_move(point_over_enemy));
frame.input_all(input::click(point_over_enemy)); // also input::drag, input::scroll
```

`report` carries `input_latency_p50_ms`, `input_latency_p99_ms` and `dispatch_p99_ms`, and refuses a scenario whose input never reached a handler that invalidated the window (`input_response`). The latency is work latency, not display latency: from the start of `dispatch_event` to the end of the present of the frame that reflects it, in an unpaced headless loop with no vsync or OS event delivery. Events of one frame share one sample. `compare` gates the input percentiles; a scenario with inputs in only one of the two results files is an error.

To enforce a frame-time budget, declare it with `.budget_ms(16.7)` (60 Hz). `report` fails the run when the p95 of gpui's per-frame `window dirty-to-draw` time exceeds it (exactly at budget passes). That histogram covers all observed iterations, including Criterion warmup and calibration, and is a real per-frame percentile, unlike `cpu_sample_p95_ms`. `report` still writes `results.json` (`frame_p95_ms`, and `budget` with `budget_ms`, `frame_p95_ms`, `ok`) and exits 1 naming the scenarios over budget. A budget with no `--log`, or a log without the histogram, is refused as unproven. `--test` runs do not enforce it.

To see how cost grows with entity count, tag each scenario with `.scaling("canvas", entities)` (`entities > 0`); scenarios of one group and series form a curve. `report` takes each point's `cpu_excl_mean_ms` (mean frame time minus excluded work), sorts by entities, and prints the marginal ms per 1k entities for each consecutive segment to stderr. With three or more points it flags the series superlinear when the last slope exceeds the first by `--scaling-factor` (default 1.5; only when the first slope is positive). This is a warning: the exit code is unchanged. `results.json` gets a `scaling` array (`series`, `points`, `slopes_ms_per_1k`, `superlinear`, `factor`). A single-point series is listed without slopes; two scenarios with the same entities in one series are an error.

 Use `frame.exclude.time(|| ...)` to subtract setup work from CPU time (reported as `cpu_excl_*`). See `crates/gpui_benchkit/benches/demo.rs` for a complete example.

## CLI

| Command | Purpose |
| --- | --- |
| `report [--target DIR] [--lockfile PATH] [--log FILE] [--out FILE] [--allow-mixed] [--no-git] [--scaling-factor F]` | Merge criterion, side files and the gpui stderr log into `results.json`. gpui's revision comes from `--lockfile`, else the nearest `Cargo.lock` above the current directory (no fallback to the target's parent), and only side files written for that lockfile's workspace are reported; the rest are counted in one stderr line. Refuses failed, mixed-run or stale scenarios, unproven declared cadences or budgets, over-budget scenarios (exit 1, results still written), side files of another schema, and `BENCH_MEASUREMENT` other than wall time. `--log` is needed for GPU time and allocations and must be the log of the same run (`bench_view` prints a run marker that `report` checks). Only blocks for reported scenarios are parsed, so a full log with other benches is fine. |
| `compare BASE NEW [--threshold PCT=5] [--noise-floor-ms MS=0.05] [--gpu] [--force] [--markdown]` | Gate CPU (excluded time removed), allocations, allocated bytes per frame (`bytes_per_frame`; no noise floor, absent in both files is skipped, in one is an error), batches and input latency. Exit 0 no regression, 1 regression, 2 refused or invalid input. `--markdown` prints a GitHub-flavored table with a one-line verdict header instead of the text table; refusals and invalid options print as a markdown note (stdout) and still exit 2. Verdicts and exit codes are identical. |
| `doctor [--manifest-path P] [--json] [--verbose]` | Check the font source (error on macOS) and gpui features that fail silently. Exit 0 ok or warnings, 1 error, 2 cargo failed. |

`cpu_sample_p95_ms` is the 95th percentile of criterion's per-sample mean frame times. Each sample averages many frames, so it is not a frame-time percentile.

## Parsed vs API-sourced

CPU time, frame counts, primitive counts and excluded time come from criterion and the public API. GPU frame time, allocations and bytes per iteration are parsed from gpui's stderr bench report and marked `"source": "stderr"` in `results.json`, because gpui keeps them private (the `BenchReport` frame snapshot is private, and `BenchAppContext`'s report has no accessor). "Per frame" allocations are gpui's "per iteration": one `bench_view` iteration is one frame.

Upstream follow-ups that would remove the parsing and workarounds:

1. A public GPU-time accessor on `BenchReport`.
2. A `BenchAppContext` accessor for its report and metrics.
3. Virtual time through the platform `now()` for bench platforms (today `VirtualClock` is passed to your view by hand).

## PRs

The repo's [`action.yml`](action.yml) runs `compare --markdown`, writes it to the job summary and posts it as one sticky PR comment (updated in place), then fails the step on a regression. Base and head must be benched on the same runner in one job: `compare` refuses different machines and gpui revisions.

```yaml
name: bench
on: pull_request
permissions:
  contents: read
  pull-requests: write # sticky comment
jobs:
  bench:
    runs-on: macos-latest
    steps:
      - uses: actions/checkout@v7
        with:
          ref: ${{ github.event.pull_request.base.sha }}
      - run: cargo install --locked gpui_benchkit_cli --version =0.3.0
      - name: Bench base
        run: |
          mkdir -p target && cargo bench -p my_app --features bench --bench frame 2>&1 | tee target/bench.log
          gpui-benchkit report --log target/bench.log --out "$RUNNER_TEMP/base.json"
          rm -rf target/benchkit
      - uses: actions/checkout@v7
        with:
          ref: ${{ github.event.pull_request.head.sha }}
      - name: Bench head
        run: |
          cargo bench -p my_app --features bench --bench frame 2>&1 | tee target/bench.log
          gpui-benchkit report --log target/bench.log --out "$RUNNER_TEMP/new.json"
      - uses: mhfen/gpui-benchkit@v0.3.0
        with:
          base: ${{ runner.temp }}/base.json
          new: ${{ runner.temp }}/new.json
```

- Pin the action to a release tag; its default `cli-version` is that release's CLI, so the two stay matched. There is no floating `v0` tag (0.x minors break). Other inputs: `threshold`, `noise-floor-ms`, `comment` (`false` for summary only), `cli-git-ref` (install the CLI from a branch, tag or sha of this repo instead of crates.io).
- Fork PRs get a read-only token: the result is in the job summary only and the comment step is skipped without failing. The regression still fails the job.
- Hosted runners are noisy; raise `threshold` or `noise-floor-ms` if you see flapping, or bench on a dedicated runner.
- The action skips the install when `gpui-benchkit --version` already reports the wanted version, so caching `~/.cargo/bin/gpui-benchkit` is enough to skip the build; any other version is replaced. `cli-git-ref` always reinstalls.

## Profiling a regression

When `compare` flags a scenario, profile just that scenario. No extra tooling ships with the kit; use any sampling profiler.

```sh
# Debug symbols in the bench build; prints the bench executable's path.
CARGO_PROFILE_BENCH_DEBUG=true cargo bench --bench <bench> --no-run
# Criterion IDs are Group/scenario/name; list them with:
<exe> --bench --list
# Run one scenario for 10 s, no statistics; a scratch target dir keeps its side files out of `report`.
CARGO_TARGET_DIR="$(mktemp -d)" samply record <exe> --bench --profile-time 10 'Group/scenario/name'
```

- [samply](https://github.com/mstange/samply) (macOS, Linux) opens the profile in Firefox Profiler. On Linux it needs `kernel.perf_event_paranoid` at 1 or lower.
- macOS without samply: `xcrun xctrace record --template 'Time Profiler' --launch -- <exe> --bench --profile-time 10 '<id>'`.
- Linux without samply: `perf record -g -- <exe> --bench --profile-time 10 '<id>'`.

## Limitations

- macOS and Linux are both tested in CI. Linux runs the benches headless on software Vulkan (lavapipe); on Ubuntu install `mesa-vulkan-drivers` and a font package such as `fonts-dejavu-core`. No display server is needed.
- Pinned to one gpui revision; see [COMPATIBILITY.md](COMPATIBILITY.md).
- GPU time is only as good as gpui's bench report; it is not gated unless `compare --gpu`.
- `machine.gpu` (`{name, driver}`) is queried from the OS by `report`, not from the bench: gpui 0.3 exposes no adapter info for bench windows. macOS uses `system_profiler SPDisplaysDataType` (driver is the Metal family); Linux uses `vulkaninfo --summary` (first non-CPU device, else the first), else `/sys/class/drm` PCI ids and kernel driver. With several GPUs (or a software adapter next to a real one) it can differ from the adapter gpui's renderer chose. If detection fails, `machine.gpu` is `null` with a stderr note. `compare` refuses a differing `machine.gpu` (`--force` overrides) and only notes when either side lacks it. The sysfs fallback (no `vulkaninfo`) yields a different `name` format (`pci 8086:9a49`) than `vulkaninfo`, so installing or removing `vulkan-tools` on a machine can trip the GPU refusal: use `--force` or install `vulkan-tools` everywhere.
- Headless harness: no input, no real vsync, no display scaling effects.

## License

MIT OR Apache-2.0.

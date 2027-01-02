# gpui-benchkit

[![crates.io](https://img.shields.io/crates/v/gpui_benchkit.svg)](https://crates.io/crates/gpui_benchkit) [![docs.rs](https://docs.rs/gpui_benchkit/badge.svg)](https://docs.rs/gpui_benchkit) [![CI](https://github.com/mhfen/gpui-benchkit/actions/workflows/ci.yml/badge.svg)](https://github.com/mhfen/gpui-benchkit/actions/workflows/ci.yml)

gpui-benchkit measures how fast a [GPUI](https://github.com/zed-industries/gpui) app renders, in benches and live in the running app. Every number comes from a scenario that ran and drew what it claims. The kit has three crates:

- **`gpui_benchkit`** ([docs.rs](https://docs.rs/gpui_benchkit)) runs your views headless inside criterion benches, against a virtual clock. Each scenario checks the rendered scene before and after measurement. A scenario that fails a check panics and writes no numbers, so a blank window can't pass as a fast frame. A scenario can also declare an update cadence, a frame budget, input response or scaling ([below](#declare-what-a-scenario-must-prove)).
- **`gpui-benchkit`**, the CLI (crate `gpui_benchkit_cli`), merges bench output into one `results.json`, compares two results for regressions and diagnoses setup traps. A GitHub Action runs the comparison on each PR and posts it as a comment.
- **`gpui_benchkit_overlay`** opens a small floating window beside a running app in dev builds. The window shows live FPS, frame-time split, scene counts and memory. It redraws only itself, so the app window never redraws for it.

The kit needs gpui 0.3 from crates.io and Rust 1.100 or later; [COMPATIBILITY.md](COMPATIBILITY.md) lists tested versions. For a complete app to copy, see [examples/virtual-table](examples/virtual-table). [skills/gpui-benchkit/SKILL.md](skills/gpui-benchkit/SKILL.md) teaches an agent the same workflow.

## Quickstart (demo bench)

```sh
git clone https://github.com/mhfen/gpui-benchkit && cd gpui-benchkit
mkdir -p target
cargo bench -p gpui_benchkit --features bench --bench demo 2>&1 | tee target/bench.log
cargo run -p gpui_benchkit_cli -- report --log target/bench.log
```

`report` writes `target/benchkit/results.json` and overwrites it on each run. To compare a change, copy the file first:

```sh
cp target/benchkit/results.json baseline.json
# change code, then rerun the bench and report
cargo run -p gpui_benchkit_cli -- compare baseline.json target/benchkit/results.json
```

### Sample output

Each scenario in `results.json` lists the checks it passed next to its numbers. Values marked `"source": "stderr"` come from gpui's bench log:

```json
{
  "group": "Demo",
  "name": "plain-2000",
  "frames": 4543,
  "cpu_excl_mean_ms": 0.5688,
  "frame_p95_ms": { "source": "stderr", "value": 0.574 },
  "allocs_per_frame": { "source": "stderr", "value": 9.102 },
  "bytes_per_frame": { "source": "stderr", "value": 1695.0 },
  "batches": 1,
  "checks": ["scene_nonempty", "validate_pre", "validate_post", "cadence"]
}
```

`compare` prints one row per scenario and metric. Two runs of the demo on an M1 MacBook Pro, trimmed:

```text
scenario                         metric                     base          new     delta  verdict
Demo/plain-2000                  cpu_excl_mean_ms         0.5688       0.5648     -0.7%  ok
Demo/plain-2000                  batches                  1.0000       1.0000     +0.0%  ok
Demo/rounded-2000                cpu_excl_mean_ms         2.7044       2.7049     +0.0%  ok
DemoInput/hover-click            input_latency_p99_ms       0.2262       0.2373     +4.9%  ok
```

The rounded quads cost about 5× the plain ones for the same 2,000 entities: gpui splits each rounded quad into five, so the scene holds 10,000 quads.

## Add it to your app

```sh
cargo install gpui_benchkit_cli
gpui-benchkit init -p my_app
cargo bench -p my_app --bench frame -- --test
```

`init` adds the dev-dependencies with `cargo add`, appends a `[[bench]]` table, and writes `benches/frame.rs` (a sample grid view with a marked spot for your own view) and `.github/workflows/bench.yml`. `--name` picks another bench name, and `--dry-run` prints the changes without writing anything. If your app pins gpui by git, `init` uses the same url and rev and adds the matching `[patch.crates-io]` entries. It checks everything in a temporary copy first, refuses to overwrite files or tables, and changes nothing on any error.

The generated workflow skips the compare on the PR that adds the bench, because the base has no bench yet.

### Manual setup

```toml
[dev-dependencies]
gpui_benchkit = { version = "0.4", features = ["bench"] }
gpui = { version = "0.3", features = ["bench-support"] }
gpui_platform = { version = "0.3", features = ["font-kit"] }

[[bench]]
name = "frame"
harness = false
```

The `font-kit` feature is required. Without it, text renders blank and tests still pass; `gpui-benchkit doctor` catches it.

If your app pins gpui by git rev, point the kit at the same rev. Otherwise Cargo builds two copies of gpui that don't work together:

```toml
[patch.crates-io]
gpui = { git = "https://github.com/zed-industries/gpui", rev = "<your rev>" }
gpui_platform = { git = "https://github.com/zed-industries/gpui", rev = "<your rev>" }
```

For a gpui newer than the latest kit release, depend on the kit's `master` branch, which follows gpui `main`.

A bench builds a view, drives it one frame at a time, and checks the scene:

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

The `ScenarioSpec` group must equal the attribute's `group`, and its name must equal the input's `Display`. `report` finds criterion's data by the two names.

## Declare what a scenario must prove

Each `ScenarioSpec` builder adds a claim that `report` checks:

| Builder | `report` checks that |
| --- | --- |
| `.cadence(expected_per_frame, tolerance)` | the app's update tick, fed with `frame.tick(..)`, advanced `expected_per_frame` times per frame. Frames are 1/60 s of virtual time, so a 10 Hz app declares `10.0 / 60.0` |
| `.budget_ms(16.7)` | the p95 frame time stays within budget; otherwise `report` exits 1 |
| `.inputs(min_response)` | input queued with `frame.input_all(input::click(p))` made the window redraw; `report` adds input-to-frame latency |
| `.scaling(series, entities)` | cost per 1k entities doesn't climb across a series. With three or more points, `report` warns when the last segment costs over 1.5× the first; with two points it never warns |

Inside `validate`, `check::batches_at_most(v.stats, max)` bounds draw batches, which are what hurt integrated GPUs. `check::quads_per_entity` catches primitives that gpui splits. To keep setup work out of CPU time, wrap it in `frame.exclude.time(|| ..)`.

[docs/reference.md](docs/reference.md) gives the exact rules for each check and metric.

## CLI

Run each command from your app's workspace.

| Command | What it does |
| --- | --- |
| `report --log FILE` | Merges criterion output and gpui's stderr log into `results.json`. Refuses scenarios that failed or didn't prove a declared claim. |
| `compare BASE NEW` | Gates CPU time, allocations, bytes per frame, batches and input latency. Exits 1 on a regression past `--threshold` (default 5%), and 2 when the files come from different machines, GPUs or gpui revisions. `--markdown` prints a GitHub table. |
| `doctor` | Finds gpui setup mistakes that fail silently, e.g. missing `font-kit`. On Linux it also checks the Vulkan driver and the X11/Wayland features. |
| `init` | Adds the kit to your app: dev-dependencies, a `[[bench]]` table, a sample bench and a PR workflow. `--dry-run` prints the changes and writes nothing. |

`report` reads `Cargo.lock` from the nearest parent directory, and bench output from `$CARGO_TARGET_DIR` or `target/`.

## PRs

The repo's [GitHub Action](action.yml) posts `compare --markdown` as one PR comment, updates it on each push, and fails the job on a regression. Bench the base and head commits in one job on the same runner, because `compare` refuses results from different machines.

```yaml
name: bench
on: pull_request
permissions:
  contents: read
  pull-requests: write # PR comment
jobs:
  bench:
    runs-on: macos-latest
    steps:
      - uses: actions/checkout@v7
        with:
          ref: ${{ github.event.pull_request.base.sha }}
      - run: cargo install --locked gpui_benchkit_cli --version =0.4.0
      - name: Bench base
        run: |
          mkdir -p target && cargo bench -p my_app --bench frame 2>&1 | tee target/bench.log
          gpui-benchkit report --log target/bench.log --out "$RUNNER_TEMP/base.json"
          rm -rf target/benchkit
      - uses: actions/checkout@v7
        with:
          ref: ${{ github.event.pull_request.head.sha }}
          clean: false
      - name: Bench head
        run: |
          cargo bench -p my_app --bench frame 2>&1 | tee target/bench.log
          gpui-benchkit report --log target/bench.log --out "$RUNNER_TEMP/new.json"
      - uses: mhfen/gpui-benchkit@v0.4.0
        with:
          base: ${{ runner.temp }}/base.json
          new: ${{ runner.temp }}/new.json
```

- Pin the action to a release tag. It installs the CLI from the same release.
- Hosted runners are noisy. If results flap, raise `threshold` or use a dedicated runner.
- Fork PRs get a read-only token, so the result goes to the job summary only.

## Profiling a regression

When `compare` flags a scenario, run the scenario alone under a sampling profiler:

```sh
# Build with debug symbols; prints the bench executable's path.
CARGO_PROFILE_BENCH_DEBUG=true cargo bench --bench <bench> --no-run
# List scenario IDs (Group/scenario/name).
<exe> --bench --list
# Run one scenario for 10 s. The scratch target dir keeps the run out of `report`.
CARGO_TARGET_DIR="$(mktemp -d)" samply record <exe> --bench --profile-time 10 'Group/scenario/name'
```

[samply](https://github.com/mstange/samply) works on macOS and Linux. On Linux it needs `kernel.perf_event_paranoid` at 1 or lower. Instead of samply, macOS can use `xcrun xctrace record --template 'Time Profiler' --launch -- <exe> ...` and Linux can use `perf record -g -- <exe> ...`.

## Live overlay

`gpui_benchkit_overlay` opens a small floating window beside your app and shows live FPS, frame-time split, scene counts and memory. The overlay redraws only itself, so an idle app stays idle. It is for dev builds: the app opts in through its own cargo feature, and `scene` is off by default.

```toml
[features]
dev-overlay = ["dep:gpui_benchkit_overlay"]

[dependencies]
gpui_benchkit_overlay = { version = "0.4", optional = true }
```

```rust
#[cfg(feature = "dev-overlay")]
#[global_allocator]
static A: gpui_benchkit_overlay::CountingAlloc = gpui_benchkit_overlay::CountingAlloc;
```

Bind a key to `ToggleFrameOverlay`. gpui dispatches an action from the focused element, so the root view tracks a focus handle, takes focus at startup and handles the action with the app window's handle:

```rust
use gpui::{div, prelude::*, App, Context, FocusHandle, KeyBinding, Window};

struct Root {
    focus_handle: FocusHandle,
}

impl Root {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        Self { focus_handle }
    }
}

impl Render for Root {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div().size_full().track_focus(&self.focus_handle);
        #[cfg(feature = "dev-overlay")]
        let root = root.on_action(cx.listener(
            |_, _: &gpui_benchkit_overlay::ToggleFrameOverlay, window, cx| {
                gpui_benchkit_overlay::toggle(window.window_handle(), cx);
            },
        ));
        root
    }
}

#[cfg(feature = "dev-overlay")]
fn bind_overlay_key(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("f3", gpui_benchkit_overlay::ToggleFrameOverlay, None)]);
}
```

The `scene` feature adds primitive and batch counts, but it compiles gpui with `bench-support` for the whole dev build and pulls in criterion. [docs/reference.md](docs/reference.md#live-overlay) lists every row and label; the [crate README](crates/gpui_benchkit_overlay/README.md) has the details.

## Limitations

- Benches run in a headless loop with no vsync and no OS input delivery.
- gpui keeps GPU time and allocations private, so `report` parses them from gpui's stderr. `compare` gates GPU time only with `--gpu`.
- `report` asks the OS for the GPU, because gpui 0.3 doesn't say which adapter rendered. On a machine with several GPUs, it can name the wrong one.
- On Linux, benches need a Vulkan driver (`mesa-vulkan-drivers` for headless CI) and a font package, e.g. `fonts-dejavu-core`. They need no display server.

## License

MIT OR Apache-2.0.

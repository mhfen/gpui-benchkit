# gpui-benchkit reference

The exact rules behind each check, metric and command. The [README](../README.md) covers setup and the common path.

## Scenario names

A scenario's `ScenarioSpec` group must equal `#[gpui::bench(group = ..)]`, and its name must equal the input's `Display`. `report` finds criterion's data at `group/<input_name>/name` (e.g. `App/n/2000`), so a mismatch fails `report` with "no criterion data". Seeded inputs (`input/seed-N`) add a path level and are unsupported. `ScenarioSpec::new` panics on names with `/`, `..` or `?"*<>:|^`, and on names over 64 bytes.

## Validation

`validate` receives `Validation { stats, phase, window, cx, cadence, inputs }`. It runs once before measurement (`Phase::Pre`) and once after (`Phase::Post`). An `Err` panics with the scenario and check name. A scene with no primitives always fails (`scene_nonempty`).

`stats.batches` and `stats.batches_by_kind` count the draw batches that gpui's `Scene::batches()` yields, which is what the renderers iterate: consecutive primitives of one kind, split per atlas texture for sprites. The count covers scene batches only. Backend extras, e.g. path rasterization passes, are not in it. `check::batches_at_most(stats, max)` fails with the count and a per-kind breakdown.

`frame.exclude.time(|| ...)` subtracts setup work from CPU time, which `report` gives as `cpu_excl_*`.

## Cadence

`.cadence(expected_per_frame, tolerance)` declares how many times per frame the app's update tick should advance. `bench_view` runs a 60 Hz virtual clock by default, so an app that updates every `interval_s` seconds declares `1.0 / (60.0 * interval_s)`, e.g. `10.0 / 60.0` for 10 Hz. Feed the tick from the frame closure with `frame.tick(app.update_tick())`. The first measured tick is a baseline, and the verdict needs `ceil(1 / tolerance)` push intervals. A declared cadence that fails in one invocation panics. `report` refuses a cadence whose merged total is unproven or that the frame closure never fed.

## Inputs

`.inputs(min_response)` declares that the frame closure queues input. `frame.input(e)` and `frame.input_all(es)` queue events from `input::{mouse_move, click, drag, scroll}`. The kit dispatches them after the closure returns, with the root view released. Queued input without the declaration fails `inputs_undeclared`.

`min_response` is the fraction of input frames that must redraw. `report` refuses a scenario whose input never reached a handler that invalidated the window (`input_response`).

`report` gives `input_latency_p50_ms`, `input_latency_p99_ms` and `dispatch_p99_ms`. The latency is work latency: it runs from the start of `dispatch_event` to the end of the present of the frame that shows the result, in an unpaced headless loop with no vsync or OS event delivery. All events of one frame share one sample.

## Frame budget

`.budget_ms(ms)` fails `report` when the p95 of gpui's per-frame `window dirty-to-draw` time is over `ms`. A p95 exactly at budget passes. gpui's histogram covers every observed iteration, including criterion warmup and calibration. `report` still writes `results.json` (`frame_p95_ms`, and `budget` with `budget_ms`, `frame_p95_ms`, `ok`), then exits 1 and names the scenarios over budget. A budget with no `--log`, or a log without the histogram, is refused as unproven. `--test` runs don't enforce budgets.

`cpu_sample_p95_ms` is a different number: the 95th percentile of criterion's per-sample mean frame times. Each sample averages many frames, so slow single frames vanish into the mean.

## Scaling

`.scaling(series, entities)` (`entities > 0`) puts a scenario on a curve with the other scenarios of its group and series. `report` sorts the points by entities and prints the marginal ms per 1k entities of `cpu_excl_mean_ms` for each segment. With three or more points, `report` warns that the series is superlinear when the last slope exceeds the first by `--scaling-factor` (default 1.5), as long as the first slope is positive. With two points `report` never warns. The warning leaves the exit code unchanged. `results.json` gets a `scaling` array (`series`, `points`, `slopes_ms_per_1k`, `superlinear`, `factor`). Two scenarios with the same entities in one series are an error.

## report

```
report [--target DIR] [--lockfile PATH] [--log FILE] [--out FILE] [--allow-mixed] [--no-git] [--scaling-factor F]
```

`report` merges criterion output, the kit's side files (one JSON file per scenario under `<target>/benchkit/`) and gpui's stderr log into `results.json`.

- gpui's revision comes from `--lockfile`, else the nearest `Cargo.lock` above the current directory.
- `--target` defaults to `$CARGO_TARGET_DIR`, else `<workspace>/target`. `report` skips side files written for another workspace and counts them in one stderr line. Side files from before the `workspace` key are accepted.
- `--log` must be the log of the same run: `bench_view` prints a run marker that `report` checks. GPU time and allocations need it. `report` parses only the blocks of the scenarios it reports, so a log with other benches is fine.
- `report` refuses failed or mixed-run scenarios, unproven cadences or budgets, side files of another schema, and a `BENCH_MEASUREMENT` other than wall time. `--allow-mixed` accepts side files from different runs.
- `report` skips a scenario whose criterion data is older than its run: it warns, lists the scenario under `skipped` in `results.json`, and can still exit 0. Check `skipped` before trusting a report as complete.

## compare

```
compare BASE NEW [--threshold PCT=5] [--noise-floor-ms MS=0.05] [--gpu] [--force] [--markdown]
```

`compare` always gates `cpu_excl_mean_ms` (CPU time with excluded work removed) and `allocs_per_frame`, and gates `gpu_mean_ms` with `--gpu`. Both files need the gated metrics, so run `report` with `--log`: allocations and GPU time come from the log. Allocations, bytes and batches ignore the ms noise floor.

The optional metrics are `bytes_per_frame`, `batches` and the input latencies. `compare` skips an optional metric absent from both files. An optional metric only in NEW, and a scenario only in NEW, print as `new` rows with base and delta `—` plus a note. `compare` never gates them and the exit code ignores them, so an upgrade that adds a metric does not need a fresh baseline. A metric or scenario only in BASE is an error, because data was lost.

`compare` refuses files from different machines, GPUs or gpui revisions; `--force` overrides. Exit codes: 0 no regression, 1 regression, 2 refused or invalid input. `--markdown` prints a GitHub-flavored table with a one-line verdict. Refusals and invalid options print as a markdown note and still exit 2.

## doctor

```
doctor [--manifest-path P] [--json] [--verbose]
```

`doctor` checks the font source (an error on macOS when `font-kit` is off) and gpui features that fail silently. On Linux hosts it also warns about:

- a missing Vulkan driver or loader. gpui then falls back to OpenGL/EGL. `doctor` searches for drivers as the Vulkan loader does and validates each manifest. `--verbose` lists the drivers found.
- `x11`/`wayland` features that match no session. One enabled backend that matches `$WAYLAND_DISPLAY` or `$DISPLAY` is enough, since XWayland sets `$DISPLAY` in Wayland sessions.
- missing `pkg-config` libraries that gpui links: `xkbcommon`, `fontconfig`, and `xkbcommon-x11` for `x11`.

Exit codes: 0 ok or warnings, 1 error, 2 cargo failed.

## Machine GPU

`report` asks the OS for the GPU and records it as `machine.gpu` (`{name, driver}`), because gpui 0.3 exposes no adapter info for bench windows. macOS uses `system_profiler SPDisplaysDataType`, where the driver is the Metal family. Linux uses `vulkaninfo --summary` (the first non-CPU device), else `/sys/class/drm` PCI ids and the kernel driver. With several GPUs, the OS answer can differ from the adapter gpui's renderer chose. Failed detection gives `null` and a stderr note, and `compare` then only notes the gap.

On Windows, `report` uses PowerShell `Get-CimInstance` for the computer model and all video controllers. It sorts controllers by name and driver version and joins each list with ` + ` so enumeration order does not affect comparisons.

The sysfs fallback names the GPU differently (`pci 8086:9a49`) from `vulkaninfo`. Installing or removing `vulkan-tools` on a machine can therefore trip the GPU refusal: install `vulkan-tools` everywhere or pass `--force`.

## Parsed numbers

CPU time, frame counts, primitive counts and excluded time come from criterion and gpui's public API. gpui keeps GPU frame time, allocations and allocated bytes private, so `report` parses them from gpui's stderr bench report and marks them `"source": "stderr"`. One `bench_view` iteration is one frame, so gpui's "per iteration" allocations are per frame.

gpui changes that would remove the parsing:

1. A public GPU-time accessor on `BenchReport`.
2. A `BenchAppContext` accessor for its report and metrics.
3. Virtual time through the platform `now()` for bench platforms. Today you pass `VirtualClock` to your view by hand.

## Live overlay

`gpui_benchkit_overlay` opens a `PopUp` window (about 360×260 px) near the app window's top-right corner, without focus. It ticks every 250 ms, subtracts the previous snapshot of the app window's `frame_duration_snapshot()`, and redraws only itself. The graph keeps 240 ticks (60 s), with a line at 16.7 ms.

| Row | Source and meaning |
| --- | --- |
| `FPS` | 1000 divided by the mean present interval in the tick, so it counts animation frames even when the GPU drew them without a CPU draw. Without interval samples the row reads `redraws N/s` instead: dirty-to-present samples per second, with `—` for the interval stats. `FPS 0 idle` means the tick had neither kind of sample. Clicking the overlay makes the app window inactive; gpui then throttles it (by default to 30 Hz, via `WindowOptions::inactive_frame_interval`, which apps can change) and stops recording intervals. The first row reads `app inactive — click the app to resume frame stats` and the frame and CPU rows show `—`. |
| `p50`, `p99`, `max` | Present interval over the tick. gpui records intervals only while the app window animates and is active, so an input-only app shows `—`. Clicking the overlay makes it the key window and blanks them. |
| `CPU draw` | Mean `Window::draw` duration. |
| `wait + GPU + present` | Mean dirty-to-present minus mean draw, clamped at 0. It shows only when the tick has as many draws as dirty-to-present samples; throttled and GPU-only frames break that pairing. Otherwise the row reads `CPU draw X ms   dirty-to-present Y ms`. It includes the wait between invalidation and draw, so the row covers more than GPU time. |
| `quads`, `sprites`, `paths`, `batches` | Primitive and batch counts of the app window's last scene, using the kit's `SceneStats` rules. Shown only with the `scene` feature. |
| `RSS` | Process resident memory, read every tick (`task_info` on macOS, `/proc/self/statm` on Linux), with a 60 s trend in MB/min once the history spans 10 s. A failed read shows `—` and logs once. |
| `allocs`, `/frame ... (process)` | Allocations and bytes per presented frame, from `CountingAlloc`. The count covers every thread, hence "(process)". Hidden unless the app installs `CountingAlloc` as its global allocator. The count includes the overlay's own allocations, made at 4 Hz. |

The means are used for the split because percentiles of two histograms can't be subtracted.

### `scene` feature

`scene` is off by default. Cargo unifies features, so enabling it compiles gpui with `bench-support` for the whole dev build, including the measured window, and pulls in criterion. Without it, `cargo tree -p gpui_benchkit_overlay -e normal` contains no criterion and the scene row is hidden.

Counting a scene of 100,000 quads took about 2 ms in a debug build, on the app's main thread, so the overlay counts once a second and shows the last count in between.

### Limits

- Wayland: gpui can't place windows there, so the overlay can open in an awkward spot or get tiled.
- One overlay per app window. Closing the app window closes its overlay, and a `toggle` call once the overlay is open closes it.
- The overlay is for dev builds. It reports no GPU memory and no input latency.

## GitHub Action inputs

- `base`, `new`: the two `results.json` paths.
- `threshold`, `noise-floor-ms`: passed to `compare`.
- `comment`: `false` writes the job summary only.
- `cli-version`: defaults to the CLI of the action's release. The action skips the install when `gpui-benchkit --version` already matches.
- `cli-git-ref`: installs the CLI from a branch, tag or sha of the repo instead, and always reinstalls.

The repo has no floating `v0` tag, because 0.x minor releases break.

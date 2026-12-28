# gpui-benchkit

Dev-time performance toolkit for [GPUI](https://github.com/zed-industries/gpui) apps. It wraps gpui's headless bench harness so every number comes with proof its scenario actually ran: a scenario that fails validation panics and writes no numbers.

- `gpui_benchkit` (library): `bench_view`, `VirtualClock`, `Excluded`, `check::*`.
- `gpui-benchkit` (CLI): `report`, `compare`, `doctor`.
- `skills/gpui-benchkit/SKILL.md`: Claude Code skill for the workflow below.

Not published to crates.io; use it as a git dependency. Pinned gpui revision: see [COMPATIBILITY.md](COMPATIBILITY.md).

## Quickstart (demo bench)

```sh
git clone <this repo> && cd gpui-benchkit
mkdir -p target && cargo bench -p gpui_benchkit --features bench --bench demo 2>&1 | tee target/bench.log
cargo run -p gpui_benchkit_cli -- report --log target/bench.log
cargo run -p gpui_benchkit_cli -- compare target/benchkit/results.json target/benchkit/results.json
cargo run -p gpui_benchkit_cli -- doctor
```

The bench writes per-scenario side files to `target/benchkit/`; `report` merges them with criterion output and the gpui stderr log into `target/benchkit/results.json`. Save that file as your baseline and `compare` it against later runs.

## Adding it to your app

```toml
[dev-dependencies]
gpui_benchkit = { git = "https://github.com/<owner>/gpui-benchkit", features = ["bench"] }
gpui = { git = "https://github.com/zed-industries/gpui", rev = "<same rev as COMPATIBILITY.md>", features = ["bench-support"] }
gpui_platform = { git = "https://github.com/zed-industries/gpui", rev = "<same rev>", features = ["font-kit"] }

[[bench]]
name = "frame"
harness = false
```

`font-kit` is required: without it text renders blank while tests still pass.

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
        |view, stats| {
            let quads = stats.primitives["quads"];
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

`validate` runs before and after measurement; `Err` panics with scenario and check name. Use `frame.exclude.time(|| ...)` to subtract setup work from CPU time (reported as `cpu_excl_*`). See `crates/gpui_benchkit/benches/demo.rs` for a complete example.

## CLI

| Command | Purpose |
| --- | --- |
| `report [--target DIR] [--log FILE] [--out FILE] [--allow-mixed] [--no-git]` | Merge criterion, side files and the gpui stderr log into `results.json`. Refuses failed, mixed-run or stale scenarios. `--log` is needed for GPU time and allocations. |
| `compare BASE NEW [--threshold PCT=5] [--noise-floor-ms MS=0.05] [--gpu] [--force]` | Gate CPU (excluded time removed) and allocations. Exit 0 no regression, 1 regression, 2 refused or invalid input. |
| `doctor [--manifest-path P] [--json] [--verbose]` | Check the font source (error on macOS) and gpui features that fail silently. Exit 0 ok or warnings, 1 error, 2 cargo failed. |

## Parsed vs API-sourced

CPU time, frame counts, primitive counts and excluded time come from criterion and the public API. GPU frame time, allocations and bytes per iteration are parsed from gpui's stderr bench report and marked `"source": "stderr"` in `results.json`, because gpui keeps them private (the `BenchReport` frame snapshot is private, and `BenchAppContext`'s report has no accessor). "Per frame" allocations are gpui's "per iteration": one `bench_view` iteration is one frame.

Upstream follow-ups that would remove the parsing and workarounds:

1. A public GPU-time accessor on `BenchReport`.
2. A `BenchAppContext` accessor for its report and metrics.
3. Virtual time through the platform `now()` for bench platforms (today `VirtualClock` is passed to your view by hand).

## Limitations

- macOS is the tested platform; Linux CI builds and runs CPU-only tests.
- Pinned to one gpui revision; see [COMPATIBILITY.md](COMPATIBILITY.md).
- GPU time is only as good as gpui's bench report; it is not gated unless `compare --gpu`.
- Headless harness: no input, no real vsync, no display scaling effects.

## License

MIT OR Apache-2.0.

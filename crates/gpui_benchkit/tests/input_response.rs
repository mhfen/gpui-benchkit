//! End-to-end proof of `input_response` through `bench_view`. macOS builds the platform text system
//! on the main thread only, so this test has its own `main` instead of libtest's worker threads.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Duration;

use gpui::{
    div, point, px, rgb, BenchAppContext, BenchMeasurement, BenchReport, Context,
    InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled,
    Window,
};
use gpui_benchkit::input;
use gpui_benchkit::record::target_dir;
use gpui_benchkit::view::{bench_view_in, ScenarioSpec};

const TARGET: f32 = 100.;

struct Hover;

impl Render for Hover {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            div()
                .id("target")
                .w(px(TARGET))
                .h(px(TARGET))
                .bg(rgb(0x0000ff))
                .on_hover(cx.listener(|_, _, _, cx| cx.notify())),
        )
    }
}

/// Runs `bench_view` against a real bench context, in recording mode, outside `cargo bench`.
fn run(spec: &ScenarioSpec, aim: fn(u64) -> (f32, f32)) {
    // A stale side file from an earlier run must not satisfy the assertions.
    let _ = std::fs::remove_file(side_path(spec));
    let out = std::env::temp_dir().join(format!("benchkit-e2e-{}", gpui_benchkit::run_id()));
    let mut criterion = gpui::private::criterion::Criterion::default()
        .with_measurement(BenchMeasurement::from_env().expect("bench measurement"))
        .output_directory(&out)
        .sample_size(10)
        .warm_up_time(Duration::from_millis(20))
        .measurement_time(Duration::from_millis(100))
        .without_plots();
    criterion.bench_function("e2e", |bencher| {
        let mut cx = BenchAppContext::new_with_platform_and_report(
            gpui::bench_platform(None, gpui_platform::bench_text_system()),
            None,
            bencher,
            BenchReport::default(),
        );
        let mut spec = spec.clone();
        spec.warmup_frames = 10;
        bench_view_in(
            &mut cx,
            &spec,
            false,
            |_, _, _| Hover,
            |_, frame, _, _| {
                let (x, y) = aim(frame.index);
                frame.input(input::mouse_move(point(px(x), px(y))));
            },
            |_, _| Ok(()),
        );
        cx.teardown();
    });
}

fn side_path(spec: &ScenarioSpec) -> std::path::PathBuf {
    target_dir()
        .expect("target dir")
        .join("benchkit")
        .join(spec.group)
        .join(format!("{}.json", spec.name))
}

fn side_file(spec: &ScenarioSpec) -> String {
    let path = side_path(spec);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn input_that_never_invalidates_fails_input_response() {
    let spec = ScenarioSpec::new("E2eInput", "missed").inputs(1.0);
    // Stays outside the only hover target: no hover change, no handler, no redraw.
    let err = catch_unwind(AssertUnwindSafe(|| {
        run(&spec, |_| (TARGET * 3., TARGET * 3.))
    }))
    .expect_err("a scenario whose input never redraws must fail");
    let msg = err.downcast_ref::<String>().expect("String panic payload");
    assert!(
        msg.contains("E2eInput/missed: check input_response failed"),
        "{msg}"
    );
    let side = side_file(&spec);
    assert!(
        side.contains("\"failed\":{\"check\":\"input_response\""),
        "{side}"
    );
}

fn input_that_toggles_hover_passes_and_is_recorded() {
    let spec = ScenarioSpec::new("E2eInput", "aimed").inputs(1.0);
    // Alternates in and out of the target so every frame changes hover.
    run(&spec, |i| {
        if i % 2 == 0 {
            (TARGET / 2., TARGET / 2.)
        } else {
            (TARGET * 3., TARGET * 3.)
        }
    });
    let side = side_file(&spec);
    assert!(!side.contains("\"failed\""), "{side}");
    assert!(side.contains("\"input_response\""), "{side}");
    assert!(side.contains("\"inputs\":{\"min_response\":1"), "{side}");
}

fn main() {
    // `cargo test` passes libtest flags (e.g. `--nocapture`); there is nothing to filter.
    input_that_toggles_hover_passes_and_is_recorded();
    println!("test input_that_toggles_hover_passes_and_is_recorded ... ok");
    input_that_never_invalidates_fails_input_response();
    println!("test input_that_never_invalidates_fails_input_response ... ok");
}

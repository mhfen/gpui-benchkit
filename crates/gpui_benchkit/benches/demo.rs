//! Demo scenarios for `bench_view`: a grid of small quads painted in a canvas.

use std::fmt;
use std::time::Duration;

use gpui::{
    canvas, div, fill, hsla, point, px, size, BenchAppContext, Bounds, Context, Hsla,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window,
};
use gpui_benchkit::check::{batches_at_most, quads_per_entity};
use gpui_benchkit::input;
use gpui_benchkit::view::{bench_view, Phase, ScenarioSpec};

const GROUP: &str = "Demo";
const QUAD: f32 = 8.;
const PITCH: f32 = 9.;
const COLUMNS: usize = 128;
const MIN_LIVE_PERCENT: u64 = 90;
const PUSH_EVERY_FRAMES: u64 = 4;

struct GridView {
    n: usize,
    rounded: bool,
    t: f32,
    ticks: u64,
}

impl Render for GridView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (n, rounded, t) = (self.n, self.rounded, self.t);
        div().size_full().child(
            canvas(
                |_, _, _| (),
                move |_, (), window, _| {
                    for i in 0..n {
                        let jitter = (i as f32 * 0.37 + t).sin();
                        let origin = point(
                            px((i % COLUMNS) as f32 * PITCH + jitter),
                            px((i / COLUMNS) as f32 * PITCH + jitter),
                        );
                        let bounds = Bounds::new(origin, size(px(QUAD), px(QUAD)));
                        let color = hsla((i % 360) as f32 / 360., 0.7, 0.5, 1.);
                        if rounded {
                            // Rounded with a border paints as several quads (gpui#1205).
                            window.paint_quad(
                                fill(bounds, color)
                                    .corner_radii(px(3.))
                                    .border_widths(px(1.))
                                    .border_color(hsla(0., 0., 1., 1.)),
                            );
                        } else {
                            window.paint_quad(fill(bounds, color));
                        }
                    }
                },
            )
            .size_full(),
        )
    }
}

#[derive(Clone, Copy)]
struct Demo {
    n: usize,
    rounded: bool,
}

impl fmt::Display for Demo {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let kind = if self.rounded { "rounded" } else { "plain" };
        write!(f, "{kind}-{}", self.n)
    }
}

fn demos() -> Vec<Demo> {
    vec![
        Demo {
            n: 2_000,
            rounded: false,
        },
        Demo {
            n: 10_000,
            rounded: false,
        },
        Demo {
            n: 2_000,
            rounded: true,
        },
    ]
}

const IDLE: Hsla = Hsla {
    h: 0.6,
    s: 1.,
    l: 0.5,
    a: 1.,
};
const HOVER: Hsla = Hsla {
    h: 0.,
    s: 1.,
    l: 0.5,
    a: 1.,
};
const TARGET: f32 = 100.;
const CLICK_EVERY_FRAMES: u64 = 4;

/// One hover target whose handlers update the root view, as an app's would.
#[derive(Default)]
struct TargetView {
    hovered: bool,
    clicks: u64,
}

impl Render for TargetView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            div()
                .id("target")
                .w(px(TARGET))
                .h(px(TARGET))
                .bg(IDLE)
                .hover(|s| s.bg(HOVER))
                .on_hover(cx.listener(|v, hovered, _, cx| {
                    v.hovered = *hovered;
                    cx.notify();
                }))
                .on_click(cx.listener(|v, _, _, cx| {
                    v.clicks += 1;
                    cx.notify();
                }))
                .on_mouse_down(MouseButton::Left, |_, _, _| {}),
        )
    }
}

fn target_color(window: &Window) -> Option<Hsla> {
    let scene = window.rendered_scene();
    [IDLE, HOVER]
        .into_iter()
        .find(|c| scene.quads.iter().any(|q| q.background == (*c).into()))
}

struct HoverClick;

impl fmt::Display for HoverClick {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("hover-click")
    }
}

#[gpui::bench(inputs = [HoverClick], input_name = "scenario", group = "DemoInput", fps = 250)]
fn demo_input(scenario: &HoverClick, cx: &mut BenchAppContext) {
    let spec = ScenarioSpec::new("DemoInput", scenario.to_string()).inputs(1.0);
    let inside = point(px(TARGET / 2.), px(TARGET / 2.));
    let outside = point(px(TARGET * 3.), px(TARGET * 3.));
    bench_view(
        cx,
        &spec,
        |_, _, _| TargetView::default(),
        |_, frame, _, _| {
            // Alternate in and out so every frame changes hover and must redraw.
            let at = if frame.index % 2 == 0 {
                inside
            } else {
                outside
            };
            frame.input(input::mouse_move(at));
            if frame.index % CLICK_EVERY_FRAMES == 0 {
                frame.input_all(input::click(inside));
            }
        },
        |view, v| {
            let want = if view.hovered { HOVER } else { IDLE };
            if target_color(v.window) != Some(want) {
                return Err(format!(
                    "hovered={} but the scene has {:?}",
                    view.hovered,
                    target_color(v.window)
                ));
            }
            let Some(inputs) = v.inputs.filter(|_| v.phase == Phase::Post) else {
                return Ok(());
            };
            if view.clicks < inputs.downs {
                return Err(format!(
                    "{} clicks handled for {} mouse downs",
                    view.clicks, inputs.downs
                ));
            }
            Ok(())
        },
    );
}

#[gpui::bench(inputs = demos(), input_name = "scenario", group = "Demo", fps = 250)]
fn demo(demo: &Demo, cx: &mut BenchAppContext) {
    let demo = *demo;
    let spec =
        ScenarioSpec::new(GROUP, demo.to_string()).cadence(1. / PUSH_EVERY_FRAMES as f32, 0.25);
    bench_view(
        cx,
        &spec,
        |_, _, _| GridView {
            n: demo.n,
            rounded: demo.rounded,
            t: 0.,
            ticks: 0,
        },
        |view, frame, _, _| {
            view.t += 0.05;
            if frame.index % PUSH_EVERY_FRAMES == 0 {
                view.ticks += 1;
            }
            frame.tick(view.ticks);
        },
        |view, v| {
            let (stats, quads) = (v.stats, v.stats.primitives["quads"]);
            let want = view.n as u64 * MIN_LIVE_PERCENT / 100;
            if quads < want {
                return Err(format!("only {quads} quads for {} entities", view.n));
            }
            // gpui main keeps small rounded quads whole (gpui#1280); the nightly sets `--cfg gpui_main`.
            #[cfg(not(gpui_main))]
            if view.rounded && quads_per_entity(stats, view.n as u64, 2.0).is_ok() {
                return Err(format!("{quads} quads did not trip the split-quad hint"));
            }
            #[cfg(gpui_main)]
            quads_per_entity(stats, view.n as u64, 1.5)?;
            batches_at_most(stats, 8)
        },
    );
}

gpui::bench_group! {
    name = benches;
    config = gpui::private::criterion::Criterion::default()
        .sample_size(10)
        .warm_up_time(Duration::from_millis(500))
        .measurement_time(Duration::from_secs(2))
        .without_plots();
    targets = demo, demo_input
}
gpui::bench_main!(benches);

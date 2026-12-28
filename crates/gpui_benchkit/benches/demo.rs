//! Demo scenarios for `bench_view`: a grid of small quads painted in a canvas.

use std::fmt;
use std::time::Duration;

use gpui::{
    canvas, div, fill, hsla, point, px, size, BenchAppContext, Bounds, Context, IntoElement,
    ParentElement, Render, Styled, Window,
};
use gpui_benchkit::check::quads_per_entity;
use gpui_benchkit::view::{bench_view, ScenarioSpec};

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
            if view.rounded && quads_per_entity(stats, view.n as u64, 2.0).is_ok() {
                return Err(format!("{quads} quads did not trip the split-quad hint"));
            }
            Ok(())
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
    targets = demo
}
gpui::bench_main!(benches);

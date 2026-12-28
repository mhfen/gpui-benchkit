//! Table scenarios: steady scrolling under a live data feed, and hover/click selection.

use std::fmt;
use std::time::Duration;

use gpui::{point, px, BenchAppContext, Hsla};
use gpui_benchkit::input;
use gpui_benchkit::view::{bench_view, Phase, ScenarioSpec};
use virtual_table_example::{TableView, HEADER_HEIGHT, ROW_HEIGHT, SELECTED};

const MIN_VISIBLE_ROWS: usize = 20;
const UPDATES_PER_FRAME: usize = 50;
const ROWS_PER_FRAME: usize = 7;
const BUDGET_MS: f64 = 16.7;

struct Rows(usize);

impl fmt::Display for Rows {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "rows-{}", self.0)
    }
}

fn row_counts() -> Vec<Rows> {
    vec![Rows(1_000), Rows(100_000)]
}

fn has_quad(window: &gpui::Window, color: Hsla) -> bool {
    window
        .rendered_scene()
        .quads
        .iter()
        .any(|q| q.background == color.into())
}

#[gpui::bench(inputs = row_counts(), input_name = "scenario", group = "Table", fps = 250)]
fn scroll_update(rows: &Rows, cx: &mut BenchAppContext) {
    let n = rows.0;
    let spec = ScenarioSpec::new("Table", rows.to_string())
        .cadence(1., 0.25)
        .budget_ms(BUDGET_MS)
        .scaling("rows", n as u64);
    bench_view(
        cx,
        &spec,
        |_, _, _| TableView::new(n),
        |view, frame, _, _| {
            view.apply_updates(UPDATES_PER_FRAME);
            let top = (frame.index as usize * ROWS_PER_FRAME) % n;
            view.scroll.scroll_to_item(top, gpui::ScrollStrategy::Top);
            frame.tick(view.updates);
        },
        |view, v| {
            let visible = view.rendered.len();
            if visible < MIN_VISIBLE_ROWS {
                return Err(format!(
                    "only {visible} rows rendered, want {MIN_VISIBLE_ROWS}"
                ));
            }
            // Every rendered cell paints glyphs, so blank text means the table is empty.
            let glyphs =
                v.stats.primitives["monochrome_sprites"] + v.stats.primitives["subpixel_sprites"];
            if glyphs < visible as u64 {
                return Err(format!("{glyphs} glyph sprites for {visible} rows"));
            }
            if v.phase == Phase::Post && view.rendered.start == 0 && n > visible {
                return Err("the list never scrolled off the top".into());
            }
            Ok(())
        },
    );
}

#[gpui::bench(inputs = [Rows(10_000)], input_name = "scenario", group = "TableInput", fps = 250)]
fn select(rows: &Rows, cx: &mut BenchAppContext) {
    let n = rows.0;
    let spec = ScenarioSpec::new("TableInput", rows.to_string()).inputs(1.0);
    let row_at = |ix: usize| {
        point(
            px(40.),
            px(HEADER_HEIGHT + ROW_HEIGHT * ix as f32 + ROW_HEIGHT / 2.),
        )
    };
    bench_view(
        cx,
        &spec,
        |_, _, _| TableView::new(n),
        |_, frame, _, _| {
            // Alternate rows so every frame changes hover and must redraw.
            let target = row_at((frame.index % 2) as usize + 2);
            frame.input(input::mouse_move(target));
            if frame.index % 4 == 0 {
                frame.input_all(input::click(target));
            }
        },
        |view, v| {
            if view.rendered.len() < MIN_VISIBLE_ROWS {
                return Err(format!("only {} rows rendered", view.rendered.len()));
            }
            if view.selected.is_none() || !has_quad(v.window, SELECTED) {
                return Err(format!("selection {:?} was not painted", view.selected));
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

gpui::bench_group! {
    name = benches;
    config = gpui::private::criterion::Criterion::default()
        .sample_size(10)
        .warm_up_time(Duration::from_millis(500))
        .measurement_time(Duration::from_secs(2))
        .without_plots();
    targets = scroll_update, select
}
gpui::bench_main!(benches);

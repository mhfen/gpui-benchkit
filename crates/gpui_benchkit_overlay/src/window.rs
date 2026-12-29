//! The floating overlay window: ticks at 4 Hz and draws the model.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    div, point, px, rgb, size, AnyWindowHandle, App, AppContext as _, Bounds, Context, FocusHandle,
    Global, InteractiveElement, IntoElement, ParentElement, Render, Styled, Task, Window,
    WindowBounds, WindowKind, WindowOptions,
};

use crate::frames::FrameDiff;
use crate::memory::{alloc_totals, rss_bytes};
use crate::model::{OverlayModel, Sample, BUDGET_MS, HISTORY, TICK};

gpui::actions!(
    gpui_benchkit_overlay,
    [
        /// Opens or closes the frame overlay.
        ToggleFrameOverlay
    ]
);

const WIDTH: f32 = 360.0;
const HEIGHT: f32 = 260.0;
const MARGIN: f32 = 12.0;
const GRAPH_H: f32 = 48.0;

enum Entry {
    Opening(#[allow(dead_code)] Task<()>),
    Open(AnyWindowHandle),
}

#[derive(Default)]
struct Overlays {
    entries: HashMap<AnyWindowHandle, Entry>,
    ticks: HashMap<AnyWindowHandle, u64>,
}

impl Global for Overlays {}

/// Opens the overlay for `app_window`, or closes it if already open.
/// A call while the overlay is still opening does nothing.
pub fn toggle(app_window: AnyWindowHandle, cx: &mut App) {
    match cx.default_global::<Overlays>().entries.get(&app_window) {
        // A pending open can't be cancelled safely, so a second call is a no-op.
        Some(Entry::Opening(_)) => return,
        Some(Entry::Open(handle)) => {
            let handle = *handle;
            cx.default_global::<Overlays>().entries.remove(&app_window);
            // A stale entry (overlay closed by its own action) falls through to reopen.
            if cx.windows().contains(&handle) {
                close(handle, cx);
                return;
            }
        }
        None => {}
    }
    let Ok(bounds) = cx.update_window(app_window, |_, window, _| window.bounds()) else {
        return;
    };
    let options = WindowOptions {
        kind: WindowKind::PopUp,
        focus: false,
        show: true,
        window_bounds: Some(WindowBounds::Windowed(overlay_bounds(bounds))),
        ..Default::default()
    };
    let open = cx.open_window(options, move |window, cx| {
        cx.new(|cx| Overlay::new(app_window, window, cx))
    });
    let task = cx.spawn(async move |cx| {
        let result = open.await;
        cx.update(|cx| {
            let overlays = cx.default_global::<Overlays>();
            match result {
                Ok(handle) => {
                    overlays
                        .entries
                        .insert(app_window, Entry::Open(handle.into()));
                }
                Err(err) => {
                    overlays.entries.remove(&app_window);
                    eprintln!("gpui_benchkit_overlay: open failed: {err}");
                }
            }
        });
    });
    cx.default_global::<Overlays>()
        .entries
        .insert(app_window, Entry::Opening(task));
}

/// Ticks that read `app_window` through the production path; for tests.
#[doc(hidden)]
pub fn ticks_for_test(app_window: AnyWindowHandle, cx: &App) -> Option<u64> {
    cx.try_global::<Overlays>()?.ticks.get(&app_window).copied()
}

/// True while an overlay window exists (or is opening) for `app_window`.
pub fn is_open(app_window: AnyWindowHandle, cx: &App) -> bool {
    match cx
        .try_global::<Overlays>()
        .and_then(|o| o.entries.get(&app_window))
    {
        Some(Entry::Opening(_)) => true,
        Some(Entry::Open(handle)) => cx.windows().contains(handle),
        None => false,
    }
}

fn close(handle: AnyWindowHandle, cx: &mut App) {
    let _ = cx.update_window(handle, |_, window, _| window.remove_window());
}

fn overlay_bounds(app: Bounds<gpui::Pixels>) -> Bounds<gpui::Pixels> {
    let x = (app.size.width - px(WIDTH + MARGIN)).max(px(0.0));
    let origin = point(app.origin.x + x, app.origin.y + px(MARGIN));
    Bounds {
        origin,
        size: size(px(WIDTH), px(HEIGHT)),
    }
}

struct Overlay {
    app_window: AnyWindowHandle,
    model: OverlayModel,
    diff: FrameDiff,
    focus: FocusHandle,
    _tick: Task<()>,
}

impl Overlay {
    fn new(app_window: AnyWindowHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tick = cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(TICK).await;
            let alive = this
                .update_in(cx, |this, window, cx| this.tick(window, cx))
                .unwrap_or(false);
            if !alive {
                break;
            }
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            app_window,
            focus,
            model: OverlayModel::new(),
            diff: FrameDiff::new(),
            _tick: tick,
        }
    }

    /// Returns false when the overlay has closed itself.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let read = cx.update_window(self.app_window, |_, app_window, _| {
            (
                app_window.frame_duration_snapshot(),
                #[cfg(feature = "scene")]
                crate::model::SceneCounts::from(&gpui_benchkit::scene::SceneStats::from(
                    app_window.rendered_scene(),
                )),
            )
        });
        if read.is_ok() {
            *cx.default_global::<Overlays>()
                .ticks
                .entry(self.app_window)
                .or_default() += 1;
        }
        let Ok(read) = read else {
            let app_window = self.app_window;
            cx.default_global::<Overlays>().entries.remove(&app_window);
            window.remove_window();
            return false;
        };
        #[cfg(feature = "scene")]
        let (snapshot, scene) = (read.0, Some(read.1));
        #[cfg(not(feature = "scene"))]
        let (snapshot, scene) = (read.0, None);

        if let Some(frame) = self.diff.tick(snapshot, TICK) {
            let rss = rss_bytes();
            if rss.is_none() {
                warn_rss_once();
            }
            self.model.push(Sample {
                frame,
                rss,
                allocs: Some(alloc_totals()),
                scene,
            });
            cx.notify();
        }
        true
    }
}

fn warn_rss_once() {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        eprintln!("gpui_benchkit_overlay: RSS read failed; showing —");
    }
}

impl Render for Overlay {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let graph = self.model.graph();
        let scale = graph
            .iter()
            .flatten()
            .fold(BUDGET_MS * 2.0, |a, b| a.max(*b));
        let bars = graph.iter().map(|v| {
            let h = v.map_or(0.0, |ms| ms / scale * f64::from(GRAPH_H)) as f32;
            let color = if v.is_some_and(|ms| ms > BUDGET_MS) {
                0xe5484d
            } else {
                0x3e9b6a
            };
            div().w(px(1.0)).h(px(h.max(0.0))).bg(rgb(color))
        });
        let budget_y = (BUDGET_MS / scale) as f32 * GRAPH_H;
        let graph = div()
            .relative()
            .h(px(GRAPH_H))
            .w(px(HISTORY as f32 + 4.0))
            .flex()
            .flex_row()
            .items_end()
            .gap(px(0.0))
            .children(bars)
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom(px(budget_y))
                    .h(px(1.0))
                    .bg(rgb(0xf5a623)),
            );

        div()
            .size_full()
            .p(px(8.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .bg(rgb(0x14161a))
            .text_color(rgb(0xd7dae0))
            .text_size(px(12.0))
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &ToggleFrameOverlay, window, _| window.remove_window()))
            .child(graph)
            .children(self.model.rows())
    }
}

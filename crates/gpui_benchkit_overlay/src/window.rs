//! The floating overlay window: ticks at 4 Hz and draws the model.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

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
// A 100k-quad scene costs about 2 ms to count in a debug build, so scene counts refresh at 1 Hz.
#[cfg(feature = "scene")]
const SCENE_EVERY: u64 = 4;

enum Entry {
    Opening(#[allow(dead_code)] Task<()>),
    Open(AnyWindowHandle),
}

#[derive(Default)]
struct Overlays {
    entries: HashMap<AnyWindowHandle, Entry>,
    #[cfg(feature = "test-support")]
    ticks: HashMap<AnyWindowHandle, u64>,
    #[cfg(feature = "test-support")]
    rows: HashMap<AnyWindowHandle, Vec<String>>,
}

impl Overlays {
    fn forget(&mut self, app_window: AnyWindowHandle) {
        self.entries.remove(&app_window);
        #[cfg(feature = "test-support")]
        self.ticks.remove(&app_window);
        #[cfg(feature = "test-support")]
        self.rows.remove(&app_window);
    }
}

impl Global for Overlays {}

/// Opens the overlay for `app_window`, or closes it if already open.
///
/// Safe to call from inside the app window's own update (e.g. an action handler): the
/// app window is read later, from a spawned task. A call while the overlay is still
/// opening does nothing.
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
    let task = cx.spawn(async move |cx| {
        let open = cx.update(|cx| {
            let bounds = cx
                .update_window(app_window, |_, window, _| window.bounds())
                .ok()?;
            let options = WindowOptions {
                kind: WindowKind::PopUp,
                focus: false,
                show: true,
                window_bounds: Some(WindowBounds::Windowed(overlay_bounds(bounds))),
                ..Default::default()
            };
            Some(cx.open_window(options, move |window, cx| {
                cx.new(|cx| Overlay::new(app_window, window, cx))
            }))
        });
        let handle = match open {
            Some(open) => open
                .await
                .inspect_err(|err| eprintln!("gpui_benchkit_overlay: open failed: {err}"))
                .ok(),
            None => None,
        };
        cx.update(|cx| {
            let overlays = cx.default_global::<Overlays>();
            match handle {
                Some(handle) => {
                    overlays
                        .entries
                        .insert(app_window, Entry::Open(handle.into()));
                }
                None => overlays.forget(app_window),
            }
        });
    });
    cx.default_global::<Overlays>()
        .entries
        .insert(app_window, Entry::Opening(task));
}

/// Ticks that read `app_window` through the production path; for tests.
#[cfg(feature = "test-support")]
pub fn ticks_for_test(app_window: AnyWindowHandle, cx: &App) -> Option<u64> {
    cx.try_global::<Overlays>()?.ticks.get(&app_window).copied()
}

/// Text rows the overlay last computed for `app_window`; for tests.
#[cfg(feature = "test-support")]
pub fn rows_for_test(app_window: AnyWindowHandle, cx: &App) -> Option<Vec<String>> {
    cx.try_global::<Overlays>()?.rows.get(&app_window).cloned()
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
    last_tick: Instant,
    ticks: u64,
    #[cfg(feature = "scene")]
    scene: Option<crate::model::SceneCounts>,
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
            last_tick: cx.background_executor().now(),
            ticks: 0,
            #[cfg(feature = "scene")]
            scene: None,
            _tick: tick,
        }
    }

    /// Returns false when the overlay has closed itself.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        #[cfg(feature = "scene")]
        let read_scene = self.ticks.is_multiple_of(SCENE_EVERY);
        let read = cx.update_window(self.app_window, |_, app_window, _| {
            (
                app_window.frame_duration_snapshot(),
                app_window.is_window_active(),
                #[cfg(feature = "scene")]
                read_scene.then(|| {
                    crate::model::SceneCounts::from(&gpui_benchkit::scene::SceneStats::from(
                        app_window.rendered_scene(),
                    ))
                }),
            )
        });
        let Ok(read) = read else {
            cx.default_global::<Overlays>().forget(self.app_window);
            window.remove_window();
            return false;
        };
        #[cfg(feature = "test-support")]
        {
            let ticks = &mut cx.default_global::<Overlays>().ticks;
            *ticks.entry(self.app_window).or_default() += 1;
        }
        self.ticks += 1;
        let now = cx.background_executor().now();
        let elapsed = now.saturating_duration_since(self.last_tick);
        self.last_tick = now;

        #[cfg(feature = "scene")]
        let (snapshot, scene) = {
            if read.2.is_some() {
                self.scene = read.2;
            }
            (read.0, self.scene.clone())
        };
        #[cfg(not(feature = "scene"))]
        let (snapshot, scene) = (read.0, None);
        let app_active = read.1;

        if let Some(frame) = self.diff.tick(snapshot, elapsed) {
            let rss = rss_bytes();
            if rss.is_none() {
                warn_rss_once();
            }
            self.model.push(Sample {
                frame,
                rss,
                allocs: Some(alloc_totals()),
                scene,
                app_active,
            });
            #[cfg(feature = "test-support")]
            {
                let rows = self.model.rows();
                cx.default_global::<Overlays>()
                    .rows
                    .insert(self.app_window, rows);
            }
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

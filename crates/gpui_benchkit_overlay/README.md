# gpui_benchkit_overlay

A dev-only floating window showing a [GPUI](https://github.com/zed-industries/gpui) app's live FPS, where frame time goes, scene counts and memory. Part of [gpui-benchkit](https://github.com/mhfen/gpui-benchkit).

The overlay is a separate small window. It reads the app window's profiler snapshots and redraws only itself, so it adds nothing to the measured scene and never makes the app redraw. It opens without taking focus. It is off in release builds unless the app opts in.

## Wire it in

```toml
[features]
dev-overlay = ["dep:gpui_benchkit_overlay"]

[dependencies]
gpui_benchkit_overlay = { version = "0.3", optional = true }
# With scene counts (see "Scene counts" below):
# gpui_benchkit_overlay = { version = "0.3", optional = true, features = ["scene"] }
```

Install the counting allocator to get allocation rows (a library can't declare a global allocator, so the app does):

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

`toggle` opens the overlay for `app_window`, or, once open, closes it. `is_open(app_window, cx)` reports which. The overlay window handles `ToggleFrameOverlay` too and closes itself. Run with `cargo run --features dev-overlay`.

## Rows

```text
FPS 58   p50 16.6   p99 24.1   max 31.0 ms
CPU draw 6.2 ms   wait + GPU + present 10.7 ms
quads 10,412  sprites 380  paths 0  batches 14
RSS 412 MB  +3.1 MB/min
allocs 9.3/frame  1.7 KB/frame (process)
```

- **FPS** is 1000 divided by the mean present interval, so GPU-only animation frames count. Without interval samples the row reads `redraws N/s` (dirty-to-present samples per second). `FPS 0 idle` means neither kind of sample arrived, and is a valid tick. Clicking the overlay makes the app window inactive; gpui then throttles it (by default to 30 Hz, via `WindowOptions::inactive_frame_interval`, which apps can change) and stops recording intervals. The first row reads `app inactive — click the app to resume frame stats` with `—` for the frame and CPU rows.
- **p50, p99, max** are present intervals. gpui records them only while the app window animates and is active, so an input-only app shows `—`. Clicking the overlay makes it the key window and blanks them until the app window is active again.
- **CPU draw** is the mean `Window::draw` duration.
- **wait + GPU + present** is mean dirty-to-present minus mean draw. It shows only when the tick has as many draws as dirty-to-present samples; otherwise the row shows `CPU draw` and `dirty-to-present` as two separate means. It includes the wait between invalidation and draw, so the row covers more than GPU time.
- **RSS** is process resident memory. The MB/min trend appears once the history spans 10 s. A failed read shows `—`.
- **allocs, bytes per frame** count every thread (`process`) and appear only when `CountingAlloc` is installed. The count includes the overlay's own allocations, made at 4 Hz.

The graph shows the per-tick present-interval max for the last 60 s, with a line at 16.7 ms.

## Scene counts

The `scene` feature adds the primitive and batch row. It compiles gpui with `bench-support` for the whole dev build, including the measured window, and pulls in criterion. It is off by default; without it the row is hidden and criterion stays out of the dependency tree.

## Limits

- On Wayland gpui can't place windows, so the overlay can open in an awkward spot or get tiled.
- The overlay reports no GPU memory and no input latency.
- macOS and Linux, Rust 1.100 or later.

## License

MIT OR Apache-2.0.

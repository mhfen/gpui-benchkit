use gpui::{
    div, AnyWindowHandle, AppContext as _, Context, FocusHandle, InteractiveElement as _,
    IntoElement, Render, Styled, TestAppContext, Window,
};
use std::time::Duration;

use gpui_benchkit_overlay::{
    is_open, rows_for_test, ticks_for_test, toggle, ToggleFrameOverlay, TICK,
};

// gpui main moved `advance_clock` onto `TestAppContext`; the nightly job sets `--cfg gpui_main`.
fn advance(cx: &mut TestAppContext, by: Duration) {
    #[cfg(gpui_main)]
    cx.advance_clock(by);
    #[cfg(not(gpui_main))]
    cx.executor().advance_clock(by);
}

struct Root;

impl Render for Root {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full()
    }
}

fn app_window(cx: &mut TestAppContext) -> AnyWindowHandle {
    *cx.add_window(|_, _| Root)
}

fn do_toggle(cx: &mut TestAppContext, w: AnyWindowHandle) {
    cx.update(|cx| toggle(w, cx));
    cx.run_until_parked();
}

#[gpui::test]
fn toggle_opens_then_closes(cx: &mut TestAppContext) {
    let w = app_window(cx);
    do_toggle(cx, w);
    assert!(cx.update(|cx| is_open(w, cx)));
    assert_eq!(cx.windows().len(), 2);
    do_toggle(cx, w);
    assert!(!cx.update(|cx| is_open(w, cx)));
    assert_eq!(cx.windows().len(), 1);
}

#[gpui::test]
fn double_toggle_never_two_overlays(cx: &mut TestAppContext) {
    let w = app_window(cx);
    cx.update(|cx| {
        toggle(w, cx);
        toggle(w, cx);
        toggle(w, cx);
    });
    cx.run_until_parked();
    assert!(cx.windows().len() <= 2, "{}", cx.windows().len());
    assert_eq!(cx.windows().len(), 2);
    assert!(cx.update(|cx| is_open(w, cx)));
}

#[gpui::test]
fn closes_with_app_window(cx: &mut TestAppContext) {
    let w = app_window(cx);
    do_toggle(cx, w);
    cx.update_window(w, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    advance(cx, TICK * 2);
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 0);
    assert!(!cx.update(|cx| is_open(w, cx)));
}

#[gpui::test]
fn toggle_for_gone_window_is_noop(cx: &mut TestAppContext) {
    let w = app_window(cx);
    cx.update_window(w, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    do_toggle(cx, w);
    assert_eq!(cx.windows().len(), 0);
    assert!(!cx.update(|cx| is_open(w, cx)));
}

#[gpui::test]
fn overlay_does_not_take_focus(cx: &mut TestAppContext) {
    let w = app_window(cx);
    cx.update_window(w, |_, window, _| window.activate_window())
        .unwrap();
    let before = cx.update(|cx| cx.active_window());
    do_toggle(cx, w);
    advance(cx, TICK);
    assert_eq!(cx.update(|cx| cx.active_window()), before);
    assert_eq!(before, Some(w));
}

#[gpui::test]
fn idle_app_not_redrawn(cx: &mut TestAppContext) {
    let w = app_window(cx);
    cx.update_window(w, |_, window, _| window.refresh())
        .unwrap();
    cx.run_until_parked();
    let count = |cx: &mut TestAppContext| {
        cx.update_window(w, |_, window, _| {
            window
                .frame_duration_snapshot()
                .draw_duration_histogram
                .len()
        })
        .unwrap()
    };
    let before = count(cx);
    assert!(before > 0, "test platform recorded no draws");
    do_toggle(cx, w);
    for _ in 0..8 {
        advance(cx, TICK);
        cx.run_until_parked();
    }
    assert_eq!(count(cx), before);
    let ticks = cx.update(|cx| ticks_for_test(w, cx)).unwrap_or(0);
    assert!(ticks >= 7, "overlay ticked {ticks} times");
}

#[gpui::test]
fn overlay_action_closes_it_and_toggle_reopens(cx: &mut TestAppContext) {
    let w = app_window(cx);
    do_toggle(cx, w);
    let overlay = cx
        .windows()
        .into_iter()
        .find(|h| *h != w)
        .expect("overlay window");
    cx.update_window(overlay, |_, window, _| window.refresh())
        .unwrap();
    cx.run_until_parked();
    cx.update_window(overlay, |_, window, cx| {
        window.dispatch_action(Box::new(ToggleFrameOverlay), cx)
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    do_toggle(cx, w);
    assert_eq!(cx.windows().len(), 2);
}

struct ActionRoot {
    focus: FocusHandle,
}

impl Render for ActionRoot {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &ToggleFrameOverlay, window, cx| {
                toggle(window.window_handle(), cx);
            }))
    }
}

#[gpui::test]
fn toggle_from_inside_app_window_action(cx: &mut TestAppContext) {
    let w: AnyWindowHandle = *cx.add_window(|window, cx| {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        ActionRoot { focus }
    });
    let dispatch = |cx: &mut TestAppContext| {
        cx.update_window(w, |_, window, cx| {
            window.dispatch_action(Box::new(ToggleFrameOverlay), cx)
        })
        .unwrap();
        cx.run_until_parked();
    };
    cx.update_window(w, |_, window, _| window.refresh())
        .unwrap();
    cx.run_until_parked();

    dispatch(cx);
    assert!(cx.update(|cx| is_open(w, cx)));
    assert_eq!(cx.windows().len(), 2);
    dispatch(cx);
    assert!(!cx.update(|cx| is_open(w, cx)));
    assert_eq!(cx.windows().len(), 1);
}

#[gpui::test]
fn inactive_app_window_is_flagged(cx: &mut TestAppContext) {
    let w = app_window(cx);
    cx.update_window(w, |_, window, _| window.activate_window())
        .unwrap();
    do_toggle(cx, w);
    // The first tick only sets the frame baseline.
    advance(cx, TICK);
    cx.run_until_parked();
    let first_row = |cx: &mut TestAppContext| {
        advance(cx, TICK);
        cx.run_until_parked();
        cx.update(|cx| rows_for_test(w, cx))
            .and_then(|rows| rows.into_iter().next())
            .expect("overlay rows")
    };
    assert!(!first_row(cx).starts_with("app inactive"));

    let overlay = cx.windows().into_iter().find(|h| *h != w).unwrap();
    cx.update_window(overlay, |_, window, _| window.activate_window())
        .unwrap();
    assert_eq!(
        first_row(cx),
        "app inactive — click the app to resume frame stats"
    );

    cx.update_window(w, |_, window, _| window.activate_window())
        .unwrap();
    assert!(!first_row(cx).starts_with("app inactive"));
}

//! Synthetic input for `bench_view` scenarios, and the accounting that proves it was handled.
//!
//! Latency here is work latency: from the start of `Window::dispatch_event` to the end of the
//! present of the frame that reflects it, in an unpaced headless loop. It is not display latency.

use gpui::{
    point, px, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    PlatformInput, Point, ScrollDelta, ScrollEvent, TouchPhase,
};

/// A mouse move with no button held.
pub fn mouse_move(at: Point<Pixels>) -> PlatformInput {
    PlatformInput::MouseMove(MouseMoveEvent {
        position: at,
        pressed_button: None,
        modifiers: Modifiers::default(),
    })
}

/// A left click: mouse down then mouse up at `at`.
pub fn click(at: Point<Pixels>) -> [PlatformInput; 2] {
    click_with(at, Modifiers::default())
}

/// A left click holding `modifiers` (e.g. shift for additive selection).
pub fn click_with(at: Point<Pixels>, modifiers: Modifiers) -> [PlatformInput; 2] {
    [
        PlatformInput::MouseDown(MouseDownEvent {
            button: MouseButton::Left,
            position: at,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        PlatformInput::MouseUp(MouseUpEvent {
            button: MouseButton::Left,
            position: at,
            modifiers,
            click_count: 1,
        }),
    ]
}

/// A left-button drag: down at `from`, `steps` moves with the button held ending at `to`, then up.
/// Queue it whole, or spread it over frames to model a slow drag. Panics if `steps` is 0.
pub fn drag(from: Point<Pixels>, to: Point<Pixels>, steps: u32) -> Vec<PlatformInput> {
    assert!(steps > 0, "input::drag: steps must be at least 1");
    let [down, up] = click_with(from, Modifiers::default());
    let up = match up {
        PlatformInput::MouseUp(e) => PlatformInput::MouseUp(MouseUpEvent { position: to, ..e }),
        other => other,
    };
    let lerp = |a: Pixels, b: Pixels, t: f32| px(f32::from(a) + (f32::from(b) - f32::from(a)) * t);
    let mut events = vec![down];
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        events.push(PlatformInput::MouseMove(MouseMoveEvent {
            position: point(lerp(from.x, to.x, t), lerp(from.y, to.y, t)),
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        }));
    }
    events.push(up);
    events
}

/// A vertical wheel scroll of `delta_y` pixels at `at`.
pub fn scroll(at: Point<Pixels>, delta_y: f32) -> PlatformInput {
    PlatformInput::Scroll(ScrollEvent {
        position: at,
        delta: ScrollDelta::Pixels(point(px(0.), px(delta_y))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        ..Default::default()
    })
}

/// Input dispatched and answered during the measured frames of one scenario.
///
/// `latency_ns` has one sample per frame that redrew because of input (gpui coalesces the events of
/// a frame into one sample); `dispatch_ns` has one per event.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InputStats {
    /// Fraction of input frames that must redraw; declared by `ScenarioSpec::inputs`.
    pub min_response: f32,
    /// Mouse moves dispatched.
    pub moves: u64,
    /// Mouse downs dispatched.
    pub downs: u64,
    /// Mouse ups dispatched.
    pub ups: u64,
    /// Scrolls dispatched.
    pub scrolls: u64,
    /// Events of any other kind dispatched.
    pub other: u64,
    /// Frames in which at least one event was dispatched.
    pub input_frames: u64,
    /// Dispatch start to present end, nanoseconds, one per responding frame.
    pub latency_ns: Vec<u64>,
    /// Wall time of each `dispatch_event` call (handlers only), nanoseconds.
    pub dispatch_ns: Vec<u64>,
}

impl InputStats {
    /// Empty stats that require `min_response` of input frames to redraw.
    pub fn new(min_response: f32) -> Self {
        Self {
            min_response,
            ..Self::default()
        }
    }

    /// Counts one dispatched event of `event`'s kind.
    pub fn count(&mut self, event: &PlatformInput) {
        let slot = match event {
            PlatformInput::MouseMove(_) => &mut self.moves,
            PlatformInput::MouseDown(_) => &mut self.downs,
            PlatformInput::MouseUp(_) => &mut self.ups,
            PlatformInput::Scroll(_) => &mut self.scrolls,
            _ => &mut self.other,
        };
        *slot += 1;
    }

    /// All events dispatched.
    pub fn dispatched(&self) -> u64 {
        self.moves + self.downs + self.ups + self.scrolls + self.other
    }

    /// Input frames that redrew.
    pub fn responded(&self) -> u64 {
        self.latency_ns.len() as u64
    }

    /// `Some(true)` when enough input frames redrew; `None` when no input was dispatched.
    pub fn response_ok(&self) -> Option<bool> {
        if self.input_frames == 0 {
            return None;
        }
        Some(self.responded() as f64 >= self.input_frames as f64 * f64::from(self.min_response))
    }

    /// Adds another invocation's measurements.
    pub fn merge(&mut self, other: &InputStats) {
        self.moves += other.moves;
        self.downs += other.downs;
        self.ups += other.ups;
        self.scrolls += other.scrolls;
        self.other += other.other;
        self.input_frames += other.input_frames;
        self.latency_ns.extend_from_slice(&other.latency_ns);
        self.dispatch_ns.extend_from_slice(&other.dispatch_ns);
    }

    /// Why the declared response was not proven, if it was not.
    pub fn unproven(&self) -> Option<String> {
        match self.response_ok() {
            None => Some("declared inputs but none were dispatched in measured frames".into()),
            Some(true) => None,
            Some(false) => Some(format!(
                "{} of {} input frames redrew, need {:.0}%; the events missed their target \
                 or the handlers did not invalidate",
                self.responded(),
                self.input_frames,
                self.min_response * 100.
            )),
        }
    }
}

/// Nearest-rank quantile (`q` in 0..=1) of `samples`; `None` when empty.
pub fn quantile(samples: &[u64], q: f64) -> Option<u64> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let rank = (q * sorted.len() as f64).ceil() as usize;
    Some(sorted[rank.clamp(1, sorted.len()) - 1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantile_is_nearest_rank() {
        let s: Vec<u64> = (1..=100).rev().collect();
        assert_eq!(quantile(&s, 0.5), Some(50));
        assert_eq!(quantile(&s, 0.99), Some(99));
        assert_eq!(quantile(&s, 1.0), Some(100));
        assert_eq!(quantile(&[7], 0.01), Some(7));
        assert_eq!(quantile(&[], 0.5), None);
    }

    #[test]
    fn drag_is_down_moves_up_with_button_held() {
        let ev = drag(point(px(0.), px(0.)), point(px(10.), px(20.)), 2);
        assert_eq!(ev.len(), 4);
        assert!(
            matches!(&ev[0], PlatformInput::MouseDown(d) if d.position == point(px(0.), px(0.)))
        );
        let PlatformInput::MouseMove(m) = &ev[1] else {
            panic!("{:?}", ev[1])
        };
        assert_eq!(
            (m.position, m.pressed_button),
            (point(px(5.), px(10.)), Some(MouseButton::Left))
        );
        assert!(
            matches!(&ev[2], PlatformInput::MouseMove(m) if m.position == point(px(10.), px(20.)))
        );
        assert!(
            matches!(&ev[3], PlatformInput::MouseUp(u) if u.position == point(px(10.), px(20.)))
        );
    }

    #[test]
    #[should_panic(expected = "steps")]
    fn drag_rejects_zero_steps() {
        let _ = drag(point(px(0.), px(0.)), point(px(1.), px(1.)), 0);
    }

    #[test]
    fn stats_count_by_kind_and_merge() {
        let mut a = InputStats::new(1.0);
        a.count(&mouse_move(point(px(1.), px(1.))));
        for e in click(point(px(1.), px(1.))) {
            a.count(&e);
        }
        a.count(&scroll(point(px(1.), px(1.)), 3.));
        a.input_frames = 3;
        a.latency_ns = vec![5, 6, 7];
        let mut b = InputStats::new(1.0);
        b.count(&mouse_move(point(px(2.), px(2.))));
        b.input_frames = 1;
        b.latency_ns = vec![9];
        a.merge(&b);
        assert_eq!(
            (a.moves, a.downs, a.ups, a.scrolls, a.dispatched()),
            (2, 1, 1, 1, 5)
        );
        assert_eq!(
            (a.input_frames, a.latency_ns.clone()),
            (4, vec![5, 6, 7, 9])
        );
    }

    #[test]
    fn response_proof_follows_declared_ratio() {
        let mut s = InputStats::new(0.75);
        assert_eq!(s.response_ok(), None);
        assert!(s.unproven().unwrap().contains("none were dispatched"));
        s.input_frames = 4;
        s.latency_ns = vec![1, 2, 3];
        assert_eq!(s.response_ok(), Some(true));
        s.latency_ns.pop();
        assert_eq!(s.response_ok(), Some(false));
        assert!(s.unproven().unwrap().contains("2 of 4"));
    }
}

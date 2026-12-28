use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Deterministic clock that only moves when `advance` is called, one frame at a time.
#[derive(Clone)]
pub struct VirtualClock {
    state: Rc<ClockState>,
}

struct ClockState {
    base: Instant,
    frame: Duration,
    frames: Cell<u64>,
}

impl VirtualClock {
    /// Clock ticking at `frame_hz` frames per second. Panics if `frame_hz` is zero.
    pub fn new(frame_hz: u32) -> Self {
        assert!(frame_hz > 0, "frame_hz must be non-zero");
        let hz = u64::from(frame_hz);
        let frame = Duration::from_nanos((1_000_000_000 + hz / 2) / hz);
        Self {
            state: Rc::new(ClockState {
                base: Instant::now(),
                frame,
                frames: Cell::new(0),
            }),
        }
    }

    /// Current virtual time.
    pub fn now(&self) -> Instant {
        let frames = u32::try_from(self.state.frames.get()).expect("frame count exceeds u32");
        self.state.base + self.state.frame * frames
    }

    /// Moves time forward one frame.
    pub fn advance(&self) {
        self.state.frames.set(self.state.frames.get() + 1);
    }

    /// Duration of one frame.
    pub fn frame(&self) -> Duration {
        self.state.frame
    }

    /// Frames advanced so far.
    pub fn frames(&self) -> u64 {
        self.state.frames.get()
    }

    /// Time source sharing this clock's state, for apps with `set_clock`-style injection.
    pub fn source(&self) -> Rc<dyn Fn() -> Instant> {
        let clock = self.clone();
        Rc::new(move || clock.now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn clock_advances_one_frame() {
        let c = VirtualClock::new(60);
        let t0 = c.now();
        c.advance();
        c.advance();
        c.advance();
        assert_eq!(c.now() - t0, Duration::from_nanos(16_666_667) * 3);
        assert_eq!(c.frames(), 3);
        assert_eq!(c.frame(), Duration::from_nanos(16_666_667));
    }

    #[test]
    fn clock_source_shares_state() {
        let c = VirtualClock::new(60);
        let s = c.source();
        c.advance();
        assert_eq!(s(), c.now());
        let c2 = c.clone();
        c2.advance();
        assert_eq!(c.frames(), 2);
        assert_eq!(s(), c.now());
    }

    #[test]
    #[should_panic]
    fn clock_rejects_zero_hz() {
        VirtualClock::new(0);
    }
}

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Accumulates wall time spent in work that must be excluded from measurements.
#[derive(Clone, Default)]
pub struct Excluded {
    total: Rc<Cell<Duration>>,
}

impl Excluded {
    /// Creates an accumulator with zero excluded time.
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs `f` and adds its wall time to the total.
    pub fn time<R>(&self, f: impl FnOnce() -> R) -> R {
        let start = Instant::now();
        let out = f();
        self.total.set(self.total.get() + start.elapsed());
        out
    }

    /// Wall time excluded so far.
    pub fn total(&self) -> Duration {
        self.total.get()
    }

    /// Clears the accumulated time.
    pub fn reset(&self) {
        self.total.set(Duration::ZERO);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn excluded_accumulates_and_returns_value() {
        let e = Excluded::new();
        let v = e.time(|| {
            std::thread::sleep(Duration::from_millis(2));
            7
        });
        assert_eq!(v, 7);
        assert!(e.total() >= Duration::from_millis(2));
        let shared = e.clone();
        shared.time(|| std::thread::sleep(Duration::from_millis(1)));
        assert!(e.total() >= Duration::from_millis(3));
        e.reset();
        assert_eq!(e.total(), Duration::ZERO);
    }
}

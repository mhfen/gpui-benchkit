use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckError {
    pub scenario: String,
    pub check: &'static str,
    pub detail: String,
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: check {} failed: {}",
            self.scenario, self.check, self.detail
        )
    }
}

impl std::error::Error for CheckError {}

pub fn at_least(actual: u64, target: u64, percent: u32) -> bool {
    u128::from(actual) * 100 >= u128::from(target) * u128::from(percent)
}

/// Runtime hint for gpui#1205: an entity that splits into many quads costs far more than it looks.
#[cfg(feature = "bench")]
pub fn quads_per_entity(
    stats: &crate::view::SceneStats,
    entities: u64,
    max: f32,
) -> Result<(), String> {
    let quads = stats.primitives.get("quads").copied().unwrap_or(0);
    let per_entity = quads as f32 / entities.max(1) as f32;
    if per_entity <= max {
        return Ok(());
    }
    Err(format!(
        "{quads} quads for {entities} entities ({per_entity:.2} per entity, max {max}); \
         borders or per-side colors split quads, see gpui#1205"
    ))
}

/// Update-push cadence: pushes per frame between the first and last push.
#[derive(Debug, Clone)]
pub struct Cadence {
    expected_per_frame: f32,
    tolerance: f32,
    last_tick: Option<u64>,
    first_frame: u64,
    last_frame: u64,
    pushes: u64,
    span: u64,
}

impl Cadence {
    pub fn new(expected_per_frame: f32, tolerance: f32) -> Self {
        Self {
            expected_per_frame,
            tolerance,
            last_tick: None,
            first_frame: 0,
            last_frame: 0,
            pushes: 0,
            span: 0,
        }
    }

    pub fn observe(&mut self, tick: u64, frame: u64) {
        if self.last_tick == Some(tick) {
            return;
        }
        if self.last_tick.is_none() {
            self.first_frame = frame;
        } else {
            self.pushes += 1;
        }
        self.last_tick = Some(tick);
        self.last_frame = frame;
        self.span = self.last_frame.saturating_sub(self.first_frame);
    }

    /// Pushes after the first.
    pub fn pushes(&self) -> u64 {
        self.pushes
    }

    /// Frames between the first and last push.
    pub fn span(&self) -> u64 {
        self.span
    }

    pub fn ratio(&self) -> Option<f32> {
        if self.pushes == 0 || self.span == 0 {
            return None;
        }
        Some(self.pushes as f32 / self.span as f32)
    }

    pub fn ok(&self) -> Option<bool> {
        let ratio = self.ratio()?;
        Some((ratio - self.expected_per_frame).abs() <= self.expected_per_frame * self.tolerance)
    }

    /// Sums pushes and spans; the gap between runs is never counted.
    pub fn merge(&mut self, other: &Cadence) {
        self.pushes += other.pushes;
        self.span += other.span;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(every: u64, pushes: u64, c: &mut Cadence) {
        for i in 0..pushes {
            c.observe(i + 1, i * every);
            for f in 1..every {
                c.observe(i + 1, i * every + f);
            }
        }
    }

    #[test]
    fn at_least_percent() {
        assert!(at_least(90, 100, 90));
        assert!(!at_least(89, 100, 90));
        assert!(at_least(u64::MAX, u64::MAX, 100));
    }

    #[test]
    fn cadence_needs_two_pushes_and_span() {
        let mut c = Cadence::new(1.0 / 6.0, 0.25);
        for f in 0..5 {
            c.observe(1, f);
        }
        assert_eq!(c.ratio(), None);
        assert_eq!(c.ok(), None);

        let mut c = Cadence::new(1.0 / 6.0, 0.25);
        run(6, 5, &mut c);
        assert_eq!(c.pushes(), 4);
        assert_eq!(c.span(), 24);
        assert_eq!(c.ratio(), Some(4.0 / 24.0));
    }

    #[test]
    fn cadence_tolerance() {
        let mut c = Cadence::new(1.0 / 6.0, 0.25);
        run(6, 5, &mut c);
        assert_eq!(c.ok(), Some(true));
        let mut c = Cadence::new(1.0 / 6.0, 0.25);
        run(4, 7, &mut c);
        assert_eq!(c.ok(), Some(false));
    }

    #[test]
    fn cadence_merge_sums_runs() {
        let mut a = Cadence::new(1.0 / 6.0, 0.25);
        run(6, 5, &mut a);
        let mut b = Cadence::new(1.0 / 6.0, 0.25);
        run(6, 5, &mut b);
        a.merge(&b);
        assert_eq!((a.pushes(), a.span()), (8, 48));
        assert_eq!(a.ratio(), Some(8.0 / 48.0));

        let mut slow = Cadence::new(1.0 / 6.0, 0.25);
        run(6, 5, &mut slow);
        let mut fast = Cadence::new(1.0 / 6.0, 0.25);
        run(2, 13, &mut fast);
        slow.merge(&fast);
        assert_eq!((slow.pushes(), slow.span()), (16, 48));
        let r = slow.ratio().unwrap();
        assert!(r > 1.0 / 6.0 && r < 0.5);
        assert_eq!(slow.ok(), Some(false));
    }

    #[test]
    fn check_error_display() {
        let e = CheckError {
            scenario: "demo-2000".into(),
            check: "at_least",
            detail: "only 10".into(),
        };
        assert_eq!(e.to_string(), "demo-2000: check at_least failed: only 10");
    }
}

use std::fmt;

/// A failed scenario check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckError {
    /// Scenario the check ran in.
    pub scenario: String,
    /// Name of the failed check.
    pub check: &'static str,
    /// Human-readable failure detail.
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

/// Whether `actual` reaches `percent` percent of `target`.
pub fn at_least(actual: u64, target: u64, percent: u32) -> bool {
    u128::from(actual) * 100 >= u128::from(target) * u128::from(percent)
}

/// Runtime hint for gpui#1205: an entity that splits into many quads costs far more than it looks.
#[cfg(feature = "scene")]
#[cfg_attr(docsrs, doc(cfg(feature = "scene")))]
pub fn quads_per_entity(
    stats: &crate::scene::SceneStats,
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

/// Fails when the scene needs more than `max` draw batches; batch count is what hurts integrated GPUs.
#[cfg(feature = "scene")]
#[cfg_attr(docsrs, doc(cfg(feature = "scene")))]
pub fn batches_at_most(stats: &crate::scene::SceneStats, max: u64) -> Result<(), String> {
    if stats.batches <= max {
        return Ok(());
    }
    let kinds: Vec<String> = stats
        .batches_by_kind
        .iter()
        .map(|(kind, n)| format!("{kind} {n}"))
        .collect();
    Err(format!(
        "{} batches, max {max} ({}); interleaving primitive kinds or atlas textures in paint order splits batches",
        stats.batches,
        kinds.join(", ")
    ))
}

/// Update-push cadence: pushes per frame, measured over the intervals between pushes.
///
/// The first tick is only a baseline. A verdict needs `min_pushes()` intervals so that the
/// whole-frame quantization error (at most one frame per span) stays inside the tolerance.
#[derive(Debug, Clone)]
pub struct Cadence {
    expected_per_frame: f32,
    tolerance: f32,
    last_tick: Option<u64>,
    last_push: Option<u64>,
    pushes: u64,
    span: u64,
}

impl Cadence {
    /// Expects `expected_per_frame` pushes per frame within a relative `tolerance`.
    pub fn new(expected_per_frame: f32, tolerance: f32) -> Self {
        Self {
            expected_per_frame,
            tolerance,
            last_tick: None,
            last_push: None,
            pushes: 0,
            span: 0,
        }
    }

    /// Feeds the app's update tick as seen on a measured `frame`.
    pub fn observe(&mut self, tick: u64, frame: u64) {
        match self.last_tick.replace(tick) {
            None => return,
            Some(previous) if previous == tick => return,
            Some(_) => {}
        }
        if let Some(previous) = self.last_push.replace(frame) {
            self.pushes += 1;
            self.span += frame.saturating_sub(previous);
        }
    }

    /// Declared pushes per frame.
    pub fn expected_per_frame(&self) -> f32 {
        self.expected_per_frame
    }

    /// Declared relative tolerance.
    pub fn tolerance(&self) -> f32 {
        self.tolerance
    }

    /// Push intervals needed before `ok` gives a verdict: `ceil(1 / tolerance)`.
    pub fn min_pushes(&self) -> u64 {
        // The epsilon keeps f32 noise (1 / 0.1f32 is 9.99999985) from rounding to a worse bound.
        (1.0 / f64::from(self.tolerance) - 1e-6).ceil().max(1.0) as u64
    }

    /// Push intervals observed.
    pub fn pushes(&self) -> u64 {
        self.pushes
    }

    /// Frames covered by those intervals.
    pub fn span(&self) -> u64 {
        self.span
    }

    /// Observed pushes per frame; `None` before any interval.
    pub fn ratio(&self) -> Option<f64> {
        if self.pushes == 0 || self.span == 0 {
            return None;
        }
        Some(self.pushes as f64 / self.span as f64)
    }

    /// `None` until `min_pushes()` intervals were seen.
    pub fn ok(&self) -> Option<bool> {
        if self.pushes < self.min_pushes() {
            return None;
        }
        let expected = f64::from(self.expected_per_frame);
        let ratio = self.ratio()?;
        Some((ratio - expected).abs() <= expected * f64::from(self.tolerance))
    }

    /// Sums intervals and spans; the gap between runs is never counted.
    pub fn merge(&mut self, other: &Cadence) {
        self.pushes += other.pushes;
        self.span += other.span;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ticks change every `every` frames, starting with the baseline at frame 0.
    fn run(every: u64, frames: u64, c: &mut Cadence) {
        for f in 0..frames {
            c.observe(f / every + 1, f);
        }
    }

    #[test]
    fn at_least_percent() {
        assert!(at_least(90, 100, 90));
        assert!(!at_least(89, 100, 90));
        assert!(at_least(u64::MAX, u64::MAX, 100));
    }

    #[test]
    fn first_tick_is_baseline_only() {
        let mut c = Cadence::new(1.0 / 6.0, 0.25);
        c.observe(1, 0);
        assert_eq!((c.pushes(), c.span()), (0, 0));
        // One frame, one tick change: the criterion calibration case gives no verdict.
        c.observe(2, 1);
        assert_eq!((c.pushes(), c.span()), (0, 0));
        assert_eq!((c.ratio(), c.ok()), (None, None));
    }

    #[test]
    fn min_pushes_is_inverse_tolerance() {
        for (tol, want) in [(0.25, 4), (0.1, 10), (0.2, 5), (0.3, 4), (1.0, 1)] {
            assert_eq!(Cadence::new(1.0, tol).min_pushes(), want, "{tol}");
        }
    }

    #[test]
    fn run_starting_mid_interval_reads_exact() {
        let mut c = Cadence::new(1.0 / 6.0, 0.25);
        // Baseline at frame 0, first push at frame 2, then every 6 frames.
        for f in 0..40u64 {
            c.observe(if f < 2 { 1 } else { (f - 2) / 6 + 2 }, f);
        }
        assert_eq!(c.ratio(), Some(1.0 / 6.0));
        assert_eq!(c.ok(), Some(true));
    }

    #[test]
    fn no_verdict_before_min_pushes() {
        let mut c = Cadence::new(1.0 / 6.0, 0.25);
        run(6, 6 * 4, &mut c);
        assert_eq!(c.pushes(), 2);
        assert_eq!(c.ok(), None);
    }

    #[test]
    fn cadence_tolerance() {
        let mut c = Cadence::new(1.0 / 6.0, 0.25);
        run(6, 6 * 7, &mut c);
        assert_eq!(c.pushes(), 5);
        assert_eq!(c.ok(), Some(true));
        let mut c = Cadence::new(1.0 / 6.0, 0.25);
        run(4, 4 * 8, &mut c);
        assert_eq!(c.ok(), Some(false));
    }

    #[test]
    fn cadence_merge_sums_runs() {
        let mut a = Cadence::new(1.0 / 6.0, 0.25);
        run(6, 6 * 7, &mut a);
        let mut b = Cadence::new(1.0 / 6.0, 0.25);
        run(6, 6 * 7, &mut b);
        a.merge(&b);
        assert_eq!((a.pushes(), a.span()), (10, 60));
        assert_eq!(a.ratio(), Some(10.0 / 60.0));

        let mut slow = Cadence::new(1.0 / 6.0, 0.25);
        run(6, 6 * 7, &mut slow);
        let mut fast = Cadence::new(1.0 / 6.0, 0.25);
        run(2, 2 * 21, &mut fast);
        slow.merge(&fast);
        assert_eq!((slow.pushes(), slow.span()), (24, 68));
        assert_eq!(slow.ok(), Some(false));
    }

    #[test]
    fn observing_after_merge_keeps_the_span() {
        let mut a = Cadence::new(1.0 / 6.0, 0.25);
        run(6, 6 * 7, &mut a);
        let mut b = Cadence::new(1.0 / 6.0, 0.25);
        run(6, 6 * 7, &mut b);
        a.merge(&b);
        let (pushes, span) = (a.pushes(), a.span());
        a.observe(100, 41);
        a.observe(101, 47);
        assert_eq!((a.pushes(), a.span()), (pushes + 2, span + 11));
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

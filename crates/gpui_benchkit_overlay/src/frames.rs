//! Per-tick frame statistics from gpui profiler snapshots.

use std::time::Duration;

use gpui::profiler::FrameDurationSnapshot;

/// Frame-interval percentiles in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Percentiles {
    /// Median.
    pub p50: f64,
    /// 99th percentile.
    pub p99: f64,
    /// Slowest sample.
    pub max: f64,
}

/// Frame statistics for one tick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameTick {
    /// Dirty-to-present samples: frames that were drawn and presented.
    pub presented: u64,
    /// Present-interval samples: frames presented while animating, drawn or not.
    pub intervals: u64,
    /// Real time the tick covers.
    pub elapsed: Duration,
    /// Frames per second from the mean present interval; `None` without intervals.
    pub fps: Option<f64>,
    /// Dirty-to-present samples per second, the fallback when there are no intervals.
    pub redraw_rate: Option<f64>,
    /// Present-interval percentiles; `None` without interval samples.
    pub interval_ms: Option<Percentiles>,
    /// Mean `Window::draw` duration.
    pub cpu_draw_ms: Option<f64>,
    /// Mean dirty-to-present duration.
    pub dirty_to_present_ms: Option<f64>,
    /// Mean dirty-to-present minus mean draw, clamped at 0; `None` unless every draw was presented.
    pub after_draw_ms: Option<f64>,
}

impl FrameTick {
    /// True when neither interval nor dirty-to-present samples were recorded.
    pub fn is_idle(&self) -> bool {
        self.presented == 0 && self.intervals == 0
    }

    /// Frames in the tick: the larger of the two sample counts.
    pub fn frames(&self) -> u64 {
        self.presented.max(self.intervals)
    }
}

/// Diffs successive profiler snapshots into per-tick stats.
#[derive(Default)]
pub struct FrameDiff {
    prev: Option<FrameDurationSnapshot>,
}

impl FrameDiff {
    /// Creates a differ with no baseline.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns stats for samples added since the previous call, `tick` being the real time between them.
    ///
    /// `None` on the first call and after a counter reset, which becomes the new baseline.
    pub fn tick(&mut self, now: FrameDurationSnapshot, tick: Duration) -> Option<FrameTick> {
        let prev = self.prev.replace(now.clone())?;
        compute(&now, &prev, tick)
    }
}

const NS_PER_MS: f64 = 1_000_000.0;
const MIN_ELAPSED: Duration = Duration::from_millis(1);

// Histogram<u64> is never named: hdrhistogram is a dev-dependency only.
macro_rules! delta {
    ($now:expr, $prev:expr) => {{
        if $now.len() < $prev.len() {
            return None;
        }
        let mut d = $now.clone();
        d.subtract(&$prev).ok()?;
        d
    }};
}

fn compute(
    now: &FrameDurationSnapshot,
    prev: &FrameDurationSnapshot,
    tick: Duration,
) -> Option<FrameTick> {
    let d2p = delta!(
        now.dirty_to_present_histogram,
        prev.dirty_to_present_histogram
    );
    let draw = delta!(now.draw_duration_histogram, prev.draw_duration_histogram);
    let interval = delta!(
        now.present_interval_histogram,
        prev.present_interval_histogram
    );

    let cpu_draw_ms = (!draw.is_empty()).then(|| draw.mean() / NS_PER_MS);
    let d2p_ms = (!d2p.is_empty()).then(|| d2p.mean() / NS_PER_MS);
    // Throttled and GPU-only frames break the draw/present pairing, so the split needs equal counts.
    let after_draw_ms = (draw.len() == d2p.len())
        .then(|| d2p_ms.zip(cpu_draw_ms).map(|(d, c)| (d - c).max(0.0)))
        .flatten();
    let interval_ms = (!interval.is_empty()).then(|| Percentiles {
        p50: interval.value_at_quantile(0.5) as f64 / NS_PER_MS,
        p99: interval.value_at_quantile(0.99) as f64 / NS_PER_MS,
        max: interval.max() as f64 / NS_PER_MS,
    });
    let presented = d2p.len();
    Some(FrameTick {
        presented,
        intervals: interval.len(),
        elapsed: tick,
        fps: (!interval.is_empty()).then(|| 1000.0 * NS_PER_MS / interval.mean()),
        redraw_rate: (presented > 0 && tick >= MIN_ELAPSED)
            .then(|| presented as f64 / tick.as_secs_f64()),
        interval_ms,
        cpu_draw_ms,
        dirty_to_present_ms: d2p_ms,
        after_draw_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hdrhistogram::Histogram;

    const TICK: Duration = Duration::from_millis(250);

    fn ms(v: f64) -> u64 {
        (v * NS_PER_MS) as u64
    }

    fn hist(samples: &[(f64, u64)]) -> Histogram<u64> {
        let mut h = Histogram::<u64>::new(3).unwrap();
        for &(v, n) in samples {
            h.record_n(ms(v), n).unwrap();
        }
        h
    }

    fn snap(
        d2p: &[(f64, u64)],
        draw: &[(f64, u64)],
        interval: &[(f64, u64)],
    ) -> FrameDurationSnapshot {
        FrameDurationSnapshot {
            dirty_to_present_histogram: hist(d2p),
            draw_duration_histogram: hist(draw),
            present_interval_histogram: hist(interval),
            by_refresh_interval: Vec::new(),
        }
    }

    #[test]
    fn first_tick_is_none() {
        assert_eq!(
            FrameDiff::new().tick(snap(&[(1.0, 3)], &[], &[]), TICK),
            None
        );
    }

    #[test]
    fn tick_uses_only_new_samples() {
        let mut d = FrameDiff::new();
        d.tick(snap(&[(5.0, 10)], &[(5.0, 10)], &[(16.6, 9)]), TICK);
        let t = d
            .tick(
                snap(
                    &[(5.0, 10), (12.0, 15)],
                    &[(5.0, 10), (8.0, 15)],
                    &[(16.6, 9), (16.6, 14)],
                ),
                TICK,
            )
            .unwrap();
        assert_eq!(t.presented, 15);
        assert!((t.fps.unwrap() - 1000.0 / 16.6).abs() < 0.2);
        assert!((t.cpu_draw_ms.unwrap() - 8.0).abs() < 0.1);
        assert!((t.after_draw_ms.unwrap() - 4.0).abs() < 0.1);
        assert!((t.interval_ms.unwrap().p50 - 16.6).abs() < 0.1);
    }

    #[test]
    fn idle_tick() {
        let mut d = FrameDiff::new();
        let s = snap(&[(5.0, 10)], &[(5.0, 10)], &[(16.6, 9)]);
        d.tick(s.clone(), TICK);
        let t = d.tick(s, TICK).unwrap();
        assert!(t.is_idle());
        assert_eq!((t.fps, t.redraw_rate), (None, None));
        assert_eq!(
            (t.interval_ms, t.cpu_draw_ms, t.after_draw_ms),
            (None, None, None)
        );
    }

    #[test]
    fn presents_without_intervals() {
        let mut d = FrameDiff::new();
        d.tick(snap(&[], &[], &[]), TICK);
        let t = d.tick(snap(&[(10.0, 3)], &[(4.0, 3)], &[]), TICK).unwrap();
        assert_eq!(t.fps, None);
        assert_eq!(t.redraw_rate, Some(12.0));
        assert_eq!(t.interval_ms, None);
    }

    #[test]
    fn after_draw_never_negative() {
        let mut d = FrameDiff::new();
        d.tick(snap(&[], &[], &[]), TICK);
        let t = d.tick(snap(&[(7.0, 4)], &[(9.0, 4)], &[]), TICK).unwrap();
        assert_eq!(t.after_draw_ms, Some(0.0));
    }

    #[test]
    fn reset_counts_restart() {
        let mut d = FrameDiff::new();
        d.tick(snap(&[(5.0, 10)], &[(5.0, 10)], &[]), TICK);
        assert_eq!(d.tick(snap(&[(5.0, 2)], &[(5.0, 2)], &[]), TICK), None);
        let t = d.tick(snap(&[(5.0, 5)], &[(5.0, 5)], &[]), TICK).unwrap();
        assert_eq!(t.presented, 3);
    }

    #[test]
    fn redraw_rate_uses_real_elapsed_time() {
        let mut d = FrameDiff::new();
        d.tick(snap(&[], &[], &[]), TICK);
        let t = d
            .tick(
                snap(&[(10.0, 30)], &[(4.0, 30)], &[]),
                Duration::from_millis(500),
            )
            .unwrap();
        assert_eq!(t.redraw_rate, Some(60.0));
        assert_eq!(t.elapsed, Duration::from_millis(500));
    }

    #[test]
    fn zero_elapsed_gives_no_redraw_rate() {
        let mut d = FrameDiff::new();
        d.tick(snap(&[], &[], &[]), TICK);
        let t = d
            .tick(snap(&[(10.0, 3)], &[(4.0, 3)], &[]), Duration::ZERO)
            .unwrap();
        assert_eq!(t.presented, 3);
        assert_eq!(t.redraw_rate, None);
    }

    #[test]
    fn gpu_only_animation_has_fps_from_intervals() {
        let mut d = FrameDiff::new();
        d.tick(snap(&[], &[], &[]), TICK);
        let t = d.tick(snap(&[], &[], &[(16.0, 15)]), TICK).unwrap();
        assert!(!t.is_idle());
        assert_eq!((t.presented, t.intervals, t.frames()), (0, 15, 15));
        assert!((t.fps.unwrap() - 62.5).abs() < 0.1);
        assert!(t.interval_ms.is_some());
    }

    #[test]
    fn split_needs_matching_draw_and_present_counts() {
        let mut d = FrameDiff::new();
        d.tick(snap(&[], &[], &[]), TICK);
        let t = d
            .tick(snap(&[(10.0, 1)], &[(4.0, 1), (20.0, 1)], &[]), TICK)
            .unwrap();
        assert_eq!(t.after_draw_ms, None);
        assert!((t.dirty_to_present_ms.unwrap() - 10.0).abs() < 0.1);
        assert!((t.cpu_draw_ms.unwrap() - 12.0).abs() < 0.1);
    }
}

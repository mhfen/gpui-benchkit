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
    /// Frames presented during the tick.
    pub presented: u64,
    /// Real time the tick covers.
    pub elapsed: Duration,
    /// Presented frames per second; `None` when the tick is too short to divide by.
    pub fps: Option<f64>,
    /// Present-interval percentiles; `None` without interval samples.
    pub interval_ms: Option<Percentiles>,
    /// Mean `Window::draw` duration.
    pub cpu_draw_ms: Option<f64>,
    /// Mean dirty-to-present minus mean draw, clamped at 0.
    pub after_draw_ms: Option<f64>,
}

impl FrameTick {
    /// True when no frame was presented.
    pub fn is_idle(&self) -> bool {
        self.presented == 0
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
    let after_draw_ms = d2p_ms.zip(cpu_draw_ms).map(|(d, c)| (d - c).max(0.0));
    let interval_ms = (!interval.is_empty()).then(|| Percentiles {
        p50: interval.value_at_quantile(0.5) as f64 / NS_PER_MS,
        p99: interval.value_at_quantile(0.99) as f64 / NS_PER_MS,
        max: interval.max() as f64 / NS_PER_MS,
    });
    let presented = d2p.len();
    Some(FrameTick {
        presented,
        elapsed: tick,
        fps: (tick >= MIN_ELAPSED).then(|| presented as f64 / tick.as_secs_f64()),
        interval_ms,
        cpu_draw_ms,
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
        assert_eq!(t.fps, Some(60.0));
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
        assert_eq!(t.fps, Some(0.0));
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
        assert_eq!(t.fps, Some(12.0));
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
    fn fps_uses_real_elapsed_time() {
        let mut d = FrameDiff::new();
        d.tick(snap(&[], &[], &[]), TICK);
        let t = d
            .tick(
                snap(&[(10.0, 30)], &[(4.0, 30)], &[]),
                Duration::from_millis(500),
            )
            .unwrap();
        assert_eq!(t.fps, Some(60.0));
        assert_eq!(t.elapsed, Duration::from_millis(500));
    }

    #[test]
    fn zero_elapsed_gives_no_fps() {
        let mut d = FrameDiff::new();
        d.tick(snap(&[], &[], &[]), TICK);
        let t = d
            .tick(snap(&[(10.0, 3)], &[(4.0, 3)], &[]), Duration::ZERO)
            .unwrap();
        assert_eq!(t.presented, 3);
        assert_eq!(t.fps, None);
    }
}

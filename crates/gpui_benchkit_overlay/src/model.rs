//! Rolling sample history and the overlay's text rows.

use std::collections::VecDeque;
use std::time::Duration;

use crate::frames::FrameTick;
use crate::memory::AllocTotals;

/// Time between samples.
pub const TICK: Duration = Duration::from_millis(250);
/// Samples kept (60 s).
pub const HISTORY: usize = 240;
/// Frame budget at 60 Hz, in milliseconds.
pub const BUDGET_MS: f64 = 16.7;

/// History span required before the RSS trend shows; startup churn swings it wildly.
pub const TREND_MIN: Duration = Duration::from_secs(10);

/// First row while the app window is inactive.
const INACTIVE_ROW: &str = "app inactive — gpui caps it at 30 Hz; click the app";

const MIB: f64 = 1024.0 * 1024.0;

/// Primitive counts of the app's last scene.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SceneCounts {
    /// Count per primitive kind.
    pub primitives: Vec<(&'static str, u64)>,
    /// Draw batches.
    pub batches: u64,
}

#[cfg(feature = "scene")]
impl From<&gpui_benchkit::scene::SceneStats> for SceneCounts {
    fn from(s: &gpui_benchkit::scene::SceneStats) -> Self {
        Self {
            primitives: s.primitives.iter().map(|(k, v)| (*k, *v)).collect(),
            batches: s.batches,
        }
    }
}

impl SceneCounts {
    fn count(&self, kinds: &[&str]) -> u64 {
        self.primitives
            .iter()
            .filter(|(k, _)| kinds.contains(k))
            .map(|(_, v)| v)
            .sum()
    }
}

/// One overlay tick.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// Frame statistics for the tick.
    pub frame: FrameTick,
    /// Resident set size in bytes, if readable.
    pub rss: Option<u64>,
    /// Cumulative allocation totals, if sampled.
    pub allocs: Option<AllocTotals>,
    /// Scene counts, if collected.
    pub scene: Option<SceneCounts>,
    /// Whether the app window was active; gpui throttles and under-records it otherwise.
    pub app_active: bool,
}

/// Ring of recent samples plus allocation bookkeeping.
#[derive(Default)]
pub struct OverlayModel {
    samples: VecDeque<Sample>,
    alloc_baseline: Option<AllocTotals>,
    allocator_seen: bool,
    // Per-frame (count, bytes) of the latest sample; `None` until computable.
    alloc_per_frame: Option<(f64, f64)>,
}

impl OverlayModel {
    /// Empty model.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a sample, evicting the oldest beyond [`HISTORY`].
    pub fn push(&mut self, s: Sample) {
        self.alloc_per_frame = None;
        if let Some(totals) = s.allocs {
            if totals != AllocTotals::default() {
                self.allocator_seen = true;
            }
            if let Some(base) = self.alloc_baseline {
                // gpui drops throttled frames' samples while inactive, so frames undercount.
                if s.app_active && s.frame.frames() > 0 {
                    let n = s.frame.frames() as f64;
                    let count = totals.count.saturating_sub(base.count) as f64;
                    let bytes = totals.bytes.saturating_sub(base.bytes) as f64;
                    self.alloc_per_frame = Some((count / n, bytes / n));
                }
            }
            self.alloc_baseline = Some(totals);
        }
        if self.samples.len() == HISTORY {
            self.samples.pop_front();
        }
        self.samples.push_back(s);
    }

    /// Per-tick interval max in ms, oldest first.
    pub fn graph(&self) -> Vec<Option<f64>> {
        self.samples
            .iter()
            .map(|s| {
                s.app_active
                    .then_some(s.frame.interval_ms)
                    .flatten()
                    .map(|p| p.max)
            })
            .collect()
    }

    /// RSS growth in MiB per minute across the history; `None` under two RSS samples or [`TREND_MIN`] of history.
    pub fn rss_trend(&self) -> Option<f64> {
        let mut readings = self
            .samples
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.rss.map(|r| (i, r)));
        let (first_i, first) = readings.next()?;
        let (last_i, last) = readings.next_back()?;
        let elapsed: Duration = self
            .samples
            .iter()
            .skip(first_i + 1)
            .take(last_i - first_i)
            .map(|s| s.frame.elapsed)
            .sum();
        if elapsed < TREND_MIN {
            return None;
        }
        let minutes = elapsed.as_secs_f64() / 60.0;
        Some((last as f64 - first as f64) / MIB / minutes)
    }

    /// Text rows for the latest sample; empty before the first push.
    pub fn rows(&self) -> Vec<String> {
        let Some(latest) = self.samples.back() else {
            return Vec::new();
        };
        let f = &latest.frame;
        let mut rows = Vec::new();

        if !latest.app_active {
            rows.push(INACTIVE_ROW.to_string());
            rows.push(frame_split_row(None, None, None));
            self.push_tail_rows(latest, &mut rows);
            return rows;
        }

        let (p50, p99, max) = match f.interval_ms {
            Some(p) => (ms(Some(p.p50)), ms(Some(p.p99)), ms(Some(p.max))),
            None => (ms(None), ms(None), ms(None)),
        };
        let head = match (f.fps, f.redraw_rate) {
            _ if f.is_idle() => "FPS 0 idle".to_string(),
            (Some(fps), _) => format!("FPS {fps:.0}"),
            (None, Some(rate)) => format!("redraws {rate:.0}/s"),
            (None, None) => "FPS —".to_string(),
        };
        if f.is_idle() {
            rows.push(head);
        } else {
            rows.push(format!("{head}   p50 {p50}   p99 {p99}   max {max} ms"));
        }

        rows.push(frame_split_row(
            f.cpu_draw_ms,
            f.after_draw_ms,
            f.dirty_to_present_ms,
        ));

        self.push_tail_rows(latest, &mut rows);
        rows
    }

    fn push_tail_rows(&self, latest: &Sample, rows: &mut Vec<String>) {
        if let Some(scene) = &latest.scene {
            rows.push(format!(
                "quads {}  sprites {}  paths {}  batches {}",
                thousands(scene.count(&["quads"])),
                thousands(scene.count(&[
                    "monochrome_sprites",
                    "subpixel_sprites",
                    "polychrome_sprites"
                ])),
                thousands(scene.count(&["paths"])),
                thousands(scene.batches),
            ));
        }

        rows.push(match latest.rss {
            None => "RSS —".to_string(),
            Some(rss) => {
                let base = format!("RSS {} MB", thousands((rss as f64 / MIB).round() as u64));
                match self.rss_trend() {
                    Some(t) => format!("{base}  {t:+.1} MB/min"),
                    None => base,
                }
            }
        });

        if self.allocator_seen {
            rows.push(match self.alloc_per_frame {
                Some((count, bytes)) => {
                    format!("allocs {count:.1}/frame  {}/frame (process)", size(bytes))
                }
                None => "allocs —/frame (process)".to_string(),
            });
        }
    }
}

fn frame_split_row(cpu: Option<f64>, after_draw: Option<f64>, d2p: Option<f64>) -> String {
    match (after_draw, cpu, d2p) {
        (None, None, None) | (Some(_), _, _) => format!(
            "CPU draw {}   wait + GPU + present {}",
            ms_unit(cpu),
            ms_unit(after_draw)
        ),
        (None, cpu, d2p) => format!(
            "CPU draw {}   dirty-to-present {}",
            ms_unit(cpu),
            ms_unit(d2p)
        ),
    }
}

fn ms(v: Option<f64>) -> String {
    v.map_or("—".to_string(), |v| format!("{v:.1}"))
}

fn ms_unit(v: Option<f64>) -> String {
    v.map_or("—".to_string(), |v| format!("{v:.1} ms"))
}

fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn size(bytes: f64) -> String {
    if bytes < 1024.0 {
        format!("{bytes:.1} B")
    } else if bytes < MIB {
        format!("{:.1} KB", bytes / 1024.0)
    } else {
        format!("{:.1} MB", bytes / MIB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frames::Percentiles;

    fn tick(presented: u64) -> FrameTick {
        FrameTick {
            presented,
            intervals: presented,
            elapsed: TICK,
            fps: (presented > 0).then_some(presented as f64 * 4.0),
            redraw_rate: None,
            interval_ms: Some(Percentiles {
                p50: 16.6,
                p99: 24.1,
                max: 31.0,
            }),
            cpu_draw_ms: Some(6.2),
            dirty_to_present_ms: Some(16.9),
            after_draw_ms: Some(10.7),
        }
    }

    fn sample(frame: FrameTick) -> Sample {
        Sample {
            frame,
            rss: None,
            allocs: None,
            scene: None,
            app_active: true,
        }
    }

    fn with_allocs(presented: u64, count: u64, bytes: u64) -> Sample {
        Sample {
            allocs: Some(AllocTotals { count, bytes }),
            ..sample(tick(presented))
        }
    }

    fn scene() -> SceneCounts {
        SceneCounts {
            primitives: vec![
                ("quads", 10_412),
                ("paths", 0),
                ("monochrome_sprites", 300),
                ("subpixel_sprites", 30),
                ("polychrome_sprites", 50),
                ("shadows", 7),
            ],
            batches: 14,
        }
    }

    #[test]
    fn rows_match_layout() {
        let mut m = OverlayModel::new();
        let mut frame = tick(58);
        frame.fps = Some(58.0);
        m.push(Sample {
            frame,
            rss: Some(412 * 1024 * 1024),
            allocs: None,
            scene: Some(scene()),
            app_active: true,
        });
        assert_eq!(
            m.rows(),
            vec![
                "FPS 58   p50 16.6   p99 24.1   max 31.0 ms",
                "CPU draw 6.2 ms   wait + GPU + present 10.7 ms",
                "quads 10,412  sprites 380  paths 0  batches 14",
                "RSS 412 MB",
            ]
        );
    }

    #[test]
    fn idle_shows_idle_and_dashes() {
        let mut m = OverlayModel::new();
        m.push(sample(FrameTick {
            presented: 0,
            intervals: 0,
            elapsed: TICK,
            fps: None,
            redraw_rate: None,
            interval_ms: None,
            cpu_draw_ms: None,
            dirty_to_present_ms: None,
            after_draw_ms: None,
        }));
        let rows = m.rows();
        assert_eq!(rows[0], "FPS 0 idle");
        assert_eq!(rows[1], "CPU draw —   wait + GPU + present —");
        assert_eq!(rows[2], "RSS —");
    }

    #[test]
    fn missing_interval_prints_dashes() {
        let mut m = OverlayModel::new();
        let mut f = tick(2);
        f.fps = Some(8.0);
        f.interval_ms = None;
        m.push(sample(f));
        assert_eq!(m.rows()[0], "FPS 8   p50 —   p99 —   max — ms");
    }

    #[test]
    fn animation_without_dirty_to_present_shows_fps_and_percentiles() {
        let mut m = OverlayModel::new();
        let mut f = tick(0);
        f.intervals = 15;
        f.fps = Some(62.5);
        f.cpu_draw_ms = None;
        f.dirty_to_present_ms = None;
        f.after_draw_ms = None;
        m.push(sample(f));
        assert_eq!(m.rows()[0], "FPS 62   p50 16.6   p99 24.1   max 31.0 ms");
        assert_eq!(m.rows()[1], "CPU draw —   wait + GPU + present —");
    }

    #[test]
    fn redraws_per_second_when_no_intervals() {
        let mut m = OverlayModel::new();
        let mut f = tick(3);
        f.intervals = 0;
        f.fps = None;
        f.interval_ms = None;
        f.redraw_rate = Some(3.0);
        m.push(sample(f));
        assert_eq!(m.rows()[0], "redraws 3/s   p50 —   p99 —   max — ms");
    }

    #[test]
    fn unmatched_draw_and_present_counts_show_separate_means() {
        let mut m = OverlayModel::new();
        let mut f = tick(1);
        f.cpu_draw_ms = Some(12.0);
        f.dirty_to_present_ms = Some(10.0);
        f.after_draw_ms = None;
        m.push(sample(f));
        assert_eq!(m.rows()[1], "CPU draw 12.0 ms   dirty-to-present 10.0 ms");
    }

    #[test]
    fn allocs_divide_by_the_larger_sample_count() {
        let mut m = OverlayModel::new();
        let with = |presented, intervals, count| {
            let mut f = tick(presented);
            f.intervals = intervals;
            Sample {
                frame: f,
                allocs: Some(AllocTotals {
                    count,
                    bytes: count * 100,
                }),
                ..sample(f)
            }
        };
        m.push(with(0, 10, 1_000));
        m.push(with(0, 10, 1_100));
        assert_eq!(
            m.rows().last().unwrap(),
            "allocs 10.0/frame  1000.0 B/frame (process)"
        );
    }

    #[test]
    fn allocs_per_frame_divides_by_presented() {
        let mut m = OverlayModel::new();
        m.push(with_allocs(10, 1_000, 100_000));
        assert_eq!(m.rows().last().unwrap(), "allocs —/frame (process)");
        m.push(with_allocs(10, 1_093, 117_408));
        assert_eq!(
            m.rows().last().unwrap(),
            "allocs 9.3/frame  1.7 KB/frame (process)"
        );
    }

    #[test]
    fn alloc_row_hidden_without_allocator() {
        let mut m = OverlayModel::new();
        m.push(with_allocs(10, 0, 0));
        m.push(with_allocs(10, 0, 0));
        assert!(m.rows().iter().all(|r| !r.starts_with("allocs")));
    }

    #[test]
    fn alloc_row_dash_when_idle() {
        let mut m = OverlayModel::new();
        m.push(with_allocs(10, 1_000, 100_000));
        m.push(with_allocs(0, 1_050, 110_000));
        assert_eq!(m.rows().last().unwrap(), "allocs —/frame (process)");
    }

    #[test]
    fn alloc_counter_going_backwards_never_underflows() {
        let mut m = OverlayModel::new();
        m.push(with_allocs(10, 1_000, 100_000));
        m.push(with_allocs(10, 10, 10));
        assert_eq!(
            m.rows().last().unwrap(),
            "allocs 0.0/frame  0.0 B/frame (process)"
        );
    }

    #[test]
    fn history_caps_at_240() {
        let mut m = OverlayModel::new();
        for _ in 0..241 {
            m.push(sample(tick(1)));
        }
        assert_eq!(m.graph().len(), 240);
    }

    #[test]
    fn graph_is_interval_max_oldest_first() {
        let mut m = OverlayModel::new();
        m.push(sample(tick(1)));
        let mut idle = tick(0);
        idle.interval_ms = None;
        m.push(sample(idle));
        assert_eq!(m.graph(), vec![Some(31.0), None]);
    }

    #[test]
    fn rss_trend_uses_real_elapsed_time() {
        let mut m = OverlayModel::new();
        for i in 0..2u64 {
            let mut frame = tick(1);
            frame.elapsed = Duration::from_secs(30);
            m.push(Sample {
                rss: Some((100 + 10 * i) << 20),
                ..sample(frame)
            });
        }
        // 10 MiB over the second sample's 30 s.
        assert!((m.rss_trend().unwrap() - 20.0).abs() < 1e-9);
    }

    #[test]
    fn rss_trend_mb_per_min() {
        let mut m = OverlayModel::new();
        let at = |i: u64| {
            let mut frame = tick(1);
            frame.elapsed = Duration::from_secs(5);
            Sample {
                rss: Some((100 + i) << 20),
                ..sample(frame)
            }
        };
        m.push(at(0));
        assert_eq!(m.rss_trend(), None);
        for i in 1..5u64 {
            m.push(at(i));
        }
        // 4 MiB over 20 s.
        let t = m.rss_trend().unwrap();
        assert!((t - 12.0).abs() < 1e-6, "{t}");
        assert!(m.rows().iter().any(|r| r == "RSS 104 MB  +12.0 MB/min"));
    }

    fn trend_samples(secs: &[u64]) -> OverlayModel {
        let mut m = OverlayModel::new();
        for (i, secs) in secs.iter().enumerate() {
            let mut frame = tick(1);
            frame.elapsed = Duration::from_secs(*secs);
            m.push(Sample {
                rss: Some((100 + 10 * i as u64) << 20),
                ..sample(frame)
            });
        }
        m
    }

    #[test]
    fn rss_trend_none_under_ten_seconds() {
        let m = trend_samples(&[1, 4, 5]);
        assert_eq!(m.rss_trend(), None);
        assert_eq!(m.rows().last().unwrap(), "RSS 120 MB");
    }

    #[test]
    fn rss_trend_appears_after_ten_seconds() {
        // First sample is the baseline; 11 s of elapsed time follows it.
        let m = trend_samples(&[1, 5, 6]);
        // 20 MiB over 11 s.
        let want = 20.0 / (11.0 / 60.0);
        assert!((m.rss_trend().unwrap() - want).abs() < 1e-9);
    }

    #[test]
    fn inactive_app_warns_and_hides_frame_numbers() {
        let mut m = OverlayModel::new();
        m.push(Sample {
            app_active: false,
            rss: Some(412 << 20),
            scene: Some(scene()),
            ..sample(tick(58))
        });
        let rows = m.rows();
        assert_eq!(
            rows[0],
            "app inactive — gpui caps it at 30 Hz; click the app"
        );
        assert_eq!(rows[1], "CPU draw —   wait + GPU + present —");
        assert_eq!(rows[2], "quads 10,412  sprites 380  paths 0  batches 14");
        assert_eq!(rows[3], "RSS 412 MB");
        for r in &rows {
            assert!(
                !r.contains("FPS") && !r.contains("idle") && !r.contains("redraws"),
                "{r}"
            );
        }
        assert_eq!(m.graph(), vec![None]);
    }

    #[test]
    fn inactive_tick_hides_per_frame_allocs_and_next_tick_uses_own_delta() {
        let mut m = OverlayModel::new();
        m.push(with_allocs(10, 1_000, 100_000));
        m.push(Sample {
            app_active: false,
            ..with_allocs(1, 2_000, 200_000)
        });
        assert_eq!(m.rows().last().unwrap(), "allocs —/frame (process)");
        m.push(with_allocs(10, 2_100, 210_000));
        // 100 allocations over 10 frames, not the inactive tick's 1,000.
        assert_eq!(
            m.rows().last().unwrap(),
            "allocs 10.0/frame  1000.0 B/frame (process)"
        );
    }

    #[test]
    fn inactive_idle_tick_is_not_reported_idle() {
        let mut m = OverlayModel::new();
        let mut f = tick(0);
        f.fps = None;
        f.interval_ms = None;
        m.push(Sample {
            app_active: false,
            ..sample(f)
        });
        assert!(m.rows()[0].starts_with("app inactive"));
    }

    #[test]
    fn thousands_separators() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
        assert_eq!(thousands(1_234_567), "1,234,567");
    }

    #[cfg(feature = "scene")]
    #[test]
    fn scene_counts_from_scene_stats() {
        use gpui_benchkit::scene::SceneStats;
        let mut stats = SceneStats::from(&gpui::Scene::default());
        stats.primitives.insert("quads", 5);
        stats.primitives.insert("paths", 2);
        stats.batches = 3;
        let c = SceneCounts::from(&stats);
        assert!(c.primitives.contains(&("quads", 5)));
        assert!(c.primitives.contains(&("paths", 2)));
        assert_eq!(c.primitives.len(), stats.primitives.len());
        assert_eq!(c.batches, 3);
    }
}

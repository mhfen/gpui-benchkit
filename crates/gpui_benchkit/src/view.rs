use std::cell::Cell;
use std::collections::BTreeMap;

use gpui::randomized_element_tree::PrimitiveCounts;
use gpui::{px, size, BenchAppContext, Context, Render, Window};

use crate::check::CheckError;
use crate::clock::VirtualClock;
use crate::exclude::Excluded;
use crate::record::{check_component, mark_failed, mark_failed_in, record, ScenarioRecord};

#[derive(Debug, Clone)]
pub struct ScenarioSpec {
    pub group: &'static str,
    pub name: String,
    pub frame_hz: u32,
    pub window: (f32, f32),
    pub warmup_frames: u32,
}

impl ScenarioSpec {
    /// `group` must equal the `group` of the `#[gpui::bench]` attribute and `name` the `Display` of the
    /// input, or `report` cannot find criterion's data. Panics on names criterion rewrites (`/`, `..`,
    /// `?"*<>:|^`, over 64 bytes). Seeded inputs (`input/seed-N`) are unsupported.
    pub fn new(group: &'static str, name: impl Into<String>) -> Self {
        let name = name.into();
        if let Err(e) = check_component("group", group).and(check_component("scenario", &name)) {
            panic!("ScenarioSpec::new: {e}");
        }
        Self {
            group,
            name,
            frame_hz: 60,
            window: (1280., 720.),
            warmup_frames: 300,
        }
    }
}

pub struct Frame<'a> {
    pub clock: &'a VirtualClock,
    pub exclude: &'a Excluded,
    pub index: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneStats {
    pub primitives: BTreeMap<&'static str, u64>,
    pub total: u64,
}

impl From<PrimitiveCounts> for SceneStats {
    fn from(c: PrimitiveCounts) -> Self {
        let primitives: BTreeMap<&'static str, u64> = [
            ("quads", c.quads),
            ("shadows", c.shadows),
            ("paths", c.paths),
            ("underlines", c.underlines),
            ("monochrome_sprites", c.monochrome_sprites),
            ("subpixel_sprites", c.subpixel_sprites),
            ("polychrome_sprites", c.polychrome_sprites),
            ("surfaces", c.surfaces),
            ("native_views", c.native_views),
        ]
        .into_iter()
        .map(|(k, v)| (k, v as u64))
        .collect();
        let total = primitives.values().sum();
        Self { primitives, total }
    }
}

/// Marks the scenario failed on disk and builds the error to panic with.
fn fail_in(
    target: Option<&std::path::Path>,
    spec: &ScenarioSpec,
    check: &'static str,
    detail: String,
) -> CheckError {
    let marked = match target {
        Some(t) => record_in_failed(t, spec, check, &detail),
        None => mark_failed(spec.group, &spec.name, check, &detail).map(|_| ()),
    };
    let detail = match marked {
        Ok(()) => detail,
        Err(e) => format!("{detail} (also could not mark side file failed: {e})"),
    };
    CheckError {
        scenario: format!("{}/{}", spec.group, spec.name),
        check,
        detail,
    }
}

fn record_in_failed(
    target: &std::path::Path,
    spec: &ScenarioSpec,
    check: &str,
    detail: &str,
) -> std::io::Result<()> {
    mark_failed_in(target, spec.group, &spec.name, check, detail).map(|_| ())
}

fn fail(spec: &ScenarioSpec, check: &'static str, detail: String) -> ! {
    panic!("{}", fail_in(None, spec, check, detail));
}

/// Mirrors criterion: only `cargo bench` passes `--bench`, so its absence (`cargo test --benches`) or
/// an explicit `--test` means test mode.
fn is_test_mode(args: impl IntoIterator<Item = String>) -> bool {
    let args: Vec<String> = args.into_iter().collect();
    args.iter().any(|a| a == "--test") || !args.iter().any(|a| a == "--bench")
}

/// Builds the view, warms it up, validates the scene, measures, validates again, then records.
/// In test mode (see `is_test_mode`) only the pre-validation runs and nothing is recorded; a failed
/// pre-validation still marks the side file failed so `report` refuses the broken scenario.
pub fn bench_view<V: Render + 'static>(
    cx: &mut BenchAppContext,
    spec: &ScenarioSpec,
    build: impl FnOnce(&VirtualClock, &mut Window, &mut Context<V>) -> V,
    mut frame: impl FnMut(&mut V, &Frame, &mut Window, &mut Context<V>),
    validate: impl Fn(&V, &SceneStats) -> Result<(), String>,
) {
    let clock = VirtualClock::new(spec.frame_hz);
    let exclude = Excluded::new();
    let mut window = cx.add_empty_window();
    window.simulate_resize(size(px(spec.window.0), px(spec.window.1)));
    let view = window.update(|window, cx| window.replace_root(cx, |w, c| build(&clock, w, c)));

    for _ in 0..spec.warmup_frames {
        clock.advance();
        window.update(|window, cx| {
            let f = Frame {
                clock: &clock,
                exclude: &exclude,
                index: clock.frames(),
            };
            view.update(cx, |v, cx| {
                frame(v, &f, window, cx);
                cx.notify();
            });
            window.refresh();
        });
        cx.run_until_idle();
    }
    cx.run_until_idle();

    let scene_stats = |window: &mut gpui::BenchWindowContext| {
        window.update(|window, _| SceneStats::from(window.rendered_scene().primitive_counts()))
    };
    window.update(|window, _| {
        let label = format_args!("{}/{}", spec.group, spec.name);
        window.rendered_scene().report_scene_stats(label);
    });
    let pre = scene_stats(&mut window);
    if let Err(detail) = window.update(|_, cx| validate(view.read(cx), &pre)) {
        fail(spec, "validate_pre", detail);
    }
    let test_mode = is_test_mode(std::env::args());

    exclude.reset();
    let measured = Cell::new(0u64);
    cx.bench_renderer(view.clone(), |v, window, cx| {
        clock.advance();
        measured.set(measured.get() + 1);
        let f = Frame {
            clock: &clock,
            exclude: &exclude,
            index: clock.frames(),
        };
        frame(v, &f, window, cx);
        cx.notify();
    });

    // Criterion requires the measurement to run even in `--test`.
    if test_mode {
        eprintln!("{}/{}: test mode, not recorded", spec.group, spec.name);
        return;
    }

    let post = scene_stats(&mut window);
    if let Err(detail) = window.update(|_, cx| validate(view.read(cx), &post)) {
        fail(spec, "validate_post", detail);
    }
    let rec = ScenarioRecord {
        group: spec.group.to_string(),
        scenario: spec.name.clone(),
        frames: measured.get(),
        excluded_ns: exclude.total().as_nanos(),
        primitives: post.primitives,
        cadence: None,
        checks: vec!["validate_pre", "validate_post"],
        invocations: 1,
    };
    if let Err(e) = record(rec) {
        panic!("{}/{}: cannot write side file: {e}", spec.group, spec.name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::quads_per_entity;

    #[test]
    fn scene_stats_from_counts() {
        let stats = SceneStats::from(PrimitiveCounts {
            quads: 1,
            shadows: 2,
            paths: 3,
            underlines: 4,
            monochrome_sprites: 5,
            subpixel_sprites: 6,
            polychrome_sprites: 7,
            surfaces: 8,
            native_views: 9,
        });
        let expect = [
            ("quads", 1),
            ("shadows", 2),
            ("paths", 3),
            ("underlines", 4),
            ("monochrome_sprites", 5),
            ("subpixel_sprites", 6),
            ("polychrome_sprites", 7),
            ("surfaces", 8),
            ("native_views", 9),
        ];
        assert_eq!(stats.primitives, BTreeMap::from(expect));
        assert_eq!(stats.total, 45);
    }

    fn quads(n: u64) -> SceneStats {
        SceneStats {
            primitives: BTreeMap::from([("quads", n)]),
            total: n,
        }
    }

    #[test]
    fn quads_per_entity_flags_splits() {
        let err = quads_per_entity(&quads(50_000), 10_000, 2.0).unwrap_err();
        assert!(err.contains("gpui#1205"), "{err}");
        assert!(quads_per_entity(&quads(10_000), 10_000, 2.0).is_ok());
    }

    #[test]
    fn validate_failure_marks_side_file_and_reports() {
        let dir = std::env::temp_dir().join(format!("benchkit-view-fail-{}", crate::run_id()));
        let spec = ScenarioSpec::new("G", "bad");
        let err = fail_in(Some(&dir), &spec, "validate_post", "too few".into());
        assert_eq!(
            err.to_string(),
            "G/bad: check validate_post failed: too few"
        );
        let text = std::fs::read_to_string(dir.join("benchkit/G/bad.json")).unwrap();
        assert!(
            text.contains("\"failed\":{\"check\":\"validate_post\""),
            "{text}"
        );
    }

    #[test]
    fn test_mode_follows_criterion() {
        let mode = |args: &[&str]| is_test_mode(args.iter().map(|a| a.to_string()));
        assert!(
            mode(&["demo-abc"]),
            "cargo test --benches passes no --bench"
        );
        assert!(mode(&["demo-abc", "--bench", "--test"]));
        assert!(mode(&["demo-abc", "--test"]));
        assert!(!mode(&["demo-abc", "--bench"]));
        assert!(!mode(&["demo-abc", "--bench", "Demo/"]));
    }

    #[test]
    #[should_panic(expected = "contains `/`")]
    fn spec_rejects_path_separators() {
        let _ = ScenarioSpec::new("G", "a/b");
    }

    #[test]
    fn spec_defaults() {
        let s = ScenarioSpec::new("G", "n");
        assert_eq!(
            (s.frame_hz, s.window, s.warmup_frames),
            (60, (1280., 720.), 300)
        );
    }
}

use std::cell::Cell;
use std::collections::BTreeMap;

use gpui::randomized_element_tree::PrimitiveCounts;
use gpui::{px, size, BenchAppContext, Context, Render, Window};

use crate::check::CheckError;
use crate::clock::VirtualClock;
use crate::exclude::Excluded;
use crate::record::{record, ScenarioRecord};

#[derive(Debug, Clone)]
pub struct ScenarioSpec {
    pub group: &'static str,
    pub name: String,
    pub frame_hz: u32,
    pub window: (f32, f32),
    pub warmup_frames: u32,
}

impl ScenarioSpec {
    pub fn new(group: &'static str, name: impl Into<String>) -> Self {
        Self {
            group,
            name: name.into(),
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

fn fail(spec: &ScenarioSpec, check: &'static str, detail: String) -> ! {
    let err = CheckError {
        scenario: format!("{}/{}", spec.group, spec.name),
        check,
        detail,
    };
    panic!("{err}");
}

/// Builds the view, warms it up, validates the scene, measures, validates again, then records.
/// Under criterion `--test` only the pre-validation runs and nothing is recorded.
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
    let test_mode = std::env::args().any(|a| a == "--test");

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
    fn spec_defaults() {
        let s = ScenarioSpec::new("G", "n");
        assert_eq!(
            (s.frame_hz, s.window, s.warmup_frames),
            (60, (1280., 720.), 300)
        );
    }
}

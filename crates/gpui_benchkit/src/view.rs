use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::time::Instant;

use gpui::profiler::InputLatencySnapshot;
use gpui::{px, size, App, BenchAppContext, Context, PlatformInput, Render, Window};

use crate::check::{Cadence, CheckError};
use crate::clock::VirtualClock;
use crate::exclude::Excluded;
use crate::input::InputStats;
use crate::record::{
    check_component, mark_failed, mark_failed_in, record, run_marker, ScenarioRecord,
};

/// Configuration for one view scenario.
#[derive(Debug, Clone)]
pub struct ScenarioSpec {
    /// Must equal the `group` of the `#[gpui::bench]` attribute.
    pub group: &'static str,
    /// Scenario name; must equal the `Display` of the bench input.
    pub name: String,
    /// Frame rate of the virtual clock.
    pub frame_hz: u32,
    /// Window size in pixels.
    pub window: (f32, f32),
    /// Frames rendered before measurement starts.
    pub warmup_frames: u32,
    cadence: Option<(f32, f32)>,
    budget_ms: Option<f64>,
    scaling: Option<(String, u64)>,
    inputs: Option<f32>,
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
            cadence: None,
            budget_ms: None,
            scaling: None,
            inputs: None,
        }
    }

    /// Declares that the app pushes updates `expected_per_frame` times per frame, within a relative
    /// `tolerance`. Feed the app's update tick to `Frame::tick`; `report` refuses a declared cadence
    /// that was never proven over at least `ceil(1 / tolerance)` push intervals.
    pub fn cadence(mut self, expected_per_frame: f32, tolerance: f32) -> Self {
        self.cadence = Some((expected_per_frame, tolerance));
        self
    }

    /// Declares a per-frame time budget in milliseconds (16.7 for 60 Hz). `report` fails the run
    /// when the p95 of gpui's per-frame dirty-to-draw time exceeds it, and refuses a budget it has
    /// no `--log` to check. Test mode does not enforce it. Panics unless `ms` is finite and positive.
    pub fn budget_ms(mut self, ms: f64) -> Self {
        assert!(
            ms.is_finite() && ms > 0.,
            "ScenarioSpec::budget_ms: budget must be finite and positive, got {ms}"
        );
        self.budget_ms = Some(ms);
        self
    }

    /// Places this scenario at `entities` on the curve `series`; scenarios of one group and series
    /// form a curve. `report` prints the marginal ms per 1k entities per segment and flags a
    /// superlinear one. Panics if `series` is empty or `entities` is 0.
    pub fn scaling(mut self, series: impl Into<String>, entities: u64) -> Self {
        let series = series.into();
        assert!(
            !series.is_empty() && entities > 0,
            "ScenarioSpec::scaling: series must be non-empty and entities > 0, got `{series}`, {entities}"
        );
        self.scaling = Some((series, entities));
        self
    }

    /// Declares that the scenario dispatches input through `Frame::input` and that at least
    /// `min_response` (in `(0, 1]`) of the frames that dispatched input must redraw because of it.
    /// `report` refuses a scenario whose input never reached a handler that invalidated the window.
    /// Queuing input without declaring it fails the scenario. Panics if `min_response` is outside
    /// `(0, 1]`.
    pub fn inputs(mut self, min_response: f32) -> Self {
        assert!(
            min_response > 0. && min_response <= 1.,
            "ScenarioSpec::inputs: min_response must be in (0, 1], got {min_response}"
        );
        self.inputs = Some(min_response);
        self
    }
}

/// Per-frame handle passed to the scenario's frame callback.
pub struct Frame<'a> {
    /// The scenario's virtual clock.
    pub clock: &'a VirtualClock,
    /// Accumulator for work excluded from measurement.
    pub exclude: &'a Excluded,
    /// Index of the current frame.
    pub index: u64,
    cadence: Option<&'a RefCell<Cadence>>,
    queue: &'a RefCell<Vec<PlatformInput>>,
}

impl Frame<'_> {
    /// Records the app's update tick. Only measured frames count; warmup ticks are ignored.
    pub fn tick(&self, tick: u64) {
        if let Some(cadence) = self.cadence {
            cadence.borrow_mut().observe(tick, self.index);
        }
    }

    /// Queues `event` for this frame. The kit dispatches the queue after the callback returns, with
    /// the root view released, so handlers may update it. Requires `ScenarioSpec::inputs`.
    pub fn input(&self, event: PlatformInput) {
        self.queue.borrow_mut().push(event);
    }

    /// Queues several events, dispatched in order within this frame.
    pub fn input_all(&self, events: impl IntoIterator<Item = PlatformInput>) {
        self.queue.borrow_mut().extend(events);
    }
}

/// When a scene is validated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Before measurement.
    Pre,
    /// After measurement.
    Post,
}

/// What `validate` sees: the scene, when it was taken, and the live app.
pub struct Validation<'a> {
    /// Primitive counts of the scene.
    pub stats: &'a SceneStats,
    /// Whether the scene was taken before or after measurement.
    pub phase: Phase,
    /// The window being rendered.
    pub window: &'a Window,
    /// The live app context.
    pub cx: &'a App,
    /// The cadence observed so far in this invocation; `None` when none was declared.
    pub cadence: Option<&'a Cadence>,
    /// Input measured so far (empty in `Phase::Pre`); `None` when `inputs` was not declared.
    pub inputs: Option<&'a InputStats>,
}

/// Primitive counts of a rendered scene.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SceneStats {
    /// Count per primitive kind.
    pub primitives: BTreeMap<&'static str, u64>,
    /// Sum of all primitive counts.
    pub total: u64,
    /// Draw batches by primitive kind, as the renderer would issue them.
    pub batches_by_kind: BTreeMap<&'static str, u64>,
    /// Sum of all batch counts.
    pub batches: u64,
}

impl SceneStats {
    fn from_counts(
        counts: [(&'static str, usize); 9],
        batches_by_kind: BTreeMap<&'static str, u64>,
    ) -> Self {
        let primitives: BTreeMap<&'static str, u64> =
            counts.into_iter().map(|(k, v)| (k, v as u64)).collect();
        let total = primitives.values().sum();
        let batches = batches_by_kind.values().sum();
        Self {
            primitives,
            total,
            batches_by_kind,
            batches,
        }
    }
}

fn batch_kind(batch: &gpui::PrimitiveBatch) -> &'static str {
    use gpui::PrimitiveBatch::*;
    match batch {
        Shadows(_) => "shadows",
        Quads(_) => "quads",
        Paths(_) => "paths",
        Underlines(_) => "underlines",
        MonochromeSprites { .. } => "monochrome_sprites",
        SubpixelSprites { .. } => "subpixel_sprites",
        PolychromeSprites { .. } => "polychrome_sprites",
        Surfaces(_) => "surfaces",
        NativeViews(_) => "native_views",
    }
}

// Reads `Scene`'s public fields: `primitive_counts()` is not in gpui 0.3.0. Batches come from
// `Scene::batches()`, the iterator the renderers draw from; the scene must be finished.
impl From<&gpui::Scene> for SceneStats {
    fn from(s: &gpui::Scene) -> Self {
        let mut batches = BTreeMap::new();
        for batch in s.batches() {
            *batches.entry(batch_kind(&batch)).or_insert(0) += 1;
        }
        Self::from_counts(
            [
                ("quads", s.quads.len()),
                ("shadows", s.shadows.len()),
                ("paths", s.paths.len()),
                ("underlines", s.underlines.len()),
                ("monochrome_sprites", s.monochrome_sprites.len()),
                ("subpixel_sprites", s.subpixel_sprites.len()),
                ("polychrome_sprites", s.polychrome_sprites.len()),
                ("surfaces", s.surfaces.len()),
                ("native_views", s.native_views.len()),
            ],
            batches,
        )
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

/// Dispatches `events` to the window, outside any view lease. Returns each event's wall time.
fn dispatch_all(
    window: &mut gpui::BenchWindowContext,
    events: Vec<PlatformInput>,
    mut observe: impl FnMut(&PlatformInput, u64),
) {
    window.update(|window, cx| {
        for event in events {
            let start = Instant::now();
            window.dispatch_event(event.clone(), cx);
            observe(&event, start.elapsed().as_nanos() as u64);
        }
    });
}

/// Mirrors criterion: only `cargo bench` passes `--bench`, so its absence (`cargo test --benches`) or
/// an explicit `--test` means test mode.
fn is_test_mode(args: impl IntoIterator<Item = String>) -> bool {
    let args: Vec<String> = args.into_iter().collect();
    args.iter().any(|a| a == "--test") || !args.iter().any(|a| a == "--bench")
}

/// Builds the view, warms it up, validates the scene, measures, validates again, then records.
/// A scene with no primitives always fails. In test mode (see `is_test_mode`) only the
/// pre-validation runs and nothing is recorded; a failed pre-validation still marks the side file
/// failed so `report` refuses the broken scenario.
pub fn bench_view<V: Render + 'static>(
    cx: &mut BenchAppContext,
    spec: &ScenarioSpec,
    build: impl FnOnce(&VirtualClock, &mut Window, &mut Context<V>) -> V,
    frame: impl FnMut(&mut V, &Frame, &mut Window, &mut Context<V>),
    validate: impl Fn(&V, &Validation) -> Result<(), String>,
) {
    bench_view_in(
        cx,
        spec,
        is_test_mode(std::env::args()),
        build,
        frame,
        validate,
    );
}

/// `bench_view` with test mode passed in rather than read from the process arguments, so
/// integration tests can exercise the checks and recording outside `cargo bench`.
#[doc(hidden)]
pub fn bench_view_in<V: Render + 'static>(
    cx: &mut BenchAppContext,
    spec: &ScenarioSpec,
    test_mode: bool,
    build: impl FnOnce(&VirtualClock, &mut Window, &mut Context<V>) -> V,
    mut frame: impl FnMut(&mut V, &Frame, &mut Window, &mut Context<V>),
    validate: impl Fn(&V, &Validation) -> Result<(), String>,
) {
    let clock = VirtualClock::new(spec.frame_hz);
    let exclude = Excluded::new();
    let cadence = spec
        .cadence
        .map(|(expected, tolerance)| RefCell::new(Cadence::new(expected, tolerance)));
    let queue = RefCell::new(Vec::new());
    let mut window = cx.add_empty_window();
    window.simulate_resize(size(px(spec.window.0), px(spec.window.1)));
    let view = window.update(|window, cx| window.replace_root(cx, |w, c| build(&clock, w, c)));

    let take_queue = || {
        let events = queue.take();
        if !events.is_empty() && spec.inputs.is_none() {
            fail(
                spec,
                "inputs_undeclared",
                "Frame::input was called without ScenarioSpec::inputs".into(),
            );
        }
        events
    };

    for _ in 0..spec.warmup_frames {
        clock.advance();
        window.update(|window, cx| {
            let f = Frame {
                clock: &clock,
                exclude: &exclude,
                index: clock.frames(),
                cadence: None,
                queue: &queue,
            };
            view.update(cx, |v, cx| {
                frame(v, &f, window, cx);
                cx.notify();
            });
            window.refresh();
        });
        let events = take_queue();
        if !events.is_empty() {
            dispatch_all(&mut window, events, |_, _| {});
        }
        cx.run_until_idle();
    }
    cx.run_until_idle();

    let scene_stats = |window: &mut gpui::BenchWindowContext| {
        window.update(|window, _| SceneStats::from(window.rendered_scene()))
    };
    let check_scene = |window: &mut gpui::BenchWindowContext,
                       stats: &SceneStats,
                       phase: Phase,
                       inputs: Option<&InputStats>| {
        if stats.total == 0 {
            fail(spec, "scene_nonempty", "the scene has no primitives".into());
        }
        let cadence = cadence.as_ref().map(|c| c.borrow());
        let result = window.update(|window, cx| {
            validate(
                view.read(cx),
                &Validation {
                    stats,
                    phase,
                    window,
                    cx,
                    cadence: cadence.as_deref(),
                    inputs,
                },
            )
        });
        if let Err(detail) = result {
            let check = match phase {
                Phase::Pre => "validate_pre",
                Phase::Post => "validate_post",
            };
            fail(spec, check, detail);
        }
    };
    let pre = scene_stats(&mut window);
    let declared = spec.inputs.map(InputStats::new);
    check_scene(&mut window, &pre, Phase::Pre, declared.as_ref());

    exclude.reset();
    let measured = Cell::new(0u64);
    let input_stats = RefCell::new(declared.clone().unwrap_or_default());
    let latency_base = declared
        .is_some()
        .then(|| window.update(|window, _| window.input_latency_snapshot()));
    window.bench_window(|w| {
        clock.advance();
        measured.set(measured.get() + 1);
        let f = Frame {
            clock: &clock,
            exclude: &exclude,
            index: clock.frames(),
            cadence: cadence.as_ref(),
            queue: &queue,
        };
        w.update(|window, cx| {
            view.update(cx, |v, cx| {
                frame(v, &f, window, cx);
                cx.notify();
            });
        });
        let events = take_queue();
        if events.is_empty() {
            return;
        }
        let mut stats = input_stats.borrow_mut();
        stats.input_frames += 1;
        dispatch_all(w, events, |event, ns| {
            stats.count(event);
            stats.dispatch_ns.push(ns);
        });
    });

    // Criterion requires the measurement to run even in test mode.
    if test_mode {
        eprintln!("{}/{}: test mode, not recorded", spec.group, spec.name);
        return;
    }

    let cadence = cadence.as_ref().map(|c| c.borrow().clone());
    if let Some(c) = &cadence {
        if c.ok() == Some(false) {
            fail(spec, "cadence", cadence_detail(c));
        }
    }
    let inputs = latency_base.map(|base| {
        let mut stats = input_stats.borrow().clone();
        stats.latency_ns = measured_latency(&mut window, &base).unwrap_or_else(|e| {
            fail(spec, "input_latency", e);
        });
        if let Some(detail) = stats.unproven() {
            fail(spec, "input_response", detail);
        }
        stats
    });
    let post = scene_stats(&mut window);
    check_scene(&mut window, &post, Phase::Post, inputs.as_ref());
    let mut checks = vec!["scene_nonempty", "validate_pre", "validate_post"];
    if cadence.is_some() {
        checks.push("cadence");
    }
    if inputs.is_some() {
        checks.push("input_response");
    }
    let rec = ScenarioRecord {
        group: spec.group.to_string(),
        scenario: spec.name.clone(),
        frames: measured.get(),
        excluded_ns: exclude.total().as_nanos(),
        primitives: post.primitives,
        batches: Some(post.batches),
        cadence,
        budget_ms: spec.budget_ms,
        scaling: spec.scaling.clone(),
        inputs,
        checks,
        invocations: 1,
    };
    if let Err(e) = record(rec) {
        panic!("{}/{}: cannot write side file: {e}", spec.group, spec.name);
    }
    eprintln!("{}", run_marker(spec.group, &spec.name));
}

/// gpui's input-to-present latencies recorded since `base`, one sample per responding frame.
fn measured_latency(
    window: &mut gpui::BenchWindowContext,
    base: &InputLatencySnapshot,
) -> Result<Vec<u64>, String> {
    let mut hist = window.update(|window, _| window.input_latency_snapshot().latency_histogram);
    hist.subtract(&base.latency_histogram)
        .map_err(|e| format!("cannot isolate measured latency from warmup: {e:?}"))?;
    Ok(hist
        .iter_recorded()
        .flat_map(|v| std::iter::repeat_n(v.value_iterated_to(), v.count_at_value() as usize))
        .collect())
}

fn cadence_detail(c: &Cadence) -> String {
    format!(
        "{} pushes over {} frames (ratio {:?}), expected {} per frame +/-{}%",
        c.pushes(),
        c.span(),
        c.ratio(),
        c.expected_per_frame(),
        c.tolerance() * 100.
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::{batches_at_most, quads_per_entity};

    #[test]
    fn scene_stats_from_counts() {
        let stats = SceneStats::from_counts(
            [
                ("quads", 1),
                ("shadows", 2),
                ("paths", 3),
                ("underlines", 4),
                ("monochrome_sprites", 5),
                ("subpixel_sprites", 6),
                ("polychrome_sprites", 7),
                ("surfaces", 8),
                ("native_views", 9),
            ],
            BTreeMap::from([("quads", 2), ("shadows", 1)]),
        );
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
        assert_eq!(stats.batches, 3);
    }

    fn synthetic_quad(x: f32) -> gpui::Quad {
        let bounds = gpui::Bounds {
            origin: gpui::point(gpui::ScaledPixels(x), gpui::ScaledPixels(0.)),
            size: gpui::size(gpui::ScaledPixels(10.), gpui::ScaledPixels(10.)),
        };
        gpui::Quad {
            bounds,
            content_mask: gpui::ContentMask { bounds },
            ..Default::default()
        }
    }

    // Shadow's fields match across gpui 0.3.0 and main; Underline's do not.
    fn synthetic_shadow(x: f32) -> gpui::Shadow {
        let q = synthetic_quad(x);
        gpui::Shadow {
            order: q.order,
            blur_radius: gpui::ScaledPixels(1.),
            bounds: q.bounds,
            corner_radii: Default::default(),
            content_mask: q.content_mask,
            color: Default::default(),
            shape_bounds: q.bounds,
            shape_corner_radii: Default::default(),
            inset: Default::default(),
            pad: 0,
        }
    }

    #[test]
    fn disjoint_quads_are_one_batch() {
        let mut scene = gpui::Scene::default();
        for i in 0..50 {
            scene.insert_primitive(synthetic_quad(i as f32 * 20.));
        }
        scene.finish();
        let stats = SceneStats::from(&scene);
        assert_eq!(stats.primitives["quads"], 50);
        assert_eq!(stats.batches, 1);
        assert_eq!(stats.batches_by_kind, BTreeMap::from([("quads", 1)]));
    }

    #[test]
    fn interleaved_kinds_split_batches() {
        let mut scene = gpui::Scene::default();
        scene.insert_primitive(synthetic_quad(0.));
        scene.insert_primitive(synthetic_shadow(0.));
        scene.insert_primitive(synthetic_quad(0.));
        scene.finish();
        let stats = SceneStats::from(&scene);
        assert_eq!(stats.batches, 3);
        assert_eq!(
            stats.batches_by_kind,
            BTreeMap::from([("quads", 2), ("shadows", 1)])
        );
    }

    fn quads(n: u64) -> SceneStats {
        SceneStats {
            primitives: BTreeMap::from([("quads", n)]),
            total: n,
            batches_by_kind: BTreeMap::new(),
            batches: 0,
        }
    }

    #[test]
    fn quads_per_entity_flags_splits() {
        let err = quads_per_entity(&quads(50_000), 10_000, 2.0).unwrap_err();
        assert!(err.contains("gpui#1205"), "{err}");
        assert!(quads_per_entity(&quads(10_000), 10_000, 2.0).is_ok());
    }

    #[test]
    fn batches_at_most_passes_at_limit_and_names_kinds_over_it() {
        let stats = SceneStats::from_counts(
            [("quads", 9); 9].map(|(k, n)| (k, n)),
            BTreeMap::from([("quads", 3), ("underlines", 2)]),
        );
        assert!(batches_at_most(&stats, 5).is_ok());
        let err = batches_at_most(&stats, 4).unwrap_err();
        assert!(
            err.contains("5 batches, max 4") && err.contains("quads 3, underlines 2"),
            "{err}"
        );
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
    fn scaling_is_declared_and_rejects_nonsense() {
        assert_eq!(ScenarioSpec::new("G", "n").scaling, None);
        assert_eq!(
            ScenarioSpec::new("G", "n").scaling("canvas", 500).scaling,
            Some(("canvas".to_string(), 500))
        );
        for (series, entities) in [("", 5), ("s", 0)] {
            let r =
                std::panic::catch_unwind(|| ScenarioSpec::new("G", "n").scaling(series, entities));
            assert!(r.is_err(), "{series:?} {entities}");
        }
    }

    #[test]
    fn budget_ms_is_declared_and_rejects_nonsense() {
        assert_eq!(ScenarioSpec::new("G", "n").budget_ms, None);
        assert_eq!(
            ScenarioSpec::new("G", "n").budget_ms(16.7).budget_ms,
            Some(16.7)
        );
        for bad in [0., -1., f64::NAN, f64::INFINITY] {
            let r = std::panic::catch_unwind(|| ScenarioSpec::new("G", "n").budget_ms(bad));
            assert!(r.is_err(), "{bad}");
        }
    }

    #[test]
    #[should_panic(expected = "contains `/`")]
    fn spec_rejects_path_separators() {
        let _ = ScenarioSpec::new("G", "a/b");
    }

    #[test]
    fn frame_tick_feeds_only_a_declared_cadence() {
        let (clock, exclude) = (VirtualClock::new(60), Excluded::new());
        let cell = RefCell::new(Cadence::new(0.5, 0.25));
        let queue = RefCell::new(Vec::new());
        for index in 0..12 {
            let f = Frame {
                clock: &clock,
                exclude: &exclude,
                index,
                cadence: Some(&cell),
                queue: &queue,
            };
            f.tick(index / 2);
        }
        // Baseline tick 0 at frame 0; ticks 1..=5 at frames 2, 4, ..., 10.
        assert_eq!((cell.borrow().pushes(), cell.borrow().span()), (4, 8));
        let none = Frame {
            clock: &clock,
            exclude: &exclude,
            index: 0,
            cadence: None,
            queue: &queue,
        };
        none.tick(9);
    }

    #[test]
    fn frame_input_queues_in_order() {
        let (clock, exclude, queue) =
            (VirtualClock::new(60), Excluded::new(), RefCell::new(vec![]));
        let f = Frame {
            clock: &clock,
            exclude: &exclude,
            index: 0,
            cadence: None,
            queue: &queue,
        };
        let at = gpui::point(px(1.), px(2.));
        f.input(crate::input::mouse_move(at));
        f.input_all(crate::input::click(at));
        let kinds: Vec<_> = queue
            .borrow()
            .iter()
            .map(|e| match e {
                PlatformInput::MouseMove(_) => "move",
                PlatformInput::MouseDown(_) => "down",
                PlatformInput::MouseUp(_) => "up",
                _ => "other",
            })
            .collect();
        assert_eq!(kinds, ["move", "down", "up"]);
    }

    #[test]
    fn inputs_declaration_round_trips_and_validates() {
        assert_eq!(ScenarioSpec::new("G", "n").inputs(0.5).inputs, Some(0.5));
        assert_eq!(ScenarioSpec::new("G", "n").inputs, None);
        for bad in [0., -1., 1.5, f32::NAN] {
            let r = std::panic::catch_unwind(|| ScenarioSpec::new("G", "n").inputs(bad));
            assert!(r.is_err(), "{bad} accepted");
        }
    }

    #[test]
    fn cadence_declaration_round_trips_through_spec() {
        let spec = ScenarioSpec::new("G", "n").cadence(0.25, 0.1);
        assert_eq!(spec.cadence, Some((0.25, 0.1)));
        assert_eq!(ScenarioSpec::new("G", "n").cadence, None);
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

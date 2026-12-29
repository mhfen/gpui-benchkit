//! Validated headless benchmarks for GPUI apps: virtual clock, scenario checks, cadence proof.
//!
//! Enable the `bench` feature for the `view` module (`bench_view`, `ScenarioSpec`, `Frame`).
//! Enable the `scene` feature for `scene::SceneStats` without the headless platform.
#![cfg_attr(docsrs, feature(doc_cfg))]
#![warn(missing_docs)]

// Linked only so `bench` enables gpui_platform/bench-support (font-kit text) for dependents.
#[cfg(feature = "bench")]
use gpui_platform as _;

/// Scenario check failures and cadence tracking.
pub mod check;
/// Deterministic virtual clock.
pub mod clock;
/// Exclusion of setup work from measurements.
pub mod exclude;
pub mod input;
pub(crate) mod json;
/// Per-scenario side files consumed by the report CLI.
pub mod record;
/// Primitive and batch counts of a rendered scene.
#[cfg(feature = "scene")]
#[cfg_attr(docsrs, doc(cfg(feature = "scene")))]
pub mod scene;
/// Headless view benchmarks with scene validation.
#[cfg(feature = "bench")]
#[cfg_attr(docsrs, doc(cfg(feature = "bench")))]
pub mod view;

pub use clock::VirtualClock;
pub use exclude::Excluded;
pub use record::run_id;

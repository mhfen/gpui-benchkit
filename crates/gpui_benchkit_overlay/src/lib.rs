//! Dev-only live frame overlay for GPUI apps.
#![warn(missing_docs)]

/// Per-tick frame statistics from gpui profiler snapshots.
pub mod frames;

// Used by the scene row in a later module.
#[cfg(feature = "scene")]
use gpui_benchkit as _;

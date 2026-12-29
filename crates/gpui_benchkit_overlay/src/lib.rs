//! Dev-only live frame overlay for GPUI apps.
#![warn(missing_docs)]

/// Per-tick frame statistics from gpui profiler snapshots.
pub mod frames;

/// Process RSS sampling and a counting allocator.
pub mod memory;

pub use memory::{alloc_totals, rss_bytes, AllocTotals, CountingAlloc};

// Used by the scene row in a later module.
#[cfg(feature = "scene")]
use gpui_benchkit as _;

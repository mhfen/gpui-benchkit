//! Dev-only live frame overlay for GPUI apps.
#![warn(missing_docs)]

/// Per-tick frame statistics from gpui profiler snapshots.
pub mod frames;

/// Process RSS sampling and a counting allocator.
pub mod memory;

/// Rolling sample history and text rows.
pub mod model;

pub use memory::{alloc_totals, rss_bytes, AllocTotals, CountingAlloc};

/// The floating overlay window.
pub mod window;

pub use window::{is_open, ticks_for_test, toggle, ToggleFrameOverlay};

//! Dev-only live frame overlay for GPUI apps.
#![warn(missing_docs)]

mod frames;
mod memory;
mod model;
mod window;

pub use memory::{alloc_totals, rss_bytes, AllocTotals, CountingAlloc};
pub use window::{is_open, toggle, ToggleFrameOverlay};

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use model::TICK;
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub use window::{rows_for_test, ticks_for_test};

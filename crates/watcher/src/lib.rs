//! FSEvents-based incremental watcher + replay, plus the directory
//! reconciliation/diff used by the daemon's `on_change`.

mod ffi;
mod marshal;
mod reconcile;
mod trampoline;
pub use reconcile::{reconcile, Diff};

/// FSEventStreamEventId — the replayable FSEvents sequence number.
pub type EventId = u64;

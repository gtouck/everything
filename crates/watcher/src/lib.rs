//! FSEvents-based incremental watcher + replay, plus the directory
//! reconciliation/diff used by the daemon's `on_change`.

mod ffi;
mod handle;
mod marshal;
mod reconcile;
mod start;
mod trampoline;
pub use handle::WatcherHandle;
pub use reconcile::{reconcile, Diff};
pub use start::start;

/// FSEventStreamEventId — the replayable FSEvents sequence number.
pub type EventId = u64;

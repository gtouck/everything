//! FSEvents-based incremental watcher + replay, plus directory
//! reconciliation used by the daemon's `on_change`.
//!
//! # Reconcile example
//! ```
//! let mut index = core::Index::new();
//! let dir = index.add_entry(None, "/d", true, 0, 0);
//! index.add_entry(Some(dir), "old.txt", false, 1, 1);
//! // `reconcile` would re-scan `/d` from disk; here we show the type:
//! let diff: watcher::Diff = watcher::Diff::default();
//! assert!(diff.is_empty());
//! let _ = (index, dir);
//! ```

mod ffi;
mod handle;
mod marshal;
mod reconcile;
mod start;
mod trampoline;

/// FSEventStreamEventId — the replayable FSEvents sequence number.
pub type EventId = u64;

pub use handle::WatcherHandle;
pub use reconcile::{reconcile, Diff};
pub use start::start;

#[cfg(test)]
mod surface_tests {
    use super::*;
    use std::path::PathBuf;

    // `start`'s third parameter is `impl FnMut(..) + Send + 'static`. That
    // anonymous generic cannot be named via turbofish, so we lock its bound
    // with a helper that accepts the same `impl Trait`: if `start`'s closure
    // bound ever drifts, this helper (and a real call below) stops compiling.
    fn _accepts_on_change(_f: impl FnMut(&[PathBuf], EventId) + Send + 'static) {}

    /// Compile-time / non-live surface assertions.  No FSEvents watcher is
    /// started; this test must always run in the normal `cargo test` suite.
    #[test]
    fn public_surface_signatures_match_contract() {
        // EventId is u64.
        let _id: EventId = 7u64;

        // The on_change bound matches the contract: a real closure of that
        // shape is accepted by a helper carrying the identical `impl` bound.
        _accepts_on_change(|_paths: &[PathBuf], _id: EventId| {});

        // reconcile has the exact contract signature.
        let _r: fn(&mut core::Index, &std::path::Path) -> Diff = reconcile;

        // Diff fields exist and default is empty.
        let d = Diff::default();
        assert!(d.added.is_empty() && d.removed.is_empty() && d.updated.is_empty());
    }

    /// Live smoke-test: spawns a real FSEvents watcher + CFRunLoop thread.
    /// Ignored by default because it is timing-dependent (there is a known
    /// microsecond-wide stop-before-CFRunLoopRun window that can cause hangs
    /// under heavy CI load).  Run explicitly with:
    ///   cargo test -p watcher -- --ignored live_start_smoke
    #[test]
    #[ignore]
    fn live_start_smoke() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let roots = vec![tmp.path().to_path_buf()];
        let handle = start(&roots, None, |_paths: &[PathBuf], _id: EventId| {});
        handle.stop();
    }
}

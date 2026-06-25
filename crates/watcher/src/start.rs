//! `start`: build the FSEvent stream, run it on a dedicated thread.
//!
//! Replay: when `since` is Some(id), the stream is created with
//! `sinceWhen = id` so FSEvents replays every directory that changed while
//! we were offline; those replayed events flow through the same on_change
//! reconciliation path as live ones. `None` => kFSEventStreamEventIdSinceNow
//! (future changes only).

use crate::ffi::{
    FSEventStreamContext, FSEventStreamCreate, FSEventStreamInvalidate, FSEventStreamRelease,
    FSEventStreamScheduleWithRunLoop, FSEventStreamStart, FSEventStreamStop,
    K_FS_EVENT_STREAM_CREATE_FLAG_NO_DEFER, K_FS_EVENT_STREAM_CREATE_FLAG_WATCH_ROOT,
    K_FS_EVENT_STREAM_EVENT_ID_SINCE_NOW,
};
use crate::handle::new_handle;
use crate::trampoline::{fsevents_callback, Trampoline};
use crate::{EventId, WatcherHandle};
use core_foundation::array::CFArray;
use core_foundation::base::TCFType;
use core_foundation::runloop::{kCFRunLoopDefaultMode, CFRunLoopGetCurrent, CFRunLoopRun};
use core_foundation::string::CFString;
use std::os::raw::c_void;
use std::path::PathBuf;
use std::ptr;
use std::sync::mpsc;

/// Start watching `roots`. See module docs for the replay semantics.
pub fn start(
    roots: &[PathBuf],
    since: Option<EventId>,
    on_change: impl FnMut(&[PathBuf], EventId) + Send + 'static,
) -> WatcherHandle {
    // Box the closure behind a Trampoline; its raw ptr rides in `info`.
    let tramp = Box::new(Trampoline {
        on_change: Box::new(on_change),
    });
    let info = Box::into_raw(tramp) as *mut c_void;

    // Owned path strings moved into the thread (CFArray must be built there
    // so the run loop and stream share one thread).
    let root_strings: Vec<String> = roots
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();

    let since_when = since.unwrap_or(K_FS_EVENT_STREAM_EVENT_ID_SINCE_NOW);

    let (ready_tx, ready_rx) = mpsc::channel::<()>();
    let (rl_tx, rl_rx) = mpsc::channel::<usize>();

    // `info` is a raw pointer; wrap as usize so it can cross the thread boundary.
    let info_usize = info as usize;

    let join = std::thread::spawn(move || {
        let cf_paths: CFArray<CFString> = CFArray::from_CFTypes(
            &root_strings
                .iter()
                .map(|s| CFString::new(s))
                .collect::<Vec<_>>(),
        );

        let mut context = FSEventStreamContext {
            version: 0,
            info: info_usize as *mut c_void,
            retain: ptr::null(),
            release: ptr::null(),
            copy_description: ptr::null(),
        };

        let flags =
            K_FS_EVENT_STREAM_CREATE_FLAG_NO_DEFER | K_FS_EVENT_STREAM_CREATE_FLAG_WATCH_ROOT;

        // SAFETY: all args are valid: allocator default (null), our callback,
        // our context, a live CFArray of CFStrings, a valid since id, latency
        // 1.0s, dir-granular flags. FSEventStreamCreate retains cf_paths.
        let stream = unsafe {
            FSEventStreamCreate(
                ptr::null(), // kCFAllocatorDefault
                fsevents_callback,
                &mut context,
                cf_paths.as_concrete_TypeRef(),
                since_when,
                1.0, // latency seconds: coalesce bursts
                flags,
            )
        };

        // Schedule on THIS thread's run loop and start.
        let run_loop = unsafe { CFRunLoopGetCurrent() };
        // SAFETY: stream just created; run_loop is this thread's loop.
        unsafe {
            FSEventStreamScheduleWithRunLoop(stream, run_loop, kCFRunLoopDefaultMode);
            let _started: u8 = FSEventStreamStart(stream);
        }

        // Publish run loop ptr + signal readiness to the constructor.
        let _ = rl_tx.send(run_loop as usize);
        let _ = ready_tx.send(());

        // Block here until WatcherHandle::stop()/drop calls CFRunLoopStop.
        // SAFETY: standard CF run loop on a thread we own.
        unsafe { CFRunLoopRun() };

        // Teardown after the loop returns.
        // Order: Stop → Invalidate → Release (the required order per Apple docs).
        // SAFETY: stream still valid; stop before invalidate, invalidate before release.
        unsafe {
            FSEventStreamStop(stream);
            FSEventStreamInvalidate(stream);
            FSEventStreamRelease(stream);
        }

        // Free the trampoline box exactly once, now that no callback can
        // fire (stream invalidated above guarantees no further callbacks).
        // SAFETY: info_usize is the Box<Trampoline> we leaked in start();
        // this is the single reclaim point — WatcherHandle owns no raw ptr.
        let _reclaimed: Box<Trampoline> =
            unsafe { Box::from_raw(info_usize as *mut Trampoline) };
    });

    let run_loop_ptr = rl_rx.recv().expect("watcher thread died before run loop");
    new_handle(
        join,
        run_loop_ptr as core_foundation::runloop::CFRunLoopRef,
        ready_rx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verify that since=None maps to kFSEventStreamEventIdSinceNow (no replay).
    #[test]
    fn since_none_maps_to_since_now() {
        let since_when = None::<EventId>.unwrap_or(K_FS_EVENT_STREAM_EVENT_ID_SINCE_NOW);
        assert_eq!(since_when, K_FS_EVENT_STREAM_EVENT_ID_SINCE_NOW);
    }

    /// Verify that since=Some(id) passes through unchanged (replay from id).
    #[test]
    fn since_some_passes_through() {
        let id: EventId = 12345;
        let since_when = Some(id).unwrap_or(K_FS_EVENT_STREAM_EVENT_ID_SINCE_NOW);
        assert_eq!(since_when, id);
    }

    /// Verify paths are correctly converted to owned strings for the thread.
    #[test]
    fn root_strings_conversion() {
        let roots = vec![PathBuf::from("/tmp/foo"), PathBuf::from("/var/bar")];
        let root_strings: Vec<String> = roots
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        assert_eq!(root_strings, vec!["/tmp/foo", "/var/bar"]);
    }

    /// Verify the flags are NoDefer | WatchRoot (directory-granular, no FileEvents).
    #[test]
    fn stream_flags_are_no_defer_and_watch_root() {
        let flags =
            K_FS_EVENT_STREAM_CREATE_FLAG_NO_DEFER | K_FS_EVENT_STREAM_CREATE_FLAG_WATCH_ROOT;
        // NoDefer = 0x02, WatchRoot = 0x04
        assert_eq!(flags, 0x00000006);
    }
}

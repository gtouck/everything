//! C<->Rust bridge: a boxed closure reached through FSEvents' `info` ptr.

use crate::marshal::marshal_events;
use std::os::raw::{c_char, c_void};
use std::path::PathBuf;

/// Holds the user's `on_change` closure across the FFI boundary.
#[allow(dead_code)] // consumed by the stream builder in a future task
pub(crate) struct Trampoline {
    pub(crate) on_change: Box<dyn FnMut(&[PathBuf], crate::EventId) + Send + 'static>,
}

#[allow(dead_code)] // registered with FSEventStreamCreate in a future task
/// The C callback FSEvents invokes on the run-loop thread.
///
/// # Safety
/// FSEvents guarantees:
/// - `info` is exactly the `*mut Trampoline` we stored in the stream's
///   `FSEventStreamContext::info`; it is alive for the stream's lifetime.
/// - `event_paths` is a `*const *const c_char` of length `num_events`.
/// - `event_ids` is a `*const u64` of length `num_events`.
/// - This runs only on our single dispatch thread, so the `&mut` to the
///   closure is never aliased.
pub(crate) extern "C" fn fsevents_callback(
    _stream: crate::ffi::FSEventStreamRef,
    info: *mut c_void,
    num_events: usize, // C size_t — matches the FSEventStreamCallback alias in ffi.rs
    event_paths: *mut c_void,
    _event_flags: *const crate::ffi::FSEventStreamEventFlags,
    event_ids: *const crate::ffi::FSEventStreamEventId,
) {
    if info.is_null() {
        return;
    }
    // SAFETY: `info` is our boxed Trampoline; we borrow it, never free it
    // here (start() frees it after FSEventStreamInvalidate).
    let tramp: &mut Trampoline = unsafe { &mut *(info as *mut Trampoline) };

    let n = num_events;
    let paths_ptr = event_paths as *const *const c_char;

    // SAFETY: shapes guaranteed by FSEvents (see fn-level safety doc).
    let (paths, max_id) = unsafe { marshal_events(n, paths_ptr, event_ids) };

    if !paths.is_empty() {
        (tramp.on_change)(&paths, max_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::sync::{Arc, Mutex};

    #[test]
    fn callback_invokes_boxed_closure_with_marshalled_batch() {
        let seen: Arc<Mutex<Vec<(Vec<PathBuf>, crate::EventId)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let seen2 = Arc::clone(&seen);

        let tramp = Box::new(Trampoline {
            on_change: Box::new(move |paths: &[PathBuf], id: crate::EventId| {
                seen2.lock().unwrap().push((paths.to_vec(), id));
            }),
        });
        let info = Box::into_raw(tramp) as *mut c_void;

        let c0 = CString::new("/x/dir").unwrap();
        let ptrs: [*const c_char; 1] = [c0.as_ptr()];
        let flags: [u32; 1] = [0];
        let ids: [u64; 1] = [99];

        // Invoke exactly as FSEvents would.
        super::fsevents_callback(
            std::ptr::null_mut(),
            info,
            1usize,
            ptrs.as_ptr() as *mut c_void,
            flags.as_ptr(),
            ids.as_ptr(),
        );

        let got = seen.lock().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, vec![PathBuf::from("/x/dir")]);
        assert_eq!(got[0].1, 99);

        // Reclaim the box so the test does not leak (real teardown is in start()).
        let _reclaimed = unsafe { Box::from_raw(info as *mut Trampoline) };
        drop((c0,));
    }
}

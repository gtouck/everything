//! Marshal FSEvents C callback payloads into Rust values.

use std::ffi::CStr;
use std::os::raw::c_char;
use std::path::PathBuf;

/// Marshal a batch of FSEvents into `(paths, max_event_id)`.
///
/// # Safety
/// - `event_paths` must point to an array of `num_events` valid
///   `*const c_char`, each a NUL-terminated UTF-8 string (FSEvents
///   guarantees UTF-8 file system paths).
/// - `event_ids` must point to an array of `num_events` `u64`.
/// - Both arrays and the strings they reference must stay valid for the
///   duration of this call (they do: FSEvents owns them for the callback).
/// - When `num_events == 0`, the pointers may be null and are not read.
#[allow(dead_code)] // called by the FSEvents stream watcher in a future task
pub(crate) unsafe fn marshal_events(
    num_events: usize,
    event_paths: *const *const c_char,
    event_ids: *const u64,
) -> (Vec<PathBuf>, crate::EventId) {
    let mut paths = Vec::with_capacity(num_events);
    let mut max_id: crate::EventId = 0;

    for i in 0..num_events {
        // SAFETY: i < num_events, array has num_events valid c_char ptrs.
        let cstr_ptr = *event_paths.add(i);
        if cstr_ptr.is_null() {
            continue;
        }
        // SAFETY: cstr_ptr is a NUL-terminated UTF-8 path from FSEvents.
        let bytes = CStr::from_ptr(cstr_ptr).to_bytes();
        let s = String::from_utf8_lossy(bytes).into_owned();
        paths.push(PathBuf::from(s));

        // SAFETY: i < num_events, ids array has num_events valid u64.
        let id = *event_ids.add(i);
        if id > max_id {
            max_id = id;
        }
    }

    (paths, max_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn marshal_events_reads_paths_and_max_id() {
        // Build a synthetic C "*const *const c_char" array of 2 paths.
        let c0 = CString::new("/tmp/a").unwrap();
        let c1 = CString::new("/tmp/b").unwrap();
        let ptrs: [*const c_char; 2] = [c0.as_ptr(), c1.as_ptr()];
        let ids: [u64; 2] = [42, 7]; // max is 42

        let (paths, max_id) = unsafe {
            super::marshal_events(2, ptrs.as_ptr(), ids.as_ptr())
        };

        assert_eq!(paths, vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]);
        assert_eq!(max_id, 42);
        // keep CStrings alive until after the call
        drop((c0, c1));
    }

    #[test]
    fn marshal_events_zero_is_empty() {
        let (paths, max_id) = unsafe {
            super::marshal_events(0, std::ptr::null(), std::ptr::null())
        };
        assert!(paths.is_empty());
        assert_eq!(max_id, 0);
    }
}

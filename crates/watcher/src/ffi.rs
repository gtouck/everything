//! Hand-written FFI to the macOS CoreServices FSEvents API.
//!
//! We declare the symbols ourselves (linking against the `CoreServices`
//! framework, pulled in transitively by `core-foundation`/`fsevent-sys`)
//! so the shapes are explicit and match the Crate Interface Contracts.
#![allow(dead_code, non_upper_case_globals, non_camel_case_types)]

use core_foundation::array::CFArrayRef;
use core_foundation::base::{CFAllocatorRef, CFIndex};
use core_foundation::date::CFTimeInterval;
use core_foundation::runloop::CFRunLoopRef;
use core_foundation::string::CFStringRef;

/// Opaque FSEventStream handle.
pub(crate) type FSEventStreamRef = *mut ::std::os::raw::c_void;
/// FSEventStreamEventId — the replayable event sequence number.
pub(crate) type FSEventStreamEventId = u64;
/// Bit flags passed at stream creation.
pub(crate) type FSEventStreamCreateFlags = u32;
/// Per-event flags delivered in the callback.
pub(crate) type FSEventStreamEventFlags = u32;

/// Context blob FSEvents threads through to every callback invocation.
/// `info` carries our boxed trampoline (the user closure + marshalling).
#[repr(C)]
pub(crate) struct FSEventStreamContext {
    pub version: CFIndex,
    pub info: *mut ::std::os::raw::c_void,
    pub retain: *const ::std::os::raw::c_void,
    pub release: *const ::std::os::raw::c_void,
    pub copy_description: *const ::std::os::raw::c_void,
}

/// The C callback signature FSEvents calls on the run-loop thread.
///
/// `event_paths` is, with the default (non-CFArray) flag set, a
/// `*const *const c_char` — an array of `num_events` UTF-8 C strings.
///
/// `num_events` is the C `size_t` from the real `FSEventStreamCallback`. We
/// spell it `usize`, which is ABI-equivalent to `size_t` (8 bytes) on the
/// project's targets (`aarch64-apple-darwin`/`x86_64-apple-darwin`); the
/// Crate Interface Contracts state this parameter as `libc::size_t`.
pub(crate) type FSEventStreamCallback = extern "C" fn(
    stream: FSEventStreamRef,
    info: *mut ::std::os::raw::c_void,
    num_events: usize, // C size_t (ABI-equivalent to libc::size_t on these targets)
    event_paths: *mut ::std::os::raw::c_void, // *const *const c_char
    event_flags: *const FSEventStreamEventFlags,
    event_ids: *const FSEventStreamEventId,
);

// Stream creation flags.
pub(crate) const K_FS_EVENT_STREAM_CREATE_FLAG_NONE: FSEventStreamCreateFlags = 0x00000000;
/// Deliver events as soon as possible after the first (lower latency).
pub(crate) const K_FS_EVENT_STREAM_CREATE_FLAG_NO_DEFER: FSEventStreamCreateFlags = 0x00000002;
/// Also notify when a watched root itself is moved/renamed/deleted.
pub(crate) const K_FS_EVENT_STREAM_CREATE_FLAG_WATCH_ROOT: FSEventStreamCreateFlags = 0x00000004;
/// File-granular events. We intentionally do NOT set this: our diff is
/// directory-granular (see crate contract). Declared for completeness.
pub(crate) const K_FS_EVENT_STREAM_CREATE_FLAG_FILE_EVENTS: FSEventStreamCreateFlags = 0x00000010;
/// Sentinel: only watch changes from "now" forward (no replay).
pub(crate) const K_FS_EVENT_STREAM_EVENT_ID_SINCE_NOW: FSEventStreamEventId =
    0xFFFFFFFFFFFFFFFF;

extern "C" {
    pub(crate) fn FSEventStreamCreate(
        allocator: CFAllocatorRef,
        callback: FSEventStreamCallback,
        context: *mut FSEventStreamContext,
        paths_to_watch: CFArrayRef,
        since_when: FSEventStreamEventId,
        latency: CFTimeInterval,
        flags: FSEventStreamCreateFlags,
    ) -> FSEventStreamRef;

    pub(crate) fn FSEventStreamSetDispatchQueue(
        stream: FSEventStreamRef,
        q: *const ::std::os::raw::c_void,
    );

    pub(crate) fn FSEventStreamScheduleWithRunLoop(
        stream: FSEventStreamRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFStringRef,
    );

    pub(crate) fn FSEventStreamStart(stream: FSEventStreamRef) -> ::std::os::raw::c_uchar;
    pub(crate) fn FSEventStreamStop(stream: FSEventStreamRef);
    pub(crate) fn FSEventStreamInvalidate(stream: FSEventStreamRef);
    pub(crate) fn FSEventStreamRelease(stream: FSEventStreamRef);
}

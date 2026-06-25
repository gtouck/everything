//! WatcherHandle: owns the dispatch thread + its run loop; stops/joins it.

use core_foundation::runloop::{CFRunLoopRef, CFRunLoopStop};
use std::sync::mpsc::Receiver;
use std::thread::JoinHandle;

/// A `CFRunLoopRef` we may legally signal (`CFRunLoopStop`) from another
/// thread. CoreFoundation documents run-loop refs as safe to stop from any
/// thread, which is the only cross-thread operation we perform.
struct SendRunLoop(CFRunLoopRef);
// SAFETY: see type doc; we only ever call CFRunLoopStop on it.
unsafe impl Send for SendRunLoop {}

/// Owns the running FSEvent stream + its dispatch thread.
pub struct WatcherHandle {
    join: Option<JoinHandle<()>>,
    run_loop: SendRunLoop,
    stopped: bool,
}

#[allow(dead_code)]
pub(crate) fn new_handle(
    join: JoinHandle<()>,
    run_loop: CFRunLoopRef,
    ready_rx: Receiver<()>,
) -> WatcherHandle {
    // Block until the thread reports its run loop is live, so a caller that
    // immediately drops the handle still has a real loop to stop.
    let _ = ready_rx.recv();
    WatcherHandle {
        join: Some(join),
        run_loop: SendRunLoop(run_loop),
        stopped: false,
    }
}

impl WatcherHandle {
    /// Stop the stream/run loop and join the dispatch thread. Idempotent.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        // SAFETY: run_loop is the dispatch thread's CFRunLoop; stopping it
        // is documented as thread-safe and breaks CFRunLoopRun there.
        unsafe { CFRunLoopStop(self.run_loop.0) };
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_foundation::date::CFAbsoluteTimeGetCurrent;
    use core_foundation::runloop::{
        kCFRunLoopDefaultMode, CFRunLoopAddTimer, CFRunLoopGetCurrent, CFRunLoopTimerCreate,
        CFRunLoopTimerRef,
    };
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::mpsc;

    /// No-op timer callback; the timer is only used to keep the run loop alive.
    extern "C" fn noop_timer_cb(_timer: CFRunLoopTimerRef, _info: *mut c_void) {}

    /// A live-FSEvents/run-loop lifecycle test. It deterministically blocks
    /// the dispatch thread inside `CFRunLoopRun` by attaching a far-future
    /// timer (a run loop with no sources/timers returns *immediately*, which
    /// would make the test prove nothing), then verifies `stop()` breaks the
    /// loop and joins. A timeout watchdog fails loudly rather than hanging
    /// forever if `CFRunLoopStop` is ever lost. Marked `#[ignore]` because it
    /// drives a real CoreFoundation run loop; run it manually with
    /// `cargo test -p watcher -- --ignored`.
    #[test]
    #[ignore = "drives a real CFRunLoop; run manually with --ignored"]
    fn stop_is_idempotent_and_joins() {
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let (rl_tx, rl_rx) = mpsc::channel::<usize>();

        let join = std::thread::spawn(move || {
            let rl = unsafe { CFRunLoopGetCurrent() };
            // Attach a far-future (year ~+100) one-shot timer so the run loop
            // has a source and blocks in CFRunLoopRun instead of returning
            // immediately. We never let it fire.
            unsafe {
                let fire_at = CFAbsoluteTimeGetCurrent() + 3.15e9; // ~100 years
                let timer: CFRunLoopTimerRef = CFRunLoopTimerCreate(
                    ptr::null(),     // default allocator
                    fire_at,         // first fire date
                    0.0,             // interval (one-shot)
                    0,               // flags
                    0,               // order
                    noop_timer_cb,       // required fn ptr; timer never fires (far-future date)
                    ptr::null_mut(), // no context
                );
                CFRunLoopAddTimer(rl, timer, kCFRunLoopDefaultMode);
            }
            rl_tx.send(rl as usize).unwrap();
            ready_tx.send(()).unwrap();
            // Run the loop; CFRunLoopStop from stop() returns it.
            unsafe { core_foundation::runloop::CFRunLoopRun() };
        });

        let rl = rl_rx.recv().unwrap() as CFRunLoopRef;
        let handle = new_handle(join, rl, ready_rx);

        // Run stop()+join under a watchdog: if CFRunLoopStop is ever lost the
        // test fails loudly instead of hanging the suite.
        let (done_tx, done_rx) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            handle.stop(); // consumes; Drop also runs shutdown() but stopped==true.
            let _ = done_tx.send(());
        });
        match done_rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(()) => {} // stop() returned and the dispatch thread joined
            Err(_) => panic!("stop() did not return within 5s — CFRunLoopStop was lost"),
        }
    }
}

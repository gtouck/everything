use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::Config;
use crate::{index_build, server, SAVE_INTERVAL};

/// Shared persistence state: a dirty flag plus the latest watcher event id,
/// and the Unix-second timestamp of the last index mutation.
/// Cloned across the watcher callback, the periodic timer thread, and the
/// shutdown handler. All fields are atomics behind `Arc`, so it is `Send +
/// Sync` and cheap to clone.
#[derive(Clone)]
pub struct SaveState {
    dirty: Arc<AtomicBool>,
    /// Exposed as a public Arc so the server accept loop can read it without
    /// going through `SaveState` (avoids passing the whole SaveState into the
    /// server layer, which has no need for persistence methods).
    pub last_event_id: Arc<AtomicU64>,
    /// Unix seconds of the most recent watcher-triggered index change.
    /// Zero means "never modified since daemon start". Exposed for the server
    /// accept loop, same rationale as `last_event_id`.
    pub last_modified: Arc<AtomicI64>,
}

impl SaveState {
    /// Start clean, resuming from `last_event_id`.
    pub fn new(last_event_id: watcher::EventId) -> SaveState {
        SaveState {
            dirty: Arc::new(AtomicBool::new(false)),
            last_event_id: Arc::new(AtomicU64::new(last_event_id)),
            last_modified: Arc::new(AtomicI64::new(0)),
        }
    }

    /// Mark the index as having unsaved changes, and record the current
    /// wall-clock time (Unix seconds) as `last_modified`.
    pub fn mark_dirty(&self) {
        // Record the current time before setting the dirty flag so a concurrent
        // reader of last_modified never sees dirty=true but last_modified=0.
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        self.last_modified.store(now_secs, Ordering::SeqCst);
        self.dirty.store(true, Ordering::SeqCst);
    }

    /// Record the newest watcher event id observed (persisted on next save).
    pub fn set_event_id(&self, id: watcher::EventId) {
        self.last_event_id.store(id, Ordering::SeqCst);
    }

    /// Save iff dirty. Clears the dirty flag only on a successful write.
    /// Returns whether a write occurred.
    pub fn save_if_dirty(
        &self,
        index: &Arc<RwLock<core::Index>>,
        snapshot_path: &std::path::Path,
    ) -> std::io::Result<bool> {
        if !self.dirty.swap(false, Ordering::SeqCst) {
            return Ok(false);
        }
        match self.write(index, snapshot_path) {
            Ok(()) => Ok(true),
            Err(e) => {
                // Re-arm the flag so a failed save is retried next tick.
                self.dirty.store(true, Ordering::SeqCst);
                Err(e)
            }
        }
    }

    /// Save unconditionally (used on shutdown). Leaves the dirty flag as-is.
    pub fn save_now(
        &self,
        index: &Arc<RwLock<core::Index>>,
        snapshot_path: &std::path::Path,
    ) -> std::io::Result<()> {
        self.write(index, snapshot_path)
    }

    fn write(
        &self,
        index: &Arc<RwLock<core::Index>>,
        snapshot_path: &std::path::Path,
    ) -> std::io::Result<()> {
        let id = self.last_event_id.load(Ordering::SeqCst);
        let guard = index.read().expect("index RwLock poisoned");
        persist::save(&guard, id, snapshot_path)
    }
}

/// Reconcile one changed directory against the index (watcher contract).
///
/// 1. Resolve the dir's entry; unknown dir => nothing to do.
/// 2. Re-scan the directory; scan error (e.g. it was deleted) => bail, a
///    parent-level event will reconcile the removal.
/// 3. Diff fresh children (by name) against current children:
///      - fresh-only        => add_entry
///      - old-only          => remove_subtree
///      - both, attrs differ => remove + re-add with fresh attrs
///
/// Note: "update in place" is implemented as remove + re-add because Entry
/// fields are not directly mutable through the public API surface. This is
/// semantically equivalent and the simplest correct approach given the contract.
pub fn reconcile_dir(index: &mut core::Index, path: &Path) {
    let dir = match index.dir_idx(path) {
        Some(idx) => idx,
        None => return,
    };
    let fresh = match scanner::scan_dir(path) {
        Ok(entries) => entries,
        Err(_) => return,
    };

    // Map current children: name -> (entry idx, is_dir, size, mtime).
    let mut old: HashMap<String, (u32, bool, u64, i64)> = HashMap::new();
    for child in index.children(dir) {
        let child_path = index.reconstruct_path(child);
        let name = child_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let entry = index.entries[child as usize];
        let is_dir = entry.flags & core::Flags::DIR.bits() != 0;
        old.insert(name, (child, is_dir, entry.size, entry.mtime));
    }

    let mut fresh_names: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    for raw in &fresh {
        fresh_names.insert(raw.name.clone());
        match old.get(&raw.name) {
            None => {
                // New child.
                index.add_entry(
                    Some(dir),
                    &raw.name,
                    raw.is_dir,
                    raw.size,
                    raw.mtime,
                );
            }
            Some(&(child_idx, _is_dir, old_size, old_mtime)) => {
                // Present in both: update in place iff attributes changed.
                if old_size != raw.size || old_mtime != raw.mtime {
                    index.remove_subtree(child_idx);
                    index.add_entry(
                        Some(dir),
                        &raw.name,
                        raw.is_dir,
                        raw.size,
                        raw.mtime,
                    );
                }
            }
        }
    }

    // Anything in old but not in fresh was deleted.
    for (name, (child_idx, _, _, _)) in &old {
        if !fresh_names.contains(name) {
            index.remove_subtree(*child_idx);
        }
    }
}

/// Install a SIGTERM/SIGINT handler that flips `FLAG` to true. Signal-safe:
/// the handler does nothing but a relaxed atomic store.
static SHUTDOWN: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_signal(_sig: libc::c_int) {
    // Async-signal-safe: only an atomic store, no allocation or locking.
    SHUTDOWN.store(true, Ordering::SeqCst);
}

/// SAFETY: `sigaction` with an async-signal-safe handler that only performs an
/// atomic store is sound. We install it once at startup before spawning the
/// worker threads. `libc::sigaction` is zero-initialized via `mem::zeroed`,
/// which is valid for the C `struct sigaction` POD layout on macOS.
unsafe fn install_shutdown_handler() {
    let mut action: libc::sigaction = std::mem::zeroed();
    action.sa_sigaction = handle_signal as *const () as usize;
    libc::sigemptyset(&mut action.sa_mask);
    action.sa_flags = 0;
    libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut());
    libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
}

/// Orchestration entry point. Never returns under normal operation.
pub fn run(config: Config) -> ! {
    // 0. Full Disk Access check (spec §5): warn the user BEFORE the scan if
    //    FDA is missing, so they are not silently handed a partial index.
    let _fda_ok = crate::fda::warn_if_no_full_disk_access();

    // 1. Build the index (snapshot or full scan) and its resume event id.
    let (index, last_event_id) = index_build::build_index(&config);
    let index = Arc::new(RwLock::new(index));

    // Shared persistence state, seeded with the resume point.
    let save_state = SaveState::new(last_event_id);

    // 2. Install the shutdown signal handler.
    // SAFETY: see install_shutdown_handler's contract.
    unsafe { install_shutdown_handler() };

    // 3. Start the watcher. Its callback locks the index for write, reconciles
    //    each changed dir, advances the event id, and marks the state dirty.
    let since: Option<watcher::EventId> = if last_event_id == 0 {
        None
    } else {
        Some(last_event_id)
    };
    let watch_index = index.clone();
    let watch_state = save_state.clone();
    let _watcher = watcher::start(&config.roots, since, move |paths, event_id| {
        {
            let mut guard = watch_index.write().expect("index RwLock poisoned");
            for path in paths {
                reconcile_dir(&mut guard, path);
            }
        }
        watch_state.set_event_id(event_id);
        watch_state.mark_dirty();
    });

    // 4. Periodic save timer: every SAVE_INTERVAL, persist iff dirty. Also the
    //    place where we honor the shutdown flag with a final save + exit.
    let timer_index = index.clone();
    let timer_state = save_state.clone();
    let snapshot_path = config.snapshot_path.clone();
    thread::spawn(move || loop {
        // Wake frequently enough to react to shutdown promptly, but only
        // persist on the SAVE_INTERVAL cadence.
        let tick = Duration::from_millis(500);
        let mut elapsed = Duration::ZERO;
        while elapsed < SAVE_INTERVAL {
            if SHUTDOWN.load(Ordering::SeqCst) {
                let _ = timer_state.save_now(&timer_index, &snapshot_path);
                std::process::exit(0);
            }
            thread::sleep(tick);
            elapsed += tick;
        }
        if let Err(e) = timer_state.save_if_dirty(&timer_index, &snapshot_path) {
            eprintln!("daemon: periodic save failed: {e}");
        }
    });

    // 5. Bind the socket and serve forever on this thread.
    let listener = match server::bind_listener(&config.socket_path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("daemon: failed to bind {:?}: {e}", config.socket_path);
            std::process::exit(1);
        }
    };
    // Clone the shared Arcs so the accept loop can read them for Status responses.
    let server_event_id = save_state.last_event_id.clone();
    let server_last_modified = save_state.last_modified.clone();
    if let Err(e) = server::accept_loop(listener, index, server_event_id, server_last_modified) {
        eprintln!("daemon: accept loop ended: {e}");
    }
    // accept_loop only returns on a fatal listener error; treat as exit.
    std::process::exit(1);
}

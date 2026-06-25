// filled in Task daemon-9 (orchestration entry point)

pub fn run() {}

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// Shared persistence state: a dirty flag plus the latest watcher event id.
/// Cloned across the watcher callback, the periodic timer thread, and the
/// shutdown handler. All fields are atomics behind `Arc`, so it is `Send +
/// Sync` and cheap to clone.
#[derive(Clone)]
pub struct SaveState {
    dirty: Arc<AtomicBool>,
    last_event_id: Arc<AtomicU64>,
}

impl SaveState {
    /// Start clean, resuming from `last_event_id`.
    pub fn new(last_event_id: watcher::EventId) -> SaveState {
        SaveState {
            dirty: Arc::new(AtomicBool::new(false)),
            last_event_id: Arc::new(AtomicU64::new(last_event_id)),
        }
    }

    /// Mark the index as having unsaved changes.
    pub fn mark_dirty(&self) {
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

use std::collections::HashMap;
use std::path::Path;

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

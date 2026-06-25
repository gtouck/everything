// filled in Task daemon-9 (orchestration entry point)

pub fn run() {}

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

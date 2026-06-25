//! Directory reconciliation: re-scan a changed dir, diff against the index.

use std::collections::HashMap;
use std::path::Path;

/// What a single-directory reconcile changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub updated: Vec<String>,
}

impl Diff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.updated.is_empty()
    }
}

/// The bare file-name segment of a child entry, used as the diff key.
///
/// The root for a child is its parent dir, so `reconstruct_path` of the
/// child ends in the child's own name; we take the final component.
pub(crate) fn child_name(index: &core::Index, child_idx: u32) -> String {
    let path = index.reconstruct_path(child_idx);
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Reconcile `index`'s view of `dir_idx`'s children against `fresh`.
/// Pure (no IO): the daemon's on_change does the scan, calls this with
/// the scanned RawEntry set. Returns the applied Diff.
pub(crate) fn reconcile_children(
    index: &mut core::Index,
    dir_idx: u32,
    fresh: &[scanner::RawEntry],
) -> Diff {
    let mut diff = Diff::default();

    // Snapshot existing child name -> idx BEFORE mutating.
    let mut old_by_name: HashMap<String, u32> = HashMap::new();
    for child in index.children(dir_idx) {
        old_by_name.insert(child_name(index, child), child);
    }

    // Set of names present in the fresh scan, for fast "still there?" lookup.
    let mut fresh_names: std::collections::HashSet<&str> =
        std::collections::HashSet::new();
    for fe in fresh {
        fresh_names.insert(fe.name.as_str());
    }

    // Removals: old names no longer in fresh -> drop the subtree.
    // Collect first to avoid mutating while iterating the map.
    let mut to_remove: Vec<(String, u32)> = Vec::new();
    for (name, idx) in &old_by_name {
        if !fresh_names.contains(name.as_str()) {
            to_remove.push((name.clone(), *idx));
        }
    }
    for (name, idx) in to_remove {
        index.remove_subtree(idx);
        old_by_name.remove(&name);
        diff.removed.push(name);
    }

    // Additions + in-place updates.
    for fe in fresh {
        match old_by_name.get(&fe.name).copied() {
            None => {
                index.add_entry(Some(dir_idx), &fe.name, fe.is_dir, fe.size, fe.mtime);
                diff.added.push(fe.name.clone());
            }
            Some(existing) => {
                let e = index.entries[existing as usize];
                if e.size != fe.size || e.mtime != fe.mtime {
                    // No metadata setter in the contract: re-add under the
                    // same parent with fresh metadata, drop the stale entry.
                    index.remove_subtree(existing);
                    index.add_entry(Some(dir_idx), &fe.name, fe.is_dir, fe.size, fe.mtime);
                    diff.updated.push(fe.name.clone());
                }
            }
        }
    }

    diff
}

/// Reconcile a single changed directory against the index by re-scanning it
/// with `scanner::scan_dir` and applying the child diff.
///
/// Returns an empty Diff (no panic, no error) when:
///   - the path is not a tracked directory (dir_idx == None), or
///   - the re-scan fails (e.g. the dir was deleted between event and scan).
/// The daemon ignores these and moves on; a deletion is caught when the
/// PARENT dir's event reconciles the now-missing child.
pub fn reconcile(index: &mut core::Index, path: &Path) -> Diff {
    let dir_idx = match index.dir_idx(path) {
        Some(i) => i,
        None => return Diff::default(),
    };
    let fresh = match scanner::scan_dir(path) {
        Ok(v) => v,
        Err(_) => return Diff::default(),
    };
    reconcile_children(index, dir_idx, &fresh)
}

#[cfg(test)]
mod tests {
    use core::Index;
    use super::{child_name, reconcile_children};

    fn raw(name: &str, is_dir: bool, size: u64, mtime: i64) -> scanner::RawEntry {
        scanner::RawEntry { name: name.to_string(), is_dir, size, mtime }
    }

    #[test]
    fn child_name_returns_file_name_segment() {
        let mut index = Index::new();
        // root "/a", child "/a/b.txt"
        let root = index.add_entry(None, "/a", true, 0, 0);
        let _root_path = index.reconstruct_path(root); // sanity: "/a"
        let child = index.add_entry(Some(root), "b.txt", false, 10, 100);
        assert_eq!(child_name(&index, child), "b.txt");
    }

    #[test]
    fn reconcile_children_removes_vanished_names() {
        let mut index = core::Index::new();
        let dir = index.add_entry(None, "/d", true, 0, 0);
        index.add_entry(Some(dir), "keep.txt", false, 1, 1);
        let gone = index.add_entry(Some(dir), "gone.txt", false, 2, 2);
        let _ = gone;

        // fresh dir no longer contains gone.txt.
        let fresh = vec![raw("keep.txt", false, 1, 1)];
        let diff = reconcile_children(&mut index, dir, &fresh);

        assert!(diff.added.is_empty());
        assert_eq!(diff.removed, vec!["gone.txt".to_string()]);

        let names: Vec<String> =
            index.children(dir).into_iter().map(|c| child_name(&index, c)).collect();
        assert_eq!(names, vec!["keep.txt".to_string()]);
    }

    #[test]
    fn reconcile_children_removes_vanished_subtree_recursively() {
        let mut index = core::Index::new();
        let dir = index.add_entry(None, "/d", true, 0, 0);
        let sub = index.add_entry(Some(dir), "sub", true, 0, 0);
        index.add_entry(Some(sub), "leaf.txt", false, 3, 3);

        // "sub" vanished entirely; its leaf must go with it.
        let fresh: Vec<scanner::RawEntry> = vec![];
        let diff = reconcile_children(&mut index, dir, &fresh);

        assert_eq!(diff.removed, vec!["sub".to_string()]);
        assert!(index.children(dir).is_empty());
    }

    #[test]
    fn reconcile_children_adds_new_names() {
        let mut index = core::Index::new();
        let dir = index.add_entry(None, "/d", true, 0, 0);
        index.add_entry(Some(dir), "old.txt", false, 1, 1);

        // fresh dir has the old file plus a brand new one.
        let fresh = vec![raw("old.txt", false, 1, 1), raw("new.txt", false, 2, 2)];
        let diff = reconcile_children(&mut index, dir, &fresh);

        assert_eq!(diff.added, vec!["new.txt".to_string()]);
        assert!(diff.removed.is_empty());
        assert!(diff.updated.is_empty());

        // new.txt is now a child of dir.
        let names: Vec<String> =
            index.children(dir).into_iter().map(|c| child_name(&index, c)).collect();
        assert!(names.contains(&"new.txt".to_string()));
        assert!(names.contains(&"old.txt".to_string()));
    }

    #[test]
    fn reconcile_children_updates_changed_size_or_mtime() {
        let mut index = core::Index::new();
        let dir = index.add_entry(None, "/d", true, 0, 0);
        let f = index.add_entry(Some(dir), "f.txt", false, 10, 100);

        // Confirm starting metadata.
        assert_eq!(index.entries[f as usize].size, 10);
        assert_eq!(index.entries[f as usize].mtime, 100);

        // fresh: same name, grown + newer mtime.
        let fresh = vec![raw("f.txt", false, 99, 200)];
        let diff = reconcile_children(&mut index, dir, &fresh);

        assert!(diff.added.is_empty());
        assert!(diff.removed.is_empty());
        assert_eq!(diff.updated, vec!["f.txt".to_string()]);

        // Exactly one child named f.txt, now carrying the new metadata.
        let kids = index.children(dir);
        assert_eq!(kids.len(), 1);
        let kid = kids[0];
        assert_eq!(child_name(&index, kid), "f.txt");
        assert_eq!(index.entries[kid as usize].size, 99);
        assert_eq!(index.entries[kid as usize].mtime, 200);
    }

    #[test]
    fn reconcile_children_no_change_yields_empty_diff() {
        let mut index = core::Index::new();
        let dir = index.add_entry(None, "/d", true, 0, 0);
        index.add_entry(Some(dir), "f.txt", false, 10, 100);

        let fresh = vec![raw("f.txt", false, 10, 100)];
        let diff = reconcile_children(&mut index, dir, &fresh);
        assert!(diff.is_empty());
    }
}

//! Directory reconciliation: re-scan a changed dir, diff against the index.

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
#[allow(dead_code)]
pub(crate) fn child_name(index: &core::Index, child_idx: u32) -> String {
    let path = index.reconstruct_path(child_idx);
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use core::Index;
    use super::child_name;

    #[test]
    fn child_name_returns_file_name_segment() {
        let mut index = Index::new();
        // root "/a", child "/a/b.txt"
        let root = index.add_entry(None, "/a", true, 0, 0);
        let _root_path = index.reconstruct_path(root); // sanity: "/a"
        let child = index.add_entry(Some(root), "b.txt", false, 10, 100);
        assert_eq!(child_name(&index, child), "b.txt");
    }
}

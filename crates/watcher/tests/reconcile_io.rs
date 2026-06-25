use std::fs;
use std::path::PathBuf;

/// Build an index whose only tracked dir is `dir`, with `children`
/// pre-registered, so reconcile can resolve and diff it.
fn index_with_dir(dir: &std::path::Path, children: &[(&str, bool, u64, i64)]) -> (core::Index, u32) {
    let mut index = core::Index::new();
    let d = index.add_entry(None, dir.to_str().unwrap(), true, 0, 0);
    for (name, is_dir, size, mtime) in children {
        index.add_entry(Some(d), name, *is_dir, *size, *mtime);
    }
    (index, d)
}

#[test]
fn reconcile_detects_new_file_on_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let dir: PathBuf = tmp.path().to_path_buf();
    fs::write(dir.join("existing.txt"), b"hi").unwrap();

    // Index knows about existing.txt only.
    let (mut index, _d) = index_with_dir(&dir, &[("existing.txt", false, 2, 0)]);

    // Now a new file appears on disk.
    fs::write(dir.join("fresh.txt"), b"yo").unwrap();

    let diff = watcher::reconcile(&mut index, &dir);
    assert!(diff.added.contains(&"fresh.txt".to_string()), "diff = {:?}", diff);
}

#[test]
fn reconcile_unknown_dir_is_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let mut index = core::Index::new(); // nothing registered
    let diff = watcher::reconcile(&mut index, tmp.path());
    assert!(diff.is_empty());
}

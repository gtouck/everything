use std::fs;
use std::path::PathBuf;

use ipc::Mode;

#[test]
fn build_index_falls_back_to_full_scan_when_no_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    // A small tree to scan.
    let root = tmp.path().join("tree");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("alpha.txt"), b"a").unwrap();
    fs::write(root.join("beta.txt"), b"b").unwrap();

    let support = tmp.path().join("support");
    fs::create_dir_all(&support).unwrap();
    let mut cfg = daemon::config::from_support_dir(&support);
    // Point the scan at our temp tree; snapshot path is absent on disk.
    cfg.roots = vec![root.clone()];
    cfg.excludes = scanner::Excludes::default();

    let (index, last_event_id) = daemon::index_build::build_index(&cfg);
    assert_eq!(last_event_id, 0, "fresh scan resumes from event id 0");

    let hits = index.search("alpha", Mode::Substr, false, 10);
    assert!(
        hits.iter().any(|p| p == &root.join("alpha.txt")),
        "scanned file must be searchable, got {hits:?}"
    );
}

#[test]
fn build_index_uses_snapshot_when_present() {
    let tmp = tempfile::tempdir().unwrap();
    let support = tmp.path().join("support");
    fs::create_dir_all(&support).unwrap();
    let mut cfg = daemon::config::from_support_dir(&support);
    cfg.roots = vec![PathBuf::from("/nonexistent-should-not-be-scanned")];

    // Hand-build an index and persist it, so load() returns Ok(Some(..)).
    let mut idx = core::Index::new();
    let root = idx.add_entry(None, "snapshot-root", true, 0, 0);
    idx.add_entry(Some(root), "gamma.txt", false, 3, 7);
    persist::save(&idx, 42, &cfg.snapshot_path).unwrap();

    let (index, last_event_id) = daemon::index_build::build_index(&cfg);
    assert_eq!(last_event_id, 42, "must resume from the snapshot's event id");
    let hits = index.search("gamma", Mode::Substr, false, 10);
    assert_eq!(hits.len(), 1, "snapshot content must be searchable: {hits:?}");
}

#[test]
fn build_index_falls_back_on_corrupt_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let support = tmp.path().join("support");
    fs::create_dir_all(&support).unwrap();
    let mut cfg = daemon::config::from_support_dir(&support);
    // Garbage bytes at the snapshot path → persist::load returns Err(_).
    fs::write(&cfg.snapshot_path, b"not valid snapshot data").unwrap();
    let tree = tmp.path().join("tree");
    fs::create_dir_all(&tree).unwrap();
    fs::write(tree.join("delta.txt"), b"d").unwrap();
    cfg.roots = vec![tree];
    cfg.excludes = scanner::Excludes::default();

    let (index, last_event_id) = daemon::index_build::build_index(&cfg);
    assert_eq!(last_event_id, 0, "corrupt snapshot must yield fresh id 0");
    let hits = index.search("delta", Mode::Substr, false, 10);
    assert!(
        hits.iter().any(|p| p.ends_with("delta.txt")),
        "full scan should have indexed delta.txt, got {hits:?}"
    );
}

#[test]
fn reconcile_dir_adds_new_and_removes_deleted_children() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("watched");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("keep.txt"), b"k").unwrap();
    fs::write(dir.join("gone.txt"), b"g").unwrap();

    let mut idx = core::Index::new();
    scanner::full_scan(
        &[dir.clone()],
        &scanner::Excludes::default(),
        &mut idx,
    );
    // Sanity: both files indexed.
    assert_eq!(idx.search("keep", Mode::Substr, false, 10).len(), 1);
    assert_eq!(idx.search("gone", Mode::Substr, false, 10).len(), 1);

    // Mutate the directory on disk: delete one, add another.
    fs::remove_file(dir.join("gone.txt")).unwrap();
    fs::write(dir.join("fresh.txt"), b"f").unwrap();

    daemon::run::reconcile_dir(&mut idx, &dir);

    assert_eq!(
        idx.search("keep", Mode::Substr, false, 10).len(),
        1,
        "kept file stays"
    );
    assert_eq!(
        idx.search("gone", Mode::Substr, false, 10).len(),
        0,
        "deleted file is removed"
    );
    assert_eq!(
        idx.search("fresh", Mode::Substr, false, 10).len(),
        1,
        "new file is added"
    );
}

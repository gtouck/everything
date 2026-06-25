use scanner::{full_scan, Excludes};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::PathBuf;

/// Collect every reconstructed absolute path in the index (dirs and files).
fn all_paths(index: &core::Index) -> BTreeSet<PathBuf> {
    (0..index.entries.len() as u32)
        .map(|i| index.reconstruct_path(i))
        .collect()
}

#[test]
fn full_scan_reconstructs_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();

    fs::create_dir(root.join("a")).unwrap();
    fs::create_dir(root.join("a/b")).unwrap();
    let mut f = fs::File::create(root.join("a/file1.txt")).unwrap();
    f.write_all(b"xyz").unwrap();
    drop(f);
    fs::File::create(root.join("a/b/file2.txt")).unwrap();

    let mut index = core::Index::new();
    full_scan(&[root.clone()], &Excludes::default(), &mut index);

    let got = all_paths(&index);

    let expected: BTreeSet<PathBuf> = [
        root.clone(),
        root.join("a"),
        root.join("a/b"),
        root.join("a/file1.txt"),
        root.join("a/b/file2.txt"),
    ]
    .into_iter()
    .collect();

    assert_eq!(got, expected, "index paths mismatch");

    // Directories are resolvable via dir_idx.
    assert!(index.dir_idx(&root).is_some());
    assert!(index.dir_idx(&root.join("a/b")).is_some());
    // A file is not a directory in dir_map.
    assert!(index.dir_idx(&root.join("a/file1.txt")).is_none());
}

#[test]
fn full_scan_honors_excludes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    fs::create_dir(root.join("keep")).unwrap();
    fs::create_dir(root.join("skip")).unwrap();
    fs::File::create(root.join("skip/secret.txt")).unwrap();

    let excludes = Excludes {
        prefixes: vec![root.join("skip")],
        names: vec![],
    };

    let mut index = core::Index::new();
    full_scan(&[root.clone()], &excludes, &mut index);

    let paths: BTreeSet<PathBuf> =
        (0..index.entries.len() as u32).map(|i| index.reconstruct_path(i)).collect();

    assert!(paths.contains(&root.join("keep")));
    assert!(!paths.iter().any(|p| p.starts_with(root.join("skip"))));
}

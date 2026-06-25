use scanner::{scan_dir, RawEntry};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;

#[test]
fn scan_dir_returns_children() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    // file "a.txt" with 5 bytes
    let mut f = fs::File::create(root.join("a.txt")).unwrap();
    f.write_all(b"hello").unwrap();
    f.sync_all().unwrap();
    drop(f);

    // empty subdir "sub"
    fs::create_dir(root.join("sub")).unwrap();

    let mut got: BTreeMap<String, RawEntry> = scan_dir(root)
        .unwrap()
        .into_iter()
        .map(|e| (e.name.clone(), e))
        .collect();

    assert_eq!(got.len(), 2, "expected exactly a.txt and sub, got {:?}", got);

    let a = got.remove("a.txt").expect("a.txt missing");
    assert_eq!(a.is_dir, false);
    assert_eq!(a.size, 5);

    let sub = got.remove("sub").expect("sub missing");
    assert_eq!(sub.is_dir, true);
}

#[test]
fn scan_dir_errors_on_missing_path() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("does-not-exist");
    assert!(scan_dir(&missing).is_err());
}

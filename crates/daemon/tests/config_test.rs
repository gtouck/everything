use std::path::PathBuf;

#[test]
fn from_support_dir_derives_socket_and_snapshot_paths() {
    let dir = PathBuf::from("/tmp/mac-everything-test-support");
    let cfg = daemon::config::from_support_dir(&dir);

    assert_eq!(cfg.roots, vec![PathBuf::from("/")]);
    assert_eq!(cfg.socket_path, dir.join("mac-everything.sock"));
    assert_eq!(cfg.snapshot_path, dir.join("snapshot.bin"));
    // Default excludes must include the firmlink-dedup prefix.
    assert!(cfg
        .excludes
        .prefixes
        .iter()
        .any(|p| p == &PathBuf::from("/System")));
}

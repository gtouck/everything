use std::fs;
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

#[test]
fn load_from_support_dir_applies_config_toml_overlay() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("config.toml"),
        r#"
roots = ["/Users/me/code"]
exclude_prefixes = ["/opt"]
exclude_names = [".git"]
"#,
    )
    .unwrap();

    let cfg = daemon::config::load_from_support_dir(dir).unwrap();
    assert_eq!(cfg.roots, vec![PathBuf::from("/Users/me/code")]);
    assert_eq!(cfg.excludes.prefixes, vec![PathBuf::from("/opt")]);
    assert_eq!(cfg.excludes.names, vec![".git".to_string()]);
    // Paths still derive from the support dir.
    assert_eq!(cfg.socket_path, dir.join("mac-everything.sock"));
}

#[test]
fn load_from_support_dir_without_toml_uses_defaults() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = daemon::config::load_from_support_dir(tmp.path()).unwrap();
    assert_eq!(cfg.roots, vec![PathBuf::from("/")]);
    assert!(cfg
        .excludes
        .prefixes
        .iter()
        .any(|p| p == &PathBuf::from("/System")));
}

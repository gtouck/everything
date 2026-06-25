//! Snapshot serialization for the index + watcher resume point.
//!
//! `Snapshot`, `save`, and `load` are added in the `persist`
//! implementation section.

use std::io;
use std::path::{Path, PathBuf};

/// Absolute path to the production snapshot file:
/// `$HOME/Library/Application Support/mac-everything/snapshot.bin`.
/// Errors only if `$HOME` is unset.
pub fn default_snapshot_path() -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "HOME environment variable is not set")
    })?;
    let mut p = PathBuf::from(home);
    p.push("Library");
    p.push("Application Support");
    p.push("mac-everything");
    p.push("snapshot.bin");
    Ok(p)
}

/// Create the parent directory of `path` (recursively) if it does not exist.
/// No-op if it already exists. Used by save() before writing.
pub fn ensure_parent_dir(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_snapshot_path_ends_with_expected_suffix() {
        let p = default_snapshot_path().expect("HOME should be set in test env");
        assert!(
            p.to_string_lossy()
                .ends_with("Library/Application Support/mac-everything/snapshot.bin"),
            "unexpected snapshot path: {}",
            p.display()
        );
        assert!(p.is_absolute(), "snapshot path must be absolute: {}", p.display());
    }

    #[test]
    fn ensure_parent_dir_creates_missing_directories() {
        let tmp = tempfile::TempDir::new().expect("create tempdir");
        let nested = tmp.path().join("a").join("b").join("snapshot.bin");
        assert!(!nested.parent().unwrap().exists(), "precondition: dir absent");
        ensure_parent_dir(&nested).expect("should create parent dirs");
        assert!(nested.parent().unwrap().is_dir(), "parent dir must now exist");
        // Idempotent: a second call must not error.
        ensure_parent_dir(&nested).expect("second call should be a no-op");
    }
}

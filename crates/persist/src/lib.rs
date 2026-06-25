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

use serde::{Deserialize, Serialize};

/// Serializable snapshot of an Index plus the watcher resume point.
/// `dir_map` is serialized as a flat Vec of (path, idx) pairs (HashMap is not
/// order-stable for bincode); load() rebuilds the HashMap from it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub entries:       Vec<core::Entry>,
    pub name_arena:    Vec<u8>,
    pub dir_map:       Vec<(PathBuf, u32)>,
    pub last_event_id: u64,
}

/// Build a Snapshot from an Index, sorting the dir_map pairs by path so the
/// encoded bytes are a deterministic function of index contents (bincode does
/// not impose any order, and HashMap iteration order is nondeterministic).
fn snapshot_from_index(index: &core::Index, last_event_id: u64) -> Snapshot {
    let mut dir_map = index.dir_map_pairs();
    dir_map.sort_by(|a, b| a.0.cmp(&b.0));
    Snapshot {
        entries: index.entries.clone(),
        name_arena: index.name_arena.clone(),
        dir_map,
        last_event_id,
    }
}

/// Serialize `index` + `last_event_id` to `path` via bincode, written
/// atomically: encode to a uniquely-named temp file in the same directory,
/// fsync it, then rename over `path`. rename(2) within one directory is atomic
/// on APFS, so a reader never observes a partially written snapshot.
pub fn save(index: &core::Index, last_event_id: u64, path: &Path) -> io::Result<()> {
    ensure_parent_dir(path)?;

    let snapshot = snapshot_from_index(index, last_event_id);
    let bytes = bincode::serialize(&snapshot)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    // Temp file in the SAME directory as `path` so the final rename stays on
    // one filesystem (cross-device rename would fail). Name is derived from the
    // process id to avoid clobbering a concurrent save.
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "snapshot.bin".to_string());
    let tmp_path = parent.join(format!(".{}.tmp.{}", file_name, std::process::id()));

    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
    } // file closed here

    // Atomic replace. On error, best-effort remove the temp file.
    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

/// Load a snapshot. Returns:
///   Ok(Some((index, last_event_id))) on success,
///   Ok(None) if the file is absent,
///   Err(_) on IO or decode failure (corrupt snapshot).
/// The daemon treats both None and Err as "fall back to full scan".
pub fn load(path: &Path) -> io::Result<Option<(core::Index, u64)>> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };

    let snapshot: Snapshot = bincode::deserialize(&bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let index = core::Index::from_snapshot_parts(
        snapshot.entries,
        snapshot.name_arena,
        snapshot.dir_map,
    );
    Ok(Some((index, snapshot.last_event_id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_returns_saved_snapshot() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path = tmp.path().join("snapshot.bin");

        let mut idx = core::Index::new();
        let root = idx.add_entry(None, "a", true, 0, 100);
        idx.add_entry(Some(root), "b", false, 7, 200);
        let saved_entry_count = idx.entries.len();

        save(&idx, 123_456_789, &path).expect("save");

        let loaded = load(&path).expect("load must not error");
        let (loaded_idx, last_event_id) =
            loaded.expect("load must return Some for an existing snapshot");

        assert_eq!(last_event_id, 123_456_789, "last_event_id must round-trip");
        assert_eq!(
            loaded_idx.entries.len(),
            saved_entry_count,
            "entry count must round-trip"
        );
        assert_eq!(
            loaded_idx.name_arena, idx.name_arena,
            "name_arena bytes must round-trip"
        );
    }

    #[test]
    fn load_preserves_dir_map_resolution() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path = tmp.path().join("snapshot.bin");

        let mut idx = core::Index::new();
        let root = idx.add_entry(None, "a", true, 0, 100);
        let sub = idx.add_entry(Some(root), "sub", true, 0, 150);
        idx.add_entry(Some(sub), "leaf", false, 1, 200);

        // Capture the reconstructed dir paths before save.
        let pairs = idx.dir_map_pairs(); // (path, idx) for "a" and "a/sub"
        save(&idx, 0, &path).expect("save");

        let (loaded_idx, _) = load(&path).expect("load").expect("some");

        // Every directory path must still resolve to the same index.
        for (dir_path, dir_idx) in &pairs {
            assert_eq!(
                loaded_idx.dir_idx(dir_path),
                Some(*dir_idx),
                "dir {:?} must resolve to {} after load",
                dir_path,
                dir_idx
            );
        }
    }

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

    #[test]
    fn save_writes_a_nonempty_file() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path = tmp.path().join("snapshot.bin");

        let mut idx = core::Index::new();
        let root = idx.add_entry(None, "a", true, 0, 100);
        idx.add_entry(Some(root), "b", false, 7, 200);

        save(&idx, 42, &path).expect("save must succeed");

        let meta = std::fs::metadata(&path).expect("file must exist after save");
        assert!(meta.len() > 0, "snapshot file must be non-empty");
        // No temp file must be left behind.
        let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "snapshot.bin")
            .collect();
        assert!(leftovers.is_empty(), "unexpected leftover files: {:?}", leftovers);
    }

    #[test]
    fn load_missing_file_returns_ok_none() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path = tmp.path().join("does-not-exist.bin");
        let result = load(&path).expect("missing file must not be an Err");
        assert!(result.is_none(), "missing file must yield Ok(None)");
    }

    #[test]
    fn load_corrupt_file_returns_err() {
        use std::io::Write;
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path = tmp.path().join("snapshot.bin");

        // Write garbage that is not a valid bincode-encoded Snapshot.
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(b"this is not a bincode snapshot \x00\x01\x02\xff").unwrap();
        f.sync_all().unwrap();
        drop(f);

        let result = load(&path);
        assert!(
            result.is_err(),
            "corrupt snapshot must be Err so the daemon falls back to full scan; got {:?}",
            result.map(|o| o.map(|(_, id)| id))
        );
    }

    #[test]
    fn load_truncated_file_returns_err() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path = tmp.path().join("snapshot.bin");

        let mut idx = core::Index::new();
        let root = idx.add_entry(None, "a", true, 0, 100);
        idx.add_entry(Some(root), "b", false, 7, 200);
        save(&idx, 7, &path).expect("save");

        // Truncate to half the bytes to simulate a partial write / disk error.
        let full = std::fs::read(&path).unwrap();
        assert!(full.len() > 2, "need a non-trivial file to truncate");
        std::fs::write(&path, &full[..full.len() / 2]).unwrap();

        let result = load(&path);
        assert!(
            result.is_err(),
            "truncated snapshot must be Err; got {:?}",
            result.map(|o| o.map(|(_, id)| id))
        );
    }

    #[test]
    fn save_is_byte_stable_for_identical_input() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path_a = tmp.path().join("a.bin");
        let path_b = tmp.path().join("b.bin");

        // Build an index with several directories so dir_map has multiple
        // pairs (this is where HashMap order would otherwise leak in).
        let mut idx = core::Index::new();
        let root = idx.add_entry(None, "root", true, 0, 1);
        let d1 = idx.add_entry(Some(root), "alpha", true, 0, 2);
        let d2 = idx.add_entry(Some(root), "beta", true, 0, 3);
        let _d3 = idx.add_entry(Some(root), "gamma", true, 0, 4);
        idx.add_entry(Some(d1), "f1", false, 10, 5);
        idx.add_entry(Some(d2), "f2", false, 20, 6);

        save(&idx, 99, &path_a).expect("save a");
        save(&idx, 99, &path_b).expect("save b");

        let bytes_a = std::fs::read(&path_a).unwrap();
        let bytes_b = std::fs::read(&path_b).unwrap();
        assert_eq!(
            bytes_a, bytes_b,
            "two saves of the same index must produce byte-identical snapshots"
        );
    }

    #[test]
    fn save_overwrites_existing_snapshot() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path = tmp.path().join("snapshot.bin");

        let mut a = core::Index::new();
        a.add_entry(None, "first", true, 0, 1);
        save(&a, 1, &path).expect("first save");
        let first_len = std::fs::metadata(&path).unwrap().len();

        let mut b = core::Index::new();
        let r = b.add_entry(None, "second", true, 0, 2);
        b.add_entry(Some(r), "child", false, 99, 3);
        save(&b, 2, &path).expect("second save");
        let second_len = std::fs::metadata(&path).unwrap().len();

        // The second index is larger, so the file must have grown; more
        // importantly, the file must reflect the second save, which we verify
        // structurally by decoding (load is tested in persist-4; here we just
        // assert the file changed and only one file exists).
        assert_ne!(first_len, second_len, "file content should reflect the new index");
        let count = std::fs::read_dir(tmp.path()).unwrap().count();
        assert_eq!(count, 1, "only the final snapshot file should remain");
    }
}

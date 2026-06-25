use std::path::{Path, PathBuf};

use scanner::Excludes;

/// Daemon runtime configuration (loaded from config.toml, with defaults).
#[derive(Debug, Clone)]
pub struct Config {
    pub roots: Vec<PathBuf>,
    pub excludes: Excludes,
    pub socket_path: PathBuf,
    pub snapshot_path: PathBuf,
}

/// Build a default `Config` whose support files live under `dir`.
/// Pure path arithmetic; no IO. The test seam for `load`.
pub fn from_support_dir(dir: &Path) -> Config {
    Config {
        roots: vec![PathBuf::from("/")],
        excludes: Excludes::defaults(),
        socket_path: dir.join("mac-everything.sock"),
        snapshot_path: dir.join("snapshot.bin"),
    }
}

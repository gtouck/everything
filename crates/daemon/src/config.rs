use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use scanner::Excludes;

/// Daemon runtime configuration (loaded from config.toml, with defaults).
#[derive(Debug, Clone)]
pub struct Config {
    pub roots: Vec<PathBuf>,
    pub excludes: Excludes,
    pub socket_path: PathBuf,
    pub snapshot_path: PathBuf,
}

/// On-disk shape of config.toml. Every field is optional; a present field
/// fully replaces the corresponding default (no merge).
#[derive(Debug, Default, Deserialize)]
struct FileConfig {
    #[serde(default)]
    roots: Option<Vec<PathBuf>>,
    #[serde(default)]
    exclude_prefixes: Option<Vec<PathBuf>>,
    #[serde(default)]
    exclude_names: Option<Vec<String>>,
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

/// Build a `Config` for `dir`, overlaying `dir/config.toml` if it exists.
/// Absent file => defaults. Present-but-malformed file => Err.
pub fn load_from_support_dir(dir: &Path) -> io::Result<Config> {
    let mut cfg = from_support_dir(dir);
    let toml_path = dir.join("config.toml");
    match fs::read_to_string(&toml_path) {
        Ok(text) => {
            let parsed: FileConfig = toml::from_str(&text)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if let Some(roots) = parsed.roots {
                cfg.roots = roots;
            }
            if let Some(prefixes) = parsed.exclude_prefixes {
                cfg.excludes.prefixes = prefixes;
            }
            if let Some(names) = parsed.exclude_names {
                cfg.excludes.names = names;
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(cfg)
}

/// `~/Library/Application Support/mac-everything`. Errors if `$HOME` is unset.
pub fn default_support_dir() -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("Application Support")
        .join("mac-everything"))
}

impl Config {
    /// Build the default config from the standard support directory,
    /// creating that directory if missing and overlaying config.toml.
    pub fn load() -> io::Result<Config> {
        let dir = default_support_dir()?;
        fs::create_dir_all(&dir)?;
        load_from_support_dir(&dir)
    }
}

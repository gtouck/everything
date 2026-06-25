//! Full-disk scanner: getattrlistbulk FFI + parallel BFS walk feeding core::Index.

mod ffi;
mod parse;

use std::path::PathBuf;

/// One directory child as returned by a single getattrlistbulk pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: i64, // seconds since Unix epoch
}

/// Exclusion set: absolute path prefixes and/or bare names to skip.
#[derive(Debug, Clone, Default)]
pub struct Excludes {
    pub prefixes: Vec<PathBuf>, // skip any path starting with one of these (e.g. /System)
    pub names: Vec<String>,     // skip any entry whose file name equals one of these (e.g. .Trashes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_entry_equality() {
        let a = RawEntry { name: "foo".into(), is_dir: true, size: 0, mtime: 1 };
        let b = RawEntry { name: "foo".into(), is_dir: true, size: 0, mtime: 1 };
        assert_eq!(a, b);
    }
}

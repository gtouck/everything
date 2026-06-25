//! Full-disk scanner: getattrlistbulk FFI + parallel BFS walk feeding core::Index.

mod ffi;
mod parse;

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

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

impl Excludes {
    /// The project's default exclusion list (see Global Constraints): firmlink
    /// dedup (`/System`), device nodes (`/dev`), Spotlight/FSEvents metadata,
    /// and the per-user temp cache, plus the bare `.Trashes` name.
    pub fn defaults() -> Excludes {
        Excludes {
            prefixes: vec![
                PathBuf::from("/System"),
                PathBuf::from("/dev"),
                PathBuf::from("/.Spotlight-V100"),
                PathBuf::from("/.fseventsd"),
                PathBuf::from("/private/var/folders"),
            ],
            names: vec![".Trashes".to_string()],
        }
    }

    /// True if `path` (whose file name is `name`) should be skipped.
    ///
    /// A path is excluded when it equals or is nested under any configured
    /// prefix (compared on whole path components, so `/dev` does not match
    /// `/developer`), or when its bare file name equals a configured name.
    pub fn is_excluded(&self, path: &Path, name: &str) -> bool {
        if self.names.iter().any(|n| n == name) {
            return true;
        }
        self.prefixes.iter().any(|p| path.starts_with(p))
    }
}

use crate::ffi::{
    attrlist, getattrlistbulk_raw, ATTR_BIT_MAP_COUNT, ATTR_CMN_MODTIME, ATTR_CMN_NAME,
    ATTR_CMN_OBJTYPE, ATTR_CMN_RETURNED_ATTRS, ATTR_FILE_DATALENGTH, FSOPT_PACK_INVAL_ATTRS,
};
use crate::parse::parse_entry;

const SCAN_BUF_LEN: usize = 256 * 1024;

/// One getattrlistbulk pass loop over a single directory. Does not recurse.
pub fn scan_dir(path: &Path) -> io::Result<Vec<RawEntry>> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;

    // SAFETY: c_path is a valid NUL-terminated C string; open() returns -1 on
    // error (errno set), which we convert to an io::Error and bail.
    let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }

    // Ensure the fd is closed on every return path (including early errors).
    struct FdGuard(libc::c_int);
    impl Drop for FdGuard {
        fn drop(&mut self) {
            // SAFETY: self.0 is a live fd we opened; closing once is correct.
            unsafe { libc::close(self.0) };
        }
    }
    let _guard = FdGuard(fd);

    let mut alist = attrlist {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: ATTR_CMN_RETURNED_ATTRS | ATTR_CMN_NAME | ATTR_CMN_OBJTYPE | ATTR_CMN_MODTIME,
        volattr: 0,
        dirattr: 0,
        fileattr: ATTR_FILE_DATALENGTH,
        forkattr: 0,
    };

    let mut buf = vec![0u8; SCAN_BUF_LEN];
    let mut out = Vec::new();

    loop {
        // SAFETY: fd is a valid open directory fd; &mut alist is a fully
        // initialized attrlist; buf has SCAN_BUF_LEN writable bytes. The kernel
        // writes at most SCAN_BUF_LEN bytes and returns the entry count.
        let count = unsafe {
            getattrlistbulk_raw(
                fd,
                &mut alist as *mut attrlist,
                buf.as_mut_ptr() as *mut libc::c_void,
                buf.len(),
                FSOPT_PACK_INVAL_ATTRS as u64,
            )
        };

        if count < 0 {
            let err = io::Error::last_os_error();
            // APFS quirk: a call that exactly filled the buffer makes the NEXT
            // call return ERANGE instead of 0. Treat that as end-of-directory,
            // not a fatal error (rdar://36268180).
            if err.raw_os_error() == Some(libc::ERANGE) {
                break;
            }
            return Err(err);
        }
        if count == 0 {
            break; // end of directory
        }

        // Walk the `count` packed entries in this batch.
        let mut offset = 0usize;
        for _ in 0..count {
            // SAFETY: the kernel wrote `count` complete entries starting at buf[0];
            // each entry's leading u32 length lets us step to the next. `offset`
            // always points at a complete entry for the remaining iterations.
            let (entry, entry_len) = unsafe { parse_entry(&buf[offset..]) };
            out.push(entry);
            offset += entry_len;
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_excluded_matches_prefix() {
        let ex = Excludes::defaults();
        // The path itself equals a prefix.
        assert!(ex.is_excluded(Path::new("/System"), "System"));
        // A path strictly under a prefix.
        assert!(ex.is_excluded(Path::new("/System/Library"), "Library"));
        assert!(ex.is_excluded(Path::new("/private/var/folders/xx/zz"), "zz"));
    }

    #[test]
    fn is_excluded_matches_basename() {
        let ex = Excludes::defaults();
        // .Trashes anywhere is excluded by bare name.
        assert!(ex.is_excluded(Path::new("/Volumes/Foo/.Trashes"), ".Trashes"));
    }

    #[test]
    fn is_excluded_allows_normal_paths() {
        let ex = Excludes::defaults();
        assert!(!ex.is_excluded(Path::new("/Users/me/Documents"), "Documents"));
        // "/dev" is a prefix but "/developer" must NOT match it (component boundary).
        assert!(!ex.is_excluded(Path::new("/developer"), "developer"));
        // Empty excludes never match.
        let empty = Excludes::default();
        assert!(!empty.is_excluded(Path::new("/System"), "System"));
    }

    #[test]
    fn raw_entry_equality() {
        let a = RawEntry { name: "foo".into(), is_dir: true, size: 0, mtime: 1 };
        let b = RawEntry { name: "foo".into(), is_dir: true, size: 0, mtime: 1 };
        assert_eq!(a, b);
    }

    #[test]
    fn defaults_contains_spec_list() {
        let ex = Excludes::defaults();
        let prefixes: Vec<&str> = ex.prefixes.iter().map(|p| p.to_str().unwrap()).collect();
        assert_eq!(
            prefixes,
            vec![
                "/System",
                "/dev",
                "/.Spotlight-V100",
                "/.fseventsd",
                "/private/var/folders",
            ]
        );
        assert_eq!(ex.names, vec![".Trashes".to_string()]);
    }
}

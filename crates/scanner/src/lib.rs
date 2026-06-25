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

use std::collections::HashSet;
use std::sync::mpsc::channel;
use std::thread;

/// Result of scanning one directory, returned by a worker to the coordinator.
struct DirResult {
    parent_idx: u32,
    dir_path: PathBuf,
    children: io::Result<Vec<RawEntry>>,
}

/// `(st_dev, st_ino)` identity used to dedup firmlinked directories.
fn dir_inode(path: &Path) -> Option<(u64, u64)> {
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: stat_buf is zeroed POD; c_path is a valid C string. stat() returns
    // -1 on error, in which case we return None and skip the inode check.
    let mut stat_buf: libc::stat = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::stat(c_path.as_ptr(), &mut stat_buf as *mut libc::stat) };
    if rc != 0 {
        return None;
    }
    Some((stat_buf.st_dev as u64, stat_buf.st_ino as u64))
}

/// Fetch a directory's mtime seconds via stat(2).
fn dir_mtime(path: &Path) -> i64 {
    let c_path = match CString::new(path.as_os_str().as_bytes()) {
        Ok(c) => c,
        Err(_) => return 0,
    };
    // SAFETY: stat_buf is zeroed POD; c_path is a valid C string.
    let mut stat_buf: libc::stat = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::stat(c_path.as_ptr(), &mut stat_buf as *mut libc::stat) };
    if rc != 0 {
        return 0;
    }
    stat_buf.st_mtime as i64
}

/// Ensure `root` (an absolute path) is represented in the index as a
/// self-parenting root entry and return its index. The full path is encoded as
/// the root's "name" (minus the leading `/`), which lets `reconstruct_path`
/// rebuild the exact absolute path while keeping the index flat (no intermediate
/// ancestor entries are created).
///
/// If the root is already present in `index.dir_idx`, its existing idx is
/// returned so multiple scan passes can share an index.
///
/// Example: `/private/var/folders/xx/T/tmpABCDE` → stored name is
/// `private/var/folders/xx/T/tmpABCDE`; `reconstruct_path` yields the
/// original absolute path because `PathBuf::push` with a non-absolute
/// multi-component string appends each component in turn.
fn ensure_root_path(root: &Path, index: &mut core::Index) -> u32 {
    // Reuse if already indexed (e.g. two roots that share a prefix).
    if let Some(idx) = index.dir_idx(root) {
        return idx;
    }

    // Strip the leading `/` to get the path segment used as the entry name.
    // `strip_prefix("/")` returns the rest; if root IS "/", name is "".
    let name_path = root.strip_prefix("/").unwrap_or(root);
    // Convert OsStr -> &str lossily (actual paths are UTF-8 on macOS/APFS).
    let name = name_path.to_string_lossy();

    let mtime = dir_mtime(root);
    index.add_entry(None, &name, true, 0, mtime)
}

/// Parallel recursive walk of `roots`, honoring `excludes`, feeding every
/// discovered entry into `index` via Index::add_entry. Tracks visited inodes
/// internally to avoid firmlink double-counting.
pub fn full_scan(roots: &[PathBuf], excludes: &Excludes, index: &mut core::Index) {
    // Channels: coordinator -> workers (dir jobs), workers -> coordinator (results).
    let (job_tx, job_rx) = channel::<(u32, PathBuf)>();
    // Wrap receiver in Arc<Mutex<>> so multiple workers share it.
    let job_rx = std::sync::Arc::new(std::sync::Mutex::new(job_rx));
    let (res_tx, res_rx) = channel::<DirResult>();

    let worker_count = thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let mut handles: Vec<thread::JoinHandle<()>> = Vec::with_capacity(worker_count);
    for _ in 0..worker_count {
        let job_rx = std::sync::Arc::clone(&job_rx);
        let res_tx = res_tx.clone();
        handles.push(thread::spawn(move || {
            loop {
                // Pull one job under the lock, then release before scanning.
                let job = {
                    let guard = job_rx.lock().unwrap();
                    guard.recv()
                };
                let (parent_idx, dir_path) = match job {
                    Ok(j) => j,
                    Err(_) => break, // job_tx dropped: shut down
                };
                let children = scan_dir(&dir_path);
                if res_tx
                    .send(DirResult { parent_idx, dir_path, children })
                    .is_err()
                {
                    break; // coordinator gone
                }
            }
        }));
    }
    // Drop the coordinator's copy of res_tx so res_rx sees EOF when all workers exit.
    drop(res_tx);

    let mut visited: HashSet<(u64, u64)> = HashSet::new();
    let mut inflight: usize = 0;

    // Seed roots: build the full path hierarchy in the index, mark visited, enqueue.
    for root in roots {
        // Mark inode before enqueueing to avoid double-visiting via firmlinks.
        if let Some(id) = dir_inode(root) {
            if !visited.insert(id) {
                continue; // already queued via another root or firmlink
            }
        }
        let root_idx = ensure_root_path(root, index);
        if job_tx.send((root_idx, root.clone())).is_ok() {
            inflight += 1;
        }
    }

    // Drain: for every dispatched dir we expect exactly one DirResult.
    while inflight > 0 {
        let DirResult { parent_idx, dir_path, children } = match res_rx.recv() {
            Ok(r) => r,
            Err(_) => break,
        };
        inflight -= 1;

        let children = match children {
            Ok(c) => c,
            Err(_) => continue, // unreadable dir (e.g. no Full Disk Access): skip
        };

        for child in children {
            let child_path = dir_path.join(&child.name);
            if excludes.is_excluded(&child_path, &child.name) {
                continue;
            }
            let child_idx = index.add_entry(
                Some(parent_idx),
                &child.name,
                child.is_dir,
                child.size,
                child.mtime,
            );
            if child.is_dir {
                // Dedup firmlinks: check inode before descending.
                if let Some(id) = dir_inode(&child_path) {
                    if !visited.insert(id) {
                        continue; // firmlink dup: indexed but not descended
                    }
                }
                if job_tx.send((child_idx, child_path)).is_ok() {
                    inflight += 1;
                }
            }
        }
    }

    // No more jobs: dropping job_tx lets every worker's recv() return Err.
    drop(job_tx);
    for h in handles {
        let _ = h.join();
    }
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

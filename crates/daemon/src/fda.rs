//! Full Disk Access (FDA / TCC) detection. macOS-only behavior, but the probe
//! is plain filesystem IO so it is unit-testable over an injected path.

use std::io;
use std::path::{Path, PathBuf};

/// True if `probe_path` is readable; false only if reading it is denied
/// (EACCES/EPERM => `io::ErrorKind::PermissionDenied`). Any other error
/// (e.g. the path does not exist) is NOT a permission problem and returns
/// true, so a missing probe target never produces a spurious FDA warning.
pub fn full_disk_access_ok(probe_path: &Path) -> bool {
    match std::fs::read_dir(probe_path) {
        Ok(mut iter) => {
            // Reading the first entry is what actually trips EACCES on some
            // protected locations; treat a permission error here as denial.
            match iter.next() {
                Some(Err(e)) if e.kind() == io::ErrorKind::PermissionDenied => false,
                _ => true,
            }
        }
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => false,
        Err(_) => true, // NotFound or other non-permission error: not an FDA problem
    }
}

/// The TCC-protected location we probe at startup. `~/Library/Mail` is
/// guarded by Full Disk Access; if `$HOME` is unset we fall back to the
/// system TCC database directory, which is also FDA-gated.
fn fda_probe_path() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        let mut p = PathBuf::from(home);
        p.push("Library");
        p.push("Mail");
        p
    } else {
        PathBuf::from("/Library/Application Support/com.apple.TCC")
    }
}

/// Probe the real protected location and, on denial, print the System
/// Settings guidance to stderr. Returns false iff a warning was emitted (the
/// index may be incomplete); true if access looks fine.
pub fn warn_if_no_full_disk_access() -> bool {
    let probe = fda_probe_path();
    if full_disk_access_ok(&probe) {
        return true;
    }
    eprintln!(
        "mac-everything: Full Disk Access not granted — the index will be \
         INCOMPLETE.\n  Open System Settings > Privacy & Security > Full Disk \
         Access and enable this binary (mac-everything-daemon), then restart \
         the daemon.\n  (Probed: {})",
        probe.display()
    );
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    #[test]
    fn unreadable_path_reports_no_access() {
        let tmp = tempfile::tempdir().unwrap();
        let locked = tmp.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("secret"), b"x").unwrap();
        // Remove all permission bits so reading the directory is denied
        // (EACCES => io::ErrorKind::PermissionDenied).
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

        let denied = !full_disk_access_ok(&locked);

        // Restore perms so the TempDir can be cleaned up regardless of result.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(denied, "an unreadable directory must report no FDA");
    }

    #[test]
    fn readable_path_reports_access() {
        let tmp = tempfile::tempdir().unwrap();
        let open = tmp.path().join("open");
        fs::create_dir(&open).unwrap();
        fs::write(open.join("file"), b"x").unwrap();
        assert!(full_disk_access_ok(&open), "a readable directory must report FDA ok");
    }

    #[test]
    fn missing_path_does_not_report_denial() {
        let missing = PathBuf::from("/no/such/path/should/exist/here");
        assert!(
            full_disk_access_ok(&missing),
            "a missing path is not a permission problem; must not warn"
        );
    }
}

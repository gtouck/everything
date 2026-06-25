//! Black-box round-trip acceptance test for the persist crate: a saved index
//! must reload into an index that is behaviorally identical (same search
//! results, same resume point).

use core::{Index, Mode};
use std::path::PathBuf;

/// Build a small but representative index:
///   /Projects            (dir)
///   /Projects/Report.txt (file)
///   /Projects/report.md  (file)   <- case differs from Report.txt
///   /Photos              (dir)
///   /Photos/IMG_001.jpg  (file)
///   /Photos/img_002.JPG  (file)
fn build_index() -> Index {
    let mut idx = Index::new();
    let projects = idx.add_entry(None, "Projects", true, 0, 1_000);
    idx.add_entry(Some(projects), "Report.txt", false, 100, 1_001);
    idx.add_entry(Some(projects), "report.md", false, 50, 1_002);
    let photos = idx.add_entry(None, "Photos", true, 0, 2_000);
    idx.add_entry(Some(photos), "IMG_001.jpg", false, 999, 2_001);
    idx.add_entry(Some(photos), "img_002.JPG", false, 888, 2_002);
    idx
}

/// All the queries we assert are identical before and after a round-trip.
/// (query, mode, case_sensitive)
fn query_matrix() -> Vec<(&'static str, Mode, bool)> {
    vec![
        ("report", Mode::Substr, false), // case-insensitive substr: both Report.txt & report.md
        ("report", Mode::Substr, true),  // case-sensitive substr: only report.md
        ("Report", Mode::Substr, true),  // case-sensitive substr: only Report.txt
        ("*.jpg", Mode::Glob, false),    // case-insensitive glob: both jpg files
        ("*.jpg", Mode::Glob, true),     // case-sensitive glob: only IMG_001.jpg
        ("img*", Mode::Glob, false),     // case-insensitive glob: both img files
        ("zzz_nomatch", Mode::Substr, false), // empty result must also match
    ]
}

/// Search results compared as sorted sets, because Index::search order is
/// unspecified and persistence must not depend on it.
fn sorted_search(idx: &Index, q: &str, mode: Mode, cs: bool) -> Vec<PathBuf> {
    let mut v = idx.search(q, mode, cs, 1_000);
    v.sort();
    v
}

#[test]
fn round_trip_preserves_search_results_and_last_event_id() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let path = tmp.path().join("snapshot.bin");

    let original = build_index();
    let last_event_id: u64 = 0x0011_2233_4455_6677;

    persist::save(&original, last_event_id, &path).expect("save must succeed");

    let (reloaded, reloaded_id) = persist::load(&path)
        .expect("load must not error")
        .expect("load must return Some for an existing snapshot");

    // 1. Resume point is identical.
    assert_eq!(
        reloaded_id, last_event_id,
        "last_event_id must survive the round-trip exactly"
    );

    // 2. Every query in the matrix yields identical (sorted) results.
    for (q, mode, cs) in query_matrix() {
        let before = sorted_search(&original, q, mode, cs);
        let after = sorted_search(&reloaded, q, mode, cs);
        assert_eq!(
            before, after,
            "search results differ after round-trip for query={:?} mode={:?} case_sensitive={}",
            q, mode, cs
        );
    }
}

#[test]
fn round_trip_of_empty_index() {
    // An empty index must also save and reload cleanly (daemon may snapshot
    // before its first scan completes).
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let path = tmp.path().join("snapshot.bin");

    let empty = Index::new();
    persist::save(&empty, 0, &path).expect("save empty");

    let (reloaded, id) = persist::load(&path)
        .expect("load")
        .expect("some for existing file");

    assert_eq!(id, 0);
    assert!(
        reloaded.search("anything", Mode::Substr, false, 10).is_empty(),
        "empty index must produce no results after round-trip"
    );
}

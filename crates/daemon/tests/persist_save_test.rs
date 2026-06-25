use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use ipc::Mode;

fn make_index() -> Arc<RwLock<core::Index>> {
    let mut idx = core::Index::new();
    let root = idx.add_entry(None, "root", true, 0, 0);
    idx.add_entry(Some(root), "saved.txt", false, 9, 123);
    Arc::new(RwLock::new(idx))
}

#[test]
fn save_if_dirty_only_writes_when_dirty_and_round_trips() {
    let tmp = tempfile::tempdir().unwrap();
    let snap = tmp.path().join("snapshot.bin");
    let index = make_index();

    let state = daemon::run::SaveState::new(7);

    // Not dirty yet: no write, returns false, file absent.
    let wrote = state.save_if_dirty(&index, &snap).unwrap();
    assert!(!wrote, "clean state must not write");
    assert!(!snap.exists(), "no snapshot when nothing is dirty");

    // Mark dirty and advance the event id, then save.
    state.set_event_id(99);
    state.mark_dirty();
    let wrote = state.save_if_dirty(&index, &snap).unwrap();
    assert!(wrote, "dirty state must write");
    assert!(snap.exists(), "snapshot file written");

    // Saving again immediately: clean, no write.
    let wrote = state.save_if_dirty(&index, &snap).unwrap();
    assert!(!wrote, "flag cleared after a successful save");

    // Round-trip: load must recover content and the advanced event id.
    let (loaded, last_event_id) = persist::load(&snap).unwrap().unwrap();
    assert_eq!(last_event_id, 99, "persisted the advanced event id");
    let hits = loaded.search("saved", Mode::Substr, false, 10);
    assert_eq!(hits.len(), 1, "persisted content searchable: {hits:?}");
    let _ = PathBuf::new();
}

#[test]
fn save_now_writes_unconditionally() {
    let tmp = tempfile::tempdir().unwrap();
    let snap = tmp.path().join("snapshot.bin");
    let index = make_index();
    let state = daemon::run::SaveState::new(3);
    // No mark_dirty; save_now must still write.
    state.save_now(&index, &snap).unwrap();
    assert!(snap.exists());
    let (_loaded, id) = persist::load(&snap).unwrap().unwrap();
    assert_eq!(id, 3);
}

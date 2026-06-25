use crate::config::Config;

/// Build the in-memory index at startup.
///
/// Returns `(index, last_event_id)`. If a valid snapshot exists it is loaded
/// and its resume event id is returned. If the snapshot is absent OR corrupt
/// (both surfaced by `persist::load`), we fall back to a full disk scan and
/// resume from event id 0.
pub fn build_index(config: &Config) -> (core::Index, u64) {
    match persist::load(&config.snapshot_path) {
        Ok(Some((index, last_event_id))) => (index, last_event_id),
        Ok(None) | Err(_) => {
            let mut index = core::Index::new();
            scanner::full_scan(&config.roots, &config.excludes, &mut index);
            (index, 0)
        }
    }
}

use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;

use crate::BATCH_SIZE;

/// Handle exactly one request on `stream`: read a `Request`, dispatch to the
/// appropriate handler, and write the response.
///
/// `Search` — run `Index::search_hits` under a read lock, stream `SearchResponse`
/// batches (<= BATCH_SIZE items each), the final batch carrying `done: true`.
/// Always emits at least one batch.
///
/// `Status` — return a single `StatusResponse` with the live item count and the
/// current values of `last_event_id` and `last_modified`.
pub fn serve_request<S: Read + Write>(
    stream: &mut S,
    index: &Arc<RwLock<core::Index>>,
    last_event_id: &Arc<AtomicU64>,
    last_modified: &Arc<AtomicI64>,
) -> std::io::Result<()> {
    match ipc::read_msg::<_, ipc::Request>(stream)? {
        ipc::Request::Search { query, mode, case_sensitive, limit } => {
            let items: Vec<ipc::FileItem> = {
                let guard = index.read().expect("index RwLock poisoned");
                guard
                    .search_hits(&query, mode, case_sensitive, limit)
                    .into_iter()
                    .map(|h| ipc::FileItem {
                        path: h.path.to_string_lossy().into_owned(),
                        size: h.size,
                        mtime: h.mtime,
                        is_dir: h.is_dir,
                    })
                    .collect()
            };

            if items.is_empty() {
                return ipc::write_msg(
                    stream,
                    &ipc::SearchResponse { items: Vec::new(), done: true },
                );
            }

            let mut chunks = items.chunks(BATCH_SIZE).peekable();
            while let Some(chunk) = chunks.next() {
                let is_last = chunks.peek().is_none();
                ipc::write_msg(
                    stream,
                    &ipc::SearchResponse { items: chunk.to_vec(), done: is_last },
                )?;
            }
            Ok(())
        }
        ipc::Request::Status => {
            let count = {
                let guard = index.read().expect("index RwLock poisoned");
                guard.live_count() as u64
            };
            let resp = ipc::StatusResponse {
                item_count: count,
                last_event_id: last_event_id.load(Ordering::SeqCst),
                last_modified: last_modified.load(Ordering::SeqCst),
            };
            ipc::write_msg(stream, &resp)
        }
    }
}

/// Bind a `UnixListener` at `socket_path`, removing any stale socket file
/// left by a previous run first (a leftover file makes `bind` fail with
/// EADDRINUSE). A `NotFound` from the unlink is expected and ignored.
pub fn bind_listener(socket_path: &Path) -> std::io::Result<UnixListener> {
    match std::fs::remove_file(socket_path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    UnixListener::bind(socket_path)
}

/// Accept connections forever. Each connection is handled on its own thread so
/// a slow client cannot stall others; per-connection errors are logged to
/// stderr and swallowed so one bad client never brings the daemon down.
pub fn accept_loop(
    listener: UnixListener,
    index: Arc<RwLock<core::Index>>,
    last_event_id: Arc<AtomicU64>,
    last_modified: Arc<AtomicI64>,
) -> std::io::Result<()> {
    for incoming in listener.incoming() {
        match incoming {
            Ok(mut stream) => {
                let index = index.clone();
                let last_event_id = last_event_id.clone();
                let last_modified = last_modified.clone();
                thread::spawn(move || {
                    if let Err(e) =
                        serve_request(&mut stream, &index, &last_event_id, &last_modified)
                    {
                        eprintln!("daemon: connection error: {e}");
                    }
                });
            }
            Err(e) => {
                eprintln!("daemon: accept error: {e}");
            }
        }
    }
    Ok(())
}

use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::thread;

use crate::BATCH_SIZE;

/// Handle exactly one query on `stream`: read a `Request`, run `Index::search_hits`
/// under a read lock, and stream `SearchResponse` batches (<= BATCH_SIZE items each),
/// the final batch carrying `done: true`. Always emits at least one batch.
pub fn serve_request<S: Read + Write>(
    stream: &mut S,
    index: &Arc<RwLock<core::Index>>,
) -> std::io::Result<()> {
    let req: ipc::Request = ipc::read_msg(stream)?;

    let items: Vec<ipc::FileItem> = {
        let guard = index.read().expect("index RwLock poisoned");
        guard
            .search_hits(&req.query, req.mode, req.case_sensitive, req.limit)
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
        return ipc::write_msg(stream, &ipc::SearchResponse { items: Vec::new(), done: true });
    }

    let mut chunks = items.chunks(BATCH_SIZE).peekable();
    while let Some(chunk) = chunks.next() {
        let is_last = chunks.peek().is_none();
        ipc::write_msg(stream, &ipc::SearchResponse { items: chunk.to_vec(), done: is_last })?;
    }
    Ok(())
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
) -> std::io::Result<()> {
    for incoming in listener.incoming() {
        match incoming {
            Ok(mut stream) => {
                let index = index.clone();
                thread::spawn(move || {
                    if let Err(e) = serve_request(&mut stream, &index) {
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

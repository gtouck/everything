use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::thread;

use ipc::{Request, Response};

use crate::BATCH_SIZE;

/// Handle exactly one query on `stream`: read a `Request`, run `Index::search`
/// under a read lock, and stream `Response` batches (<= BATCH_SIZE paths each),
/// the final batch carrying `done: true`. Always emits at least one batch.
pub fn serve_request<S: Read + Write>(
    stream: &mut S,
    index: &Arc<RwLock<core::Index>>,
) -> std::io::Result<()> {
    let req: Request = ipc::read_msg(stream)?;

    // Search under a read lock, then release it before doing any IO.
    let paths: Vec<String> = {
        let guard = index
            .read()
            .expect("index RwLock poisoned");
        guard
            .search(&req.query, req.mode, req.case_sensitive, req.limit)
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    };

    if paths.is_empty() {
        let resp = Response {
            paths: Vec::new(),
            done: true,
        };
        return ipc::write_msg(stream, &resp);
    }

    let mut chunks = paths.chunks(BATCH_SIZE).peekable();
    while let Some(chunk) = chunks.next() {
        let is_last = chunks.peek().is_none();
        let resp = Response {
            paths: chunk.to_vec(),
            done: is_last,
        };
        ipc::write_msg(stream, &resp)?;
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

use std::io::{Read, Write};
use std::sync::{Arc, RwLock};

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

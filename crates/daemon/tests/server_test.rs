use std::io::Cursor;
use std::sync::{Arc, RwLock};

use ipc::{Mode, Request, Response};

/// A two-buffer fake stream: reads consume `inbound`, writes append `outbound`.
struct DuplexBuf {
    inbound: Cursor<Vec<u8>>,
    outbound: Vec<u8>,
}
impl std::io::Read for DuplexBuf {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inbound.read(buf)
    }
}
impl std::io::Write for DuplexBuf {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.outbound.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn build_test_index() -> Arc<RwLock<core::Index>> {
    let mut idx = core::Index::new();
    let root = idx.add_entry(None, "r", true, 0, 0);
    idx.add_entry(Some(root), "needle.txt", false, 1, 0);
    idx.add_entry(Some(root), "haystack.txt", false, 1, 0);
    Arc::new(RwLock::new(idx))
}

#[test]
fn serve_request_streams_matching_paths_and_final_done() {
    let index = build_test_index();

    // Pre-write a Request into the inbound buffer.
    let mut req_buf = Vec::new();
    let req = Request {
        query: "needle".to_string(),
        mode: Mode::Substr,
        case_sensitive: false,
        limit: 1000,
    };
    ipc::write_msg(&mut req_buf, &req).unwrap();

    let mut stream = DuplexBuf {
        inbound: Cursor::new(req_buf),
        outbound: Vec::new(),
    };

    daemon::server::serve_request(&mut stream, &index).unwrap();

    // Read back the streamed responses from the captured outbound bytes.
    let mut out = Cursor::new(stream.outbound);
    let mut all_paths = Vec::new();
    loop {
        let resp: Response = ipc::read_msg(&mut out).unwrap();
        all_paths.extend(resp.paths);
        if resp.done {
            break;
        }
    }
    assert!(
        all_paths.iter().any(|p| p.ends_with("needle.txt")),
        "expected needle.txt in {all_paths:?}"
    );
    assert!(
        !all_paths.iter().any(|p| p.ends_with("haystack.txt")),
        "haystack.txt should not match 'needle'"
    );
}

#[test]
fn serve_request_batches_large_result_sets() {
    // Build an index with more than BATCH_SIZE matching files.
    let mut idx = core::Index::new();
    let root = idx.add_entry(None, "r", true, 0, 0);
    let n = daemon::BATCH_SIZE + 5;
    for i in 0..n {
        idx.add_entry(Some(root), &format!("match-{i}.txt"), false, 1, 0);
    }
    let index = Arc::new(RwLock::new(idx));

    let mut req_buf = Vec::new();
    let req = Request {
        query: "match-".to_string(),
        mode: Mode::Substr,
        case_sensitive: false,
        limit: 100_000,
    };
    ipc::write_msg(&mut req_buf, &req).unwrap();
    let mut stream = DuplexBuf {
        inbound: Cursor::new(req_buf),
        outbound: Vec::new(),
    };
    daemon::server::serve_request(&mut stream, &index).unwrap();

    let mut out = Cursor::new(stream.outbound);
    let mut batches = 0usize;
    let mut total = 0usize;
    loop {
        let resp: Response = ipc::read_msg(&mut out).unwrap();
        assert!(resp.paths.len() <= daemon::BATCH_SIZE);
        total += resp.paths.len();
        batches += 1;
        if resp.done {
            break;
        }
    }
    assert_eq!(total, n, "every match must be streamed exactly once");
    assert!(batches >= 2, "result larger than one batch must span >= 2 batches");
}

#[test]
fn serve_request_emits_single_done_batch_for_no_matches() {
    let index = build_test_index();
    let mut req_buf = Vec::new();
    let req = Request {
        query: "zzz-no-such-file".to_string(),
        mode: Mode::Substr,
        case_sensitive: false,
        limit: 10,
    };
    ipc::write_msg(&mut req_buf, &req).unwrap();
    let mut stream = DuplexBuf {
        inbound: Cursor::new(req_buf),
        outbound: Vec::new(),
    };
    daemon::server::serve_request(&mut stream, &index).unwrap();

    let mut out = Cursor::new(stream.outbound);
    let resp: Response = ipc::read_msg(&mut out).unwrap();
    assert!(resp.paths.is_empty());
    assert!(resp.done);
    // No further frames.
    assert_eq!(out.position() as usize, out.get_ref().len());
}

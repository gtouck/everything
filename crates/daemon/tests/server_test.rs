use std::io::Cursor;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, RwLock};
use std::thread;

use ipc::{Mode, Request, SearchResponse};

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
        let resp: SearchResponse = ipc::read_msg(&mut out).unwrap();
        all_paths.extend(resp.items.iter().map(|item| item.path.clone()));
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
    let mut all_paths = Vec::new();
    loop {
        let resp: SearchResponse = ipc::read_msg(&mut out).unwrap();
        assert!(resp.items.len() <= daemon::BATCH_SIZE);
        let is_done = resp.done;
        // Contract: only the final batch carries done. A non-final batch must
        // report done == false and be a full BATCH_SIZE batch.
        if !is_done {
            assert_eq!(
                resp.items.len(),
                daemon::BATCH_SIZE,
                "non-final batch must be a full BATCH_SIZE batch"
            );
        }
        all_paths.extend(resp.items.iter().map(|item| item.path.clone()));
        batches += 1;
        if is_done {
            break;
        }
    }
    assert_eq!(all_paths.len(), n, "every match must be streamed exactly once");
    assert!(batches >= 2, "result larger than one batch must span >= 2 batches");
    // Verify the actual path content survives, not just the count: every
    // generated match-<i>.txt name must appear exactly once across all batches.
    for i in 0..n {
        let name = format!("match-{i}.txt");
        assert_eq!(
            all_paths.iter().filter(|p| p.ends_with(&name)).count(),
            1,
            "expected exactly one streamed path ending in {name}"
        );
    }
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
    let resp: SearchResponse = ipc::read_msg(&mut out).unwrap();
    assert!(resp.items.is_empty());
    assert!(resp.done);
    // No further frames.
    assert_eq!(out.position() as usize, out.get_ref().len());
}

#[test]
fn accept_loop_serves_a_client_over_a_real_socket() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("test.sock");
    let index = build_test_index();

    let listener = daemon::server::bind_listener(&sock).unwrap();
    let idx_for_loop = index.clone();
    let handle = thread::spawn(move || {
        // accept_loop runs forever; we only need it alive for one client.
        let _ = daemon::server::accept_loop(listener, idx_for_loop);
    });

    // Client side: connect, send one Request, read batches until done.
    let mut client = UnixStream::connect(&sock).unwrap();
    let req = Request {
        query: "needle".to_string(),
        mode: Mode::Substr,
        case_sensitive: false,
        limit: 1000,
    };
    ipc::write_msg(&mut client, &req).unwrap();

    let mut all = Vec::new();
    loop {
        let resp: SearchResponse = ipc::read_msg(&mut client).unwrap();
        all.extend(resp.items.iter().map(|item| item.path.clone()));
        if resp.done {
            break;
        }
    }
    assert!(
        all.iter().any(|p| p.ends_with("needle.txt")),
        "expected needle.txt over the socket, got {all:?}"
    );
    // The accept loop thread is detached/looping; the tempdir drop and process
    // exit clean it up. We do not join `handle`.
    drop(handle);
}

#[test]
fn bind_listener_unlinks_stale_socket_file() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("stale.sock");
    // Create a stale file at the socket path (simulating a previous run).
    std::fs::write(&sock, b"not a socket").unwrap();
    // bind must succeed by unlinking the stale file first.
    let listener = daemon::server::bind_listener(&sock).unwrap();
    assert!(sock.exists(), "a fresh socket file must exist after bind");
    drop(listener);
}

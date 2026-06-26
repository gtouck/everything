use std::io::Cursor;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicI64, AtomicU64};
use std::sync::{Arc, RwLock};
use std::thread;

use ipc::{Mode, Request, SearchResponse, StatusResponse};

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

fn dummy_arcs() -> (Arc<AtomicU64>, Arc<AtomicI64>) {
    (
        Arc::new(AtomicU64::new(0)),
        Arc::new(AtomicI64::new(0)),
    )
}

#[test]
fn serve_request_streams_matching_paths_and_final_done() {
    let index = build_test_index();
    let (last_event_id, last_modified) = dummy_arcs();

    // Pre-write a Request into the inbound buffer.
    let mut req_buf = Vec::new();
    let req = Request::Search {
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

    daemon::server::serve_request(&mut stream, &index, &last_event_id, &last_modified).unwrap();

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
    let (last_event_id, last_modified) = dummy_arcs();

    let mut req_buf = Vec::new();
    let req = Request::Search {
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
    daemon::server::serve_request(&mut stream, &index, &last_event_id, &last_modified).unwrap();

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
    let (last_event_id, last_modified) = dummy_arcs();

    let mut req_buf = Vec::new();
    let req = Request::Search {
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
    daemon::server::serve_request(&mut stream, &index, &last_event_id, &last_modified).unwrap();

    let mut out = Cursor::new(stream.outbound);
    let resp: SearchResponse = ipc::read_msg(&mut out).unwrap();
    assert!(resp.items.is_empty());
    assert!(resp.done);
    // No further frames.
    assert_eq!(out.position() as usize, out.get_ref().len());
}

#[test]
fn serve_request_status_returns_live_count_and_arc_values() {
    // Build an index: root + dir "a" + 2 files under "a" + 1 file at root.
    // Then tombstone the dir subtree so live_count drops.
    let mut idx = core::Index::new();
    let root = idx.add_entry(None, "", true, 0, 0);
    let a = idx.add_entry(Some(root), "a", true, 0, 0);
    idx.add_entry(Some(a), "f1.txt", false, 0, 0);
    idx.add_entry(Some(a), "f2.txt", false, 0, 0);
    idx.add_entry(Some(root), "keep.txt", false, 0, 0);
    // Tombstone subtree: a, f1, f2 gone → live = root + keep.txt = 2.
    idx.remove_subtree(a);
    assert_eq!(idx.live_count(), 2);

    let index = Arc::new(RwLock::new(idx));
    let last_event_id = Arc::new(AtomicU64::new(42));
    let last_modified = Arc::new(AtomicI64::new(1_700_000_000));

    let mut req_buf = Vec::new();
    ipc::write_msg(&mut req_buf, &Request::Status).unwrap();
    let mut stream = DuplexBuf {
        inbound: Cursor::new(req_buf),
        outbound: Vec::new(),
    };

    daemon::server::serve_request(&mut stream, &index, &last_event_id, &last_modified).unwrap();

    let mut out = Cursor::new(stream.outbound);
    let resp: StatusResponse = ipc::read_msg(&mut out).unwrap();

    assert_eq!(resp.item_count, 2, "item_count must equal live_count()");
    assert_eq!(resp.last_event_id, 42);
    assert_eq!(resp.last_modified, 1_700_000_000);
    // No further frames.
    assert_eq!(out.position() as usize, out.get_ref().len());
}

#[test]
fn accept_loop_serves_a_client_over_a_real_socket() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("test.sock");
    let index = build_test_index();
    let (last_event_id, last_modified) = dummy_arcs();

    let listener = daemon::server::bind_listener(&sock).unwrap();
    let idx_for_loop = index.clone();
    let handle = thread::spawn(move || {
        // accept_loop runs forever; we only need it alive for one client.
        let _ = daemon::server::accept_loop(
            listener,
            idx_for_loop,
            last_event_id,
            last_modified,
        );
    });

    // Client side: connect, send one Request, read batches until done.
    let mut client = UnixStream::connect(&sock).unwrap();
    let req = Request::Search {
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

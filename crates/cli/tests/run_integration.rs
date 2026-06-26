use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::thread;

use cli::{run_with_writer, Args};
use ipc::Mode;

fn sample_args(query: &str) -> Args {
    Args {
        query: query.to_string(),
        mode: Mode::Substr,
        case_sensitive: false,
        limit: 1000,
    }
}

#[test]
fn connection_refused_returns_err() {
    // Point at a path that does not exist -> connect fails -> Err.
    let bogus = PathBuf::from("/tmp/mac-everything-does-not-exist.sock");
    let mut out: Vec<u8> = Vec::new();
    let result = run_with_writer(sample_args("anything"), &bogus, &mut out);
    assert!(result.is_err(), "expected Err for missing socket");
    assert!(out.is_empty(), "no paths should be printed on connect failure");
}

/// Spin a one-shot in-process server on `socket_path`: accept one client,
/// read its ipc::Request, and reply with the given batches. Returns the
/// request the client sent so the test can assert the wire shape.
fn serve_once(
    socket_path: PathBuf,
    batches: Vec<ipc::SearchResponse>,
) -> thread::JoinHandle<ipc::Request> {
    let listener = UnixListener::bind(&socket_path).expect("bind stub socket");
    thread::spawn(move || {
        let (mut conn, _addr) = listener.accept().expect("accept client");
        let req: ipc::Request = ipc::read_msg(&mut conn).expect("read request");
        for batch in &batches {
            ipc::write_msg(&mut conn, batch).expect("write response batch");
        }
        req
    })
}

#[test]
fn streams_all_paths_until_done() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket_path = dir.path().join("mac-everything.sock");

    let batches = vec![
        ipc::SearchResponse {
            items: vec![
                ipc::FileItem { path: "/a/one.txt".to_string(), size: 0, mtime: 0, is_dir: false },
                ipc::FileItem { path: "/a/two.txt".to_string(), size: 0, mtime: 0, is_dir: false },
            ],
            done: false,
        },
        ipc::SearchResponse {
            items: vec![
                ipc::FileItem { path: "/a/three.txt".to_string(), size: 0, mtime: 0, is_dir: false },
            ],
            done: true,
        },
    ];

    let server = serve_once(socket_path.clone(), batches);

    let mut out: Vec<u8> = Vec::new();
    let result = run_with_writer(sample_args("txt"), &socket_path, &mut out);
    assert!(result.is_ok(), "run failed: {result:?}");

    let printed = String::from_utf8(out).expect("utf8 output");
    assert_eq!(printed, "/a/one.txt\n/a/two.txt\n/a/three.txt\n");

    let received = server.join().expect("server thread");
    match received {
        ipc::Request::Search { query, mode, case_sensitive, limit } => {
            assert_eq!(query, "txt");
            assert_eq!(mode, Mode::Substr);
            assert!(!case_sensitive);
            assert_eq!(limit, 1000);
        }
        _ => panic!("expected Request::Search variant"),
    }
}

#[test]
fn empty_done_batch_prints_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let socket_path = dir.path().join("mac-everything.sock");

    let batches = vec![ipc::SearchResponse {
        items: vec![],
        done: true,
    }];
    let server = serve_once(socket_path.clone(), batches);

    let mut out: Vec<u8> = Vec::new();
    let result = run_with_writer(sample_args("zzz-no-match"), &socket_path, &mut out);
    assert!(result.is_ok(), "run failed: {result:?}");
    assert!(out.is_empty(), "expected no output for zero results");

    let received = server.join().expect("server thread");
    match received {
        ipc::Request::Search { query, .. } => {
            assert_eq!(query, "zzz-no-match");
        }
        _ => panic!("expected Request::Search variant"),
    }
}

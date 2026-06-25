use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

/// Real FSEvents delivery is timing-dependent (kernel coalescing + ~1s
/// latency). This test is `#[ignore]` by default; run it explicitly with
/// `cargo test -p watcher --test live_stream -- --ignored --nocapture`.
/// It is inherently flaky on a busy machine and is NOT part of CI's gate.
#[test]
#[ignore = "real FSEvents delivery is timing-dependent; run manually"]
fn live_stream_reports_a_change() {
    let tmp = tempfile::tempdir().unwrap();
    let root: PathBuf = tmp.path().to_path_buf();

    let (tx, rx) = mpsc::channel::<(Vec<PathBuf>, u64)>();
    let handle = watcher::start(&[root.clone()], None, move |paths, id| {
        let _ = tx.send((paths.to_vec(), id));
    });

    // Give the stream a beat to arm, then make a change.
    std::thread::sleep(Duration::from_millis(500));
    fs::write(root.join("touched.txt"), b"x").unwrap();

    // FSEvents latency is ~1s; wait generously.
    let got = rx.recv_timeout(Duration::from_secs(10));
    handle.stop();

    let (paths, id) = got.expect("expected an FSEvents batch within 10s");
    assert!(id > 0, "event id should be a real FSEvents id, got {id}");
    assert!(
        paths.iter().any(|p| p.starts_with(&root)),
        "expected a path under {root:?}, got {paths:?}"
    );
}

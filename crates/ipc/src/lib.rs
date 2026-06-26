//! Wire protocol shared by the daemon (server) and cli (client).
//!
//! Framing is a u32 big-endian byte-length prefix followed by a JSON body.
//! JSON is chosen over bincode for this channel because the IPC socket is a
//! debugging-friendly localhost transport; persistence (the `persist` crate)
//! uses bincode where compactness/layout-stability matter instead.

use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Re-export so cli/daemon depend on a single `Mode` definition.
pub use core::Mode;

/// Query request: daemon <- cli.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    Search { query: String, mode: Mode, case_sensitive: bool, limit: usize },
    Status,
}

/// Status response: daemon -> cli/app.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusResponse {
    pub item_count:    u64,
    pub last_event_id: u64,
    pub last_modified: i64,
}

/// 单条命中结果：daemon -> cli/app。path 已 NFC 归一。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileItem {
    pub path:   String,
    pub size:   u64,
    pub mtime:  i64,  // Unix 秒
    pub is_dir: bool,
}

/// 流式响应批：daemon -> cli/app。done == true 标记最后一批（可为空）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub items: Vec<FileItem>,
    pub done:  bool,
}

/// Length-prefixed framing: write a u32 big-endian body-byte length, then the
/// JSON body. Generic over any `Serialize` type. Serialization errors are
/// mapped to `io::Error` with `ErrorKind::InvalidData`. A body larger than
/// `u32::MAX` bytes is rejected as `InvalidData` (the prefix could not encode
/// it); in practice a single batch never approaches 4 GiB.
pub fn write_msg<W: Write, T: Serialize>(w: &mut W, msg: &T) -> io::Result<()> {
    let body = serde_json::to_vec(msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let len = u32::try_from(body.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "message body exceeds u32::MAX bytes",
        )
    })?;
    w.write_all(&len.to_be_bytes())?;
    w.write_all(&body)?;
    Ok(())
}

/// Read one length-prefixed JSON frame written by `write_msg`. Reads the
/// 4-byte big-endian length, then reads exactly that many bytes (handling
/// short reads via `read_exact`), then deserializes. Generic over any
/// `DeserializeOwned` type. Deserialization errors are mapped to `io::Error`
/// with `ErrorKind::InvalidData`. An EOF before the full frame is read
/// surfaces as `read_exact`'s `ErrorKind::UnexpectedEof`.
pub fn read_msg<R: Read, T: DeserializeOwned>(r: &mut R) -> io::Result<T> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_then_read_single_request_round_trips() {
        use std::io::Cursor;

        let req = Request::Search {
            query: "hello".to_string(),
            mode: Mode::Substr,
            case_sensitive: false,
            limit: 1000,
        };

        let mut buf: Vec<u8> = Vec::new();
        write_msg(&mut buf, &req).expect("write_msg should succeed");

        // The buffer must begin with a 4-byte big-endian length whose value
        // equals the remaining byte count (the JSON body length).
        assert!(buf.len() > 4, "frame must carry a 4-byte prefix plus a body");
        let prefix = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
        assert_eq!(prefix as usize, buf.len() - 4);

        let mut cursor = Cursor::new(buf);
        let got: Request = read_msg(&mut cursor).expect("read_msg should succeed");
        match (&got, &req) {
            (Request::Search { query: gq, mode: gm, case_sensitive: gc, limit: gl },
             Request::Search { query: rq, mode: rm, case_sensitive: rc, limit: rl }) => {
                assert_eq!(gq, rq);
                assert_eq!(gm, rm);
                assert_eq!(gc, rc);
                assert_eq!(gl, rl);
            }
            _ => panic!("expected Search variant"),
        }
    }

    #[test]
    fn multi_batch_response_stream_round_trips() {
        use std::io::Cursor;

        let batches = vec![
            SearchResponse {
                items: vec![
                    FileItem { path: "/a".to_string(), size: 0, mtime: 0, is_dir: false },
                    FileItem { path: "/b".to_string(), size: 0, mtime: 0, is_dir: false },
                ],
                done: false,
            },
            SearchResponse {
                items: vec![
                    FileItem { path: "/c".to_string(), size: 0, mtime: 0, is_dir: false },
                ],
                done: false,
            },
            // Final batch may carry zero items but must set done = true.
            SearchResponse {
                items: vec![],
                done: true,
            },
        ];

        let mut buf: Vec<u8> = Vec::new();
        for b in &batches {
            write_msg(&mut buf, b).expect("write_msg batch");
        }

        let mut cursor = Cursor::new(buf);
        let mut got: Vec<SearchResponse> = Vec::new();
        loop {
            let r: SearchResponse = read_msg(&mut cursor).expect("read_msg batch");
            let is_done = r.done;
            got.push(r);
            if is_done {
                break;
            }
        }

        assert_eq!(got.len(), 3);
        assert_eq!(got[0].items.len(), 2);
        assert_eq!(got[0].items[0].path, "/a");
        assert_eq!(got[0].items[1].path, "/b");
        assert_eq!(got[0].done, false);
        assert_eq!(got[1].items.len(), 1);
        assert_eq!(got[1].items[0].path, "/c");
        assert_eq!(got[1].done, false);
        assert_eq!(got[2].items, Vec::<FileItem>::new());
        assert_eq!(got[2].done, true);
    }

    #[test]
    fn mode_reexport_is_core_mode() {
        // A function typed against ipc::Mode must accept a value built as
        // core::Mode, proving they are the same type, not a copy.
        fn takes_ipc_mode(m: Mode) -> Mode {
            m
        }
        let from_core: core::Mode = core::Mode::Glob;
        let back: Mode = takes_ipc_mode(from_core);
        assert_eq!(back, Mode::Glob);
        assert_ne!(Mode::Substr, Mode::Glob);
    }

    #[test]
    fn request_and_response_json_round_trip() {
        let req = Request::Search {
            query: "fö\u{0301}o".to_string(), // arbitrary unicode payload survives JSON
            mode: Mode::Glob,
            case_sensitive: true,
            limit: 250,
        };
        let req_json = serde_json::to_string(&req).expect("serialize Request");
        let req_back: Request =
            serde_json::from_str(&req_json).expect("deserialize Request");
        match (&req_back, &req) {
            (Request::Search { query: bq, mode: bm, case_sensitive: bc, limit: bl },
             Request::Search { query: rq, mode: rm, case_sensitive: rc, limit: rl }) => {
                assert_eq!(bq, rq);
                assert_eq!(bm, rm);
                assert_eq!(bc, rc);
                assert_eq!(bl, rl);
            }
            _ => panic!("expected Search variant"),
        }

        let resp = SearchResponse {
            items: vec![
                FileItem { path: "/Users/me/a.txt".to_string(), size: 100, mtime: 1000, is_dir: false },
                FileItem { path: "/tmp/b".to_string(), size: 200, mtime: 2000, is_dir: true },
            ],
            done: false,
        };
        let resp_json = serde_json::to_string(&resp).expect("serialize SearchResponse");
        let resp_back: SearchResponse =
            serde_json::from_str(&resp_json).expect("deserialize SearchResponse");
        assert_eq!(resp_back.items.len(), resp.items.len());
        assert_eq!(resp_back.items[0].path, resp.items[0].path);
        assert_eq!(resp_back.items[1].path, resp.items[1].path);
        assert_eq!(resp_back.done, resp.done);
    }

    /// Test-only reader that returns at most `chunk` bytes per `read` call,
    /// simulating a socket that delivers a frame across many short reads.
    struct ChunkedReader<'a> {
        data: &'a [u8],
        pos: usize,
        chunk: usize,
    }

    impl<'a> ChunkedReader<'a> {
        fn new(data: &'a [u8], chunk: usize) -> ChunkedReader<'a> {
            ChunkedReader { data, pos: 0, chunk }
        }
    }

    impl<'a> std::io::Read for ChunkedReader<'a> {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            let remaining = self.data.len() - self.pos;
            if remaining == 0 {
                return Ok(0); // EOF
            }
            let n = remaining.min(self.chunk).min(out.len());
            out[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn read_msg_reassembles_one_byte_at_a_time() {
        let req = Request::Search {
            query: "boundary".to_string(),
            mode: Mode::Glob,
            case_sensitive: true,
            limit: 42,
        };

        let mut buf: Vec<u8> = Vec::new();
        write_msg(&mut buf, &req).expect("write_msg");

        // chunk = 1 forces the length prefix itself to span 4 separate reads,
        // then the body to arrive one byte per read.
        let mut reader = ChunkedReader::new(&buf, 1);
        let got: Request = read_msg(&mut reader).expect("read_msg over short reads");
        match (&got, &req) {
            (Request::Search { query: gq, mode: gm, case_sensitive: gc, limit: gl },
             Request::Search { query: rq, mode: rm, case_sensitive: rc, limit: rl }) => {
                assert_eq!(gq, rq);
                assert_eq!(gm, rm);
                assert_eq!(gc, rc);
                assert_eq!(gl, rl);
            }
            _ => panic!("expected Search variant"),
        }
    }

    #[test]
    fn read_msg_on_empty_stream_is_unexpected_eof() {
        use std::io::Cursor;
        let mut cursor = Cursor::new(Vec::<u8>::new());
        let result: io::Result<Request> = read_msg(&mut cursor);
        let err = result.expect_err("empty stream must error");
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn read_msg_truncated_body_is_unexpected_eof() {
        use std::io::Cursor;
        // Prefix says 100 bytes; we provide only 3.
        let mut frame: Vec<u8> = Vec::new();
        frame.extend_from_slice(&100u32.to_be_bytes());
        frame.extend_from_slice(b"abc");
        let mut cursor = Cursor::new(frame);
        let result: io::Result<SearchResponse> = read_msg(&mut cursor);
        let err = result.expect_err("truncated body must error");
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn read_msg_malformed_json_body_is_invalid_data() {
        use std::io::Cursor;
        let body = b"not json at all";
        let mut frame: Vec<u8> = Vec::new();
        frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
        frame.extend_from_slice(body);
        let mut cursor = Cursor::new(frame);
        let result: io::Result<SearchResponse> = read_msg(&mut cursor);
        let err = result.expect_err("malformed JSON must error");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}

#[cfg(test)]
mod search_response_tests {
    use super::*;

    #[test]
    fn search_response_roundtrips_through_frame() {
        let resp = SearchResponse {
            items: vec![
                FileItem { path: "/a/b.txt".into(), size: 12, mtime: 100, is_dir: false },
                FileItem { path: "/a".into(), size: 0, mtime: 50, is_dir: true },
            ],
            done: true,
        };
        let mut buf: Vec<u8> = Vec::new();
        write_msg(&mut buf, &resp).unwrap();
        let mut cur = std::io::Cursor::new(buf);
        let back: SearchResponse = read_msg(&mut cur).unwrap();
        assert_eq!(back.items.len(), 2);
        assert_eq!(back.items[0].path, "/a/b.txt");
        assert_eq!(back.items[0].size, 12);
        assert_eq!(back.items[0].mtime, 100);
        assert!(!back.items[0].is_dir);
        assert!(back.items[1].is_dir);
        assert!(back.done);
    }
}

#[cfg(test)]
mod request_enum_tests {
    use super::*;
    #[test]
    fn search_and_status_roundtrip() {
        for req in [
            Request::Search { query: "x".into(), mode: Mode::Substr, case_sensitive: false, limit: 10 },
            Request::Status,
        ] {
            let mut buf = Vec::new();
            write_msg(&mut buf, &req).unwrap();
            let mut cur = std::io::Cursor::new(buf);
            let back: Request = read_msg(&mut cur).unwrap();
            match (&req, &back) {
                (Request::Status, Request::Status) => {}
                (Request::Search { query: a, .. }, Request::Search { query: b, .. }) => assert_eq!(a, b),
                _ => panic!("variant mismatch"),
            }
        }
    }
    #[test]
    fn status_response_roundtrips() {
        let s = StatusResponse { item_count: 1234, last_event_id: 99, last_modified: 1700 };
        let mut buf = Vec::new(); write_msg(&mut buf, &s).unwrap();
        let mut cur = std::io::Cursor::new(buf);
        let back: StatusResponse = read_msg(&mut cur).unwrap();
        assert_eq!(back.item_count, 1234);
        assert_eq!(back.last_event_id, 99);
        assert_eq!(back.last_modified, 1700);
    }

    #[test]
    fn request_wire_format_is_externally_tagged() {
        assert_eq!(serde_json::to_string(&Request::Status).unwrap(), "\"Status\"");
        let s = serde_json::to_string(&Request::Search {
            query: "x".into(), mode: Mode::Substr, case_sensitive: false, limit: 10,
        }).unwrap();
        assert!(s.starts_with("{\"Search\":{"), "Search must be externally tagged: {s}");
    }
}

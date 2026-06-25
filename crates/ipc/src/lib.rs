//! Wire protocol shared by the daemon (server) and cli (client).
//!
//! Framing is a u32 big-endian byte-length prefix followed by a JSON body.
//! JSON is chosen over bincode for this channel because the IPC socket is a
//! debugging-friendly localhost transport; persistence (the `persist` crate)
//! uses bincode where compactness/layout-stability matter instead.

use serde::{Deserialize, Serialize};

/// Re-export so cli/daemon depend on a single `Mode` definition.
pub use core::Mode;

/// Query request: daemon <- cli.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub query:          String,
    pub mode:           Mode,
    pub case_sensitive: bool,
    pub limit:          usize,
}

/// Streamed response batch: daemon -> cli. `done == true` marks the final
/// batch (which may itself carry zero paths).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub paths: Vec<String>,
    pub done:  bool,
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let req = Request {
            query: "fö\u{0301}o".to_string(), // arbitrary unicode payload survives JSON
            mode: Mode::Glob,
            case_sensitive: true,
            limit: 250,
        };
        let req_json = serde_json::to_string(&req).expect("serialize Request");
        let req_back: Request =
            serde_json::from_str(&req_json).expect("deserialize Request");
        assert_eq!(req_back.query, req.query);
        assert_eq!(req_back.mode, req.mode);
        assert_eq!(req_back.case_sensitive, req.case_sensitive);
        assert_eq!(req_back.limit, req.limit);

        let resp = Response {
            paths: vec!["/Users/me/a.txt".to_string(), "/tmp/b".to_string()],
            done: false,
        };
        let resp_json = serde_json::to_string(&resp).expect("serialize Response");
        let resp_back: Response =
            serde_json::from_str(&resp_json).expect("deserialize Response");
        assert_eq!(resp_back.paths, resp.paths);
        assert_eq!(resp_back.done, resp.done);
    }
}

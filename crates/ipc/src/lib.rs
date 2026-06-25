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
}

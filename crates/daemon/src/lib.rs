//! mac-everything daemon: orchestrates core/scanner/watcher/persist/ipc and
//! serves queries over a Unix domain socket. Std threads + RwLock; no async.

pub mod config;
pub mod fda;
pub mod index_build;
pub mod run;
pub mod server;

pub use config::Config;
pub use run::run;

/// How often the background timer thread checks the dirty flag and persists.
pub const SAVE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// Max number of reconstructed paths streamed in a single `ipc::Response`.
pub const BATCH_SIZE: usize = 256;

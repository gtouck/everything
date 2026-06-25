use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use cli::{args_from_raw, run, RawCli};

/// Build the daemon socket path from a home directory:
///   <home>/Library/Application Support/mac-everything/mac-everything.sock
fn socket_path_from_home(home: &Path) -> PathBuf {
    home.join("Library")
        .join("Application Support")
        .join("mac-everything")
        .join("mac-everything.sock")
}

fn main() -> ExitCode {
    let raw = RawCli::parse();
    let args = args_from_raw(raw);

    let home = match std::env::var_os("HOME") {
        Some(h) => PathBuf::from(h),
        None => {
            eprintln!("everything: HOME is not set; cannot locate the daemon socket");
            return ExitCode::FAILURE;
        }
    };
    let socket_path = socket_path_from_home(&home);

    match run(args, &socket_path) {
        Ok(()) => ExitCode::SUCCESS,
        // run already printed a friendly message for connect failures and an
        // io error for stream failures; we only need a non-zero exit code.
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn socket_path_is_under_application_support() {
        let home = PathBuf::from("/Users/example");
        let got = socket_path_from_home(&home);
        assert_eq!(
            got,
            PathBuf::from(
                "/Users/example/Library/Application Support/mac-everything/mac-everything.sock"
            )
        );
    }
}

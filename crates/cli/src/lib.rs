use clap::Parser;
use ipc::Mode;
use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

/// Parsed command line (resolved shape consumed by the rest of the crate):
///   everything <query> [-g] [-i] [-n <limit>]
///   -g  glob mode (Mode::Glob; default Mode::Substr)
///   -i  case-sensitive
///   -n  result limit (default 1000)
#[derive(Debug, Parser)]
pub struct Args {
    pub query: String,

    /// Search mode, resolved from the `-g` flag by `args_from_raw`.
    /// clap never parses this field directly in the real binary, but the
    /// contract requires `Args` to derive `Parser`, so we give it an
    /// explicit default + skip so the derive is unambiguous.
    #[arg(skip = Mode::Substr)]
    pub mode: Mode,

    #[arg(short = 'i', long = "case-sensitive")]
    pub case_sensitive: bool,

    #[arg(short = 'n', long = "limit", default_value_t = 1000)]
    pub limit: usize,
}

/// Literal flag layout parsed by clap. `args_from_raw` maps this onto `Args`.
#[derive(Debug, Parser)]
#[command(name = "everything", about = "Fast filename search over the local index")]
pub struct RawCli {
    /// Substring (default) or glob (`-g`) query against the file name segment.
    pub query: String,

    /// Use glob matching (`*`, `?`) instead of substring.
    #[arg(short = 'g', long = "glob")]
    pub glob: bool,

    /// Match case-sensitively (default is case-insensitive).
    #[arg(short = 'i', long = "case-sensitive")]
    pub case_sensitive: bool,

    /// Maximum number of results to print.
    #[arg(short = 'n', long = "limit", default_value_t = 1000)]
    pub limit: usize,
}

/// Map the literal parsed flags onto the resolved `Args`. Pure: no IO, no
/// global state. `-g` selects `Mode::Glob`, otherwise `Mode::Substr`.
pub fn args_from_raw(raw: RawCli) -> Args {
    Args {
        query: raw.query,
        mode: if raw.glob { Mode::Glob } else { Mode::Substr },
        case_sensitive: raw.case_sensitive,
        limit: raw.limit,
    }
}

/// Build the wire request from parsed args. `Mode` is `Copy`; the query is
/// cloned because `ipc::Request` owns its `String`.
pub fn request_from_args(args: &Args) -> ipc::Request {
    ipc::Request::Search {
        query: args.query.clone(),
        mode: args.mode,
        case_sensitive: args.case_sensitive,
        limit: args.limit,
    }
}

/// Connect to the daemon socket, send one request, stream responses to
/// `out`, printing one path per line. A connect failure is reported as
/// "daemon not running" on stderr and surfaced as the original io::Error.
pub fn run_with_writer<W: Write>(
    args: Args,
    socket_path: &Path,
    out: &mut W,
) -> io::Result<()> {
    let mut stream = match UnixStream::connect(socket_path) {
        Ok(s) => s,
        Err(e) => {
            // NotFound (no socket file) and ConnectionRefused (file exists,
            // no listener) both mean the daemon isn't up.
            eprintln!(
                "everything: daemon not running (could not connect to {})",
                socket_path.display()
            );
            return Err(e);
        }
    };

    let request = request_from_args(&args);
    ipc::write_msg(&mut stream, &request)?;

    loop {
        let batch: ipc::SearchResponse = ipc::read_msg(&mut stream)?;
        for item in &batch.items {
            writeln!(out, "{}", item.path)?;
        }
        if batch.done {
            break;
        }
    }
    out.flush()?;
    Ok(())
}

/// Connect to `socket_path`, send one ipc::Request, read streamed
/// ipc::Response batches until `done`, printing one path per line to stdout.
pub fn run(args: Args, socket_path: &Path) -> io::Result<()> {
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    run_with_writer(args, socket_path, &mut handle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rawcli_parses_query() {
        let raw = RawCli::parse_from(["everything", "test"]);
        assert_eq!(raw.query, "test");
        assert!(!raw.glob);
        assert!(!raw.case_sensitive);
        assert_eq!(raw.limit, 1000);
    }

    #[test]
    fn test_rawcli_parses_glob_flag() {
        let raw = RawCli::parse_from(["everything", "-g", "*.txt"]);
        assert_eq!(raw.query, "*.txt");
        assert!(raw.glob);
        assert!(!raw.case_sensitive);
        assert_eq!(raw.limit, 1000);
    }

    #[test]
    fn test_rawcli_parses_case_sensitive_flag() {
        let raw = RawCli::parse_from(["everything", "-i", "Test"]);
        assert_eq!(raw.query, "Test");
        assert!(!raw.glob);
        assert!(raw.case_sensitive);
        assert_eq!(raw.limit, 1000);
    }

    #[test]
    fn test_rawcli_parses_limit() {
        let raw = RawCli::parse_from(["everything", "-n", "500", "query"]);
        assert_eq!(raw.query, "query");
        assert_eq!(raw.limit, 500);
    }

    #[test]
    fn test_rawcli_parses_multiple_flags() {
        let raw = RawCli::parse_from(["everything", "-g", "-i", "-n", "100", "*.rs"]);
        assert_eq!(raw.query, "*.rs");
        assert!(raw.glob);
        assert!(raw.case_sensitive);
        assert_eq!(raw.limit, 100);
    }

    #[test]
    fn test_args_default_mode() {
        let args = Args::parse_from(["everything", "query"]);
        assert_eq!(args.query, "query");
        assert_eq!(args.mode, Mode::Substr);
        assert!(!args.case_sensitive);
        assert_eq!(args.limit, 1000);
    }

    #[test]
    fn test_args_case_sensitive_flag() {
        let args = Args::parse_from(["everything", "-i", "query"]);
        assert_eq!(args.query, "query");
        assert!(args.case_sensitive);
    }

    #[test]
    fn test_args_limit_flag() {
        let args = Args::parse_from(["everything", "-n", "200", "query"]);
        assert_eq!(args.limit, 200);
    }
}

#[cfg(test)]
mod arg_mapping_tests {
    use super::*;
    use ipc::Mode;

    #[test]
    fn default_flags_give_substr_case_insensitive_limit_1000() {
        let raw = RawCli {
            query: "needle".to_string(),
            glob: false,
            case_sensitive: false,
            limit: 1000,
        };
        let args = args_from_raw(raw);
        assert_eq!(args.query, "needle");
        assert_eq!(args.mode, Mode::Substr);
        assert!(!args.case_sensitive);
        assert_eq!(args.limit, 1000);
    }

    #[test]
    fn glob_flag_selects_glob_mode() {
        let raw = RawCli {
            query: "*.rs".to_string(),
            glob: true,
            case_sensitive: false,
            limit: 1000,
        };
        let args = args_from_raw(raw);
        assert_eq!(args.mode, Mode::Glob);
        assert_eq!(args.query, "*.rs");
    }

    #[test]
    fn case_sensitive_and_custom_limit_pass_through() {
        let raw = RawCli {
            query: "Cargo".to_string(),
            glob: false,
            case_sensitive: true,
            limit: 5,
        };
        let args = args_from_raw(raw);
        assert!(args.case_sensitive);
        assert_eq!(args.limit, 5);
        assert_eq!(args.mode, Mode::Substr);
    }
}

#[cfg(test)]
mod request_mapping_tests {
    use super::*;
    use ipc::Mode;

    #[test]
    fn request_from_args_copies_all_fields() {
        let args = Args {
            query: "report".to_string(),
            mode: Mode::Glob,
            case_sensitive: true,
            limit: 42,
        };
        let req = request_from_args(&args);
        match req {
            ipc::Request::Search { query, mode, case_sensitive, limit } => {
                assert_eq!(query, "report");
                assert_eq!(mode, Mode::Glob);
                assert!(case_sensitive);
                assert_eq!(limit, 42);
            }
            _ => panic!("expected Request::Search variant"),
        }
    }

    #[test]
    fn request_from_args_borrows_does_not_consume() {
        // Compiles only if request_from_args takes &Args; args is still usable.
        let args = Args {
            query: "x".to_string(),
            mode: Mode::Substr,
            case_sensitive: false,
            limit: 1000,
        };
        let req = request_from_args(&args);
        match req {
            ipc::Request::Search { query, mode, case_sensitive, limit } => {
                assert_eq!(query, "x");
                assert_eq!(mode, Mode::Substr);
                assert!(!case_sensitive);
                assert_eq!(limit, 1000);
            }
            _ => panic!("expected Request::Search variant"),
        }
        assert_eq!(args.query, "x"); // args not moved
    }
}

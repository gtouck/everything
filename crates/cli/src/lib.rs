use clap::Parser;
use ipc::Mode;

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

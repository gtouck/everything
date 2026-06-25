use serde::{Deserialize, Serialize};

/// Search semantics. Owned by `core`; re-exported by `ipc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    /// Case-(in)sensitive substring match against the name segment.
    Substr,
    /// Glob match (`*`, `?`) against the name segment.
    Glob,
}

bitflags::bitflags! {
    /// Entry type/attribute flags packed into `Entry::flags`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Flags: u8 {
        const DIR  = 0b0000_0001;
        const FILE = 0b0000_0010;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_variants_are_distinct_and_copy() {
        let a = Mode::Substr;
        let b = Mode::Glob;
        assert_ne!(a, b);
        let c = a; // Copy
        assert_eq!(a, c);
    }

    #[test]
    fn flags_bits_compose_and_test() {
        let dir = Flags::DIR;
        let file = Flags::FILE;
        assert!(dir.contains(Flags::DIR));
        assert!(!dir.contains(Flags::FILE));
        assert_eq!(dir.bits(), 0b0000_0001);
        assert_eq!(file.bits(), 0b0000_0010);
        let both = dir | file;
        assert!(both.contains(Flags::DIR));
        assert!(both.contains(Flags::FILE));
    }
}

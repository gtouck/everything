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

/// Compact index record. Field order is fixed (`#[repr(C)]`) so the on-disk
/// bincode layout is stable; `name` is stored out-of-line in `name_arena`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name_offset: u32, // byte offset into Index::name_arena
    pub name_len:    u16, // byte length of the UTF-8 name in name_arena
    pub parent_idx:  u32, // index of parent Entry; self-referential for roots (parent_idx == own idx)
    pub flags:       u8,  // Flags bits (DIR / FILE)
    pub size:        u64,
    pub mtime:       i64, // seconds since Unix epoch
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

    #[test]
    fn entry_is_constructible_and_copy() {
        let e = Entry {
            name_offset: 0,
            name_len: 4,
            parent_idx: 0,
            flags: Flags::FILE.bits(),
            size: 123,
            mtime: 1_700_000_000,
        };
        let copy = e; // Copy
        assert_eq!(copy.name_offset, 0);
        assert_eq!(copy.name_len, 4);
        assert_eq!(copy.parent_idx, 0);
        assert_eq!(copy.flags, Flags::FILE.bits());
        assert_eq!(copy.size, 123);
        assert_eq!(copy.mtime, 1_700_000_000);
        assert_eq!(e, copy); // PartialEq
    }

    #[test]
    fn entry_flags_roundtrip_through_u8() {
        let e = Entry {
            name_offset: 10,
            name_len: 2,
            parent_idx: 5,
            flags: Flags::DIR.bits(),
            size: 0,
            mtime: 0,
        };
        let f = Flags::from_bits_truncate(e.flags);
        assert!(f.contains(Flags::DIR));
        assert!(!f.contains(Flags::FILE));
    }
}

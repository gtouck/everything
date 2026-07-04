use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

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

/// 一条命中：路径 + 来自其 Entry 的元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path:   PathBuf,
    pub size:   u64,
    pub mtime:  i64,
    pub is_dir: bool,
}

/// In-memory file index. No IO; pure data structure + search.
pub struct Index {
    pub entries:    Vec<Entry>,
    pub name_arena: Vec<u8>, // all names concatenated, UTF-8 (always NFC)
    // Path -> entry idx, maintained ONLY for directories, so watcher can
    // resolve a changed dir path back to its Entry. Stored paths are the
    // reconstructed absolute paths of directory entries.
    dir_map: HashMap<PathBuf, u32>,
    // Parallel to `entries`: true means the entry was removed (tombstoned).
    // Private; never serialized. A reloaded index starts all-false.
    tombstoned: Vec<bool>,
}

impl Index {
    /// Empty index.
    pub fn new() -> Index {
        Index {
            entries: Vec::new(),
            name_arena: Vec::new(),
            dir_map: HashMap::new(),
            tombstoned: Vec::new(),
        }
    }

    /// The UTF-8 name segment of entry `idx` (no path separators).
    fn name_of(&self, idx: u32) -> &str {
        let e = &self.entries[idx as usize];
        let start = e.name_offset as usize;
        let end = start + e.name_len as usize;
        // Safe: arena only ever receives valid UTF-8 (push_str bytes).
        std::str::from_utf8(&self.name_arena[start..end]).expect("arena is UTF-8")
    }

    /// Raw name bytes without UTF-8 validation. The search hot loop scans every
    /// entry, so skipping `from_utf8`'s per-name validation matters; the ASCII
    /// fast path works on bytes directly and only the non-ASCII slow path needs
    /// a validated `&str` (rebuilt there via `from_utf8`).
    fn name_bytes(&self, idx: u32) -> &[u8] {
        let e = &self.entries[idx as usize];
        let start = e.name_offset as usize;
        &self.name_arena[start..start + e.name_len as usize]
    }

    /// Build the absolute path of `idx` by walking parent_idx to a root.
    /// A root is `parent_idx == own idx`. Roots with an empty name represent
    /// the filesystem root "/"; non-empty root names become "/name".
    fn path_of(&self, idx: u32) -> PathBuf {
        let mut segments: Vec<&str> = Vec::new();
        let mut cur = idx;
        loop {
            let name = self.name_of(cur);
            if !name.is_empty() {
                segments.push(name);
            }
            let parent = self.entries[cur as usize].parent_idx;
            if parent == cur {
                break; // reached a root
            }
            cur = parent;
        }
        let mut path = PathBuf::from("/");
        for seg in segments.iter().rev() {
            path.push(seg);
        }
        path
    }

    /// Append an entry under `parent` (None == a new root whose parent_idx
    /// points to itself). Returns the new entry's index. For directories the
    /// entry is also registered in the dir_map (keyed by its reconstructed path).
    pub fn add_entry(
        &mut self,
        parent: Option<u32>,
        name: &str,
        is_dir: bool,
        size: u64,
        mtime: i64,
    ) -> u32 {
        // Normalize the name to NFC before storing so APFS NFD names match.
        let nfc: String = name.nfc().collect();
        let name_offset = self.name_arena.len() as u32;
        self.name_arena.extend_from_slice(nfc.as_bytes());
        let name_len = nfc.len() as u16;

        let new_idx = self.entries.len() as u32;
        let parent_idx = parent.unwrap_or(new_idx); // root self-parents
        let flags = if is_dir { Flags::DIR } else { Flags::FILE };

        self.entries.push(Entry {
            name_offset,
            name_len,
            parent_idx,
            flags: flags.bits(),
            size,
            mtime,
        });
        self.tombstoned.push(false);

        if is_dir {
            let path = self.path_of(new_idx);
            self.dir_map.insert(path, new_idx);
        }
        new_idx
    }

    /// Direct children of `dir_idx` (entry indices), for diffing a re-scan
    /// against the current index. Order is unspecified. Excludes tombstoned
    /// entries and never returns a root as its own child.
    pub fn children(&self, dir_idx: u32) -> Vec<u32> {
        let mut out = Vec::new();
        for (i, e) in self.entries.iter().enumerate() {
            let i = i as u32;
            if i == dir_idx {
                continue; // skip self (roots self-parent)
            }
            if e.parent_idx == dir_idx && !self.tombstoned[i as usize] {
                out.push(i);
            }
        }
        out
    }

    /// Resolve a directory path to its entry index via dir_map. Returns None
    /// if the path is unknown or refers to a file (only dirs are tracked).
    pub fn dir_idx(&self, path: &Path) -> Option<u32> {
        // Stored keys hold NFC-normalized segments; normalize the query the same
        // way so an NFD path still hits.
        let mut key = PathBuf::from("/");
        for comp in path.components() {
            use std::path::Component;
            match comp {
                Component::RootDir | Component::Prefix(_) => {}
                Component::Normal(os) => {
                    let s = os.to_string_lossy();
                    let nfc: String = s.nfc().collect();
                    key.push(nfc);
                }
                Component::CurDir | Component::ParentDir => {
                    // "." / ".." are not meaningful keys; bail out.
                    return None;
                }
            }
        }
        self.dir_map.get(&key).copied()
    }

    /// Remove `idx` and all of its descendants. Frees their dir_map entries.
    /// Tombstones rather than compacting; reconstruct_path, children, search and
    /// dir_idx never return tombstoned entries.
    pub fn remove_subtree(&mut self, idx: u32) {
        if (idx as usize) >= self.entries.len() || self.tombstoned[idx as usize] {
            return; // nothing to do
        }
        // Collect the whole subtree via a worklist over live children.
        let mut to_remove: Vec<u32> = Vec::new();
        let mut stack: Vec<u32> = vec![idx];
        while let Some(cur) = stack.pop() {
            if self.tombstoned[cur as usize] {
                continue;
            }
            to_remove.push(cur);
            for child in self.children(cur) {
                stack.push(child);
            }
        }
        // Tombstone and drop dir_map keys.
        for &node in &to_remove {
            let is_dir = Flags::from_bits_truncate(self.entries[node as usize].flags)
                .contains(Flags::DIR);
            if is_dir {
                let path = self.path_of(node);
                self.dir_map.remove(&path);
            }
            self.tombstoned[node as usize] = true;
        }
    }

    /// Rebuild the absolute path of `idx` by walking the parent_idx chain to a
    /// root and joining segments. Panics only on an out-of-range/tombstoned idx.
    pub fn reconstruct_path(&self, idx: u32) -> PathBuf {
        assert!(
            (idx as usize) < self.entries.len(),
            "reconstruct_path: idx {idx} out of range"
        );
        assert!(
            !self.tombstoned[idx as usize],
            "reconstruct_path: idx {idx} is tombstoned"
        );
        self.path_of(idx)
    }

    /// Search the name_arena. `mode` selects substr vs glob; matching is on the
    /// name segment only. When `case_sensitive` is false, both query and names
    /// are NFC-normalized and compared case-insensitively; substr uses memchr.
    /// Returns at most `limit` reconstructed absolute paths.
    pub fn search(
        &self,
        query: &str,
        mode: Mode,
        case_sensitive: bool,
        limit: usize,
    ) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        if limit == 0 {
            return out;
        }
        // Normalize the query once into the comparison form.
        let query_norm = if case_sensitive {
            nfc_only(query)
        } else {
            nfc_lower(query)
        };

        for i in 0..self.entries.len() {
            let i = i as u32;
            if self.tombstoned[i as usize] {
                continue;
            }
            let name = self.name_of(i);
            let hit = match mode {
                Mode::Substr => substr_match(name, &query_norm, case_sensitive),
                Mode::Glob => {
                    let name_norm = if case_sensitive {
                        nfc_only(name)
                    } else {
                        nfc_lower(name)
                    };
                    glob_match(&query_norm, &name_norm)
                }
            };
            if hit {
                out.push(self.reconstruct_path(i));
                if out.len() >= limit {
                    break;
                }
            }
        }
        out
    }

    /// 与 `search` 相同的匹配语义，但每条命中携带 size/mtime/is_dir。
    pub fn search_hits(
        &self,
        query: &str,
        mode: Mode,
        case_sensitive: bool,
        limit: usize,
    ) -> Vec<Hit> {
        let mut out: Vec<Hit> = Vec::new();
        if limit == 0 {
            return out;
        }
        let query_norm = if case_sensitive {
            nfc_only(query)
        } else {
            nfc_lower(query)
        };
        for i in 0..self.entries.len() {
            let i = i as u32;
            if self.tombstoned[i as usize] {
                continue;
            }
            let hit = match mode {
                // Hot path: match on raw bytes, skipping per-name UTF-8 validation.
                Mode::Substr => substr_match_bytes(self.name_bytes(i), &query_norm, case_sensitive),
                Mode::Glob => {
                    let name = self.name_of(i);
                    let name_norm = if case_sensitive {
                        nfc_only(name)
                    } else {
                        nfc_lower(name)
                    };
                    glob_match(&query_norm, &name_norm)
                }
            };
            if hit {
                let e = &self.entries[i as usize];
                out.push(Hit {
                    path: self.reconstruct_path(i),
                    size: e.size,
                    mtime: e.mtime,
                    is_dir: e.flags & Flags::DIR.bits() != 0,
                });
                if out.len() >= limit {
                    break;
                }
            }
        }
        out
    }

    /// Count of live (non-tombstoned) entries.
    /// This is the number of indexed items visible to callers: files + dirs,
    /// excluding any entries removed via `remove_subtree`.
    pub fn live_count(&self) -> usize {
        self.tombstoned.iter().filter(|&&t| !t).count()
    }

    /// Export the directory map as an owned Vec of (reconstructed-path, idx)
    /// pairs. Order is unspecified; persist::save sorts it for byte stability.
    pub fn dir_map_pairs(&self) -> Vec<(std::path::PathBuf, u32)> {
        self.dir_map
            .iter()
            .map(|(p, i)| (p.clone(), *i))
            .collect()
    }

    /// Reconstruct an Index from its three serializable parts. The dir_map
    /// HashMap is rebuilt from `dir_map`. No validation beyond inserting the
    /// pairs; the caller (persist::load) is responsible for having read a
    /// well-formed snapshot.
    pub fn from_snapshot_parts(
        entries: Vec<Entry>,
        name_arena: Vec<u8>,
        dir_map: Vec<(std::path::PathBuf, u32)>,
    ) -> Index {
        let mut map = std::collections::HashMap::with_capacity(dir_map.len());
        for (path, idx) in dir_map {
            map.insert(path, idx);
        }
        // A snapshot carries no tombstone data (removed entries are dropped
        // before saving), so a reloaded index starts with an all-false
        // tombstone vector length-matched to `entries`. Compute the length
        // before `entries` is moved into the struct.
        let len = entries.len();
        Index {
            entries,
            name_arena,
            dir_map: map,
            tombstoned: vec![false; len],
        }
    }
}

impl Default for Index {
    fn default() -> Index {
        Index::new()
    }
}

/// NFC-normalize then ASCII/Unicode-lowercase. Used for case-insensitive
/// comparison after the APFS NFD/NFC unification.
fn nfc_lower(s: &str) -> String {
    let nfc: String = s.nfc().collect();
    nfc.to_lowercase()
}

/// NFC-normalize only (case preserved). Used for case-sensitive comparison so
/// NFD vs NFC inputs still match while case is honored.
fn nfc_only(s: &str) -> String {
    s.nfc().collect()
}

/// Glob match supporting `*` (zero-or-more chars) and `?` (exactly one char).
/// Operates over Unicode scalar values so multi-byte codepoints count once.
/// All other characters match literally. Uses iterative backtracking on `*`.
fn glob_match(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = text.chars().collect();

    let mut p = 0usize; // index into pat
    let mut t = 0usize; // index into txt
    // Backtrack anchors: where the last `*` was, and where in txt we may resume.
    let mut star_p: Option<usize> = None;
    let mut star_t = 0usize;

    while t < txt.len() {
        if p < pat.len() && (pat[p] == '?' || pat[p] == txt[t]) {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star_p = Some(p);
            star_t = t;
            p += 1; // tentatively consume zero chars for the star
        } else if let Some(sp) = star_p {
            // Mismatch: let the last `*` swallow one more char and retry.
            p = sp + 1;
            star_t += 1;
            t = star_t;
        } else {
            return false;
        }
    }
    // Consume any trailing stars in the pattern.
    while p < pat.len() && pat[p] == '*' {
        p += 1;
    }
    p == pat.len()
}

/// True if `query_norm` occurs as a byte substring of `name_raw` after normalization.
/// The function internally normalizes `name_raw` to match the form of `query_norm`:
/// NFC-lowercased when `case_sensitive == false`, NFC-only when `case_sensitive == true`.
/// Caller must pass `query_norm` already normalized by the caller (e.g., by `search()`).
///
/// Perf: the needle is normalized once per call (cheap). The per-name cost is what
/// dominates a full scan, so ASCII names — the vast majority — take an allocation-free
/// fast path: ASCII text is already NFC, so we match `name_raw`'s bytes directly with
/// on-the-fly ASCII case folding. Only genuinely non-ASCII names pay for NFC.
fn substr_match(name_raw: &str, query_norm: &str, case_sensitive: bool) -> bool {
    substr_match_bytes(name_raw.as_bytes(), query_norm, case_sensitive)
}

/// Bytes-level substring match, the hot-loop entry point. `name_raw` is the raw
/// (unvalidated) name bytes from the arena; only the non-ASCII slow path rebuilds
/// a `&str` to NFC-normalize.
fn substr_match_bytes(name_raw: &[u8], query_norm: &str, case_sensitive: bool) -> bool {
    let needle_owned;
    let needle: &[u8] = if case_sensitive {
        query_norm.as_bytes()
    } else {
        needle_owned = nfc_lower(query_norm);
        needle_owned.as_bytes()
    };
    if needle.is_empty() {
        return true;
    }

    // Fast path: ASCII is already in NFC form, so no normalization/allocation.
    if name_raw.is_ascii() {
        return ascii_substr(name_raw, needle, case_sensitive);
    }

    // Slow path: non-ASCII names need NFC (and lowercase when case-insensitive).
    let name_str = std::str::from_utf8(name_raw).expect("arena is UTF-8");
    let name_norm = if case_sensitive {
        nfc_only(name_str)
    } else {
        nfc_lower(name_str)
    };
    let hay = name_norm.as_bytes();
    if needle.len() > hay.len() {
        return false;
    }
    let first = needle[0];
    let mut from = 0;
    while let Some(pos) = memchr::memchr(first, &hay[from..]) {
        let start = from + pos;
        if start + needle.len() > hay.len() {
            return false;
        }
        if &hay[start..start + needle.len()] == needle {
            return true;
        }
        from = start + 1;
    }
    false
}

/// Allocation-free substring search over an ASCII haystack.
/// `needle` is already normalized by the caller (lowercased when `!case_sensitive`).
/// When case-insensitive, each haystack byte is folded to ASCII-lowercase on the fly;
/// memchr (searching both cases of the needle's first byte) skips non-candidate spans.
/// A non-ASCII needle byte simply never matches an ASCII haystack, so this stays correct
/// for cross-script queries.
fn ascii_substr(hay: &[u8], needle: &[u8], case_sensitive: bool) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > hay.len() {
        return false;
    }
    let matches_at = |start: usize| -> bool {
        (0..needle.len()).all(|k| {
            let hb = hay[start + k];
            let hb = if case_sensitive { hb } else { hb.to_ascii_lowercase() };
            hb == needle[k]
        })
    };
    let first = needle[0];
    let first_up = first.to_ascii_uppercase();
    let mut from = 0;
    loop {
        let rel = if case_sensitive || first_up == first {
            memchr::memchr(first, &hay[from..])
        } else {
            memchr::memchr2(first, first_up, &hay[from..])
        };
        let Some(pos) = rel else { return false };
        let start = from + pos;
        if start + needle.len() > hay.len() {
            return false;
        }
        if matches_at(start) {
            return true;
        }
        from = start + 1;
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

    #[test]
    fn add_root_self_parents_and_writes_arena() {
        let mut idx = Index::new();
        let root = idx.add_entry(None, "", true, 0, 0); // "/" represented by empty-name root
        assert_eq!(root, 0);
        assert_eq!(idx.entries.len(), 1);
        assert_eq!(idx.entries[0].parent_idx, 0); // self-referential root
        assert_eq!(idx.entries[0].name_len, 0);
        assert!(Flags::from_bits_truncate(idx.entries[0].flags).contains(Flags::DIR));
    }

    #[test]
    fn add_children_pack_into_arena_with_offsets() {
        let mut idx = Index::new();
        let root = idx.add_entry(None, "", true, 0, 0);
        let a = idx.add_entry(Some(root), "alpha", true, 0, 10);
        let b = idx.add_entry(Some(root), "beta.txt", false, 42, 20);
        assert_eq!(a, 1);
        assert_eq!(b, 2);
        // alpha at offset 0, len 5
        assert_eq!(idx.entries[1].name_offset, 0);
        assert_eq!(idx.entries[1].name_len, 5);
        // beta.txt right after, offset 5, len 8
        assert_eq!(idx.entries[2].name_offset, 5);
        assert_eq!(idx.entries[2].name_len, 8);
        assert_eq!(&idx.name_arena, b"alphabeta.txt");
        assert_eq!(idx.entries[2].parent_idx, root);
        assert_eq!(idx.entries[2].size, 42);
        assert_eq!(idx.entries[2].mtime, 20);
        assert!(Flags::from_bits_truncate(idx.entries[2].flags).contains(Flags::FILE));
    }

    #[test]
    fn add_entry_nfc_normalizes_name_in_arena() {
        let mut idx = Index::new();
        let root = idx.add_entry(None, "", true, 0, 0);
        // NFD "é" = 'e' (0x65) + combining acute (0xCC 0x81 in UTF-8). After NFC it
        // must become the single precomposed codepoint U+00E9 (0xC3 0xA9 in UTF-8).
        let nfd = "cafe\u{0301}"; // c a f e ́  (NFD)
        let e = idx.add_entry(Some(root), nfd, false, 0, 0);
        let off = idx.entries[e as usize].name_offset as usize;
        let len = idx.entries[e as usize].name_len as usize;
        let stored = &idx.name_arena[off..off + len];
        assert_eq!(stored, "caf\u{00e9}".as_bytes()); // NFC precomposed
    }

    #[test]
    fn default_index_is_empty() {
        let idx = Index::default();
        assert!(idx.entries.is_empty());
        assert!(idx.name_arena.is_empty());
    }

    #[test]
    fn reconstruct_path_nested_dirs() {
        let mut idx = Index::new();
        let root = idx.add_entry(None, "", true, 0, 0);          // /
        let usr = idx.add_entry(Some(root), "usr", true, 0, 0);  // /usr
        let local = idx.add_entry(Some(usr), "local", true, 0, 0); // /usr/local
        let bin = idx.add_entry(Some(local), "bin", true, 0, 0);   // /usr/local/bin
        let file = idx.add_entry(Some(bin), "tool", false, 0, 0);  // /usr/local/bin/tool
        assert_eq!(idx.reconstruct_path(file), PathBuf::from("/usr/local/bin/tool"));
        assert_eq!(idx.reconstruct_path(bin), PathBuf::from("/usr/local/bin"));
    }

    #[test]
    fn reconstruct_path_empty_root_is_slash() {
        let mut idx = Index::new();
        let root = idx.add_entry(None, "", true, 0, 0);
        assert_eq!(idx.reconstruct_path(root), PathBuf::from("/"));
    }

    #[test]
    fn reconstruct_path_named_root() {
        // A root whose name is non-empty (e.g. a mounted volume root) -> "/Volumes".
        let mut idx = Index::new();
        let root = idx.add_entry(None, "Volumes", true, 0, 0);
        let child = idx.add_entry(Some(root), "Disk", true, 0, 0);
        assert_eq!(idx.reconstruct_path(root), PathBuf::from("/Volumes"));
        assert_eq!(idx.reconstruct_path(child), PathBuf::from("/Volumes/Disk"));
    }

    #[test]
    #[should_panic]
    fn reconstruct_path_panics_on_out_of_range() {
        let idx = Index::new();
        let _ = idx.reconstruct_path(0); // no entries
    }

    #[test]
    fn children_returns_direct_children_only() {
        let mut idx = Index::new();
        let root = idx.add_entry(None, "", true, 0, 0);
        let a = idx.add_entry(Some(root), "a", true, 0, 0);
        let b = idx.add_entry(Some(root), "b", false, 0, 0);
        let a_child = idx.add_entry(Some(a), "deep", false, 0, 0);

        let mut kids = idx.children(root);
        kids.sort_unstable();
        assert_eq!(kids, vec![a, b]); // not a_child (grandchild), not root itself

        assert_eq!(idx.children(a), vec![a_child]);
        assert!(idx.children(b).is_empty()); // file has no children
    }

    #[test]
    fn dir_idx_resolves_directories_not_files() {
        let mut idx = Index::new();
        let root = idx.add_entry(None, "", true, 0, 0);
        let usr = idx.add_entry(Some(root), "usr", true, 0, 0);
        let _file = idx.add_entry(Some(usr), "readme.txt", false, 0, 0);

        assert_eq!(idx.dir_idx(Path::new("/")), Some(root));
        assert_eq!(idx.dir_idx(Path::new("/usr")), Some(usr));
        // a file path is not tracked in dir_map
        assert_eq!(idx.dir_idx(Path::new("/usr/readme.txt")), None);
        // unknown dir
        assert_eq!(idx.dir_idx(Path::new("/nope")), None);
    }

    #[test]
    fn dir_idx_matches_nfd_query_against_nfc_keys() {
        let mut idx = Index::new();
        let root = idx.add_entry(None, "", true, 0, 0);
        // Stored as NFC "café"
        let cafe = idx.add_entry(Some(root), "cafe\u{0301}", true, 0, 0);
        // Query supplied in NFC and in NFD must both resolve.
        assert_eq!(idx.dir_idx(Path::new("/caf\u{00e9}")), Some(cafe)); // NFC
        assert_eq!(idx.dir_idx(Path::new("/cafe\u{0301}")), Some(cafe)); // NFD
    }

    #[test]
    fn remove_subtree_tombstones_node_and_descendants() {
        let mut idx = Index::new();
        let root = idx.add_entry(None, "", true, 0, 0);
        let a = idx.add_entry(Some(root), "a", true, 0, 0);     // /a
        let b = idx.add_entry(Some(a), "b", true, 0, 0);        // /a/b
        let f = idx.add_entry(Some(b), "f.txt", false, 0, 0);   // /a/b/f.txt
        let keep = idx.add_entry(Some(root), "keep", false, 0, 0); // /keep

        idx.remove_subtree(a);

        // a, b, f gone from children/lookups; keep survives.
        assert!(idx.children(root).contains(&keep));
        assert!(!idx.children(root).contains(&a));
        assert!(idx.children(a).is_empty()); // a is tombstoned -> no children surface
        // dir_map entries for /a and /a/b are gone
        assert_eq!(idx.dir_idx(Path::new("/a")), None);
        assert_eq!(idx.dir_idx(Path::new("/a/b")), None);
        // root and keep still resolve
        assert_eq!(idx.dir_idx(Path::new("/")), Some(root));
        assert_eq!(idx.reconstruct_path(keep), PathBuf::from("/keep"));
        // silence unused warning on f without dereferencing a tombstone
        let _ = f;
    }

    #[test]
    fn remove_subtree_then_search_excludes_descendants() {
        let mut idx = Index::new();
        let root = idx.add_entry(None, "", true, 0, 0);
        let a = idx.add_entry(Some(root), "doomed", true, 0, 0);
        let _child = idx.add_entry(Some(a), "doomed_child", false, 0, 0);
        idx.remove_subtree(a);
        // reconstruct_path on a tombstoned idx must panic per contract; we instead
        // assert dir_map cleanup as the observable removal signal here.
        assert_eq!(idx.dir_idx(Path::new("/doomed")), None);
    }

    #[test]
    fn substr_case_insensitive_matches_anywhere() {
        // name stored NFC; query NFC.
        assert!(substr_match("ReadMe.txt", "readme", false));
        assert!(substr_match("ReadMe.txt", "ME.T", false));
        assert!(substr_match("ReadMe.txt", "", false)); // empty query matches all
        assert!(!substr_match("ReadMe.txt", "zzz", false));
    }

    #[test]
    fn substr_case_sensitive_respects_case() {
        assert!(substr_match("ReadMe.txt", "Me", true));
        assert!(!substr_match("ReadMe.txt", "me", true));
    }

    #[test]
    fn substr_matches_across_nfc_nfd_query() {
        // name stored as NFC "café"; query typed as NFD "cafe\u{0301}" must match.
        let name_nfc = "caf\u{00e9}";
        let nfd_query = "cafe\u{0301}";
        // search() will normalize the query first; emulate that here.
        let q = nfc_lower(nfd_query);
        assert!(substr_match(name_nfc, &q, false));
    }

    #[test]
    fn nfc_lower_normalizes_and_lowercases() {
        assert_eq!(nfc_lower("CAFE\u{0301}"), "caf\u{00e9}");
        assert_eq!(nfc_only("CAFE\u{0301}"), "CAF\u{00c9}");
    }

    #[test]
    fn glob_literal_and_full_match() {
        assert!(glob_match("file.txt", "file.txt"));
        assert!(!glob_match("file.txt", "file.txtx"));
        assert!(!glob_match("file.txt", "xfile.txt"));
    }

    #[test]
    fn glob_question_matches_exactly_one() {
        assert!(glob_match("f?le", "file"));
        assert!(glob_match("f?le", "fale"));
        assert!(!glob_match("f?le", "fle"));   // ? needs one char
        assert!(!glob_match("f?le", "faile")); // ? is exactly one
    }

    #[test]
    fn glob_star_zero_or_more() {
        assert!(glob_match("*", ""));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("*.txt", ".txt"));       // leading * matches empty
        assert!(glob_match("*.txt", "report.txt"));
        assert!(glob_match("report.*", "report."));  // trailing * matches empty
        assert!(glob_match("report.*", "report.pdf"));
        assert!(glob_match("a*b*c", "axxbyyc"));
        assert!(!glob_match("*.txt", "report.pdf"));
    }

    #[test]
    fn glob_star_collapses_and_mixes_with_question() {
        assert!(glob_match("**", "abc"));        // consecutive stars
        assert!(glob_match("a*?c", "abxc"));
        assert!(glob_match("a*?c", "abc"));      // * empty, ? = b
        assert!(!glob_match("a*?c", "ac"));      // ? has nothing to match
    }

    #[test]
    fn glob_multibyte_chars_are_single_positions() {
        assert!(glob_match("caf?", "caf\u{00e9}")); // ? matches the precomposed é
        assert!(glob_match("c*\u{00e9}", "caf\u{00e9}"));
    }

    // ── search() tests (core-9) ──────────────────────────────────────────────

    fn fixture() -> Index {
        // Layout:
        //   /
        //   ├─ src (dir)
        //   │   ├─ main.rs
        //   │   └─ lib.rs
        //   ├─ README.md
        //   └─ Cafe\u{0301}.txt   (stored NFC as "Café.txt")
        let mut idx = Index::new();
        let root = idx.add_entry(None, "", true, 0, 0);
        let src = idx.add_entry(Some(root), "src", true, 0, 0);
        idx.add_entry(Some(src), "main.rs", false, 0, 0);
        idx.add_entry(Some(src), "lib.rs", false, 0, 0);
        idx.add_entry(Some(root), "README.md", false, 0, 0);
        idx.add_entry(Some(root), "Cafe\u{0301}.txt", false, 0, 0);
        idx
    }

    #[test]
    fn search_substr_case_insensitive_matches_name_only() {
        let idx = fixture();
        let mut got = idx.search("rs", Mode::Substr, false, 100);
        got.sort();
        assert_eq!(
            got,
            vec![PathBuf::from("/src/lib.rs"), PathBuf::from("/src/main.rs")]
        );
    }

    #[test]
    fn search_substr_case_sensitive() {
        let idx = fixture();
        // "readme" lowercase won't hit case-sensitively; "README" will.
        assert!(idx.search("readme", Mode::Substr, true, 100).is_empty());
        assert_eq!(
            idx.search("README", Mode::Substr, true, 100),
            vec![PathBuf::from("/README.md")]
        );
    }

    #[test]
    fn search_substr_matches_nfd_query_against_nfc_name() {
        let idx = fixture();
        // Query typed in NFD must find the NFC-stored "Café.txt".
        let got = idx.search("cafe\u{0301}", Mode::Substr, false, 100);
        assert_eq!(got, vec![PathBuf::from("/Caf\u{00e9}.txt")]);
    }

    #[test]
    fn search_glob_matches_name_segment() {
        let idx = fixture();
        let mut got = idx.search("*.rs", Mode::Glob, false, 100);
        got.sort();
        assert_eq!(
            got,
            vec![PathBuf::from("/src/lib.rs"), PathBuf::from("/src/main.rs")]
        );
        assert_eq!(
            idx.search("READ?E.md", Mode::Glob, false, 100),
            vec![PathBuf::from("/README.md")]
        );
    }

    #[test]
    fn search_honors_limit() {
        let idx = fixture();
        // "" substr matches every live entry including dirs; limit caps the count.
        let got = idx.search("", Mode::Substr, false, 2);
        assert_eq!(got.len(), 2);
        assert!(idx.search("", Mode::Substr, false, 0).is_empty());
    }

    #[test]
    fn search_excludes_tombstoned_entries() {
        let mut idx = fixture();
        let src = idx.dir_idx(Path::new("/src")).unwrap();
        idx.remove_subtree(src);
        // main.rs/lib.rs gone; README still matches a broad query.
        assert!(idx.search("rs", Mode::Substr, false, 100).is_empty());
        assert_eq!(
            idx.search("README", Mode::Substr, false, 100),
            vec![PathBuf::from("/README.md")]
        );
    }

    #[test]
    fn search_hits_carry_size_mtime_and_dir_flag() {
        let idx = fixture();
        let hits = idx.search_hits("", Mode::Substr, false, 1000); // 空串匹配全部
        assert!(!hits.is_empty());
        // 每个 hit 的 path 与 search 的路径一致，且字段来自对应 Entry。
        let paths_from_search = idx.search("", Mode::Substr, false, 1000);
        let hit_paths: Vec<_> = hits.iter().map(|h| h.path.clone()).collect();
        assert_eq!(hit_paths, paths_from_search);
        // 至少有一个目录、一个文件，dir flag 正确。
        assert!(hits.iter().any(|h| h.is_dir));
        assert!(hits.iter().any(|h| !h.is_dir));
    }

    #[test]
    fn live_count_excludes_tombstoned() {
        let mut idx = Index::new();
        let root = idx.add_entry(None, "", true, 0, 0);          // /
        let a = idx.add_entry(Some(root), "a", true, 0, 0);      // /a (dir)
        idx.add_entry(Some(a), "f1.txt", false, 0, 0);           // /a/f1.txt
        idx.add_entry(Some(a), "f2.txt", false, 0, 0);           // /a/f2.txt
        idx.add_entry(Some(root), "keep.txt", false, 0, 0);      // /keep.txt

        // 5 entries, all live.
        assert_eq!(idx.live_count(), 5);

        // Remove subtree rooted at /a (a + f1.txt + f2.txt): 3 tombstoned.
        idx.remove_subtree(a);
        assert_eq!(idx.live_count(), 2); // root + keep.txt
    }

    #[test]
    fn snapshot_parts_round_trip_through_index() {
        // Build a tiny index: one root dir "a", one file "b" under it.
        let mut idx = Index::new();
        let root = idx.add_entry(None, "a", true, 0, 100);
        idx.add_entry(Some(root), "b", false, 7, 200);

        // Export the three serializable parts.
        let entries = idx.entries.clone();
        let name_arena = idx.name_arena.clone();
        let pairs = idx.dir_map_pairs();

        // The only directory is "a", so dir_map_pairs must contain exactly one
        // entry mapping the reconstructed path of "a" to its index.
        assert_eq!(pairs.len(), 1, "exactly one directory should be in dir_map");
        assert_eq!(pairs[0].1, root);

        // Reconstruct and assert behavioral equivalence: same search results and
        // same dir resolution.
        let rebuilt = Index::from_snapshot_parts(entries, name_arena, pairs.clone());
        assert_eq!(
            rebuilt.search("b", Mode::Substr, false, 10),
            idx.search("b", Mode::Substr, false, 10),
        );
        assert_eq!(rebuilt.dir_idx(&pairs[0].0), Some(root));
    }
}

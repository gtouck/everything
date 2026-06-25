> For agentic workers: this plan is the authoritative interface contract for the mac-everything Rust workspace. Implement strictly against the type and function signatures in "Crate Interface Contracts" — do not invent, rename, or alter any cross-crate type or signature. Honor every item in "Global Constraints". Follow TDD: write the failing test first, then the implementation, then commit.

# mac-everything Implementation Plan

**Goal:** Build a macOS-native, "Everything"-style instant filename search engine in Rust: a resident daemon that holds a compact in-memory index (built from a `getattrlistbulk` full-disk scan, kept current via FSEvents incremental diffing, and persisted to a snapshot for fast restart), queried over a Unix domain socket by a thin CLI.

**Architecture:** A single Cargo workspace of seven single-responsibility crates. `core` is the pure (no-IO) compact index + search engine. `scanner` does the `getattrlistbulk` FFI walk that feeds `core`. `watcher` runs an FSEvents stream and reconciles changed directories by re-scanning and diffing against `core`. `persist` snapshots the index plus the FSEvents `last_event_id` via bincode. `ipc` defines the length-prefixed JSON socket protocol shared by `daemon` and `cli`. `daemon` orchestrates everything behind an `Arc<RwLock<Index>>` with a std-thread accept loop (no async runtime). `cli` is a thin client that connects, sends one request, and streams results. Data flows: scanner/watcher → `core` (write); cli → daemon → `core` (read) → streamed responses; `core` → persist (snapshot) → `core` (restore).

**Tech Stack:** Rust 2021, macOS-only. FFI: `getattrlistbulk` via `libc`; FSEvents via `fsevent-sys` + `core-foundation`. Serialization: `serde` + `bincode` (snapshot) and `serde_json` (wire). Search: `memchr` (substr) + a hand-rolled `*`/`?` glob matcher. Bit flags via `bitflags`. CLI parsing via `clap` (derive). Concurrency via `std::thread` + `std::sync::RwLock`. NFC normalization via `unicode-normalization`.

## Global Constraints

- Rust edition 2021; all crates in the workspace share the same edition.
- macOS-only project (Darwin). FFI targets Apple APIs (`getattrlistbulk`, FSEvents) and is not expected to compile or run on other platforms.
- Single Cargo workspace with seven member crates: `core`, `scanner`, `watcher`, `persist`, `ipc`, `daemon`, `cli`. Dependency edges are exactly: `scanner`→{`core`,`libc`}; `watcher`→{`core`,`scanner`,`fsevent-sys`,`core-foundation`}; `persist`→{`core`,`bincode`,`serde`}; `ipc`→{`core`,`serde`,`serde_json`}; `daemon`→{`core`,`scanner`,`watcher`,`persist`,`ipc`}; `cli`→{`ipc`,`clap`}. `core` has no internal-crate dependencies. No crate may add a cross-crate dependency not listed here.
- Key crate version floors: `fsevent-sys` >= 4, `core-foundation` >= 0.9, `bincode` >= 1.3 with `serde` >= 1.0, `serde_json` >= 1.0, `clap` >= 4 (derive feature), `memchr` >= 2, `bitflags` >= 2, `unicode-normalization` >= 0.1. No async runtime (no tokio/async-std).
- All support files live under `~/Library/Application Support/mac-everything/`: `snapshot.bin` (index snapshot), `mac-everything.sock` (Unix domain socket), `config.toml` (config + custom excludes). Paths are resolved at runtime from the user's home directory; the directory is created if missing.
- NFC normalization rule: every name is normalized to Unicode NFC both at index/insert time and at query time before comparison (resolves APFS NFD "looks identical, won't match"). Case-insensitive comparison applies after NFC normalization.
- Default exclusion list (overridable via config.toml, may be path prefixes or bare names): `/System` (firmlink dedup), `/dev`, `/.Spotlight-V100`, `/.fseventsd`, `/private/var/folders`, `.Trashes`. The scanner additionally tracks visited inodes to prevent firmlink double-counting.
- IPC framing is length-prefixed (u32 big-endian byte length) + JSON body; request/response types are serde-derived and shared via the `ipc` crate. `Mode` is defined once in `core` and re-exported by `ipc`.
- The index never stores full paths: paths are reconstructed on demand by walking the `parent_idx` chain. A `HashMap<PathBuf,u32>` is maintained for directories only, so the watcher can resolve a changed directory path to its entry.
- TDD discipline: write a failing test before implementation for every unit of behavior; `core` (index + search) is the primary TDD target with full unit coverage; `scanner`/`watcher` use temp-directory integration tests; `persist` uses round-trip tests. Commit after each green step with a descriptive message; never commit on a red test. Each step in the development order must be independently verifiable before moving on.

---

## Crate Interface Contracts

These signatures are the single, authoritative source of truth. Every crate draft MUST match them verbatim — same names, same parameter order, same types, same return types, same trait bounds. Where a type is owned by one crate and used by another, the owning crate is stated and the consumer imports it (no duplicate definitions).

Ownership summary:
- `Mode` is defined in **core** and re-exported by **ipc** (`pub use core::Mode;`). `ipc::Request` uses `core::Mode` directly.
- `Entry`, `Index`, `Mode`, `Flags` live in **core**. `Flags` is public so consumers (e.g. `daemon`, `watcher`) can decode `Entry::flags` via `core::Flags::DIR.bits()` rather than hand-rolling bit math.
- `RawEntry`, `Excludes`, `scan_dir`, `full_scan` live in **scanner**.
- `Request`, `Response`, `read_msg`, `write_msg` live in **ipc**.
- `Snapshot`, `save`, `load` live in **persist**.
- `EventId`, `WatcherHandle`, `start` live in **watcher**.
- `Config`, `run` live in **daemon**.

---

### crate `core`

```rust
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use serde::{Serialize, Deserialize};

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

/// In-memory file index. No IO; pure data structure + search.
pub struct Index {
    pub entries:    Vec<Entry>,
    pub name_arena: Vec<u8>, // all names concatenated, UTF-8
    // Path -> entry idx, maintained ONLY for directories, so watcher can
    // resolve a changed dir path back to its Entry. Stored paths are the
    // reconstructed absolute paths of directory entries.
    dir_map: HashMap<PathBuf, u32>,
}

impl Index {
    /// Empty index.
    pub fn new() -> Index;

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
    ) -> u32;

    /// Remove `idx` and all of its descendants. Frees their dir_map entries.
    /// Implementations may tombstone rather than compact; reconstruct_path,
    /// children, search and dir_idx MUST never return tombstoned entries.
    pub fn remove_subtree(&mut self, idx: u32);

    /// Rebuild the absolute path of `idx` by walking the parent_idx chain to a
    /// root and joining segments. Panics only on an out-of-range/tombstoned idx.
    pub fn reconstruct_path(&self, idx: u32) -> PathBuf;

    /// Resolve a directory path to its entry index via dir_map. Returns None
    /// if the path is unknown or refers to a file (only dirs are tracked).
    pub fn dir_idx(&self, path: &Path) -> Option<u32>;

    /// Direct children of `dir_idx` (entry indices), for diffing a re-scan
    /// against the current index. Order is unspecified.
    pub fn children(&self, dir_idx: u32) -> Vec<u32>;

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
    ) -> Vec<PathBuf>;
}

impl Default for Index {
    fn default() -> Index;
}
```

---

### crate `scanner` (depends on `core`, `libc`)

```rust
use std::io;
use std::path::{Path, PathBuf};

/// One directory child as returned by a single getattrlistbulk pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawEntry {
    pub name:   String,
    pub is_dir: bool,
    pub size:   u64,
    pub mtime:  i64, // seconds since Unix epoch
}

/// Exclusion set: absolute path prefixes and/or bare names to skip.
#[derive(Debug, Clone, Default)]
pub struct Excludes {
    pub prefixes: Vec<PathBuf>, // skip any path starting with one of these (e.g. /System)
    pub names:    Vec<String>,  // skip any entry whose file name equals one of these (e.g. .Trashes)
}

impl Excludes {
    /// The project's default exclusion list (see Global Constraints).
    pub fn defaults() -> Excludes;

    /// True if `path` (with file name `name`) should be skipped.
    pub fn is_excluded(&self, path: &Path, name: &str) -> bool;
}

/// One getattrlistbulk pass over a single directory. Does not recurse.
pub fn scan_dir(path: &Path) -> io::Result<Vec<RawEntry>>;

/// Parallel recursive walk of `roots`, honoring `excludes`, feeding every
/// discovered entry into `index` via Index::add_entry. Tracks visited inodes
/// internally to avoid firmlink double-counting.
pub fn full_scan(roots: &[PathBuf], excludes: &Excludes, index: &mut core::Index);
```

---

### crate `ipc` (depends on `core`, `serde`)

```rust
use std::io::{self, Read, Write};
use serde::{Serialize, de::DeserializeOwned};

/// Re-export so cli/daemon depend on a single Mode definition.
pub use core::Mode;

/// Query request: daemon <- cli.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub query:          String,
    pub mode:           Mode,
    pub case_sensitive: bool,
    pub limit:          usize,
}

/// Streamed response batch: daemon -> cli. `done == true` marks the final batch
/// (which may itself carry zero paths).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub paths: Vec<String>,
    pub done:  bool,
}

/// Length-prefixed framing: write a u32 big-endian byte length, then the JSON
/// body. Generic over any Serialize type.
pub fn write_msg<W: Write, T: Serialize>(w: &mut W, msg: &T) -> io::Result<()>;

/// Read one length-prefixed JSON frame written by `write_msg`. Generic over any
/// DeserializeOwned type. Maps serialization errors to io::Error.
pub fn read_msg<R: Read, T: DeserializeOwned>(r: &mut R) -> io::Result<T>;
```

---

### crate `persist` (depends on `core`, `bincode`, `serde`)

```rust
use std::io;
use std::path::Path;
use serde::{Serialize, Deserialize};
use core::Entry;

/// Serializable snapshot of an Index plus the watcher resume point.
/// `dir_map` is serialized as a flat Vec of (path, idx) pairs (HashMap is not
/// order-stable for bincode); load() rebuilds the HashMap from it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub entries:       Vec<Entry>,
    pub name_arena:    Vec<u8>,
    pub dir_map:       Vec<(std::path::PathBuf, u32)>, // serialized dir_map
    pub last_event_id: u64, // watcher::EventId (FSEventStreamEventId)
}

/// Serialize `index` + `last_event_id` to `path` via bincode (atomic
/// write-temp-then-rename recommended).
pub fn save(index: &core::Index, last_event_id: u64, path: &Path) -> io::Result<()>;

/// Load a snapshot. Returns:
///   Ok(Some((index, last_event_id))) on success,
///   Ok(None) if the file is absent,
///   Err(_) on IO or decode failure (corrupt snapshot).
/// Caller treats both None and Err as "fall back to full scan".
pub fn load(path: &Path) -> io::Result<Option<(core::Index, u64)>>;
```

---

### crate `watcher` (depends on `core`, `scanner`, `fsevent-sys`, `core-foundation`)

```rust
use std::path::PathBuf;

/// FSEventStreamEventId.
pub type EventId = u64;

/// Owns the running FSEvent stream + its dispatch thread. Dropping it (or
/// calling stop) tears the stream down (FSEventStreamStop + Invalidate +
/// Release) and joins the thread.
pub struct WatcherHandle {
    // opaque: join handle + a stop signal + the CFRunLoop ref to wake.
}

impl WatcherHandle {
    /// Stop the stream and join the dispatch thread. Idempotent.
    pub fn stop(self);
}

/// Start watching `roots`. If `since` is Some, the stream is created with that
/// event id so FSEvents replays directory changes that occurred while offline.
/// `on_change` is invoked from the watcher thread with the batch of changed
/// directory paths and the latest EventId observed in that batch.
pub fn start(
    roots: &[PathBuf],
    since: Option<EventId>,
    on_change: impl FnMut(&[PathBuf], EventId) + Send + 'static,
) -> WatcherHandle;

/// Reconciliation contract (the daemon's on_change callback implements this for
/// each changed dir path):
///   1. let idx = index.dir_idx(path)?;                 // unknown dir -> ignore or treat parent
///   2. let fresh = scanner::scan_dir(path)?;           // re-read the directory
///   3. let old = index.children(idx);                  // current children
///   4. diff `fresh` (by name) against `old` (names via reconstruct_path/file_name):
///        - name in fresh but not old   -> index.add_entry(Some(idx), ..)
///        - name in old but not fresh   -> index.remove_subtree(child)
///        - present in both, size/mtime changed -> update in place
/// FSEvents is directory-granular and gives no explicit action, so add/remove/
/// rename are inferred entirely from this diff.

// ---- FFI surface (signature-level; declared in watcher's ffi module) ----
// Provided by fsevent-sys / core-foundation; listed so all crates agree on shape:
//   FSEventStreamCreate(
//       allocator:  core_foundation::base::CFAllocatorRef,
//       callback:   FSEventStreamCallback,
//       context:    *mut FSEventStreamContext,
//       pathsToWatch: core_foundation::array::CFArrayRef,
//       sinceWhen:  FSEventStreamEventId,           // EventId; kFSEventStreamEventIdSinceNow if None
//       latency:    core_foundation::base::CFTimeInterval,
//       flags:      FSEventStreamCreateFlags,        // kFSEventStreamCreateFlagFileEvents not used (dir-level)
//   ) -> FSEventStreamRef;
//   FSEventStreamStart(stream: FSEventStreamRef) -> bool;
//   FSEventStreamStop(stream: FSEventStreamRef);
//   FSEventStreamInvalidate(stream: FSEventStreamRef);
//   FSEventStreamRelease(stream: FSEventStreamRef);
//
// The C callback has the shape:
//   type FSEventStreamCallback = extern "C" fn(
//       stream:        FSEventStreamRef,
//       info:          *mut libc::c_void,           // -> boxed trampoline holding the on_change closure
//       num_events:    libc::size_t,
//       event_paths:   *mut libc::c_void,           // *const *const c_char (array of UTF-8 paths)
//       event_flags:   *const u32,                  // FSEventStreamEventFlags
//       event_ids:     *const u64,                  // FSEventStreamEventId
//   );
```

---

### crate `daemon` (depends on `core`, `scanner`, `watcher`, `persist`, `ipc`)

```rust
use std::path::PathBuf;
use scanner::Excludes;

/// Daemon runtime configuration (loaded from config.toml, with defaults).
#[derive(Debug, Clone)]
pub struct Config {
    pub roots:         Vec<PathBuf>, // default: vec!["/".into()]
    pub excludes:      Excludes,     // default: Excludes::defaults()
    pub socket_path:   PathBuf,      // ~/Library/Application Support/mac-everything/mac-everything.sock
    pub snapshot_path: PathBuf,      // ~/Library/Application Support/mac-everything/snapshot.bin
}

impl Config {
    /// Build the default config (standard support paths, root "/", default
    /// excludes), overlaying config.toml if present.
    pub fn load() -> std::io::Result<Config>;
}

/// Orchestration entry point. Never returns under normal operation:
///   1. persist::load(&config.snapshot_path) -> (Index, last_event_id),
///      else full_scan into a fresh Index (last_event_id = 0 / SinceNow).
///   2. Wrap the Index in Arc<RwLock<Index>>.
///   3. watcher::start(roots, since, on_change) where on_change locks the index
///      for write and runs the reconciliation contract above.
///   4. Bind the Unix socket; accept loop dispatches each ipc::Request through
///      Index::search (read lock) and streams ipc::Response batches via
///      ipc::write_msg.
///   5. Periodic (dirty + interval) and on-signal/on-exit persist::save.
pub fn run(config: Config) -> !;
```

---

### crate `cli` (depends on `ipc` only)

```rust
use std::path::PathBuf;
use ipc::Mode;

/// Parsed command line (clap):
///   everything <query> [-g] [-i] [-n <limit>]
///   -g  glob mode (Mode::Glob; default Mode::Substr)
///   -i  case-sensitive
///   -n  result limit (default e.g. 1000)
#[derive(Debug, clap::Parser)]
pub struct Args {
    pub query:          String,
    pub mode:           Mode,   // derived from -g
    pub case_sensitive: bool,   // from -i
    pub limit:          usize,  // from -n
}

/// Connect to `socket_path`, send one ipc::Request, read streamed
/// ipc::Response batches until `done`, printing one path per line. A connection
/// error is reported as "daemon not running".
pub fn run(args: Args, socket_path: &std::path::Path) -> std::io::Result<()>;
```

---

I have full context now. Here is the workspace crate's section of the implementation plan.

## Workspace & tooling (crates/workspace)

This section bootstraps the Cargo workspace that every other crate slots into. There is **no** crate literally named `workspace`; this section owns the *root* of the repository (the `[workspace]` manifest, the toolchain pin, the `.gitignore`) plus the empty-but-compiling skeleton of all seven member crates (`core`, `scanner`, `ipc`, `persist`, `watcher`, `daemon`, `cli`). After these tasks land, `cargo build` and `cargo metadata` succeed against an empty (logic-free) workspace, and later crate sections only *fill in* `lib.rs`/`main.rs` and append dependencies they are explicitly allowed to add.

Things a fresh engineer must understand before starting:

- **A Cargo workspace** is a directory containing a top-level `Cargo.toml` with a `[workspace]` table that lists member crate directories. Members share one `Cargo.lock` and one `target/` directory. The root `Cargo.toml` here is a *virtual manifest* — it has **no** `[package]` section, only `[workspace]`. Do not put a `[package]` in the root file; if you do, `cargo` will try to build the root as a crate and the member resolution changes.
- **Edition** is pinned to `2021` for every crate (Global Constraints). It is set per-crate in each crate's `[package]` table, and we factor it into `[workspace.package]` so members inherit it via `edition.workspace = true`. This is DRY: one place to bump the edition later.
- **Dependency versions** are declared once in `[workspace.dependencies]` in the root manifest and referenced by members with `dep.workspace = true`. This keeps version floors (from Global Constraints) in a single source of truth.
- **This is a macOS-only project.** The FFI crates (`fsevent-sys`, `core-foundation`, `libc`) only need to *resolve and compile* on Darwin. We are on macOS, so `cargo build` exercises them for real.
- **No logic in this section.** Each member's `lib.rs` (or `main.rs` for binaries) is intentionally empty except for what is needed to compile. Search/index/FFI code belongs to the other crate sections. If you find yourself writing a `pub fn search`, stop — that is the `core` section's job.

The repository root is the current working directory in every command below. All paths are relative to that repository root unless stated otherwise. There is exactly one binary crate type distinction: `daemon` and `cli` produce binaries (`main.rs`), the other five (`core`, `scanner`, `ipc`, `persist`, `watcher`) are libraries (`lib.rs`).

Tasks in this section:

- **workspace-1** — root virtual manifest + toolchain pin + `.gitignore`, with the five member crate *directories* referenced but only the two leaf crates (`core`, plus a trivial check) wired enough for `cargo metadata` to succeed.
- **workspace-2** — create all seven member crate skeletons (manifests + empty `lib.rs`/`main.rs`) with their full inter-crate and external dependency wiring, ending in a green `cargo build` across the whole workspace.

Splitting at exactly this boundary lets a reviewer accept the workspace plumbing (manifest shape, toolchain, ignore rules) independently from accepting the seven-crate dependency graph; either can be rejected without dragging the other down.

---

### Task workspace-1: Root virtual manifest, toolchain pin, and .gitignore

This task creates the repository's root scaffolding: the virtual workspace manifest (with the shared edition and the full `[workspace.dependencies]` version table), the `rust-toolchain.toml` pin, and `.gitignore`. To make `cargo metadata` succeed at the end of *this* task (a workspace manifest with zero members is an error), we create exactly **one** real member crate — `core` — as an empty library here, and add the remaining six members in workspace-2. We verify with `cargo metadata`, which resolves the manifest and member graph **without** compiling, so it is a fast, dependency-light gate.

**Files:**
- Create: `Cargo.toml` (root virtual manifest)
- Create: `rust-toolchain.toml`
- Create: `.gitignore`
- Create: `crates/core/Cargo.toml`
- Create: `crates/core/src/lib.rs`
- Test: `cargo metadata --format-version 1` (no separate test file — the metadata resolution is the gate)

**Interfaces:**

Consumes:
- Nothing from other crates. This task only consumes the **Global Constraints** version floors: `fsevent-sys` >= 4, `core-foundation` >= 0.9, `bincode` >= 1.3, `serde` >= 1.0, `serde_json` >= 1.0, `clap` >= 4 (derive), `memchr` >= 2, `bitflags` >= 2, `unicode-normalization` >= 0.1, plus `libc` (used by `scanner`/`watcher`), `toml` >= 0.8 (used by `daemon` for `config.toml`), and the `tempfile` >= 3 dev-dependency (used by `scanner`/`persist`/`watcher`/`daemon`/`cli` tests).

Produces:
- A `[workspace.dependencies]` table that later tasks reference verbatim via `<dep>.workspace = true`. Exact keys and version requirements:
  ```toml
  serde = { version = "1.0", features = ["derive"] }
  serde_json = "1.0"
  bincode = "1.3"
  memchr = "2"
  bitflags = { version = "2", features = ["serde"] }
  unicode-normalization = "0.1"
  clap = { version = "4", features = ["derive"] }
  libc = "0.2"
  fsevent-sys = "4"
  core-foundation = "0.9"
  toml = "0.8"
  tempfile = "3"
  ```
- A `[workspace.package]` table exposing `edition = "2021"` for inheritance.
- An empty library crate `core` at `crates/core` (its real API is produced by the `core` section).

- [ ] **Step 1: Pin the toolchain.** Create `rust-toolchain.toml` so every engineer and CI uses the same compiler. We pin to the `stable` channel (edition 2021 has been stable for years; no nightly features are used anywhere in this project) and explicitly target Apple Silicon and Intel macOS so `rustup` fetches the right std.

  Create `rust-toolchain.toml`:
  ```toml
  [toolchain]
  channel = "stable"
  components = ["rustfmt", "clippy"]
  targets = ["aarch64-apple-darwin", "x86_64-apple-darwin"]
  profile = "minimal"
  ```

- [ ] **Step 2: Create the `.gitignore`.** The Cargo build output directory `/target` is the only generated artifact at this stage; ignore it (leading slash anchors it to the repo root so a `crates/*/target` would *not* be ignored — but Cargo only ever writes the root `target/` in a workspace, so this is correct). We also ignore the macOS Finder droppings since this is a macOS-only project.

  Create `.gitignore`:
  ```gitignore
  /target
  .DS_Store
  ```

- [ ] **Step 3: Write the root virtual manifest.** This is the heart of the task. The `[workspace]` table lists members (only `crates/core` for now; workspace-2 appends the rest). `resolver = "2"` is required for edition-2021 workspaces and gives per-target feature resolution (important since our FFI deps are macOS-only). `[workspace.package]` holds the shared `edition`. `[workspace.dependencies]` is the single source of truth for every external version floor from the Global Constraints.

  Create `Cargo.toml`:
  ```toml
  [workspace]
  resolver = "2"
  members = [
      "crates/core",
  ]

  [workspace.package]
  edition = "2021"
  version = "0.1.0"
  license = "MIT"

  [workspace.dependencies]
  serde = { version = "1.0", features = ["derive"] }
  serde_json = "1.0"
  bincode = "1.3"
  memchr = "2"
  bitflags = { version = "2", features = ["serde"] }
  unicode-normalization = "0.1"
  clap = { version = "4", features = ["derive"] }
  libc = "0.2"
  fsevent-sys = "4"
  core-foundation = "0.9"
  toml = "0.8"
  tempfile = "3"
  ```
  (`toml` is used by `daemon` to parse `config.toml`; `tempfile` is a *dev-dependency* used by the temp-directory integration/round-trip tests in `scanner`, `persist`, `watcher`, `daemon`, and `cli`. Both are declared here once so members reference them via `<dep>.workspace = true`.)

- [ ] **Step 4: Create the `core` crate manifest.** `core` has no internal-crate dependencies (Global Constraints). Its real dependencies (`serde`, `bitflags`, `memchr`, `unicode-normalization`) are declared here now so the crate compiles empty and the `core` section can start adding code without touching this manifest. `edition` is inherited from the workspace. Note the package name is `core`; because Rust has a built-in `core` crate, we keep the *package* name `core` but this is fine for a workspace member — Cargo distinguishes workspace members from the sysroot `core`. (The `core` section will reference it as `core::` from sibling crates via the dependency name.)

  Create `crates/core/Cargo.toml`:
  ```toml
  [package]
  name = "core"
  version.workspace = true
  edition.workspace = true
  license.workspace = true

  [dependencies]
  serde.workspace = true
  bitflags.workspace = true
  memchr.workspace = true
  unicode-normalization.workspace = true
  ```

- [ ] **Step 5: Create the empty `core` library root.** An empty file is a valid library crate. We add a single doc comment so the file is non-empty and self-documenting; no `pub` items yet (those belong to the `core` section).

  Create `crates/core/src/lib.rs`:
  ```rust
  //! Compact in-memory file index and search engine (pure logic, no IO).
  //!
  //! The real `Entry`, `Index`, `Mode`, and `Flags` types are added in the
  //! `core` implementation section. This file intentionally exposes nothing yet.
  ```

- [ ] **Step 6: Run the metadata gate and observe success.** `cargo metadata` resolves the workspace manifest and the (single) member without compiling. Run:
  ```
  cargo metadata --format-version 1 --no-deps
  ```
  Expected: a JSON document is printed to stdout and the command exits `0`. Confirm the `"workspace_members"` array contains exactly one entry whose id mentions `core` and that `"target_directory"` ends in `/target`. If instead you see `error: manifest path ... contains no package: The manifest is virtual, and the workspace has no members`, you forgot the `members` entry in Step 3 — re-check it lists `"crates/core"`.

- [ ] **Step 7: Sanity-build the lone crate.** Confirm the empty `core` crate actually compiles with its declared external deps (this also primes the lockfile). Run:
  ```
  cargo build -p core
  ```
  Expected: Cargo downloads `serde`, `bitflags`, `memchr`, `unicode-normalization` and their transitive deps, then prints `Finished \`dev\` profile [unoptimized + debuginfo] target(s) in ...` and exits `0`. A `Cargo.lock` now exists at the repo root.

- [ ] **Step 8: Commit the workspace scaffolding.** Stage exactly the root scaffolding plus the `core` skeleton and the generated lockfile (the lockfile is committed for a binary-producing workspace so builds are reproducible).
  ```
  git add Cargo.toml Cargo.lock rust-toolchain.toml .gitignore crates/core/Cargo.toml crates/core/src/lib.rs && git commit -m "chore: scaffold cargo workspace root, toolchain pin, and core skeleton"
  ```

---

### Task workspace-2: Create the six remaining member crate skeletons with full dependency wiring

This task adds the other six member crates (`scanner`, `ipc`, `persist`, `watcher`, `daemon`, `cli`) as empty-but-compiling skeletons and wires every inter-crate and external dependency exactly as the Global Constraints dependency graph dictates. `daemon` and `cli` are **binary** crates (`main.rs` with an empty `fn main()`); the rest are **libraries** (`lib.rs`). After this task the entire seven-crate graph builds. No crate logic is written here; later crate sections only fill in the body of these files and, where a section is explicitly permitted, append a dependency.

The dependency edges this task encodes (verbatim from Global Constraints) are exactly:
- `scanner` → `core`, `libc`
- `watcher` → `core`, `scanner`, `fsevent-sys`, `core-foundation`
- `persist` → `core`, `bincode`, `serde`
- `ipc` → `core`, `serde`, `serde_json`
- `daemon` → `core`, `scanner`, `watcher`, `persist`, `ipc`
- `cli` → `ipc`, `clap`

Path-dependency note: internal crates are referenced by relative path, e.g. `core = { path = "../core" }`. Cargo resolves the package *name* (`core`) for `use core::...` statements, regardless of the directory name.

**Files:**
- Modify: `Cargo.toml` (extend `[workspace] members`)
- Create: `crates/scanner/Cargo.toml`, `crates/scanner/src/lib.rs`
- Create: `crates/ipc/Cargo.toml`, `crates/ipc/src/lib.rs`
- Create: `crates/persist/Cargo.toml`, `crates/persist/src/lib.rs`
- Create: `crates/watcher/Cargo.toml`, `crates/watcher/src/lib.rs`
- Create: `crates/daemon/Cargo.toml`, `crates/daemon/src/lib.rs`, `crates/daemon/src/main.rs`
- Create: `crates/cli/Cargo.toml`, `crates/cli/src/lib.rs`, `crates/cli/src/main.rs`
- Test: `cargo build --workspace` and `cargo metadata --format-version 1` (build + resolution are the gate; no separate test source)

**Interfaces:**

Consumes:
- The `[workspace.dependencies]` table produced by **workspace-1** (keys: `serde`, `serde_json`, `bincode`, `memchr`, `bitflags`, `unicode-normalization`, `clap`, `libc`, `fsevent-sys`, `core-foundation`, `toml`, `tempfile`), referenced via `<dep>.workspace = true`.
- The `[workspace.package]` table from **workspace-1** (`edition`, `version`, `license`), referenced via `<field>.workspace = true`.
- The `core` member crate skeleton produced by **workspace-1** (referenced by sibling crates as `core = { path = "../core" }`).

Produces:
- Six additional compiling member crates so the full graph builds. No public Rust items (those are produced by each crate's own implementation section). The deliverable is the buildable workspace, not any signature.

- [ ] **Step 1: Add the new members to the root manifest.** Extend the `[workspace] members` array. Order does not matter to Cargo; keep it alphabetical-ish/grouped for readability. Replace the existing single-member array.

  In `Cargo.toml`, replace:
  ```toml
  members = [
      "crates/core",
  ]
  ```
  with:
  ```toml
  members = [
      "crates/core",
      "crates/scanner",
      "crates/ipc",
      "crates/persist",
      "crates/watcher",
      "crates/daemon",
      "crates/cli",
  ]
  ```

- [ ] **Step 2: Create the `scanner` crate manifest.** Edges: `core` (internal, by path) and `libc` (external, from the workspace table). No `serde`/`bitflags` here — `scanner`'s `RawEntry`/`Excludes` are not serde types per the contract.

  Create `crates/scanner/Cargo.toml`:
  ```toml
  [package]
  name = "scanner"
  version.workspace = true
  edition.workspace = true
  license.workspace = true

  [dependencies]
  core = { path = "../core" }
  libc.workspace = true

  [dev-dependencies]
  tempfile.workspace = true
  ```

- [ ] **Step 3: Create the empty `scanner` library root.** No public items yet; the `scanner` section adds `RawEntry`, `Excludes`, `scan_dir`, `full_scan`.

  Create `crates/scanner/src/lib.rs`:
  ```rust
  //! `getattrlistbulk`-based parallel directory scanner (macOS only).
  //!
  //! `RawEntry`, `Excludes`, `scan_dir`, and `full_scan` are added in the
  //! `scanner` implementation section.
  ```

- [ ] **Step 4: Create the `ipc` crate manifest.** Edges: `core`, `serde`, `serde_json`. `ipc` re-exports `core::Mode` and length-prefixes JSON, so it needs all three.

  Create `crates/ipc/Cargo.toml`:
  ```toml
  [package]
  name = "ipc"
  version.workspace = true
  edition.workspace = true
  license.workspace = true

  [dependencies]
  core = { path = "../core" }
  serde.workspace = true
  serde_json.workspace = true
  ```

- [ ] **Step 5: Create the empty `ipc` library root.**

  Create `crates/ipc/src/lib.rs`:
  ```rust
  //! IPC wire protocol shared by `daemon` and `cli`.
  //!
  //! `Request`, `Response`, `read_msg`, `write_msg`, and the `core::Mode`
  //! re-export are added in the `ipc` implementation section.
  ```

- [ ] **Step 6: Create the `persist` crate manifest.** Edges: `core`, `bincode`, `serde`.

  Create `crates/persist/Cargo.toml`:
  ```toml
  [package]
  name = "persist"
  version.workspace = true
  edition.workspace = true
  license.workspace = true

  [dependencies]
  core = { path = "../core" }
  bincode.workspace = true
  serde.workspace = true

  [dev-dependencies]
  tempfile.workspace = true
  ```

- [ ] **Step 7: Create the empty `persist` library root.**

  Create `crates/persist/src/lib.rs`:
  ```rust
  //! Snapshot serialization for the index + watcher resume point.
  //!
  //! `Snapshot`, `save`, and `load` are added in the `persist`
  //! implementation section.
  ```

- [ ] **Step 8: Create the `watcher` crate manifest.** Edges: `core`, `scanner`, `fsevent-sys`, `core-foundation`. The two external deps are macOS-only FFI crates; they resolve from the workspace table.

  Create `crates/watcher/Cargo.toml`:
  ```toml
  [package]
  name = "watcher"
  version.workspace = true
  edition.workspace = true
  license.workspace = true

  [dependencies]
  core = { path = "../core" }
  scanner = { path = "../scanner" }
  fsevent-sys.workspace = true
  core-foundation.workspace = true

  [dev-dependencies]
  tempfile.workspace = true
  ```

- [ ] **Step 9: Create the empty `watcher` library root.**

  Create `crates/watcher/src/lib.rs`:
  ```rust
  //! FSEvents-based incremental directory watcher (macOS only).
  //!
  //! `EventId`, `WatcherHandle`, `start`, and the FFI module are added in the
  //! `watcher` implementation section.
  ```

- [ ] **Step 10: Create the `daemon` crate manifest.** `daemon` produces a **binary** (`mac-everything-daemon`) plus a library (`src/lib.rs`) that the binary and the daemon section's unit tests both use. Internal edges: `core`, `scanner`, `watcher`, `persist`, `ipc`. External edges (per Global Constraints' daemon allowance): `serde` (config derive), `toml` (parse `config.toml`), `libc` (signal handling / FFI), and the `tempfile` dev-dependency (temp-dir tests). All external versions are inherited from `[workspace.dependencies]`. The `[[bin]]` name is `mac-everything-daemon` so it does not collide with the `cli` binary; the crate package name stays `daemon`.

  Create `crates/daemon/Cargo.toml`:
  ```toml
  [package]
  name = "daemon"
  version.workspace = true
  edition.workspace = true
  license.workspace = true

  [[bin]]
  name = "mac-everything-daemon"
  path = "src/main.rs"

  [dependencies]
  core = { path = "../core" }
  scanner = { path = "../scanner" }
  watcher = { path = "../watcher" }
  persist = { path = "../persist" }
  ipc = { path = "../ipc" }
  serde.workspace = true
  toml.workspace = true
  libc.workspace = true

  [dev-dependencies]
  tempfile.workspace = true
  ```

- [ ] **Step 11: Create the empty `daemon` library + binary roots.** The daemon ships both a library (where `Config`/`run` and the unit-tested modules live) and a thin binary that calls into it. We give both empty-but-compiling bodies here; the real `Config`/`run` orchestration is the `daemon` section's job.

  Create `crates/daemon/src/lib.rs`:
  ```rust
  //! mac-everything resident daemon library: scans, watches, serves the query
  //! socket. `Config`, `run`, and the orchestration modules are added in the
  //! `daemon` implementation section.
  ```

  Create `crates/daemon/src/main.rs`:
  ```rust
  //! `mac-everything-daemon` binary entry point. The real orchestration lives in
  //! the `daemon` library (`daemon::run`); this is a thin wrapper added in the
  //! `daemon` implementation section.
  fn main() {}
  ```

- [ ] **Step 12: Create the `cli` crate manifest.** `cli` is a **binary** crate. Edges: `ipc`, `clap` only (Global Constraints — `cli` must NOT depend on `core` directly; it uses `ipc::Mode`). The `[[bin]]` name is `everything` to match the user-facing command in the spec.

  Create `crates/cli/Cargo.toml`. The crate ships both a library (where the cli section's pure, unit-tested functions — `args_from_raw`, `request_from_args`, `run` — live) and the thin `everything` binary that calls into it.
  ```toml
  [package]
  name = "cli"
  version.workspace = true
  edition.workspace = true
  license.workspace = true

  [lib]
  name = "cli"
  path = "src/lib.rs"

  [[bin]]
  name = "everything"
  path = "src/main.rs"

  [dependencies]
  ipc = { path = "../ipc" }
  clap.workspace = true

  [dev-dependencies]
  tempfile.workspace = true
  ```

- [ ] **Step 13: Create the empty `cli` binary root.**

  Create `crates/cli/src/lib.rs`:
  ```rust
  //! `everything` thin-client library: arg parsing and the daemon request flow.
  //! `Args`, `RawCli`, `args_from_raw`, `request_from_args`, and `run` are added
  //! in the `cli` implementation section.
  ```

  Create `crates/cli/src/main.rs`:
  ```rust
  //! `everything` thin-client binary entry point. The real flow lives in the
  //! `cli` library (`cli::run`); this is a thin wrapper added in the `cli`
  //! implementation section.
  fn main() {}
  ```

- [ ] **Step 14: Resolve the full member graph.** Before a full compile, confirm the seven-member graph resolves and the path edges are valid. Run:
  ```
  cargo metadata --format-version 1 --no-deps
  ```
  Expected: exits `0`; the `"workspace_members"` array now contains **seven** ids (`core`, `scanner`, `ipc`, `persist`, `watcher`, `daemon`, `cli`). If you see `error: failed to load manifest for workspace member ... crates/<x>` then that crate's `Cargo.toml` or `src/` file is missing or malformed — re-check the corresponding Create step.

- [ ] **Step 15: Build the whole workspace and observe success.** This is the real gate: it compiles all seven crates including the macOS-only FFI deps (`fsevent-sys`, `core-foundation`, `libc`). Run:
  ```
  cargo build --workspace
  ```
  Expected: Cargo downloads and compiles `clap`, `bincode`, `serde_json`, `fsevent-sys`, `core-foundation`, `libc` and their transitive deps, then prints `Finished \`dev\` profile [unoptimized + debuginfo] target(s) in ...` and exits `0`. Two binaries now exist: `target/debug/mac-everything-daemon` and `target/debug/everything` (both currently no-ops). If `fsevent-sys` or `core-foundation` fail to compile, confirm you are on macOS (`uname` prints `Darwin`) — these crates are macOS-only by design.

- [ ] **Step 16: Confirm clean clippy (optional-strict gate, fast).** A logic-free workspace should be clippy-clean; running it now catches any manifest-induced warning (e.g. an unused dependency lint) before logic lands. Run:
  ```
  cargo clippy --workspace --all-targets
  ```
  Expected: exits `0` with `Finished` and no `warning:`/`error:` lines. If clippy reports `unused manifest key` or `dependency X is never used`, that is expected for skeletons only if `cargo` (not clippy) flags it — clippy does not lint unused *dependencies* by default, so a clean exit is the norm. Do not add `#![allow(...)]` to silence anything here; there is nothing to silence.

- [ ] **Step 17: Commit the full skeleton workspace.** Stage every new crate plus the updated root manifest and refreshed lockfile.
  ```
  git add Cargo.toml Cargo.lock crates/scanner crates/ipc crates/persist crates/watcher crates/daemon crates/cli && git commit -m "chore: scaffold scanner, ipc, persist, watcher, daemon, and cli crate skeletons with dependency wiring"
  ```

---

I have enough context. Now I'll write the complete `core` crate plan section. Let me think carefully through each behavior and the exact tombstoning semantics, then produce the full Markdown.

A key design decision I need to settle: `remove_subtree` says implementations may tombstone. I'll use a tombstone flag stored in the entry. Since `Entry` is `#[repr(C)]` with a fixed serializable layout matching the contract verbatim, I cannot add a field to `Entry`. So tombstones must be tracked out-of-line in `Index`. But `Index`'s public fields are fixed too (`entries`, `name_arena`, `dir_map`). I can add a private `tombstoned: Vec<bool>` field to `Index` — the contract shows public fields and one private (`dir_map`); adding another private field is consistent with the spec since `persist::Snapshot` reconstructs from `entries`/`name_arena`/`dir_map` only. I'll handle tombstoning via a private field and exclude tombstoned entries on rebuild.

Let me produce the deliverable.

## Index & search engine (crates/core)

This crate is the heart of mac-everything: a pure, IO-free in-memory file index plus the search engine over it. It owns the `Mode`, `Flags`, `Entry`, and `Index` types. Every other crate ultimately stores data into, or reads results out of, this crate. Because it is pure logic, it is the primary TDD target: every behavior below gets a failing test, a minimal implementation, a passing test, and a commit.

**Background for the implementing engineer (read this — you are not expected to know the project):**

- The index never stores absolute paths. It stores a flat `Vec<Entry>`. Each `Entry` records the byte range of its name inside one big shared `name_arena: Vec<u8>` (all UTF-8 names concatenated), plus the *index* of its parent entry. A path like `/a/b/c.txt` is reconstructed on demand by starting at the entry for `c.txt`, walking `parent_idx` up to a root, collecting the name segments, then joining them. This is a classic memory-compaction trick: a million `PathBuf`s would waste gigabytes; a million `Entry` records of 27 bytes each plus a packed name arena is tiny.
- A **root** is an entry whose `parent_idx` points at *itself* (`parent_idx == own_idx`). That is the loop-terminator when walking up.
- A `HashMap<PathBuf, u32>` (`dir_map`) is maintained **for directories only**. The watcher gets told "directory X changed" and must turn the path X back into an entry index to re-scan it; `dir_map` is that reverse lookup. Files are never put in `dir_map`.
- **Tombstoning:** `remove_subtree` must not invalidate the `u32` indices that other live entries (and the watcher) already hold, so we do NOT compact the `entries` vector. Instead we mark removed entries dead in a private `tombstoned: Vec<bool>` parallel to `entries`, and we remove their paths from `dir_map`. Every read path (`reconstruct_path`, `children`, `dir_idx`, `search`) must skip tombstoned entries. The `tombstoned` vector is private and is NOT part of the serialized snapshot; `persist` reconstructs an index from live `entries`/`name_arena`/`dir_map` only, so a fresh index simply starts with all-`false` tombstones.
- **APFS Unicode trap:** macOS may hand you a filename in Unicode NFD form (e.g. `é` stored as `e` + a combining accent), while a user types the visually-identical NFC form (a single `é` codepoint). Byte-for-byte they differ, so a naive search misses. We normalize every name to NFC at insert time and every query to NFC at search time, so they compare equal. Case-insensitive comparison is applied *after* NFC normalization.
- **memchr:** a SIMD-accelerated byte search. We use it to find the first byte of the (lowercased, NFC) query inside each (lowercased, NFC) candidate name as a fast substring prefilter/scan.

### Task core-1: `Mode` and `Flags` (crate skeleton already exists from workspace-1)

**Files:**
- Modify: `crates/core/src/lib.rs`
- Test: inline `#[cfg(test)]` in `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: nothing (core has no internal-crate dependencies).
- Produces:
  ```rust
  pub enum Mode { Substr, Glob }
  pub struct Flags: u8 { const DIR = 0b0000_0001; const FILE = 0b0000_0010; }
  ```

- [ ] **Step 1: Verify the workspace and `core` manifests exist (do NOT recreate).** The root virtual `Cargo.toml` (with `[workspace.dependencies]` listing `serde`, `bitflags`, `memchr`, `unicode-normalization`, …) and `crates/core/Cargo.toml` (declaring `serde`/`bitflags`/`memchr`/`unicode-normalization` via `<dep>.workspace = true`, with `version.workspace = true` and `license.workspace = true`) were both created by **workspace-1**. Confirm they are present and that `core`'s manifest already inherits the workspace deps:
  ```
  test -f Cargo.toml && test -f crates/core/Cargo.toml && cargo metadata --format-version 1 --no-deps -q >/dev/null && echo OK
  ```
  Expected: prints `OK`. Do not edit either manifest in this task — `core`'s dependency set (`serde`, `bitflags`, `memchr`, `unicode-normalization`) is already wired by workspace-1.

- [ ] **Step 2: Write the failing test for `Mode` and `Flags`.** Replace the placeholder doc-comment body of `crates/core/src/lib.rs` (created empty by workspace-1) with this test at the top of the file (the `Mode`/`Flags` types do not exist yet, so this will not compile — that is the red state).
  ```rust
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
  ```

- [ ] **Step 3: Run the failing test and observe the exact failure.**
  ```
  cargo test -p core mode_variants_are_distinct_and_copy
  ```
  Expected: compile error `cannot find type `Mode` in this scope` (and `Flags`). This confirms the test is wired to not-yet-existing types.

- [ ] **Step 4: Write the minimal `Mode` and `Flags` definitions.** Insert above the `#[cfg(test)]` module in `crates/core/src/lib.rs`.
  ```rust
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
  ```

- [ ] **Step 5: Run the tests and observe PASS.**
  ```
  cargo test -p core
  ```
  Expected: `test tests::mode_variants_are_distinct_and_copy ... ok` and `test tests::flags_bits_compose_and_test ... ok`; `test result: ok. 2 passed`.

- [ ] **Step 6: Commit.** Only `lib.rs` changed — the manifests are owned by workspace-1.
  ```
  git add crates/core/src/lib.rs && git commit -m "feat(core): add Mode enum and Flags bitfield"
  ```

### Task core-2: `Entry` struct (packed `#[repr(C)]` record)

**Files:**
- Modify: `crates/core/src/lib.rs`
- Test: inline `#[cfg(test)]` in `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: `Flags` (from core-1).
- Produces:
  ```rust
  #[repr(C)]
  pub struct Entry {
      pub name_offset: u32,
      pub name_len:    u16,
      pub parent_idx:  u32,
      pub flags:       u8,
      pub size:        u64,
      pub mtime:       i64,
  }
  ```

- [ ] **Step 1: Write the failing test for `Entry` construction and field access.** Add inside the `tests` module in `crates/core/src/lib.rs`.
  ```rust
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
  ```

- [ ] **Step 2: Run the failing test and observe the exact failure.**
  ```
  cargo test -p core entry_is_constructible_and_copy
  ```
  Expected: compile error `cannot find struct, variant or union type `Entry` in this scope`.

- [ ] **Step 3: Write the `Entry` definition.** Insert below the `Flags` block in `crates/core/src/lib.rs`.
  ```rust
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
  ```

- [ ] **Step 4: Run the tests and observe PASS.**
  ```
  cargo test -p core
  ```
  Expected: `entry_is_constructible_and_copy ... ok`, `entry_flags_roundtrip_through_u8 ... ok`; total now `4 passed`.

- [ ] **Step 5: Commit.**
  ```
  git add crates/core/src/lib.rs && git commit -m "feat(core): add packed repr(C) Entry record"
  ```

### Task core-3: `Index::new`/`Default` + `add_entry` (arena, indices, dir_map)

This is the foundational mutation. `add_entry` appends a name to `name_arena`, pushes an `Entry`, and — for directories only — registers the entry's reconstructed path in `dir_map`. Roots (`parent == None`) get `parent_idx == own_idx`. Names are NFC-normalized at insert time (so the arena always holds NFC). Because registering a directory in `dir_map` needs the entry's full path, this task introduces a private `reconstruct_path` helper inline; the public `reconstruct_path` method is hardened and tested separately in core-4. To keep core-3 self-contained, we implement the full path-walk here and core-4 only adds the public method + its dedicated tests.

**Files:**
- Modify: `crates/core/src/lib.rs`
- Test: inline `#[cfg(test)]` in `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: `Entry`, `Flags` (core-1, core-2).
- Produces:
  ```rust
  pub struct Index {
      pub entries:    Vec<Entry>,
      pub name_arena: Vec<u8>,
      dir_map: std::collections::HashMap<std::path::PathBuf, u32>,
      // private:
      tombstoned: Vec<bool>,
  }
  impl Index {
      pub fn new() -> Index;
      pub fn add_entry(&mut self, parent: Option<u32>, name: &str, is_dir: bool, size: u64, mtime: i64) -> u32;
      fn name_of(&self, idx: u32) -> &str;          // private helper
      fn path_of(&self, idx: u32) -> std::path::PathBuf; // private helper
  }
  impl Default for Index { fn default() -> Index; }
  ```

- [ ] **Step 1: Add imports.** At the top of `crates/core/src/lib.rs`, below the existing `use serde...` line, add:
  ```rust
  use std::collections::HashMap;
  use std::path::{Path, PathBuf};
  use unicode_normalization::UnicodeNormalization;
  ```

- [ ] **Step 2: Write the failing test for `add_entry` arena bookkeeping and root self-parenting.** Add to the `tests` module.
  ```rust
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
  ```

- [ ] **Step 3: Run the failing test and observe the exact failure.**
  ```
  cargo test -p core add_root_self_parents_and_writes_arena
  ```
  Expected: compile error `cannot find struct, variant or union type `Index` in this scope`.

- [ ] **Step 4: Write the `Index` struct and `new`/`Default`.** Insert below the `Entry` block in `crates/core/src/lib.rs`.
  ```rust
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
  }

  impl Default for Index {
      fn default() -> Index {
          Index::new()
      }
  }
  ```

- [ ] **Step 5: Write private helpers `name_of` and `path_of`, and the public `add_entry`.** Add a new `impl Index { ... }` block (or extend the existing one) below `Index::new`.
  ```rust
  impl Index {
      /// The UTF-8 name segment of entry `idx` (no path separators).
      fn name_of(&self, idx: u32) -> &str {
          let e = &self.entries[idx as usize];
          let start = e.name_offset as usize;
          let end = start + e.name_len as usize;
          // Safe: arena only ever receives valid UTF-8 (push_str bytes).
          std::str::from_utf8(&self.name_arena[start..end]).expect("arena is UTF-8")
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
  }
  ```

- [ ] **Step 6: Run the tests and observe PASS.**
  ```
  cargo test -p core
  ```
  Expected: `add_root_self_parents_and_writes_arena ... ok`, `add_children_pack_into_arena_with_offsets ... ok`, `add_entry_nfc_normalizes_name_in_arena ... ok`, `default_index_is_empty ... ok`; all green.

- [ ] **Step 7: Commit.**
  ```
  git add crates/core/src/lib.rs && git commit -m "feat(core): Index::new/default and add_entry with NFC arena and dir_map"
  ```

### Task core-4: public `reconstruct_path` (parent-chain walk)

`path_of` already exists privately. This task promotes the contract method `reconstruct_path`, which delegates to `path_of` but additionally panics on out-of-range or tombstoned indices (the contract: "Panics only on an out-of-range/tombstoned idx"). Tests cover nested dirs and roots.

**Files:**
- Modify: `crates/core/src/lib.rs`
- Test: inline `#[cfg(test)]` in `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: `Index::add_entry` (core-3), private `path_of`/`tombstoned` (core-3).
- Produces:
  ```rust
  pub fn reconstruct_path(&self, idx: u32) -> PathBuf;
  ```

- [ ] **Step 1: Write the failing tests for `reconstruct_path`.** Add to the `tests` module.
  ```rust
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
  ```

- [ ] **Step 2: Run the failing test and observe the exact failure.**
  ```
  cargo test -p core reconstruct_path_nested_dirs
  ```
  Expected: compile error `no method named `reconstruct_path` found for struct `Index``.

- [ ] **Step 3: Implement `reconstruct_path`.** Add to the `impl Index` block.
  ```rust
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
  ```

- [ ] **Step 4: Run the tests and observe PASS.**
  ```
  cargo test -p core reconstruct_path
  ```
  Expected: `reconstruct_path_nested_dirs ... ok`, `reconstruct_path_empty_root_is_slash ... ok`, `reconstruct_path_named_root ... ok`, `reconstruct_path_panics_on_out_of_range ... ok`.

- [ ] **Step 5: Commit.**
  ```
  git add crates/core/src/lib.rs && git commit -m "feat(core): public reconstruct_path with tombstone/range guards"
  ```

### Task core-5: `children(dir_idx)` and `dir_idx(path)` lookups

`children` returns the entry indices whose `parent_idx == dir_idx` (excluding the dir itself — recall roots self-parent, so we must not return a root as its own child — and excluding tombstoned entries). `dir_idx` reverse-resolves a path through `dir_map` (directories only). The path passed to `dir_idx` must be normalized the same way stored keys are: `dir_map` keys come from `reconstruct_path`, which joins raw segment strings — but those segments were NFC-normalized at insert. So `dir_idx` must NFC-normalize each component of the incoming query path before lookup, or a caller passing an NFD path would miss. We do that.

**Files:**
- Modify: `crates/core/src/lib.rs`
- Test: inline `#[cfg(test)]` in `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: `Index::add_entry`, `dir_map`, `tombstoned` (core-3).
- Produces:
  ```rust
  pub fn children(&self, dir_idx: u32) -> Vec<u32>;
  pub fn dir_idx(&self, path: &Path) -> Option<u32>;
  ```

- [ ] **Step 1: Write the failing tests.** Add to the `tests` module.
  ```rust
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
  ```

- [ ] **Step 2: Run the failing test and observe the exact failure.**
  ```
  cargo test -p core children_returns_direct_children_only
  ```
  Expected: compile error `no method named `children` found for struct `Index``.

- [ ] **Step 3: Implement `children` and `dir_idx`.** Add to the `impl Index` block.
  ```rust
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
  ```

- [ ] **Step 4: Run the tests and observe PASS.**
  ```
  cargo test -p core
  ```
  Expected: `children_returns_direct_children_only ... ok`, `dir_idx_resolves_directories_not_files ... ok`, `dir_idx_matches_nfd_query_against_nfc_keys ... ok`.

- [ ] **Step 5: Commit.**
  ```
  git add crates/core/src/lib.rs && git commit -m "feat(core): children() and dir_idx() lookups with NFC-normalized keys"
  ```

### Task core-6: `remove_subtree` (recursive tombstoning + dir_map cleanup)

Removes `idx` and all descendants. We tombstone (do not compact) so existing indices stay valid, and we delete each removed directory's path from `dir_map`. Removal is recursive via a worklist over `children`. We guard against re-processing: a tombstoned entry's children are still discoverable by `parent_idx`, so we collect the subtree first using the *pre-removal* parent links, then tombstone all collected nodes.

**Files:**
- Modify: `crates/core/src/lib.rs`
- Test: inline `#[cfg(test)]` in `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: `Index::children`, `Index::path_of`, `dir_map`, `tombstoned`, `Flags` (core-1..core-5).
- Produces:
  ```rust
  pub fn remove_subtree(&mut self, idx: u32);
  ```

- [ ] **Step 1: Write the failing tests.** Add to the `tests` module.
  ```rust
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
  ```

- [ ] **Step 2: Run the failing test and observe the exact failure.**
  ```
  cargo test -p core remove_subtree_tombstones_node_and_descendants
  ```
  Expected: compile error `no method named `remove_subtree` found for struct `Index``.

- [ ] **Step 3: Implement `remove_subtree`.** Add to the `impl Index` block.
  ```rust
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
  ```

- [ ] **Step 4: Run the tests and observe PASS.**
  ```
  cargo test -p core remove_subtree
  ```
  Expected: `remove_subtree_tombstones_node_and_descendants ... ok`, `remove_subtree_then_search_excludes_descendants ... ok`.

- [ ] **Step 5: Commit.**
  ```
  git add crates/core/src/lib.rs && git commit -m "feat(core): remove_subtree recursive tombstoning with dir_map cleanup"
  ```

### Task core-7: NFC + case-insensitive substring match helpers (memchr)

Two free helpers used by `search` for `Mode::Substr`. `nfc_lower` produces the NFC, lowercased form of a string. `substr_match` decides whether a query appears in a name, honoring `case_sensitive`. When case-insensitive, both sides are NFC-lowercased, then we use `memchr` to find candidate start positions of the query's first byte and check the slice equality there. When case-sensitive, both sides are still NFC-normalized (per Global Constraints: NFC at index AND query time) but not lowercased, and we do a direct byte search. This makes NFD/NFC inputs match regardless of case mode.

**Files:**
- Modify: `crates/core/src/lib.rs`
- Test: inline `#[cfg(test)]` in `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: nothing internal beyond `unicode_normalization` + `memchr` deps (core-1).
- Produces:
  ```rust
  fn nfc_lower(s: &str) -> String;          // private
  fn nfc_only(s: &str) -> String;           // private
  fn substr_match(name_nfc: &str, query_norm: &str, case_sensitive: bool) -> bool; // private
  ```

- [ ] **Step 1: Write the failing tests.** Add to the `tests` module.
  ```rust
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
  ```

- [ ] **Step 2: Run the failing test and observe the exact failure.**
  ```
  cargo test -p core substr_case_insensitive_matches_anywhere
  ```
  Expected: compile error `cannot find function `substr_match` in this scope` (and `nfc_lower`, `nfc_only`).

- [ ] **Step 3: Implement the helpers.** Add as free functions at module scope in `crates/core/src/lib.rs` (below the `impl Index` blocks, above `#[cfg(test)]`).
  ```rust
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

  /// True if `query_norm` occurs as a byte substring of `name_nfc`.
  /// Caller must pass `name_nfc` already in the SAME normalization/case form as
  /// `query_norm`: NFC-lowercased when `case_sensitive == false`, NFC-only when
  /// `case_sensitive == true`. Uses memchr to scan for the query's first byte.
  fn substr_match(name_raw: &str, query_norm: &str, case_sensitive: bool) -> bool {
      let name_norm = if case_sensitive {
          nfc_only(name_raw)
      } else {
          nfc_lower(name_raw)
      };
      let hay = name_norm.as_bytes();
      let needle = query_norm.as_bytes();
      if needle.is_empty() {
          return true;
      }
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
  ```

- [ ] **Step 4: Run the tests and observe PASS.**
  ```
  cargo test -p core
  ```
  Expected: `substr_case_insensitive_matches_anywhere ... ok`, `substr_case_sensitive_respects_case ... ok`, `substr_matches_across_nfc_nfd_query ... ok`, `nfc_lower_normalizes_and_lowercases ... ok`.

- [ ] **Step 5: Commit.**
  ```
  git add crates/core/src/lib.rs && git commit -m "feat(core): NFC normalization and memchr substring match helpers"
  ```

### Task core-8: glob matcher (`*` and `?`)

A standalone recursive-with-backtracking glob matcher over Unicode scalar values (`char`), supporting `*` (zero-or-more chars) and `?` (exactly one char). All other characters match literally. Inputs are compared as `Vec<char>` so multi-byte codepoints count as single positions (important after NFC). The matcher itself is case/normalization-agnostic; `search` normalizes both sides before calling it.

**Files:**
- Modify: `crates/core/src/lib.rs`
- Test: inline `#[cfg(test)]` in `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: nothing internal.
- Produces:
  ```rust
  fn glob_match(pattern: &str, text: &str) -> bool; // private
  ```

- [ ] **Step 1: Write the failing tests covering the required edge cases.** Add to the `tests` module.
  ```rust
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
  ```

- [ ] **Step 2: Run the failing test and observe the exact failure.**
  ```
  cargo test -p core glob_literal_and_full_match
  ```
  Expected: compile error `cannot find function `glob_match` in this scope`.

- [ ] **Step 3: Implement `glob_match`.** Add as a free function below the substr helpers.
  ```rust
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
  ```

- [ ] **Step 4: Run the tests and observe PASS.**
  ```
  cargo test -p core glob
  ```
  Expected: `glob_literal_and_full_match ... ok`, `glob_question_matches_exactly_one ... ok`, `glob_star_zero_or_more ... ok`, `glob_star_collapses_and_mixes_with_question ... ok`, `glob_multibyte_chars_are_single_positions ... ok`.

- [ ] **Step 5: Commit.**
  ```
  git add crates/core/src/lib.rs && git commit -m "feat(core): glob matcher supporting * and ? over unicode chars"
  ```

### Task core-9: `search` (mode/case/limit over name_arena → reconstructed paths)

Ties everything together. Iterates live (non-tombstoned) entries, matches the NAME segment only against the query per `mode`/`case_sensitive`, reconstructs the absolute path of each match, and stops at `limit`. Normalization rules: the query is NFC-normalized once up front (NFC-lowercased when case-insensitive, NFC-only when case-sensitive). For `Substr`, `substr_match` re-normalizes the candidate name in the matching form. For `Glob`, the candidate name is normalized the same way as the query before calling `glob_match`. A `limit` of 0 returns an empty vec.

**Files:**
- Modify: `crates/core/src/lib.rs`
- Test: inline `#[cfg(test)]` in `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: `Mode` (core-1), `Index::name_of`/`reconstruct_path` (core-3/4), `tombstoned` (core-3), `substr_match`/`nfc_lower`/`nfc_only` (core-7), `glob_match` (core-8).
- Produces:
  ```rust
  pub fn search(&self, query: &str, mode: Mode, case_sensitive: bool, limit: usize) -> Vec<PathBuf>;
  ```

- [ ] **Step 1: Write the failing tests.** Add to the `tests` module.
  ```rust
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
  ```

- [ ] **Step 2: Run the failing test and observe the exact failure.**
  ```
  cargo test -p core search_substr_case_insensitive_matches_name_only
  ```
  Expected: compile error `no method named `search` found for struct `Index``.

- [ ] **Step 3: Implement `search`.** Add to the `impl Index` block.
  ```rust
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
  ```

- [ ] **Step 4: Run the tests and observe PASS.**
  ```
  cargo test -p core search
  ```
  Expected: `search_substr_case_insensitive_matches_name_only ... ok`, `search_substr_case_sensitive ... ok`, `search_substr_matches_nfd_query_against_nfc_name ... ok`, `search_glob_matches_name_segment ... ok`, `search_honors_limit ... ok`, `search_excludes_tombstoned_entries ... ok`.

- [ ] **Step 5: Run the entire core suite to confirm no regressions.**
  ```
  cargo test -p core
  ```
  Expected: every test from core-1 through core-9 reported `ok`; final line `test result: ok. N passed; 0 failed`.

- [ ] **Step 6: Commit.**
  ```
  git add crates/core/src/lib.rs && git commit -m "feat(core): search() over name_arena with substr/glob, case, limit"
  ```

---

I have full context now. Here is the deliverable.

## Wire protocol (crates/ipc)

This crate defines the on-the-wire types and framing shared by `daemon` (server) and `cli` (client). It owns nothing semantic about searching — it re-exports `core::Mode` so both sides depend on a single `Mode` definition, defines the serde-derived `Request`/`Response` structs, and implements the length-prefixed framing functions `write_msg`/`read_msg`.

Wire format decision (binding for this crate): **u32 big-endian byte-length prefix followed by a JSON body**, per the Global Constraints ("IPC framing is length-prefixed (u32 big-endian byte length) + JSON body"). JSON (via `serde_json`) is chosen over bincode here because the IPC channel is a debugging-friendly localhost socket where human-readable frames are worth the small size cost, and because `serde_json` is the dependency the workspace already pins for this crate (`ipc`→{`core`,`serde`,`serde_json`}). Persistence — where layout stability and compactness matter — uses bincode in the separate `persist` crate; do not confuse the two.

Dependency edges for this crate are exactly `ipc`→{`core`, `serde`, `serde_json`}. No other internal crate may be added.

A note on the `core` crate name: `core` is also the name of a Rust standard library crate. Within the workspace the member crate is referred to as `core` in `Cargo.toml` dependency tables, and in source you reach it via the crate path `::core` is ambiguous — so this crate renames the dependency in `Cargo.toml` (`core = { package = "core", path = "../core" }` works because Cargo resolves the path-declared member before the sysroot `core`), and source code uses `core::Mode`. Every code block below uses `core::Mode`; if the compiler ever resolves `core` to the sysroot crate, the fix is a `package`-renamed dependency entry, shown in Task ipc-1.

---

### Task ipc-1: `Mode` re-export (crate skeleton already exists from workspace-2)

Fill in the `ipc` crate's `lib.rs` to re-export `core::Mode` so `daemon`/`cli` can name the type as `ipc::Mode`. The crate, its manifest, and its membership in the workspace were already created by **workspace-2**; this task's deliverable is a `lib.rs` whose public surface exposes `Mode` and whose test proves the re-export resolves to the same type defined in `core`.

**Files:**
- Modify: `crates/ipc/src/lib.rs`
- Test: inline `#[cfg(test)]` in `crates/ipc/src/lib.rs`

**Interfaces:**

Consumes (from `core`, verbatim from the contracts):
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    Substr,
    Glob,
}
```

Produces (relied on by `daemon`, `cli`, and later ipc tasks):
```rust
pub use core::Mode;
```

- [ ] **Step 1: Verify the `ipc` skeleton exists (do NOT recreate its manifest).** Workspace-2 already registered `"crates/ipc"` in the root `[workspace] members` and created `crates/ipc/Cargo.toml` with `core = { path = "../core" }`, `serde.workspace = true`, and `serde_json.workspace = true`. Confirm:
  ```
  test -f crates/ipc/Cargo.toml && cargo metadata --format-version 1 --no-deps -q >/dev/null && echo OK
  ```
  Expected: prints `OK`. Do not edit the manifest in this task. (If a real `core`/sysroot name collision ever surfaces at build time, that is fixed once, in the single workspace-2 manifest, by adding `package = "core"` to its `core` dependency — not here.)

- [ ] **Step 2: Write the minimal `lib.rs` that re-exports `Mode`.**
  Replace the placeholder doc-comment body of `crates/ipc/src/lib.rs` (created empty by workspace-2) with exactly the re-export and the imports later tasks will extend. No `Request`/`Response`/framing yet — those land in subsequent tasks so each carries its own review gate.
  ```rust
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
  ```
  (The `Read`/`Write`/`Serialize`/`Deserialize`/`DeserializeOwned`/`io` imports are unused at this step and will trigger `unused_imports` warnings — that is expected and harmless; they are consumed by ipc-2 and ipc-3. If you prefer a clean build now, prefix each unused import line with `#[allow(unused_imports)]` is not possible per-use; instead leave the warnings, they vanish once the next tasks land. Do not delete the imports.)

- [ ] **Step 3: Write the failing test that the re-export is identical to `core::Mode`.**
  Append to `crates/ipc/src/lib.rs`:
  ```rust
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
  ```

- [ ] **Step 4: Run the test and observe it compile and pass.**
  ```
  cargo test -p ipc mode_reexport_is_core_mode -- --nocapture
  ```
  Expected: compilation succeeds (warnings about unused `io`/`Read`/`Write`/`Serialize`/`Deserialize`/`DeserializeOwned` imports are acceptable), and the test output contains:
  ```
  test tests::mode_reexport_is_core_mode ... ok
  ```
  with `test result: ok. 1 passed`. If the compiler instead errors with "unresolved import `core::Mode`" or resolves `core` to the sysroot crate, the fix is to add `package = "core"` to the `core` dependency in the workspace-2 `crates/ipc/Cargo.toml` (the single authoritative manifest) — do not create a competing manifest here.

- [ ] **Step 5: Commit.** Only `lib.rs` changed — the manifest and workspace membership are owned by workspace-2.
  ```
  git add crates/ipc/src/lib.rs && git commit -m "feat(ipc): re-export core::Mode"
  ```

---

### Task ipc-2: `Request` and `Response` serde types

Define the two wire payload structs exactly as the contracts specify, and prove they serde-round-trip through JSON (the body format the framing layer will carry). This task gates the data model independently of the framing logic.

**Files:**
- Modify: `crates/ipc/src/lib.rs`
- Test: inline `#[cfg(test)]` in `crates/ipc/src/lib.rs`

**Interfaces:**

Consumes (from ipc-1 / `core`):
```rust
pub use core::Mode;
```

Produces (relied on by `daemon`, `cli`, and ipc-3/ipc-4):
```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub query:          String,
    pub mode:           Mode,
    pub case_sensitive: bool,
    pub limit:          usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub paths: Vec<String>,
    pub done:  bool,
}
```

- [ ] **Step 1: Write the failing round-trip test for `Request` and `Response` before the types exist.**
  Append a new test inside the existing `mod tests` block in `crates/ipc/src/lib.rs` (place it after `mode_reexport_is_core_mode`):
  ```rust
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
  ```

- [ ] **Step 2: Run the test and observe the exact compile failure.**
  ```
  cargo test -p ipc request_and_response_json_round_trip -- --nocapture
  ```
  Expected: compilation fails with `error[E0422]: cannot find struct, variant or union type 'Request' in this scope` (and the same for `Response`). This confirms the test is exercising not-yet-defined types.

- [ ] **Step 3: Add the `Request` and `Response` struct definitions.**
  Insert into `crates/ipc/src/lib.rs` immediately after the `pub use core::Mode;` line:
  ```rust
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
  ```

- [ ] **Step 4: Run the test and observe PASS.**
  ```
  cargo test -p ipc request_and_response_json_round_trip -- --nocapture
  ```
  Expected output contains:
  ```
  test tests::request_and_response_json_round_trip ... ok
  ```
  with `test result: ok. 2 passed` (this test plus `mode_reexport_is_core_mode`). The `Serialize`/`Deserialize` imports are now used; their unused-import warnings disappear.

- [ ] **Step 5: Commit.**
  ```
  git add crates/ipc/src/lib.rs && git commit -m "feat(ipc): add Request/Response serde types with JSON round-trip test"
  ```

---

### Task ipc-3: Length-prefixed framing — `write_msg` / `read_msg`

Implement the framing functions: `write_msg` serializes a value to JSON, prefixes the body with a u32 big-endian byte length, and writes both; `read_msg` reads the 4-byte length, then reads exactly that many bytes, then deserializes. Both map serialization errors to `io::Error`. Prove an in-memory round-trip of a `Request` and a multi-batch streamed sequence of `Response`s.

**Files:**
- Modify: `crates/ipc/src/lib.rs`
- Test: inline `#[cfg(test)]` in `crates/ipc/src/lib.rs`

**Interfaces:**

Consumes (from ipc-1 / ipc-2):
```rust
pub use core::Mode;
pub struct Request { pub query: String, pub mode: Mode, pub case_sensitive: bool, pub limit: usize }
pub struct Response { pub paths: Vec<String>, pub done: bool }
```

Produces (relied on by `daemon`, `cli`, and ipc-4):
```rust
pub fn write_msg<W: Write, T: Serialize>(w: &mut W, msg: &T) -> io::Result<()>;
pub fn read_msg<R: Read, T: DeserializeOwned>(r: &mut R) -> io::Result<T>;
```

- [ ] **Step 1: Write the failing single-frame round-trip test (`Request` through a `Vec<u8>` / `Cursor`).**
  Append inside `mod tests`:
  ```rust
  #[test]
  fn write_then_read_single_request_round_trips() {
      use std::io::Cursor;

      let req = Request {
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
      assert_eq!(got.query, req.query);
      assert_eq!(got.mode, req.mode);
      assert_eq!(got.case_sensitive, req.case_sensitive);
      assert_eq!(got.limit, req.limit);
  }
  ```

- [ ] **Step 2: Run the test and observe the exact compile failure.**
  ```
  cargo test -p ipc write_then_read_single_request_round_trips -- --nocapture
  ```
  Expected: compilation fails with `error[E0425]: cannot find function 'write_msg' in this scope` (and the same for `read_msg`).

- [ ] **Step 3: Implement `write_msg` and `read_msg`.**
  Insert into `crates/ipc/src/lib.rs` after the `Response` struct (before the `#[cfg(test)]` module):
  ```rust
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
  ```

- [ ] **Step 4: Run the single-frame test and observe PASS.**
  ```
  cargo test -p ipc write_then_read_single_request_round_trips -- --nocapture
  ```
  Expected output contains:
  ```
  test tests::write_then_read_single_request_round_trips ... ok
  ```

- [ ] **Step 5: Write the failing multi-batch streamed `Response` test.**
  Append inside `mod tests`. This streams several `Response` frames into one buffer and reads them back in order, asserting the `done` flag delimits the stream — the exact pattern the daemon→cli channel uses.
  ```rust
  #[test]
  fn multi_batch_response_stream_round_trips() {
      use std::io::Cursor;

      let batches = vec![
          Response {
              paths: vec!["/a".to_string(), "/b".to_string()],
              done: false,
          },
          Response {
              paths: vec!["/c".to_string()],
              done: false,
          },
          // Final batch may carry zero paths but must set done = true.
          Response {
              paths: vec![],
              done: true,
          },
      ];

      let mut buf: Vec<u8> = Vec::new();
      for b in &batches {
          write_msg(&mut buf, b).expect("write_msg batch");
      }

      let mut cursor = Cursor::new(buf);
      let mut got: Vec<Response> = Vec::new();
      loop {
          let r: Response = read_msg(&mut cursor).expect("read_msg batch");
          let is_done = r.done;
          got.push(r);
          if is_done {
              break;
          }
      }

      assert_eq!(got.len(), 3);
      assert_eq!(got[0].paths, vec!["/a".to_string(), "/b".to_string()]);
      assert_eq!(got[0].done, false);
      assert_eq!(got[1].paths, vec!["/c".to_string()]);
      assert_eq!(got[1].done, false);
      assert_eq!(got[2].paths, Vec::<String>::new());
      assert_eq!(got[2].done, true);
  }
  ```

- [ ] **Step 6: Run the multi-batch test and observe PASS.**
  ```
  cargo test -p ipc multi_batch_response_stream_round_trips -- --nocapture
  ```
  Expected output contains:
  ```
  test tests::multi_batch_response_stream_round_trips ... ok
  ```
  (Because `write_msg`/`read_msg` already exist from Step 3, this behavior compiles immediately; the test is the gate proving framed streaming works for multiple frames in one byte stream.)

- [ ] **Step 7: Commit.**
  ```
  git add crates/ipc/src/lib.rs && git commit -m "feat(ipc): length-prefixed JSON framing write_msg/read_msg with stream round-trip tests"
  ```

---

### Task ipc-4: Framing robustness — partial/short reads and prefix-boundary handling

Harden the framing contract with tests that exercise the transport edges the real socket will hit: a reader that delivers bytes a few at a time (short reads must be transparently re-assembled by `read_exact`), an empty stream (clean EOF), and a truncated frame where the length prefix promises more body than the stream contains (must surface as `UnexpectedEof`, not a hang or a panic). No production code should be needed if ipc-3 is correct; if any test fails, the minimal fix lands here under its own gate.

**Files:**
- Modify: `crates/ipc/src/lib.rs`
- Test: inline `#[cfg(test)]` in `crates/ipc/src/lib.rs`

**Interfaces:**

Consumes (from ipc-3):
```rust
pub fn write_msg<W: Write, T: Serialize>(w: &mut W, msg: &T) -> io::Result<()>;
pub fn read_msg<R: Read, T: DeserializeOwned>(r: &mut R) -> io::Result<T>;
```

Produces: none (no new public surface; this task only adds tests and, if needed, hardens existing functions).

- [ ] **Step 1: Add a test-only `Read` adapter that forces short reads.**
  Append inside `mod tests`. This struct yields at most `chunk` bytes per `read` call, simulating a socket that returns data in dribbles — the canonical "partial read" condition. `read_exact` inside `read_msg` must loop and re-assemble.
  ```rust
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
  ```

- [ ] **Step 2: Write the failing short-read round-trip test.**
  Append inside `mod tests`. One byte per `read` call is the maximally adversarial case; it also splits the 4-byte length prefix across multiple reads, exercising the prefix boundary directly.
  ```rust
  #[test]
  fn read_msg_reassembles_one_byte_at_a_time() {
      let req = Request {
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
      assert_eq!(got.query, req.query);
      assert_eq!(got.mode, req.mode);
      assert_eq!(got.case_sensitive, req.case_sensitive);
      assert_eq!(got.limit, req.limit);
  }
  ```

- [ ] **Step 3: Run the short-read test and observe PASS.**
  ```
  cargo test -p ipc read_msg_reassembles_one_byte_at_a_time -- --nocapture
  ```
  Expected output contains:
  ```
  test tests::read_msg_reassembles_one_byte_at_a_time ... ok
  ```
  This passes because `read_msg` uses `read_exact`, which loops until the buffer is full. If it instead failed (e.g. with `UnexpectedEof`), the fix would be to ensure `read_msg` uses `read_exact` rather than a single `read` — but ipc-3 already does, so observe the pass.

- [ ] **Step 4: Write the clean-EOF test (empty stream yields `UnexpectedEof`).**
  Append inside `mod tests`. A reader at immediate EOF means "no more frames"; `read_exact` on the length prefix returns `UnexpectedEof`, which the daemon/cli accept loop treats as "peer closed".
  ```rust
  #[test]
  fn read_msg_on_empty_stream_is_unexpected_eof() {
      use std::io::Cursor;
      let mut cursor = Cursor::new(Vec::<u8>::new());
      let result: io::Result<Request> = read_msg(&mut cursor);
      let err = result.expect_err("empty stream must error");
      assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
  }
  ```

- [ ] **Step 5: Write the truncated-body test (prefix promises more than the stream holds).**
  Append inside `mod tests`. We hand-craft a frame whose u32 prefix claims 100 body bytes but supply only 3, asserting `read_msg` reports `UnexpectedEof` (it must not hang waiting forever or panic on the short buffer).
  ```rust
  #[test]
  fn read_msg_truncated_body_is_unexpected_eof() {
      use std::io::Cursor;
      // Prefix says 100 bytes; we provide only 3.
      let mut frame: Vec<u8> = Vec::new();
      frame.extend_from_slice(&100u32.to_be_bytes());
      frame.extend_from_slice(b"abc");
      let mut cursor = Cursor::new(frame);
      let result: io::Result<Response> = read_msg(&mut cursor);
      let err = result.expect_err("truncated body must error");
      assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
  }
  ```

- [ ] **Step 6: Write the malformed-body test (well-framed bytes, invalid JSON → `InvalidData`).**
  Append inside `mod tests`. A correctly framed but non-JSON body must map to `ErrorKind::InvalidData` per the `read_msg` contract ("Maps serialization errors to io::Error"), distinguishing a protocol/transport EOF from a payload-decode failure.
  ```rust
  #[test]
  fn read_msg_malformed_json_body_is_invalid_data() {
      use std::io::Cursor;
      let body = b"not json at all";
      let mut frame: Vec<u8> = Vec::new();
      frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
      frame.extend_from_slice(body);
      let mut cursor = Cursor::new(frame);
      let result: io::Result<Response> = read_msg(&mut cursor);
      let err = result.expect_err("malformed JSON must error");
      assert_eq!(err.kind(), io::ErrorKind::InvalidData);
  }
  ```

- [ ] **Step 7: Run the full ipc test suite and observe every test pass.**
  ```
  cargo test -p ipc -- --nocapture
  ```
  Expected: all tests pass — `mode_reexport_is_core_mode`, `request_and_response_json_round_trip`, `write_then_read_single_request_round_trips`, `multi_batch_response_stream_round_trips`, `read_msg_reassembles_one_byte_at_a_time`, `read_msg_on_empty_stream_is_unexpected_eof`, `read_msg_truncated_body_is_unexpected_eof`, `read_msg_malformed_json_body_is_invalid_data`. The summary line reads `test result: ok. 8 passed; 0 failed`.

- [ ] **Step 8: Commit.**
  ```
  git add crates/ipc/src/lib.rs && git commit -m "test(ipc): cover short reads, EOF, truncated frames, and malformed bodies"
  ```

---

I have full context now. Let me draft the scanner crate plan. The key FFI details I need to get right: `getattrlistbulk` signature, the `attrlist` struct, attribute bitmasks, and parsing the variable-length attribute buffer.

Here is the deliverable:

## getattrlistbulk full scan (crates/scanner)

This crate performs the initial full-disk traversal. It hand-writes the `getattrlistbulk(2)` FFI binding, parses the packed variable-length attribute buffer into `RawEntry`, applies the project's default exclusion list, and runs a parallel breadth-first walk that feeds every discovered entry into a `core::Index`.

Before writing any task code, understand the `getattrlistbulk` ABI, because every FFI task depends on it:

- `getattrlistbulk(dirfd, attrlist*, attrbuf*, attrbufsize, options)` is called repeatedly on an open directory file descriptor. Each call fills `attrbuf` with as many directory entries as fit, and returns the number of entries written (0 means end-of-directory; negative means error — check `errno`).
- The `attrlist` struct tells the kernel which attributes we want. We request, in this fixed order: `ATTR_CMN_RETURNED_ATTRS` (always first — a bitmap of which attrs were actually returned), `ATTR_CMN_NAME`, `ATTR_CMN_OBJTYPE`, `ATTR_CMN_MODTIME` (in the *common* attr group), and `ATTR_FILE_DATALENGTH` (in the *file* attr group). Directories do not carry `ATTR_FILE_DATALENGTH`, so its presence is gated by the returned-attrs bitmap.
- Each entry in `attrbuf` begins with a `u32` length field (the byte length of that entry, used to advance to the next entry), followed immediately by an `attribute_set_t` (the returned-attrs bitmap), then the requested attributes packed in attrlist order. Variable-length attributes (the name) are stored as an `attrreference_t { attr_dataoffset: i32, attr_length: u32 }` where `attr_dataoffset` is relative to the start of that `attrreference_t`.

Field types come from `<sys/attr.h>`:
```c
typedef struct attrlist {
    u_short bitmapcount;   // = ATTR_BIT_MAP_COUNT (5)
    u_int16_t reserved;
    attrgroup_t commonattr;
    attrgroup_t volattr;
    attrgroup_t dirattr;
    attrgroup_t fileattr;
    attrgroup_t forkattr;
} attrlist_t;            // attrgroup_t == u_int32_t

typedef struct attribute_set { attrgroup_t commonattr, volattr, dirattr, fileattr, forkattr; } attribute_set_t;
typedef struct attrreference { int32_t attr_dataoffset; u_int32_t attr_length; } attrreference_t;
```

Relevant constants (`<sys/attr.h>`, `<sys/vnode.h>`):
```
ATTR_BIT_MAP_COUNT     = 5
ATTR_CMN_RETURNED_ATTRS= 0x80000000
ATTR_CMN_NAME          = 0x00000001
ATTR_CMN_OBJTYPE       = 0x00000008
ATTR_CMN_MODTIME       = 0x00000400
ATTR_FILE_DATALENGTH   = 0x00000200
FSOPT_NOFOLLOW         = 0x00000001
FSOPT_PACK_INVAL_ATTRS = 0x00000008
VREG = 1   (regular file)
VDIR = 2   (directory)
```
`ATTR_CMN_MODTIME` returns a `struct timespec { tv_sec: i64, tv_nsec: i64 }` (we keep `tv_sec`). `ATTR_CMN_OBJTYPE` returns an `fsobj_type_t` (`u32`, a `vnode` type — `VDIR` means directory). `ATTR_FILE_DATALENGTH` returns an `off_t` (`i64`). We must request `ATTR_CMN_RETURNED_ATTRS` first and pass `FSOPT_PACK_INVAL_ATTRS` so the buffer layout is predictable even when an attribute is absent.

---

### Task scanner-1: RawEntry/Excludes types compile (crate skeleton already exists from workspace-2)

**Files:**
- Modify: `crates/scanner/src/lib.rs`

**Interfaces:**
- Consumes: nothing yet (this task only establishes the public data types; the crate, its dependency on `core`/`libc`, and the `tempfile` dev-dependency were wired by workspace-2).
- Produces:
  ```rust
  pub struct RawEntry { pub name: String, pub is_dir: bool, pub size: u64, pub mtime: i64 }
  pub struct Excludes { pub prefixes: Vec<std::path::PathBuf>, pub names: Vec<String> }
  ```

- [ ] **Step 1: Verify the `scanner` skeleton exists (do NOT recreate its manifest).** Workspace-2 already created `crates/scanner/Cargo.toml` (`core = { path = "../core" }`, `libc.workspace = true`, and `tempfile.workspace = true` under `[dev-dependencies]`) and registered `"crates/scanner"` in the workspace members. Confirm:
  ```
  test -f crates/scanner/Cargo.toml && cargo metadata --format-version 1 --no-deps -q >/dev/null && echo OK
  ```
  Expected: prints `OK`. Do not edit the manifest in this task — all of `scanner`'s dependencies are already wired by workspace-2.

- [ ] **Step 2: Write a failing test for `RawEntry` equality.**
  Replace the placeholder doc-comment body of `crates/scanner/src/lib.rs` (created empty by workspace-2) with the type and an inline test, but leave the type body empty so the test fails to compile (red).
  ```rust
  //! Full-disk scanner: getattrlistbulk FFI + parallel BFS walk feeding core::Index.

  /// One directory child as returned by a single getattrlistbulk pass.
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct RawEntry {
      // fields added in next step
  }

  #[cfg(test)]
  mod tests {
      use super::*;

      #[test]
      fn raw_entry_equality() {
          let a = RawEntry { name: "foo".into(), is_dir: true, size: 0, mtime: 1 };
          let b = RawEntry { name: "foo".into(), is_dir: true, size: 0, mtime: 1 };
          assert_eq!(a, b);
      }
  }
  ```

- [ ] **Step 3: Run the test and observe the compile failure.**
  ```
  cargo test -p scanner raw_entry_equality
  ```
  Expected: compile error `error[E0560]: struct \`RawEntry\` has no field named \`name\``.

- [ ] **Step 4: Fill in `RawEntry`'s fields and add `Excludes`.**
  Replace the placeholder body so it compiles. Add the `Excludes` struct now (it has no logic yet — `defaults`/`is_excluded` arrive in scanner-5/6).
  ```rust
  use std::path::PathBuf;

  /// One directory child as returned by a single getattrlistbulk pass.
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct RawEntry {
      pub name: String,
      pub is_dir: bool,
      pub size: u64,
      pub mtime: i64, // seconds since Unix epoch
  }

  /// Exclusion set: absolute path prefixes and/or bare names to skip.
  #[derive(Debug, Clone, Default)]
  pub struct Excludes {
      pub prefixes: Vec<PathBuf>, // skip any path starting with one of these (e.g. /System)
      pub names: Vec<String>,     // skip any entry whose file name equals one of these (e.g. .Trashes)
  }
  ```

- [ ] **Step 5: Run the test and observe PASS.**
  ```
  cargo test -p scanner raw_entry_equality
  ```
  Expected: `test tests::raw_entry_equality ... ok`, `test result: ok. 1 passed`.

- [ ] **Step 6: Commit.** Only `lib.rs` changed — the manifest is owned by workspace-2.
  ```
  git add crates/scanner/src/lib.rs && git commit -m "feat(scanner): add RawEntry and Excludes types"
  ```

---

### Task scanner-2: getattrlistbulk FFI declarations (structs, constants, extern fn)

**Files:**
- Create: `crates/scanner/src/ffi.rs`
- Modify: `crates/scanner/src/lib.rs` (add `mod ffi;`)

**Interfaces:**
- Consumes: nothing (raw FFI layer).
- Produces (crate-internal, used by scanner-3/4):
  ```rust
  pub(crate) const ATTR_BIT_MAP_COUNT: u16;
  pub(crate) const ATTR_CMN_RETURNED_ATTRS: u32;
  pub(crate) const ATTR_CMN_NAME: u32;
  pub(crate) const ATTR_CMN_OBJTYPE: u32;
  pub(crate) const ATTR_CMN_MODTIME: u32;
  pub(crate) const ATTR_FILE_DATALENGTH: u32;
  pub(crate) const FSOPT_PACK_INVAL_ATTRS: u32;
  pub(crate) const VDIR: u32;
  #[repr(C)] pub(crate) struct attrlist { /* ... */ }
  #[repr(C)] pub(crate) struct attribute_set_t { /* ... */ }
  #[repr(C)] pub(crate) struct attrreference_t { pub attr_dataoffset: i32, pub attr_length: u32 }
  // The safe typed wrapper consumed by scanner-3/4 (the bare `getattrlistbulk`
  // name is reserved for the private raw `extern "C"` symbol, which takes
  // `alist: *mut c_void`).
  pub(crate) unsafe fn getattrlistbulk_raw(dirfd: c_int, alist: *mut attrlist, attrbuf: *mut c_void, attrbufsize: size_t, options: u64) -> c_int;
  ```

- [ ] **Step 1: Register the module.**
  Add to the top of `crates/scanner/src/lib.rs`, just under the crate doc comment:
  ```rust
  mod ffi;
  ```

- [ ] **Step 2: Write a failing test asserting the struct sizes match the C ABI.**
  These sizes are fixed by `<sys/attr.h>` on macOS (`attrgroup_t`/`u_int32_t` = 4 bytes, `u_short`/`u_int16_t` = 2 bytes). Put this test at the bottom of `crates/scanner/src/ffi.rs` — but the file does not exist yet, so create it containing ONLY the test (red).
  ```rust
  #[cfg(test)]
  mod ffi_tests {
      use super::*;

      #[test]
      fn struct_layout_matches_c_abi() {
          // attrlist: u_short + u_int16_t + 5 * attrgroup_t(u32) = 2 + 2 + 20 = 24
          assert_eq!(std::mem::size_of::<attrlist>(), 24);
          // attribute_set_t: 5 * attrgroup_t(u32) = 20
          assert_eq!(std::mem::size_of::<attribute_set_t>(), 20);
          // attrreference_t: int32_t + u_int32_t = 8
          assert_eq!(std::mem::size_of::<attrreference_t>(), 8);
      }
  }
  ```

- [ ] **Step 3: Run the test and observe the compile failure.**
  ```
  cargo test -p scanner struct_layout_matches_c_abi
  ```
  Expected: compile error `cannot find type \`attrlist\` in this scope` (and the others). The types do not exist yet.

- [ ] **Step 4: Write the FFI declarations above the test in `ffi.rs`.**
  These are the actual `extern "C"` binding, `#[repr(C)]` structs, and bitmask constants. Insert this block at the TOP of `crates/scanner/src/ffi.rs`, before the `#[cfg(test)]` module from step 2.
  ```rust
  //! Hand-written `getattrlistbulk(2)` FFI. macOS-only.
  //!
  //! Layout and constants taken verbatim from `<sys/attr.h>` and `<sys/vnode.h>`.
  #![allow(non_camel_case_types)]

  use libc::{c_int, c_void, size_t};

  pub(crate) const ATTR_BIT_MAP_COUNT: u16 = 5;

  // Common attribute group bits (attrgroup_t == u32).
  pub(crate) const ATTR_CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
  pub(crate) const ATTR_CMN_NAME: u32 = 0x0000_0001;
  pub(crate) const ATTR_CMN_OBJTYPE: u32 = 0x0000_0008;
  pub(crate) const ATTR_CMN_MODTIME: u32 = 0x0000_0400;

  // File attribute group bits.
  pub(crate) const ATTR_FILE_DATALENGTH: u32 = 0x0000_0200;

  // getattrlistbulk options.
  pub(crate) const FSOPT_PACK_INVAL_ATTRS: u32 = 0x0000_0008;

  // fsobj_type_t values from <sys/vnode.h>.
  pub(crate) const VDIR: u32 = 2;

  /// `struct attrlist` from <sys/attr.h>. Tells the kernel which attributes to
  /// return and in which groups.
  #[repr(C)]
  pub(crate) struct attrlist {
      pub bitmapcount: u16, // = ATTR_BIT_MAP_COUNT
      pub reserved: u16,
      pub commonattr: u32,
      pub volattr: u32,
      pub dirattr: u32,
      pub fileattr: u32,
      pub forkattr: u32,
  }

  /// `attribute_set_t` from <sys/attr.h>. Returned (via ATTR_CMN_RETURNED_ATTRS)
  /// as the first attribute of every entry: a bitmap of which attrs are present.
  #[repr(C)]
  #[derive(Clone, Copy)]
  pub(crate) struct attribute_set_t {
      pub commonattr: u32,
      pub volattr: u32,
      pub dirattr: u32,
      pub fileattr: u32,
      pub forkattr: u32,
  }

  /// `attrreference_t` from <sys/attr.h>: describes a variable-length attribute
  /// (e.g. the name). `attr_dataoffset` is relative to the address of this struct.
  #[repr(C)]
  #[derive(Clone, Copy)]
  pub(crate) struct attrreference_t {
      pub attr_dataoffset: i32,
      pub attr_length: u32,
  }

  extern "C" {
      /// Raw libc binding. `getattrlistbulk(dirfd, alist, attrbuf, attrbufsize, options)`.
      /// Returns the number of entries written (>=0), 0 at end of directory, or -1
      /// on error (errno set). The kernel reads the requested-attr bitmaps from
      /// `*alist` and writes packed entries into `attrbuf`.
      fn getattrlistbulk(
          dirfd: c_int,
          alist: *mut c_void,
          attrbuf: *mut c_void,
          attrbufsize: size_t,
          options: u64,
      ) -> c_int;
  }

  /// Safe-ish typed wrapper around the raw `getattrlistbulk` symbol.
  ///
  /// # Safety
  /// - `dirfd` must be a valid open directory file descriptor.
  /// - `alist` must point to a valid, fully-initialized `attrlist`.
  /// - `attrbuf` must point to at least `attrbufsize` writable bytes.
  /// The kernel writes up to `attrbufsize` bytes into `attrbuf`.
  pub(crate) unsafe fn getattrlistbulk_raw(
      dirfd: c_int,
      alist: *mut attrlist,
      attrbuf: *mut c_void,
      attrbufsize: size_t,
      options: u64,
  ) -> c_int {
      // SAFETY: caller upholds the dirfd/alist/attrbuf validity contract above;
      // we merely forward the pointers with the matching C ABI types.
      getattrlistbulk(
          dirfd,
          alist as *mut c_void,
          attrbuf,
          attrbufsize,
          options,
      )
  }
  ```

- [ ] **Step 5: Run the test and observe PASS.**
  ```
  cargo test -p scanner struct_layout_matches_c_abi
  ```
  Expected: `test ffi::ffi_tests::struct_layout_matches_c_abi ... ok`, `1 passed`.

- [ ] **Step 6: Commit.**
  ```
  git add crates/scanner/src/ffi.rs crates/scanner/src/lib.rs && git commit -m "feat(scanner): add getattrlistbulk FFI structs, constants, extern binding"
  ```

---

### Task scanner-3: Parse one packed attrbuf entry into RawEntry

**Files:**
- Create: `crates/scanner/src/parse.rs`
- Modify: `crates/scanner/src/lib.rs` (add `mod parse;`)

**Interfaces:**
- Consumes (from scanner-2, crate-internal):
  ```rust
  pub(crate) const ATTR_CMN_NAME: u32;
  pub(crate) const ATTR_CMN_OBJTYPE: u32;
  pub(crate) const ATTR_CMN_MODTIME: u32;
  pub(crate) const ATTR_FILE_DATALENGTH: u32;
  pub(crate) const VDIR: u32;
  #[repr(C)] pub(crate) struct attribute_set_t { pub commonattr: u32, pub volattr: u32, pub dirattr: u32, pub fileattr: u32, pub forkattr: u32 }
  #[repr(C)] pub(crate) struct attrreference_t { pub attr_dataoffset: i32, pub attr_length: u32 }
  ```
- Produces (crate-internal, used by scanner-4):
  ```rust
  /// Parse a single packed entry starting at `buf[0]`. Returns (RawEntry, entry_total_len_bytes).
  pub(crate) unsafe fn parse_entry(buf: &[u8]) -> (crate::RawEntry, usize);
  ```

This task is unit-tested against a hand-built byte buffer (no real FFI call), so it is deterministic and platform-agnostic for the parse logic. We construct a buffer with the exact packing the kernel produces and assert we decode it correctly.

- [ ] **Step 1: Register the module.**
  Add to `crates/scanner/src/lib.rs` under `mod ffi;`:
  ```rust
  mod parse;
  ```

- [ ] **Step 2: Write a failing test that builds a packed entry and parses it.**
  Create `crates/scanner/src/parse.rs` containing ONLY this test (red — `parse_entry` does not exist). The helper `build_entry` packs: `u32 length`, `attribute_set_t`, `attrreference_t` (name), `u32 objtype`, `timespec(i64,i64) modtime`, `i64 datalength`, then the name bytes after all fixed fields.
  ```rust
  #[cfg(test)]
  mod parse_tests {
      use super::*;
      use crate::ffi::{attribute_set_t, attrreference_t, ATTR_CMN_NAME, ATTR_CMN_OBJTYPE, ATTR_CMN_MODTIME, ATTR_FILE_DATALENGTH, VDIR};
      use crate::RawEntry;

      /// Pack one entry exactly as getattrlistbulk would, given fixed-field values
      /// followed by the name placed immediately after the fixed region.
      fn build_entry(name: &str, objtype: u32, mtime_sec: i64, datalength: i64) -> Vec<u8> {
          let mut fixed: Vec<u8> = Vec::new();
          // returned-attrs bitmap: common = NAME|OBJTYPE|MODTIME, file = DATALENGTH
          let returned = attribute_set_t {
              commonattr: ATTR_CMN_NAME | ATTR_CMN_OBJTYPE | ATTR_CMN_MODTIME,
              volattr: 0,
              dirattr: 0,
              fileattr: ATTR_FILE_DATALENGTH,
              forkattr: 0,
          };
          // We will place the name right after the fixed region. The attrreference
          // dataoffset is relative to the attrreference's own address.
          // Fixed region after the u32 length: returned(20) + attrref(8) + objtype(4)
          //   + modtime timespec(16) + datalength(8) = 56 bytes.
          // attrreference starts at offset 20 within the post-length region.
          // name starts at offset 56 within the post-length region.
          // => dataoffset = 56 - 20 = 36.
          let name_bytes = name.as_bytes();
          let attrref = attrreference_t { attr_dataoffset: 36, attr_length: name_bytes.len() as u32 + 1 };

          fixed.extend_from_slice(&bytes_of_attrset(&returned));
          fixed.extend_from_slice(&attrref.attr_dataoffset.to_ne_bytes());
          fixed.extend_from_slice(&attrref.attr_length.to_ne_bytes());
          fixed.extend_from_slice(&objtype.to_ne_bytes());
          fixed.extend_from_slice(&mtime_sec.to_ne_bytes()); // tv_sec
          fixed.extend_from_slice(&0i64.to_ne_bytes());       // tv_nsec
          fixed.extend_from_slice(&datalength.to_ne_bytes());

          let mut name_region = Vec::new();
          name_region.extend_from_slice(name_bytes);
          name_region.push(0); // NUL terminator included in attr_length

          let post_len_len = (fixed.len() + name_region.len()) as u32;
          let total_len = 4 + post_len_len; // include the leading u32 length field

          let mut buf = Vec::new();
          buf.extend_from_slice(&total_len.to_ne_bytes());
          buf.extend_from_slice(&fixed);
          buf.extend_from_slice(&name_region);
          buf
      }

      fn bytes_of_attrset(s: &attribute_set_t) -> [u8; 20] {
          let mut out = [0u8; 20];
          out[0..4].copy_from_slice(&s.commonattr.to_ne_bytes());
          out[4..8].copy_from_slice(&s.volattr.to_ne_bytes());
          out[8..12].copy_from_slice(&s.dirattr.to_ne_bytes());
          out[12..16].copy_from_slice(&s.fileattr.to_ne_bytes());
          out[16..20].copy_from_slice(&s.forkattr.to_ne_bytes());
          out
      }

      #[test]
      fn parses_file_entry() {
          let buf = build_entry("hello.txt", 1 /* VREG */, 1700000000, 4096);
          // SAFETY: buffer was packed with the exact kernel layout parse_entry expects.
          let (entry, consumed) = unsafe { parse_entry(&buf) };
          assert_eq!(entry, RawEntry { name: "hello.txt".into(), is_dir: false, size: 4096, mtime: 1700000000 });
          assert_eq!(consumed, buf.len());
      }

      #[test]
      fn parses_dir_entry() {
          let buf = build_entry("subdir", VDIR, 1700000001, 0);
          // SAFETY: as above.
          let (entry, _consumed) = unsafe { parse_entry(&buf) };
          assert_eq!(entry.is_dir, true);
          assert_eq!(entry.name, "subdir");
          assert_eq!(entry.mtime, 1700000001);
      }
  }
  ```

- [ ] **Step 3: Run the tests and observe the compile failure.**
  ```
  cargo test -p scanner parse_tests
  ```
  Expected: compile error `cannot find function \`parse_entry\` in this scope`.

- [ ] **Step 4: Implement `parse_entry` above the test in `parse.rs`.**
  The parser walks the fixed region in attrlist order, gated by the returned-attrs bitmap, then resolves the name via the `attrreference_t` offset. All reads are unaligned (`read_unaligned`) because the kernel packs fields without padding guarantees relative to our slice.
  ```rust
  //! Parse a single packed getattrlistbulk entry into a RawEntry.

  use crate::ffi::{
      attribute_set_t, attrreference_t, ATTR_CMN_MODTIME, ATTR_CMN_NAME, ATTR_CMN_OBJTYPE,
      ATTR_FILE_DATALENGTH, VDIR,
  };
  use crate::RawEntry;

  /// Read a `u32` (native endian) from `buf` at byte `off` without alignment reqs.
  ///
  /// # Safety
  /// `off + 4 <= buf.len()` must hold.
  unsafe fn read_u32(buf: &[u8], off: usize) -> u32 {
      // SAFETY: caller guarantees 4 bytes are in-bounds at `off`; read_unaligned
      // tolerates the slice's arbitrary alignment.
      (buf.as_ptr().add(off) as *const u32).read_unaligned()
  }

  /// Read an `i64` (native endian) from `buf` at byte `off` without alignment reqs.
  ///
  /// # Safety
  /// `off + 8 <= buf.len()` must hold.
  unsafe fn read_i64(buf: &[u8], off: usize) -> i64 {
      // SAFETY: caller guarantees 8 bytes are in-bounds at `off`.
      (buf.as_ptr().add(off) as *const i64).read_unaligned()
  }

  /// Parse one packed entry whose first byte is `buf[0]`.
  /// Returns the decoded `RawEntry` and the total byte length of the entry
  /// (the leading `u32` length field), used to advance to the next entry.
  ///
  /// # Safety
  /// `buf` must begin with a complete entry as written by getattrlistbulk, i.e.
  /// at least the leading `u32` length and all requested fixed attributes plus
  /// the referenced name bytes must be in-bounds. We request, in attrlist order:
  /// RETURNED_ATTRS, NAME, OBJTYPE, MODTIME (common) and DATALENGTH (file), with
  /// FSOPT_PACK_INVAL_ATTRS so absent attrs still occupy their slot.
  pub(crate) unsafe fn parse_entry(buf: &[u8]) -> (RawEntry, usize) {
      // SAFETY for all reads below: this function's contract guarantees the entry
      // (length + fixed region + name) is fully in-bounds; offsets are computed
      // from the fixed attrlist order and the attrreference's own offset.

      // Leading u32: total length of this entry.
      let entry_len = read_u32(buf, 0) as usize;

      // The first attribute is the returned-attrs bitmap (attribute_set_t, 20 bytes)
      // beginning right after the length field.
      let mut cursor = 4usize;
      let returned_commonattr = read_u32(buf, cursor); // attribute_set_t.commonattr
      let returned_fileattr = read_u32(buf, cursor + 12); // attribute_set_t.fileattr
      cursor += std::mem::size_of::<attribute_set_t>(); // advance past the 20-byte set

      // NAME: attrreference_t (8 bytes). dataoffset is relative to its own address.
      let name = if returned_commonattr & ATTR_CMN_NAME != 0 {
          let ref_off = cursor;
          let data_off = read_u32(buf, ref_off) as i32; // attr_dataoffset (i32)
          let length = read_u32(buf, ref_off + 4) as usize; // attr_length (includes NUL)
          let name_start = (ref_off as isize + data_off as isize) as usize;
          // attr_length includes the trailing NUL; strip exactly one if present.
          let raw = &buf[name_start..name_start + length];
          let trimmed = if raw.last() == Some(&0) { &raw[..length - 1] } else { raw };
          String::from_utf8_lossy(trimmed).into_owned()
      } else {
          String::new()
      };
      cursor += std::mem::size_of::<attrreference_t>();

      // OBJTYPE: fsobj_type_t (u32).
      let is_dir = if returned_commonattr & ATTR_CMN_OBJTYPE != 0 {
          let objtype = read_u32(buf, cursor);
          cursor += 4;
          objtype == VDIR
      } else {
          false
      };

      // MODTIME: struct timespec { tv_sec: i64, tv_nsec: i64 } (16 bytes). Keep tv_sec.
      let mtime = if returned_commonattr & ATTR_CMN_MODTIME != 0 {
          let sec = read_i64(buf, cursor);
          cursor += 16;
          sec
      } else {
          0
      };

      // DATALENGTH: off_t (i64). Absent for directories; treat as 0 there.
      let size = if returned_fileattr & ATTR_FILE_DATALENGTH != 0 {
          let len = read_i64(buf, cursor);
          // cursor advance unnecessary (last fixed field) but kept for clarity.
          if len < 0 { 0 } else { len as u64 }
      } else {
          0
      };

      (RawEntry { name, is_dir, size, mtime }, entry_len)
  }
  ```

- [ ] **Step 5: Run the tests and observe PASS.**
  ```
  cargo test -p scanner parse_tests
  ```
  Expected: `test parse::parse_tests::parses_file_entry ... ok`, `test parse::parse_tests::parses_dir_entry ... ok`, `2 passed`.

- [ ] **Step 6: Commit.**
  ```
  git add crates/scanner/src/parse.rs crates/scanner/src/lib.rs && git commit -m "feat(scanner): parse packed getattrlistbulk entry into RawEntry"
  ```

---

### Task scanner-4: `scan_dir` — open dir fd, loop getattrlistbulk, collect RawEntry

**Files:**
- Modify: `crates/scanner/src/lib.rs` (add `pub fn scan_dir`)
- Test: `crates/scanner/tests/scan_dir.rs` (Create)

**Interfaces:**
- Consumes:
  - From scanner-2: `getattrlistbulk_raw`, `attrlist`, the attribute constants, `ATTR_BIT_MAP_COUNT`, `FSOPT_PACK_INVAL_ATTRS`.
  - From scanner-3: `parse_entry`.
- Produces (public, used by scanner-7 and the `watcher` crate):
  ```rust
  pub fn scan_dir(path: &std::path::Path) -> std::io::Result<Vec<RawEntry>>;
  ```

- [ ] **Step 1: Write a failing integration test against a tempdir.**
  Create `crates/scanner/tests/scan_dir.rs`. It builds a known tree, scans the top directory, and asserts the returned `RawEntry` set (names, `is_dir`, sizes). `getattrlistbulk` does NOT return `.`/`..`, so the set is exactly our created children.
  ```rust
  use scanner::{scan_dir, RawEntry};
  use std::collections::BTreeMap;
  use std::fs;
  use std::io::Write;

  #[test]
  fn scan_dir_returns_children() {
      let tmp = tempfile::tempdir().unwrap();
      let root = tmp.path();

      // file "a.txt" with 5 bytes
      let mut f = fs::File::create(root.join("a.txt")).unwrap();
      f.write_all(b"hello").unwrap();
      f.sync_all().unwrap();
      drop(f);

      // empty subdir "sub"
      fs::create_dir(root.join("sub")).unwrap();

      let mut got: BTreeMap<String, RawEntry> = scan_dir(root)
          .unwrap()
          .into_iter()
          .map(|e| (e.name.clone(), e))
          .collect();

      assert_eq!(got.len(), 2, "expected exactly a.txt and sub, got {:?}", got);

      let a = got.remove("a.txt").expect("a.txt missing");
      assert_eq!(a.is_dir, false);
      assert_eq!(a.size, 5);

      let sub = got.remove("sub").expect("sub missing");
      assert_eq!(sub.is_dir, true);
  }

  #[test]
  fn scan_dir_errors_on_missing_path() {
      let tmp = tempfile::tempdir().unwrap();
      let missing = tmp.path().join("does-not-exist");
      assert!(scan_dir(&missing).is_err());
  }
  ```

- [ ] **Step 2: Run the test and observe the failure.**
  ```
  cargo test -p scanner --test scan_dir
  ```
  Expected: compile error `cannot find function \`scan_dir\` in crate \`scanner\``.

- [ ] **Step 3: Implement `scan_dir` in `lib.rs`.**
  Add to `crates/scanner/src/lib.rs` (after the type definitions). It opens the directory with `open(2)` (`O_RDONLY | O_DIRECTORY`), builds the `attrlist`, loops `getattrlistbulk_raw` parsing each batch, and closes the fd. The buffer is 256 KiB to amortize syscalls. One macOS/APFS quirk must be handled: per `getattrlistbulk(2)` (rdar://36268180), when a call exactly fills `attrbuf`, the *next* call can return `-1` with `errno == ERANGE` instead of `0`. Treat that case as a benign end-of-directory (`break`), not a fatal error — otherwise a directory whose entries land exactly on the 256 KiB boundary would spuriously fail the whole scan.
  ```rust
  use std::ffi::CString;
  use std::io;
  use std::os::unix::ffi::OsStrExt;
  use std::path::Path;

  use crate::ffi::{
      attrlist, getattrlistbulk_raw, ATTR_BIT_MAP_COUNT, ATTR_CMN_MODTIME, ATTR_CMN_NAME,
      ATTR_CMN_OBJTYPE, ATTR_CMN_RETURNED_ATTRS, ATTR_FILE_DATALENGTH, FSOPT_PACK_INVAL_ATTRS,
  };
  use crate::parse::parse_entry;

  const SCAN_BUF_LEN: usize = 256 * 1024;

  /// One getattrlistbulk pass loop over a single directory. Does not recurse.
  pub fn scan_dir(path: &Path) -> io::Result<Vec<RawEntry>> {
      let c_path = CString::new(path.as_os_str().as_bytes())
          .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;

      // SAFETY: c_path is a valid NUL-terminated C string; open() returns -1 on
      // error (errno set), which we convert to an io::Error and bail.
      let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY) };
      if fd < 0 {
          return Err(io::Error::last_os_error());
      }

      // Ensure the fd is closed on every return path (including early errors).
      struct FdGuard(libc::c_int);
      impl Drop for FdGuard {
          fn drop(&mut self) {
              // SAFETY: self.0 is a live fd we opened; closing once is correct.
              unsafe { libc::close(self.0) };
          }
      }
      let _guard = FdGuard(fd);

      let mut alist = attrlist {
          bitmapcount: ATTR_BIT_MAP_COUNT,
          reserved: 0,
          commonattr: ATTR_CMN_RETURNED_ATTRS | ATTR_CMN_NAME | ATTR_CMN_OBJTYPE | ATTR_CMN_MODTIME,
          volattr: 0,
          dirattr: 0,
          fileattr: ATTR_FILE_DATALENGTH,
          forkattr: 0,
      };

      let mut buf = vec![0u8; SCAN_BUF_LEN];
      let mut out = Vec::new();

      loop {
          // SAFETY: fd is a valid open directory fd; &mut alist is a fully
          // initialized attrlist; buf has SCAN_BUF_LEN writable bytes. The kernel
          // writes at most SCAN_BUF_LEN bytes and returns the entry count.
          let count = unsafe {
              getattrlistbulk_raw(
                  fd,
                  &mut alist as *mut attrlist,
                  buf.as_mut_ptr() as *mut libc::c_void,
                  buf.len(),
                  FSOPT_PACK_INVAL_ATTRS as u64,
              )
          };

          if count < 0 {
              let err = io::Error::last_os_error();
              // APFS quirk: a call that exactly filled the buffer makes the NEXT
              // call return ERANGE instead of 0. Treat that as end-of-directory,
              // not a fatal error (rdar://36268180).
              if err.raw_os_error() == Some(libc::ERANGE) {
                  break;
              }
              return Err(err);
          }
          if count == 0 {
              break; // end of directory
          }

          // Walk the `count` packed entries in this batch.
          let mut offset = 0usize;
          for _ in 0..count {
              // SAFETY: the kernel wrote `count` complete entries starting at buf[0];
              // each entry's leading u32 length lets us step to the next. `offset`
              // always points at a complete entry for the remaining iterations.
              let (entry, entry_len) = unsafe { parse_entry(&buf[offset..]) };
              out.push(entry);
              offset += entry_len;
          }
      }

      Ok(out)
  }
  ```

- [ ] **Step 4: Run the tests and observe PASS.**
  ```
  cargo test -p scanner --test scan_dir
  ```
  Expected: `test scan_dir_returns_children ... ok`, `test scan_dir_errors_on_missing_path ... ok`, `2 passed`.

- [ ] **Step 5: Commit.**
  ```
  git add crates/scanner/src/lib.rs crates/scanner/tests/scan_dir.rs && git commit -m "feat(scanner): scan_dir opens dir fd and loops getattrlistbulk"
  ```

---

### Task scanner-5: `Excludes::defaults` — the project default exclusion list

**Files:**
- Modify: `crates/scanner/src/lib.rs` (add `impl Excludes` with `defaults`)

**Interfaces:**
- Consumes: the `Excludes` type from scanner-1.
- Produces:
  ```rust
  impl Excludes { pub fn defaults() -> Excludes; }
  ```

The Global Constraints fix the default list: prefixes `/System`, `/dev`, `/.Spotlight-V100`, `/.fseventsd`, `/private/var/folders`; bare name `.Trashes`.

- [ ] **Step 1: Write a failing test asserting the exact default contents.**
  Add to the inline `tests` module in `crates/scanner/src/lib.rs`.
  ```rust
  #[test]
  fn defaults_contains_spec_list() {
      let ex = Excludes::defaults();
      let prefixes: Vec<&str> = ex.prefixes.iter().map(|p| p.to_str().unwrap()).collect();
      assert_eq!(
          prefixes,
          vec![
              "/System",
              "/dev",
              "/.Spotlight-V100",
              "/.fseventsd",
              "/private/var/folders",
          ]
      );
      assert_eq!(ex.names, vec![".Trashes".to_string()]);
  }
  ```

- [ ] **Step 2: Run the test and observe the failure.**
  ```
  cargo test -p scanner defaults_contains_spec_list
  ```
  Expected: compile error `no function or associated item named \`defaults\` found for struct \`Excludes\``.

- [ ] **Step 3: Implement `Excludes::defaults` in `lib.rs`.**
  Add after the `Excludes` struct definition.
  ```rust
  impl Excludes {
      /// The project's default exclusion list (see Global Constraints): firmlink
      /// dedup (`/System`), device nodes (`/dev`), Spotlight/FSEvents metadata,
      /// and the per-user temp cache, plus the bare `.Trashes` name.
      pub fn defaults() -> Excludes {
          Excludes {
              prefixes: vec![
                  PathBuf::from("/System"),
                  PathBuf::from("/dev"),
                  PathBuf::from("/.Spotlight-V100"),
                  PathBuf::from("/.fseventsd"),
                  PathBuf::from("/private/var/folders"),
              ],
              names: vec![".Trashes".to_string()],
          }
      }
  }
  ```

- [ ] **Step 4: Run the test and observe PASS.**
  ```
  cargo test -p scanner defaults_contains_spec_list
  ```
  Expected: `test tests::defaults_contains_spec_list ... ok`, `1 passed`.

- [ ] **Step 5: Commit.**
  ```
  git add crates/scanner/src/lib.rs && git commit -m "feat(scanner): Excludes::defaults with spec default exclusion list"
  ```

---

### Task scanner-6: `Excludes::is_excluded` — prefix + basename matching

**Files:**
- Modify: `crates/scanner/src/lib.rs` (add `is_excluded` to `impl Excludes`)

**Interfaces:**
- Consumes: the `Excludes` type (scanner-1), `Excludes::defaults` (scanner-5) in tests.
- Produces:
  ```rust
  impl Excludes { pub fn is_excluded(&self, path: &std::path::Path, name: &str) -> bool; }
  ```

- [ ] **Step 1: Write failing tests covering prefix, basename, and non-match cases.**
  Add to the inline `tests` module in `crates/scanner/src/lib.rs`.
  ```rust
  #[test]
  fn is_excluded_matches_prefix() {
      let ex = Excludes::defaults();
      // The path itself equals a prefix.
      assert!(ex.is_excluded(Path::new("/System"), "System"));
      // A path strictly under a prefix.
      assert!(ex.is_excluded(Path::new("/System/Library"), "Library"));
      assert!(ex.is_excluded(Path::new("/private/var/folders/xx/zz"), "zz"));
  }

  #[test]
  fn is_excluded_matches_basename() {
      let ex = Excludes::defaults();
      // .Trashes anywhere is excluded by bare name.
      assert!(ex.is_excluded(Path::new("/Volumes/Foo/.Trashes"), ".Trashes"));
  }

  #[test]
  fn is_excluded_allows_normal_paths() {
      let ex = Excludes::defaults();
      assert!(!ex.is_excluded(Path::new("/Users/me/Documents"), "Documents"));
      // "/dev" is a prefix but "/developer" must NOT match it (component boundary).
      assert!(!ex.is_excluded(Path::new("/developer"), "developer"));
      // Empty excludes never match.
      let empty = Excludes::default();
      assert!(!empty.is_excluded(Path::new("/System"), "System"));
  }
  ```

- [ ] **Step 2: Run the tests and observe the failure.**
  ```
  cargo test -p scanner is_excluded
  ```
  Expected: compile error `no method named \`is_excluded\` found for struct \`Excludes\``.

- [ ] **Step 3: Implement `is_excluded`.**
  Add to the existing `impl Excludes` block. Prefix matching is component-aware via `Path::starts_with` (so `/dev` does not swallow `/developer`); basename matching compares the bare `name`.
  ```rust
      /// True if `path` (whose file name is `name`) should be skipped.
      ///
      /// A path is excluded when it equals or is nested under any configured
      /// prefix (compared on whole path components, so `/dev` does not match
      /// `/developer`), or when its bare file name equals a configured name.
      pub fn is_excluded(&self, path: &Path, name: &str) -> bool {
          if self.names.iter().any(|n| n == name) {
              return true;
          }
          self.prefixes.iter().any(|p| path.starts_with(p))
      }
  ```

- [ ] **Step 4: Run the tests and observe PASS.**
  ```
  cargo test -p scanner is_excluded
  ```
  Expected: `is_excluded_matches_prefix ... ok`, `is_excluded_matches_basename ... ok`, `is_excluded_allows_normal_paths ... ok`, `3 passed`.

- [ ] **Step 5: Commit.**
  ```
  git add crates/scanner/src/lib.rs && git commit -m "feat(scanner): Excludes::is_excluded prefix + basename matching"
  ```

---

### Task scanner-7: `full_scan` — parallel BFS feeding core::Index, honoring excludes and visited inodes

**Files:**
- Modify: `crates/scanner/src/lib.rs` (add `pub fn full_scan`)
- Test: `crates/scanner/tests/full_scan.rs` (Create)

**Interfaces:**
- Consumes:
  - From scanner-4: `pub fn scan_dir(path: &Path) -> io::Result<Vec<RawEntry>>`.
  - From scanner-6: `Excludes::is_excluded(&self, path: &Path, name: &str) -> bool`.
  - From `core` (Crate Interface Contracts, verbatim):
    ```rust
    pub fn core::Index::new() -> core::Index;
    pub fn core::Index::add_entry(&mut self, parent: Option<u32>, name: &str, is_dir: bool, size: u64, mtime: i64) -> u32;
    pub fn core::Index::dir_idx(&self, path: &std::path::Path) -> Option<u32>;
    pub fn core::Index::reconstruct_path(&self, idx: u32) -> std::path::PathBuf;
    ```
- Produces (public, used by `daemon`):
  ```rust
  pub fn full_scan(roots: &[std::path::PathBuf], excludes: &Excludes, index: &mut core::Index);
  ```

Design notes for the implementing engineer:
- `core::Index` is not `Sync` for concurrent mutation; the contract requires every entry land via `Index::add_entry` which takes `&mut self`. We therefore parallelize the *IO* (the `scan_dir` syscalls, which dominate runtime) across a worker pool, and funnel the resulting `RawEntry` batches back to a single thread that owns `&mut index` and performs `add_entry`. This keeps `Index` single-threaded while still overlapping syscalls. We use `std::thread` + channels only (no extra crates — `scanner` may only depend on `core` and `libc`).
- A work item is `(parent_idx, dir_path)`. The coordinator seeds the queue with the roots, dispatches dir paths to workers, receives each directory's children, inserts them into the index (recording the new index for any child dir), and enqueues child dirs. We track in-flight work with a counter so we know when the BFS is drained.
- Visited inodes (`(st_dev, st_ino)`) guard against firmlink double-counting: a directory already visited is skipped before we descend.

- [ ] **Step 1: Write a failing integration test that reconstructs all expected paths.**
  Create `crates/scanner/tests/full_scan.rs`. Build a small tree, run `full_scan` with one root and empty excludes, and assert every expected absolute path is reconstructible from the index (via `dir_idx` for dirs; via scanning all entries for files).
  ```rust
  use scanner::{full_scan, Excludes};
  use std::collections::BTreeSet;
  use std::fs;
  use std::io::Write;
  use std::path::PathBuf;

  /// Collect every reconstructed absolute path in the index (dirs and files).
  fn all_paths(index: &core::Index) -> BTreeSet<PathBuf> {
      (0..index.entries.len() as u32)
          .map(|i| index.reconstruct_path(i))
          .collect()
  }

  #[test]
  fn full_scan_reconstructs_tree() {
      let tmp = tempfile::tempdir().unwrap();
      let root = tmp.path().to_path_buf();

      fs::create_dir(root.join("a")).unwrap();
      fs::create_dir(root.join("a/b")).unwrap();
      let mut f = fs::File::create(root.join("a/file1.txt")).unwrap();
      f.write_all(b"xyz").unwrap();
      drop(f);
      fs::File::create(root.join("a/b/file2.txt")).unwrap();

      let mut index = core::Index::new();
      full_scan(&[root.clone()], &Excludes::default(), &mut index);

      let got = all_paths(&index);

      let expected: BTreeSet<PathBuf> = [
          root.clone(),
          root.join("a"),
          root.join("a/b"),
          root.join("a/file1.txt"),
          root.join("a/b/file2.txt"),
      ]
      .into_iter()
      .collect();

      assert_eq!(got, expected, "index paths mismatch");

      // Directories are resolvable via dir_idx.
      assert!(index.dir_idx(&root).is_some());
      assert!(index.dir_idx(&root.join("a/b")).is_some());
      // A file is not a directory in dir_map.
      assert!(index.dir_idx(&root.join("a/file1.txt")).is_none());
  }

  #[test]
  fn full_scan_honors_excludes() {
      let tmp = tempfile::tempdir().unwrap();
      let root = tmp.path().to_path_buf();
      fs::create_dir(root.join("keep")).unwrap();
      fs::create_dir(root.join("skip")).unwrap();
      fs::File::create(root.join("skip/secret.txt")).unwrap();

      let excludes = Excludes {
          prefixes: vec![root.join("skip")],
          names: vec![],
      };

      let mut index = core::Index::new();
      full_scan(&[root.clone()], &excludes, &mut index);

      let paths: BTreeSet<PathBuf> =
          (0..index.entries.len() as u32).map(|i| index.reconstruct_path(i)).collect();

      assert!(paths.contains(&root.join("keep")));
      assert!(!paths.iter().any(|p| p.starts_with(root.join("skip"))));
  }
  ```

- [ ] **Step 2: Run the tests and observe the failure.**
  ```
  cargo test -p scanner --test full_scan
  ```
  Expected: compile error `cannot find function \`full_scan\` in crate \`scanner\``.

- [ ] **Step 3: Implement `full_scan` in `lib.rs`.**
  Add to `crates/scanner/src/lib.rs`. This uses a fixed worker pool that runs `scan_dir` in parallel and a single coordinator thread (the calling thread) that owns the index. `stat(2)` provides `(st_dev, st_ino)` for the visited-inode guard.
  ```rust
  use std::collections::HashSet;
  use std::sync::mpsc::{channel, Sender};
  use std::thread;

  /// Result of scanning one directory, returned by a worker to the coordinator.
  struct DirResult {
      parent_idx: u32,
      dir_path: PathBuf,
      children: io::Result<Vec<RawEntry>>,
  }

  /// `(st_dev, st_ino)` identity used to dedup firmlinked directories.
  fn dir_inode(path: &Path) -> Option<(u64, u64)> {
      let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
      // SAFETY: stat_buf is zeroed POD; c_path is a valid C string. stat() returns
      // -1 on error, in which case we return None and skip the inode check.
      let mut stat_buf: libc::stat = unsafe { std::mem::zeroed() };
      let rc = unsafe { libc::stat(c_path.as_ptr(), &mut stat_buf as *mut libc::stat) };
      if rc != 0 {
          return None;
      }
      Some((stat_buf.st_dev as u64, stat_buf.st_ino as u64))
  }

  /// Parallel recursive walk of `roots`, honoring `excludes`, feeding every
  /// discovered entry into `index` via Index::add_entry. Tracks visited inodes
  /// internally to avoid firmlink double-counting.
  pub fn full_scan(roots: &[PathBuf], excludes: &Excludes, index: &mut core::Index) {
      // Channels: coordinator -> workers (dir jobs), workers -> coordinator (results).
      let (job_tx, job_rx) = channel::<(u32, PathBuf)>();
      let job_rx = std::sync::Arc::new(std::sync::Mutex::new(job_rx));
      let (res_tx, res_rx) = channel::<DirResult>();

      let worker_count = thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
      let mut handles = Vec::with_capacity(worker_count);
      for _ in 0..worker_count {
          let job_rx = std::sync::Arc::clone(&job_rx);
          let res_tx = res_tx.clone();
          handles.push(thread::spawn(move || {
              loop {
                  // Pull one job under the lock, then release before scanning.
                  let job = {
                      let guard = job_rx.lock().unwrap();
                      guard.recv()
                  };
                  let (parent_idx, dir_path) = match job {
                      Ok(j) => j,
                      Err(_) => break, // job_tx dropped: shut down
                  };
                  let children = scan_dir(&dir_path);
                  if res_tx
                      .send(DirResult { parent_idx, dir_path, children })
                      .is_err()
                  {
                      break; // coordinator gone
                  }
              }
          }));
      }
      // Coordinator does not send results; drop its copy so workers can observe
      // disconnect only via job_tx (handled below).
      drop(res_tx);

      let mut visited: HashSet<(u64, u64)> = HashSet::new();
      let mut inflight: usize = 0;

      // Seed roots: insert the root dir entry (parent = None) and enqueue it.
      for root in roots {
          let name = root
              .file_name()
              .map(|s| s.to_string_lossy().into_owned())
              .unwrap_or_else(|| root.to_string_lossy().into_owned());
          if let Some(id) = dir_inode(root) {
              if !visited.insert(id) {
                  continue; // already visited via a firmlink
              }
          }
          let (sec, _size) = root_meta(root);
          let root_idx = index.add_entry(None, &name, true, 0, sec);
          if job_tx.send((root_idx, root.clone())).is_ok() {
              inflight += 1;
          }
      }

      // Drain: for every dispatched dir we expect exactly one DirResult.
      while inflight > 0 {
          let DirResult { parent_idx, dir_path, children } = match res_rx.recv() {
              Ok(r) => r,
              Err(_) => break,
          };
          inflight -= 1;

          let children = match children {
              Ok(c) => c,
              Err(_) => continue, // unreadable dir (e.g. no Full Disk Access): skip
          };

          for child in children {
              let child_path = dir_path.join(&child.name);
              if excludes.is_excluded(&child_path, &child.name) {
                  continue;
              }
              let child_idx = index.add_entry(
                  Some(parent_idx),
                  &child.name,
                  child.is_dir,
                  child.size,
                  child.mtime,
              );
              if child.is_dir {
                  if let Some(id) = dir_inode(&child_path) {
                      if !visited.insert(id) {
                          continue; // firmlink dup: indexed but not descended
                      }
                  }
                  if job_tx.send((child_idx, child_path)).is_ok() {
                      inflight += 1;
                  }
              }
          }
      }

      // No more jobs: dropping job_tx lets every worker's recv() return Err.
      drop(job_tx);
      for h in handles {
          let _ = h.join();
      }
  }

  /// Fetch a root directory's mtime seconds (size is meaningless for dirs -> 0).
  fn root_meta(path: &Path) -> (i64, u64) {
      let c_path = match CString::new(path.as_os_str().as_bytes()) {
          Ok(c) => c,
          Err(_) => return (0, 0),
      };
      // SAFETY: stat_buf is zeroed POD; c_path is a valid C string. On error we
      // fall back to (0, 0).
      let mut stat_buf: libc::stat = unsafe { std::mem::zeroed() };
      let rc = unsafe { libc::stat(c_path.as_ptr(), &mut stat_buf as *mut libc::stat) };
      if rc != 0 {
          return (0, 0);
      }
      (stat_buf.st_mtime as i64, 0)
  }
  ```
  Note: the `Sender<(u32, PathBuf)>` type is referenced implicitly via `job_tx`; the `use ... Sender` import above is part of this step's added imports. Keep it — it documents the channel's element type for the reviewer even though inference would suffice.

- [ ] **Step 4: Run the tests and observe PASS.**
  ```
  cargo test -p scanner --test full_scan
  ```
  Expected: `test full_scan_reconstructs_tree ... ok`, `test full_scan_honors_excludes ... ok`, `2 passed`.

- [ ] **Step 5: Run the full scanner test suite to confirm nothing regressed.**
  ```
  cargo test -p scanner
  ```
  Expected: all tests across `lib`, `tests/scan_dir.rs`, `tests/full_scan.rs` pass; final line `test result: ok` for each binary, `0 failed` overall.

- [ ] **Step 6: Commit.**
  ```
  git add crates/scanner/src/lib.rs crates/scanner/tests/full_scan.rs && git commit -m "feat(scanner): parallel BFS full_scan feeding core::Index with excludes + inode dedup"
  ```

---

### Task scanner-8: Remove the now-unused `Sender` import warning gate (cleanup)

**Files:**
- Modify: `crates/scanner/src/lib.rs`

**Interfaces:**
- Consumes: nothing.
- Produces: nothing (warning hygiene only).

If `cargo test -p scanner` emits an `unused import: Sender` warning from scanner-7's imports, this task removes it so the crate builds warning-clean (frequent-commits + clean-tree discipline). If no warning appeared, this task is a no-op and may be skipped — but verify explicitly.

- [ ] **Step 1: Build and inspect warnings.**
  ```
  cargo build -p scanner 2>&1 | grep -i warning
  ```
  Expected: either no output (skip the rest of this task and record that), or `warning: unused import: \`Sender\``.

- [ ] **Step 2: If a warning was reported, drop the unused name from the import.**
  Change the scanner-7 import line in `crates/scanner/src/lib.rs` from:
  ```rust
  use std::sync::mpsc::{channel, Sender};
  ```
  to:
  ```rust
  use std::sync::mpsc::channel;
  ```

- [ ] **Step 3: Confirm a warning-clean build.**
  ```
  cargo build -p scanner 2>&1 | grep -i warning
  ```
  Expected: no output.

- [ ] **Step 4: Re-run the suite to confirm still green.**
  ```
  cargo test -p scanner
  ```
  Expected: all tests pass, `0 failed`.

- [ ] **Step 5: Commit (only if a change was made).**
  ```
  git add crates/scanner/src/lib.rs && git commit -m "chore(scanner): drop unused Sender import for warning-clean build"
  ```

---

## Snapshot persistence (crates/persist)

This crate turns an in-memory `core::Index` plus the watcher's resume point (`last_event_id`) into a stable on-disk file and back again, using `bincode` for the body and `serde` derives for the wire format. It owns three public items only — `Snapshot`, `save`, `load` — exactly as fixed in the Crate Interface Contracts.

Two design facts drive every task below; read them before starting:

1. **`core::Index::dir_map` is a *private* field.** A crate outside `core` (which `persist` is) cannot read or write it. Therefore `persist` *cannot* construct an `Index` from raw parts on its own, and *cannot* read the dir map out of an `Index` on its own. The contracts give `persist` a dependency on `core` precisely so `core` can hand it the two bridge methods it needs. Because those bridge methods exist *only* to serve persistence, this plan authors them here, as `persist-1`, editing `crates/core/src/lib.rs`. They are additive `pub` methods on the already-contracted `Index` type — they do not change any contracted signature, they only expose the snapshot round-trip surface that the `Snapshot` DTO in the contract already implies (the contract literally says "load() rebuilds the HashMap from it"). Every later persist task consumes these two methods; no later task touches `core` again.

2. **`bincode` 1.x is *not* self-describing and does not encode `HashMap` iteration order.** That is the documented reason the `Snapshot` DTO stores `dir_map` as a `Vec<(PathBuf, u32)>` rather than a `HashMap`: a `Vec` has a deterministic, reproducible byte layout. `save` flattens the map into a sorted `Vec`; `load` rebuilds the `HashMap`. Sorting on save is what makes the on-disk bytes a pure function of index contents, which is what lets `persist-5` assert byte-for-byte stability.

The snapshot file lives at `~/Library/Application Support/mac-everything/snapshot.bin`. A path helper (`persist-2`) computes that location from `$HOME`; production callers (the `daemon` crate) use it, while every test in this crate injects a `tempfile::TempDir` path so tests never touch the real support directory.

Crate manifest dependencies (set up in `persist-1`): `core` (path dep, the workspace member), `bincode = "1.3"`, `serde = { version = "1.0", features = ["derive"] }`. Dev-dependencies: `tempfile = "3"`. No other dependency edge is permitted by the Global Constraints.

The development order is: bridge methods on `core` → path helper → DTO + `save` → `load` happy path → `load` absent-file and corrupt-file paths → the full round-trip equivalence test that ties search results and `last_event_id` together. Each task is its own red→green→commit cycle.

---

### Task persist-1: Add snapshot bridge methods to `core::Index` (persist skeleton already exists from workspace-2)

`persist` cannot reach `Index::dir_map` (private). This task adds the two additive `pub` methods on `core::Index` that the snapshot DTO needs: `dir_map_pairs()` to export, and `from_snapshot_parts(..)` to import. These are the only edits this crate makes to `core`. The `persist` crate's manifest, empty `lib.rs`, and workspace registration were already created by workspace-2, so this task only verifies they exist before adding the bridge methods.

**Files:**
- Modify: `crates/core/src/lib.rs` (add two `pub` methods to `impl Index`; add inline `#[cfg(test)]` tests for them)
- Test: inline `#[cfg(test)]` module in `crates/core/src/lib.rs`

**Interfaces:**

Consumes (from the `core` contract, verbatim — these already exist before this task):
```rust
pub struct Entry { /* name_offset:u32, name_len:u16, parent_idx:u32, flags:u8, size:u64, mtime:i64 */ }
pub struct Index {
    pub entries:    Vec<Entry>,
    pub name_arena: Vec<u8>,
    // dir_map: HashMap<PathBuf, u32>  (private)
}
impl Index {
    pub fn new() -> Index;
    pub fn search(&self, query: &str, mode: Mode, case_sensitive: bool, limit: usize) -> Vec<PathBuf>;
    pub fn dir_idx(&self, path: &Path) -> Option<u32>;
}
```

Produces (new `pub` surface on `core::Index`, consumed by every later persist task):
```rust
impl Index {
    /// Export the directory map as an owned Vec of (reconstructed-path, idx)
    /// pairs. Order is unspecified; persist::save sorts it for byte stability.
    pub fn dir_map_pairs(&self) -> Vec<(std::path::PathBuf, u32)>;

    /// Reconstruct an Index from its three serializable parts. The dir_map
    /// HashMap is rebuilt from `dir_map`. No validation beyond inserting the
    /// pairs; the caller (persist::load) is responsible for having read a
    /// well-formed snapshot.
    pub fn from_snapshot_parts(
        entries: Vec<Entry>,
        name_arena: Vec<u8>,
        dir_map: Vec<(std::path::PathBuf, u32)>,
    ) -> Index;
}
```

Steps:

- [ ] **Step 1: Verify the `persist` skeleton exists (do NOT recreate its manifest).** Workspace-2 already created `crates/persist/Cargo.toml` (`core = { path = "../core" }`, `bincode.workspace = true`, `serde.workspace = true`, and `tempfile.workspace = true` under `[dev-dependencies]`), the empty `crates/persist/src/lib.rs`, and registered `"crates/persist"` in the workspace members. Confirm:
```
test -f crates/persist/Cargo.toml && cargo build -p persist -q && echo OK
```
Expected: prints `OK` (an empty lib always compiles). Do not edit the manifest or workspace `members` in this task — `persist`'s dependencies are already wired by workspace-2. This task only adds the two bridge methods to `core::Index`.

- [ ] **Step 2: Write a failing test for the bridge methods in `core`.** In `crates/core/src/lib.rs`, inside (or appended to) the existing `#[cfg(test)] mod tests`, add:
```rust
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
```

- [ ] **Step 3: Run the new test and observe the EXACT failure.** Run:
```
cargo test -p core snapshot_parts_round_trip_through_index
```
Expected: a *compile* failure, not an assertion failure — `error[E0599]: no method named `dir_map_pairs` found for struct `Index`` and `error[E0599]: no function or associated item named `from_snapshot_parts``. This confirms the methods do not yet exist.

- [ ] **Step 4: Implement the two bridge methods.** In `crates/core/src/lib.rs`, inside `impl Index`, add:
```rust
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
```

- [ ] **Step 5: Run the test and observe PASS.** Run:
```
cargo test -p core snapshot_parts_round_trip_through_index
```
Expected: `test tests::snapshot_parts_round_trip_through_index ... ok`, `test result: ok. 1 passed`.

- [ ] **Step 6: Confirm the whole `core` test suite is still green.** Run:
```
cargo test -p core
```
Expected: `test result: ok` with the new test included and zero failures. This guards against the additive methods breaking an existing `core` test.

- [ ] **Step 7: Commit.** Only `core`'s `lib.rs` changed — the `persist` manifest/skeleton are owned by workspace-2.
```
git add crates/core/src/lib.rs && git commit -m "feat(core): add Index snapshot bridge methods"
```

---

### Task persist-2: Snapshot path helper

The production snapshot location is `~/Library/Application Support/mac-everything/snapshot.bin`. This task adds a pure helper that derives that path from `$HOME` and ensures the parent directory exists. Tests inject a `TempDir` everywhere else, so this helper is the *only* code that knows the real production path.

**Files:**
- Modify: `crates/persist/src/lib.rs` (add `mod paths` with `default_snapshot_path` + `ensure_parent_dir`)
- Test: inline `#[cfg(test)]` module in `crates/persist/src/lib.rs`

**Interfaces:**

Consumes: nothing from other crates (uses only `std`).

Produces:
```rust
/// Absolute path to the production snapshot file:
/// `$HOME/Library/Application Support/mac-everything/snapshot.bin`.
/// Errors only if `$HOME` is unset.
pub fn default_snapshot_path() -> std::io::Result<std::path::PathBuf>;

/// Create the parent directory of `path` (recursively) if it does not exist.
/// No-op if it already exists. Used by save() before writing.
pub fn ensure_parent_dir(path: &std::path::Path) -> std::io::Result<()>;
```

Steps:

- [ ] **Step 1: Write a failing test for `default_snapshot_path`.** In `crates/persist/src/lib.rs`, add a `#[cfg(test)] mod tests` block (or extend it). The two assertions are the load-bearing checks: a stable trailing suffix (the absolute prefix varies per machine/CI user, so we only assert the tail) and absoluteness.
```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_snapshot_path_ends_with_expected_suffix() {
        let p = default_snapshot_path().expect("HOME should be set in test env");
        assert!(
            p.to_string_lossy()
                .ends_with("Library/Application Support/mac-everything/snapshot.bin"),
            "unexpected snapshot path: {}",
            p.display()
        );
        assert!(p.is_absolute(), "snapshot path must be absolute: {}", p.display());
    }
}
```

- [ ] **Step 2: Run the test and observe the EXACT failure.** Run:
```
cargo test -p persist default_snapshot_path_ends_with_expected_suffix
```
Expected: compile failure `error[E0425]: cannot find function `default_snapshot_path` in this scope`. This confirms the helper is missing.

- [ ] **Step 3: Implement the path helper.** At the top of `crates/persist/src/lib.rs` (above the `#[cfg(test)]` block), add:
```rust
use std::io;
use std::path::{Path, PathBuf};

/// Absolute path to the production snapshot file:
/// `$HOME/Library/Application Support/mac-everything/snapshot.bin`.
/// Errors only if `$HOME` is unset.
pub fn default_snapshot_path() -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "HOME environment variable is not set")
    })?;
    let mut p = PathBuf::from(home);
    p.push("Library");
    p.push("Application Support");
    p.push("mac-everything");
    p.push("snapshot.bin");
    Ok(p)
}

/// Create the parent directory of `path` (recursively) if it does not exist.
/// No-op if it already exists. Used by save() before writing.
pub fn ensure_parent_dir(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}
```

- [ ] **Step 4: Run the test and observe PASS.** Run:
```
cargo test -p persist default_snapshot_path_ends_with_expected_suffix
```
Expected: `test tests::default_snapshot_path_ends_with_expected_suffix ... ok`, `1 passed`.

- [ ] **Step 5: Write a failing test for `ensure_parent_dir`.** Add to the `tests` module:
```rust
    #[test]
    fn ensure_parent_dir_creates_missing_directories() {
        let tmp = tempfile::TempDir::new().expect("create tempdir");
        let nested = tmp.path().join("a").join("b").join("snapshot.bin");
        assert!(!nested.parent().unwrap().exists(), "precondition: dir absent");
        ensure_parent_dir(&nested).expect("should create parent dirs");
        assert!(nested.parent().unwrap().is_dir(), "parent dir must now exist");
        // Idempotent: a second call must not error.
        ensure_parent_dir(&nested).expect("second call should be a no-op");
    }
```

- [ ] **Step 6: Run the test and observe PASS (already-implemented helper).** Run:
```
cargo test -p persist ensure_parent_dir_creates_missing_directories
```
Expected: `ok. 1 passed`. (We implemented `ensure_parent_dir` alongside `default_snapshot_path` in Step 3 because `save` needs both and they share the same module; this test confirms the behavior.)

- [ ] **Step 7: Commit.** Run:
```
git add crates/persist/src/lib.rs && git commit -m "feat(persist): add snapshot path helper and parent-dir creation"
```

---

### Task persist-3: `Snapshot` DTO and `save`

Define the contracted `Snapshot` DTO and the `save` function: flatten an `Index` into a `Snapshot`, bincode-encode it, and write it atomically (temp file in the same directory, then rename) so a crash mid-write never leaves a torn snapshot.

**Files:**
- Modify: `crates/persist/src/lib.rs` (add `Snapshot`, `save`, and an internal `snapshot_from_index` helper)
- Test: inline `#[cfg(test)]` module in `crates/persist/src/lib.rs`

**Interfaces:**

Consumes:
```rust
// from core (existing contract + persist-1):
use core::{Entry, Index, Mode};
impl Index {
    pub fn dir_map_pairs(&self) -> Vec<(std::path::PathBuf, u32)>;
}
// Index public fields: pub entries: Vec<Entry>, pub name_arena: Vec<u8>
```

Produces:
```rust
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    pub entries:       Vec<core::Entry>,
    pub name_arena:    Vec<u8>,
    pub dir_map:       Vec<(std::path::PathBuf, u32)>,
    pub last_event_id: u64,
}

/// Serialize `index` + `last_event_id` to `path` via bincode, written
/// atomically (temp file then rename).
pub fn save(index: &core::Index, last_event_id: u64, path: &std::path::Path) -> std::io::Result<()>;
```

Steps:

- [ ] **Step 1: Write a failing test that `save` writes a non-empty file.** Add to the `tests` module:
```rust
    #[test]
    fn save_writes_a_nonempty_file() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path = tmp.path().join("snapshot.bin");

        let mut idx = core::Index::new();
        let root = idx.add_entry(None, "a", true, 0, 100);
        idx.add_entry(Some(root), "b", false, 7, 200);

        save(&idx, 42, &path).expect("save must succeed");

        let meta = std::fs::metadata(&path).expect("file must exist after save");
        assert!(meta.len() > 0, "snapshot file must be non-empty");
        // No temp file must be left behind.
        let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "snapshot.bin")
            .collect();
        assert!(leftovers.is_empty(), "unexpected leftover files: {:?}", leftovers);
    }
```

- [ ] **Step 2: Run the test and observe the EXACT failure.** Run:
```
cargo test -p persist save_writes_a_nonempty_file
```
Expected: compile failure `error[E0425]: cannot find function `save` in this scope`. Confirms `save` is missing.

- [ ] **Step 3: Add the `Snapshot` DTO and the `snapshot_from_index` helper.** In `crates/persist/src/lib.rs`, below the path helpers, add:
```rust
use serde::{Deserialize, Serialize};

/// Serializable snapshot of an Index plus the watcher resume point.
/// `dir_map` is serialized as a flat Vec of (path, idx) pairs (HashMap is not
/// order-stable for bincode); load() rebuilds the HashMap from it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub entries:       Vec<core::Entry>,
    pub name_arena:    Vec<u8>,
    pub dir_map:       Vec<(PathBuf, u32)>,
    pub last_event_id: u64,
}

/// Build a Snapshot from an Index, sorting the dir_map pairs by path so the
/// encoded bytes are a deterministic function of index contents (bincode does
/// not impose any order, and HashMap iteration order is nondeterministic).
fn snapshot_from_index(index: &core::Index, last_event_id: u64) -> Snapshot {
    let mut dir_map = index.dir_map_pairs();
    dir_map.sort_by(|a, b| a.0.cmp(&b.0));
    Snapshot {
        entries: index.entries.clone(),
        name_arena: index.name_arena.clone(),
        dir_map,
        last_event_id,
    }
}
```

- [ ] **Step 4: Implement `save` with atomic write-temp-then-rename.** Add below the helper:
```rust
/// Serialize `index` + `last_event_id` to `path` via bincode, written
/// atomically: encode to a uniquely-named temp file in the same directory,
/// fsync it, then rename over `path`. rename(2) within one directory is atomic
/// on APFS, so a reader never observes a partially written snapshot.
pub fn save(index: &core::Index, last_event_id: u64, path: &Path) -> io::Result<()> {
    ensure_parent_dir(path)?;

    let snapshot = snapshot_from_index(index, last_event_id);
    let bytes = bincode::serialize(&snapshot)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    // Temp file in the SAME directory as `path` so the final rename stays on
    // one filesystem (cross-device rename would fail). Name is derived from the
    // process id to avoid clobbering a concurrent save.
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "snapshot.bin".to_string());
    let tmp_path = parent.join(format!(".{}.tmp.{}", file_name, std::process::id()));

    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
    } // file closed here

    // Atomic replace. On error, best-effort remove the temp file.
    if let Err(e) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}
```

- [ ] **Step 5: Run the test and observe PASS.** Run:
```
cargo test -p persist save_writes_a_nonempty_file
```
Expected: `test tests::save_writes_a_nonempty_file ... ok`, `1 passed`. The leftover-files assertion confirms the temp file was renamed away, not left behind.

- [ ] **Step 6: Write a failing test that `save` overwrites an existing snapshot.** Add to the `tests` module:
```rust
    #[test]
    fn save_overwrites_existing_snapshot() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path = tmp.path().join("snapshot.bin");

        let mut a = core::Index::new();
        a.add_entry(None, "first", true, 0, 1);
        save(&a, 1, &path).expect("first save");
        let first_len = std::fs::metadata(&path).unwrap().len();

        let mut b = core::Index::new();
        let r = b.add_entry(None, "second", true, 0, 2);
        b.add_entry(Some(r), "child", false, 99, 3);
        save(&b, 2, &path).expect("second save");
        let second_len = std::fs::metadata(&path).unwrap().len();

        // The second index is larger, so the file must have grown; more
        // importantly, the file must reflect the second save, which we verify
        // structurally by decoding (load is tested in persist-4; here we just
        // assert the file changed and only one file exists).
        assert_ne!(first_len, second_len, "file content should reflect the new index");
        let count = std::fs::read_dir(tmp.path()).unwrap().count();
        assert_eq!(count, 1, "only the final snapshot file should remain");
    }
```

- [ ] **Step 7: Run the test and observe PASS.** Run:
```
cargo test -p persist save_overwrites_existing_snapshot
```
Expected: `ok. 1 passed`. (`save` already supports overwrite because `rename` replaces the destination.)

- [ ] **Step 8: Commit.** Run:
```
git add crates/persist/src/lib.rs && git commit -m "feat(persist): add Snapshot DTO and atomic save"
```

---

### Task persist-4: `load` — happy path

Implement `load` for the success case: read the file, bincode-decode a `Snapshot`, rebuild a `core::Index` via `from_snapshot_parts`, and return `Ok(Some((index, last_event_id)))`. This task only proves a saved snapshot decodes; the absent/corrupt branches are `persist-5`, and full search-equivalence is `persist-6`.

**Files:**
- Modify: `crates/persist/src/lib.rs` (add `load`)
- Test: inline `#[cfg(test)]` module in `crates/persist/src/lib.rs`

**Interfaces:**

Consumes:
```rust
// from persist-1:
impl core::Index {
    pub fn from_snapshot_parts(
        entries: Vec<core::Entry>,
        name_arena: Vec<u8>,
        dir_map: Vec<(std::path::PathBuf, u32)>,
    ) -> core::Index;
}
// from persist-3:
pub struct Snapshot { /* entries, name_arena, dir_map, last_event_id */ }
pub fn save(index: &core::Index, last_event_id: u64, path: &std::path::Path) -> std::io::Result<()>;
```

Produces:
```rust
/// Load a snapshot. Returns Ok(Some((index, last_event_id))) on success,
/// Ok(None) if the file is absent, Err(_) on IO or decode failure.
pub fn load(path: &std::path::Path) -> std::io::Result<Option<(core::Index, u64)>>;
```

Steps:

- [ ] **Step 1: Write a failing test: save then load returns the same `last_event_id` and entry count.** Add to the `tests` module:
```rust
    #[test]
    fn load_returns_saved_snapshot() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path = tmp.path().join("snapshot.bin");

        let mut idx = core::Index::new();
        let root = idx.add_entry(None, "a", true, 0, 100);
        idx.add_entry(Some(root), "b", false, 7, 200);
        let saved_entry_count = idx.entries.len();

        save(&idx, 123_456_789, &path).expect("save");

        let loaded = load(&path).expect("load must not error");
        let (loaded_idx, last_event_id) =
            loaded.expect("load must return Some for an existing snapshot");

        assert_eq!(last_event_id, 123_456_789, "last_event_id must round-trip");
        assert_eq!(
            loaded_idx.entries.len(),
            saved_entry_count,
            "entry count must round-trip"
        );
        assert_eq!(
            loaded_idx.name_arena, idx.name_arena,
            "name_arena bytes must round-trip"
        );
    }
```

- [ ] **Step 2: Run the test and observe the EXACT failure.** Run:
```
cargo test -p persist load_returns_saved_snapshot
```
Expected: compile failure `error[E0425]: cannot find function `load` in this scope`. Confirms `load` is missing.

- [ ] **Step 3: Implement `load` (happy + absent + error all in one function, but only the happy path is exercised here).** Add to `crates/persist/src/lib.rs`:
```rust
/// Load a snapshot. Returns:
///   Ok(Some((index, last_event_id))) on success,
///   Ok(None) if the file is absent,
///   Err(_) on IO or decode failure (corrupt snapshot).
/// The daemon treats both None and Err as "fall back to full scan".
pub fn load(path: &Path) -> io::Result<Option<(core::Index, u64)>> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };

    let snapshot: Snapshot = bincode::deserialize(&bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let index = core::Index::from_snapshot_parts(
        snapshot.entries,
        snapshot.name_arena,
        snapshot.dir_map,
    );
    Ok(Some((index, snapshot.last_event_id)))
}
```

- [ ] **Step 4: Run the test and observe PASS.** Run:
```
cargo test -p persist load_returns_saved_snapshot
```
Expected: `test tests::load_returns_saved_snapshot ... ok`, `1 passed`.

- [ ] **Step 5: Write a failing test that `dir_map` round-trips (dir resolution survives load).** Add to the `tests` module:
```rust
    #[test]
    fn load_preserves_dir_map_resolution() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path = tmp.path().join("snapshot.bin");

        let mut idx = core::Index::new();
        let root = idx.add_entry(None, "a", true, 0, 100);
        let sub = idx.add_entry(Some(root), "sub", true, 0, 150);
        idx.add_entry(Some(sub), "leaf", false, 1, 200);

        // Capture the reconstructed dir paths before save.
        let pairs = idx.dir_map_pairs(); // (path, idx) for "a" and "a/sub"
        save(&idx, 0, &path).expect("save");

        let (loaded_idx, _) = load(&path).expect("load").expect("some");

        // Every directory path must still resolve to the same index.
        for (dir_path, dir_idx) in &pairs {
            assert_eq!(
                loaded_idx.dir_idx(dir_path),
                Some(*dir_idx),
                "dir {:?} must resolve to {} after load",
                dir_path,
                dir_idx
            );
        }
    }
```

- [ ] **Step 6: Run the test and observe PASS.** Run:
```
cargo test -p persist load_preserves_dir_map_resolution
```
Expected: `ok. 1 passed`. This confirms `from_snapshot_parts` rebuilt the `HashMap` correctly and that sorting in `save` did not lose any pair.

- [ ] **Step 7: Commit.** Run:
```
git add crates/persist/src/lib.rs && git commit -m "feat(persist): add load happy path with dir_map round-trip"
```

---

### Task persist-5: `load` — absent file, corrupt file, and byte stability

Lock down the two fallback branches the daemon relies on: a missing file yields `Ok(None)`, and a corrupt/truncated file yields `Err(_)` (never a panic, never a wrong `Index`). Also assert that `save` is byte-stable for identical input — the property that justified sorting `dir_map`.

**Files:**
- Modify: `crates/persist/src/lib.rs` (tests only; no production change expected — `load` already handles these branches)
- Test: inline `#[cfg(test)]` module in `crates/persist/src/lib.rs`

**Interfaces:**

Consumes:
```rust
pub fn save(index: &core::Index, last_event_id: u64, path: &std::path::Path) -> std::io::Result<()>;
pub fn load(path: &std::path::Path) -> std::io::Result<Option<(core::Index, u64)>>;
```

Produces: no new public surface (hardening + property tests).

Steps:

- [ ] **Step 1: Write a failing-or-passing test for absent file → `Ok(None)`.** Add to the `tests` module:
```rust
    #[test]
    fn load_missing_file_returns_ok_none() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path = tmp.path().join("does-not-exist.bin");
        let result = load(&path).expect("missing file must not be an Err");
        assert!(result.is_none(), "missing file must yield Ok(None)");
    }
```

- [ ] **Step 2: Run the test and observe PASS.** Run:
```
cargo test -p persist load_missing_file_returns_ok_none
```
Expected: `ok. 1 passed`. (`load` already maps `NotFound` to `Ok(None)`; this test pins that contract so a future refactor can't regress it.)

- [ ] **Step 3: Write a test for a corrupt file → `Err(_)`.** Add to the `tests` module:
```rust
    #[test]
    fn load_corrupt_file_returns_err() {
        use std::io::Write;
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path = tmp.path().join("snapshot.bin");

        // Write garbage that is not a valid bincode-encoded Snapshot.
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(b"this is not a bincode snapshot \x00\x01\x02\xff").unwrap();
        f.sync_all().unwrap();
        drop(f);

        let result = load(&path);
        assert!(
            result.is_err(),
            "corrupt snapshot must be Err so the daemon falls back to full scan; got {:?}",
            result.map(|o| o.map(|(_, id)| id))
        );
    }
```

- [ ] **Step 4: Run the test and observe PASS.** Run:
```
cargo test -p persist load_corrupt_file_returns_err
```
Expected: `ok. 1 passed`. The garbage bytes fail bincode decode, which `load` maps to `io::Error(InvalidData)`.

- [ ] **Step 5: Write a test for a truncated valid snapshot → `Err(_)`.** A file that *starts* like a valid snapshot but is cut short must also fail rather than silently returning a partial index. Add to the `tests` module:
```rust
    #[test]
    fn load_truncated_file_returns_err() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path = tmp.path().join("snapshot.bin");

        let mut idx = core::Index::new();
        let root = idx.add_entry(None, "a", true, 0, 100);
        idx.add_entry(Some(root), "b", false, 7, 200);
        save(&idx, 7, &path).expect("save");

        // Truncate to half the bytes to simulate a partial write / disk error.
        let full = std::fs::read(&path).unwrap();
        assert!(full.len() > 2, "need a non-trivial file to truncate");
        std::fs::write(&path, &full[..full.len() / 2]).unwrap();

        let result = load(&path);
        assert!(
            result.is_err(),
            "truncated snapshot must be Err; got {:?}",
            result.map(|o| o.map(|(_, id)| id))
        );
    }
```

- [ ] **Step 6: Run the test and observe PASS.** Run:
```
cargo test -p persist load_truncated_file_returns_err
```
Expected: `ok. 1 passed`. bincode reaches EOF mid-struct and returns a decode error, which `load` maps to `Err`.

- [ ] **Step 7: Write a byte-stability property test.** Saving the *same* index+id twice must produce identical bytes (this is why `save` sorts `dir_map`). Add to the `tests` module:
```rust
    #[test]
    fn save_is_byte_stable_for_identical_input() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path_a = tmp.path().join("a.bin");
        let path_b = tmp.path().join("b.bin");

        // Build an index with several directories so dir_map has multiple
        // pairs (this is where HashMap order would otherwise leak in).
        let mut idx = core::Index::new();
        let root = idx.add_entry(None, "root", true, 0, 1);
        let d1 = idx.add_entry(Some(root), "alpha", true, 0, 2);
        let d2 = idx.add_entry(Some(root), "beta", true, 0, 3);
        let _d3 = idx.add_entry(Some(root), "gamma", true, 0, 4);
        idx.add_entry(Some(d1), "f1", false, 10, 5);
        idx.add_entry(Some(d2), "f2", false, 20, 6);

        save(&idx, 99, &path_a).expect("save a");
        save(&idx, 99, &path_b).expect("save b");

        let bytes_a = std::fs::read(&path_a).unwrap();
        let bytes_b = std::fs::read(&path_b).unwrap();
        assert_eq!(
            bytes_a, bytes_b,
            "two saves of the same index must produce byte-identical snapshots"
        );
    }
```

- [ ] **Step 8: Run the test and observe PASS.** Run:
```
cargo test -p persist save_is_byte_stable_for_identical_input
```
Expected: `ok. 1 passed`. If this fails, `save` is not sorting `dir_map` — re-check `snapshot_from_index` in `persist-3`.

- [ ] **Step 9: Commit.** Run:
```
git add crates/persist/src/lib.rs && git commit -m "test(persist): cover absent/corrupt/truncated load and save byte-stability"
```

---

### Task persist-6: Full round-trip equivalence (search results + last_event_id)

The integration-level acceptance test demanded by the spec: build a non-trivial `Index`, `save` it, `load` it back, and assert the reconstructed `Index` yields *identical search results* (substr and glob, case-sensitive and insensitive) and the *identical* `last_event_id`. This is the single test a reviewer reads to trust the crate. It lives in `crates/persist/tests/` as a black-box integration test (it only touches the public API), distinguishing it from the white-box unit tests in `lib.rs`.

**Files:**
- Create: `crates/persist/tests/round_trip.rs`

**Interfaces:**

Consumes (public API only):
```rust
// core:
use core::{Index, Mode};
impl Index {
    pub fn new() -> Index;
    pub fn add_entry(&mut self, parent: Option<u32>, name: &str, is_dir: bool, size: u64, mtime: i64) -> u32;
    pub fn search(&self, query: &str, mode: Mode, case_sensitive: bool, limit: usize) -> Vec<std::path::PathBuf>;
}
// persist:
pub fn save(index: &core::Index, last_event_id: u64, path: &std::path::Path) -> std::io::Result<()>;
pub fn load(path: &std::path::Path) -> std::io::Result<Option<(core::Index, u64)>>;
```

Produces: no public surface (top-level acceptance test).

Steps:

- [ ] **Step 1: Create the integration test file with a shared index builder.** Write `crates/persist/tests/round_trip.rs`:
```rust
//! Black-box round-trip acceptance test for the persist crate: a saved index
//! must reload into an index that is behaviorally identical (same search
//! results, same resume point).

use core::{Index, Mode};
use std::path::PathBuf;

/// Build a small but representative index:
///   /Projects            (dir)
///   /Projects/Report.txt (file)
///   /Projects/report.md  (file)   <- case differs from Report.txt
///   /Photos              (dir)
///   /Photos/IMG_001.jpg  (file)
///   /Photos/img_002.JPG  (file)
fn build_index() -> Index {
    let mut idx = Index::new();
    let projects = idx.add_entry(None, "Projects", true, 0, 1_000);
    idx.add_entry(Some(projects), "Report.txt", false, 100, 1_001);
    idx.add_entry(Some(projects), "report.md", false, 50, 1_002);
    let photos = idx.add_entry(None, "Photos", true, 0, 2_000);
    idx.add_entry(Some(photos), "IMG_001.jpg", false, 999, 2_001);
    idx.add_entry(Some(photos), "img_002.JPG", false, 888, 2_002);
    idx
}

/// All the queries we assert are identical before and after a round-trip.
/// (query, mode, case_sensitive)
fn query_matrix() -> Vec<(&'static str, Mode, bool)> {
    vec![
        ("report", Mode::Substr, false), // case-insensitive substr: both Report.txt & report.md
        ("report", Mode::Substr, true),  // case-sensitive substr: only report.md
        ("Report", Mode::Substr, true),  // case-sensitive substr: only Report.txt
        ("*.jpg", Mode::Glob, false),    // case-insensitive glob: both jpg files
        ("*.jpg", Mode::Glob, true),     // case-sensitive glob: only IMG_001.jpg
        ("img*", Mode::Glob, false),     // case-insensitive glob: both img files
        ("zzz_nomatch", Mode::Substr, false), // empty result must also match
    ]
}

/// Search results compared as sorted sets, because Index::search order is
/// unspecified and persistence must not depend on it.
fn sorted_search(idx: &Index, q: &str, mode: Mode, cs: bool) -> Vec<PathBuf> {
    let mut v = idx.search(q, mode, cs, 1_000);
    v.sort();
    v
}

#[test]
fn round_trip_preserves_search_results_and_last_event_id() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let path = tmp.path().join("snapshot.bin");

    let original = build_index();
    let last_event_id: u64 = 0x0011_2233_4455_6677;

    persist::save(&original, last_event_id, &path).expect("save must succeed");

    let (reloaded, reloaded_id) = persist::load(&path)
        .expect("load must not error")
        .expect("load must return Some for an existing snapshot");

    // 1. Resume point is identical.
    assert_eq!(
        reloaded_id, last_event_id,
        "last_event_id must survive the round-trip exactly"
    );

    // 2. Every query in the matrix yields identical (sorted) results.
    for (q, mode, cs) in query_matrix() {
        let before = sorted_search(&original, q, mode, cs);
        let after = sorted_search(&reloaded, q, mode, cs);
        assert_eq!(
            before, after,
            "search results differ after round-trip for query={:?} mode={:?} case_sensitive={}",
            q, mode, cs
        );
    }
}

#[test]
fn round_trip_of_empty_index() {
    // An empty index must also save and reload cleanly (daemon may snapshot
    // before its first scan completes).
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let path = tmp.path().join("snapshot.bin");

    let empty = Index::new();
    persist::save(&empty, 0, &path).expect("save empty");

    let (reloaded, id) = persist::load(&path)
        .expect("load")
        .expect("some for existing file");

    assert_eq!(id, 0);
    assert!(
        reloaded.search("anything", Mode::Substr, false, 10).is_empty(),
        "empty index must produce no results after round-trip"
    );
}
```

- [ ] **Step 2: Run the round-trip tests and observe PASS.** Run:
```
cargo test -p persist --test round_trip -- --nocapture
```
Expected: both `round_trip_preserves_search_results_and_last_event_id` and `round_trip_of_empty_index` report `ok`, `test result: ok. 2 passed`. If any query assertion fails, the failure message names the exact `query`/`mode`/`case_sensitive` triple that diverged.

- [ ] **Step 3: Run the entire persist test suite (unit + integration) to confirm nothing regressed.** Run:
```
cargo test -p persist
```
Expected: all unit tests from `persist-2`..`persist-5` plus both integration tests pass; `test result: ok` for each test binary, zero failures.

- [ ] **Step 4: Commit.** Run:
```
git add crates/persist/tests/round_trip.rs && git commit -m "test(persist): add full round-trip acceptance test for search results and last_event_id"
```

---

Now I have full context. Let me write the watcher crate plan. This is FFI-heavy with the reconcile/diff logic as the cleverest part. Let me produce the complete Markdown deliverable.

```markdown
## FSEvents incremental + replay (crates/watcher)

This crate is the trickiest in the workspace. It does two things:

1. **FSEvents binding + dispatch thread.** It wraps the macOS CoreServices `FSEventStream*` C API behind a safe `start(roots, since, on_change) -> WatcherHandle`. A dedicated OS thread owns a CFRunLoop; the stream delivers batches of changed directory paths to a C callback, which we trampoline back into a boxed Rust closure. `WatcherHandle` stops the stream, wakes/stops the run loop, and joins the thread on `stop()`/`drop`.

2. **Reconciliation / diff.** FSEvents is *directory-granular* and gives *no action* (it does not say "X was created"). When a directory changes we re-scan it with `scanner::scan_dir`, diff the fresh child set against `core::Index::children` *by name*, and apply add/remove/update to the index. This diff is the cleverest pure logic in the crate and gets the heaviest TDD.

**Replay flow (offline catch-up), stated here once and wired in Task watcher-9:** The daemon persists `last_event_id` alongside the index snapshot. On restart the daemon loads the snapshot and calls `watcher::start(roots, Some(last_event_id), on_change)`. FSEvents is a *persistent, replayable* log keyed by `FSEventStreamEventId`: creating the stream with `sinceWhen = last_event_id` (instead of `kFSEventStreamEventIdSinceNow`) makes the kernel replay every directory that changed while we were offline. Each replayed directory flows through the *same* `on_change` reconciliation path as live events, so the index catches up to "now" with no special-casing. If `since` is `None` (no usable snapshot) we pass `kFSEventStreamEventIdSinceNow` and only watch future changes. The `EventId` carried out of every batch (the max id seen) is what the daemon stores so the *next* restart resumes from the right point.

**Dependencies (per Global Constraints):** `watcher` depends only on `core`, `scanner`, `fsevent-sys`, and `core-foundation`. We declare the FFI ourselves against `core-foundation` types and the `fsevent-sys` flag/constant set; we do NOT pull in any other crate.

**Threading / safety model:** The boxed `on_change` closure lives behind a raw pointer stored in `FSEventStreamContext::info`. The C callback (`extern "C"`) reconstructs a `&mut` to it. Because FSEvents invokes the callback only on the single run-loop thread we own, there is no concurrent access to the closure; the closure itself is `Send + 'static` so it can legally cross the thread boundary at `start` time. We free the box exactly once, after the stream is invalidated, in the dispatch thread.

A note for the implementer with questionable taste: do **not** be tempted to make the C callback do the locking or call into the index. Its only job is to marshal C arrays into `Vec<PathBuf>` + the max `EventId` and call the user closure. All index mutation lives in the daemon's `on_change`, tested as pure logic via `reconcile`.

---

### Task watcher-0: FFI constants and declarations (crate skeleton already exists from workspace-2)

**Files:**
- Modify: `crates/watcher/src/lib.rs`
- Create: `crates/watcher/src/ffi.rs`

**Interfaces:**
- Consumes: nothing yet (only declares FFI shapes and constants).
- Produces:
  ```rust
  // crate-internal FFI surface, re-used by later tasks
  pub type EventId = u64;
  // ffi.rs (pub(crate)):
  pub(crate) const K_FS_EVENT_STREAM_CREATE_FLAG_NONE: FSEventStreamCreateFlags = 0x00000000;
  pub(crate) const K_FS_EVENT_STREAM_CREATE_FLAG_NO_DEFER: FSEventStreamCreateFlags = 0x00000002;
  pub(crate) const K_FS_EVENT_STREAM_CREATE_FLAG_WATCH_ROOT: FSEventStreamCreateFlags = 0x00000004;
  pub(crate) const K_FS_EVENT_STREAM_CREATE_FLAG_FILE_EVENTS: FSEventStreamCreateFlags = 0x00000010;
  pub(crate) const K_FS_EVENT_STREAM_EVENT_ID_SINCE_NOW: FSEventStreamEventId = 0xFFFFFFFFFFFFFFFF;
  ```

- [ ] **Step 1: Verify the `watcher` skeleton exists (do NOT recreate its manifest).** Workspace-2 already created `crates/watcher/Cargo.toml` (`core`/`scanner` path deps, `fsevent-sys.workspace = true`, `core-foundation.workspace = true`, and `tempfile.workspace = true` under `[dev-dependencies]`), the empty `crates/watcher/src/lib.rs`, and registered `"crates/watcher"` in the workspace members. Confirm:
  ```
  test -f crates/watcher/Cargo.toml && cargo build -p watcher -q && echo OK
  ```
  Expected: prints `OK`. Do not edit the manifest in this task — all four allowed deps are already wired by workspace-2.

- [ ] **Step 2: Create `crates/watcher/src/ffi.rs`** with the complete CoreServices `extern "C"` surface, `#[repr(C)]` context struct, callback type, and constants. We declare these against `core-foundation` types rather than relying on `fsevent-sys`'s exact symbol names, so the binding is explicit and self-documenting.
  ```rust
  //! Hand-written FFI to the macOS CoreServices FSEvents API.
  //!
  //! We declare the symbols ourselves (linking against the `CoreServices`
  //! framework, pulled in transitively by `core-foundation`/`fsevent-sys`)
  //! so the shapes are explicit and match the Crate Interface Contracts.
  #![allow(non_upper_case_globals, non_camel_case_types)]

  use core_foundation::array::CFArrayRef;
  use core_foundation::base::{CFAllocatorRef, CFIndex, CFTimeInterval};
  use core_foundation::runloop::CFRunLoopRef;
  use core_foundation::string::CFStringRef;

  /// Opaque FSEventStream handle.
  pub(crate) type FSEventStreamRef = *mut ::std::os::raw::c_void;
  /// FSEventStreamEventId — the replayable event sequence number.
  pub(crate) type FSEventStreamEventId = u64;
  /// Bit flags passed at stream creation.
  pub(crate) type FSEventStreamCreateFlags = u32;
  /// Per-event flags delivered in the callback.
  pub(crate) type FSEventStreamEventFlags = u32;

  /// Context blob FSEvents threads through to every callback invocation.
  /// `info` carries our boxed trampoline (the user closure + marshalling).
  #[repr(C)]
  pub(crate) struct FSEventStreamContext {
      pub version: CFIndex,
      pub info: *mut ::std::os::raw::c_void,
      pub retain: *const ::std::os::raw::c_void,
      pub release: *const ::std::os::raw::c_void,
      pub copy_description: *const ::std::os::raw::c_void,
  }

  /// The C callback signature FSEvents calls on the run-loop thread.
  ///
  /// `event_paths` is, with the default (non-CFArray) flag set, a
  /// `*const *const c_char` — an array of `num_events` UTF-8 C strings.
  ///
  /// `num_events` is the C `size_t` from the real `FSEventStreamCallback`. We
  /// spell it `usize`, which is ABI-equivalent to `size_t` (8 bytes) on the
  /// project's targets (`aarch64-apple-darwin`/`x86_64-apple-darwin`); the
  /// Crate Interface Contracts state this parameter as `libc::size_t`.
  pub(crate) type FSEventStreamCallback = extern "C" fn(
      stream: FSEventStreamRef,
      info: *mut ::std::os::raw::c_void,
      num_events: usize, // C size_t (ABI-equivalent to libc::size_t on these targets)
      event_paths: *mut ::std::os::raw::c_void, // *const *const c_char
      event_flags: *const FSEventStreamEventFlags,
      event_ids: *const FSEventStreamEventId,
  );

  // Stream creation flags.
  pub(crate) const K_FS_EVENT_STREAM_CREATE_FLAG_NONE: FSEventStreamCreateFlags = 0x00000000;
  /// Deliver events as soon as possible after the first (lower latency).
  pub(crate) const K_FS_EVENT_STREAM_CREATE_FLAG_NO_DEFER: FSEventStreamCreateFlags = 0x00000002;
  /// Also notify when a watched root itself is moved/renamed/deleted.
  pub(crate) const K_FS_EVENT_STREAM_CREATE_FLAG_WATCH_ROOT: FSEventStreamCreateFlags = 0x00000004;
  /// File-granular events. We intentionally do NOT set this: our diff is
  /// directory-granular (see crate contract). Declared for completeness.
  pub(crate) const K_FS_EVENT_STREAM_CREATE_FLAG_FILE_EVENTS: FSEventStreamCreateFlags = 0x00000010;
  /// Sentinel: only watch changes from "now" forward (no replay).
  pub(crate) const K_FS_EVENT_STREAM_EVENT_ID_SINCE_NOW: FSEventStreamEventId =
      0xFFFFFFFFFFFFFFFF;

  extern "C" {
      pub(crate) fn FSEventStreamCreate(
          allocator: CFAllocatorRef,
          callback: FSEventStreamCallback,
          context: *mut FSEventStreamContext,
          paths_to_watch: CFArrayRef,
          since_when: FSEventStreamEventId,
          latency: CFTimeInterval,
          flags: FSEventStreamCreateFlags,
      ) -> FSEventStreamRef;

      pub(crate) fn FSEventStreamSetDispatchQueue(
          stream: FSEventStreamRef,
          q: *const ::std::os::raw::c_void,
      );

      pub(crate) fn FSEventStreamScheduleWithRunLoop(
          stream: FSEventStreamRef,
          run_loop: CFRunLoopRef,
          run_loop_mode: CFStringRef,
      );

      pub(crate) fn FSEventStreamStart(stream: FSEventStreamRef) -> ::std::os::raw::c_uchar;
      pub(crate) fn FSEventStreamStop(stream: FSEventStreamRef);
      pub(crate) fn FSEventStreamInvalidate(stream: FSEventStreamRef);
      pub(crate) fn FSEventStreamRelease(stream: FSEventStreamRef);
  }
  ```

- [ ] **Step 3: Fill in `crates/watcher/src/lib.rs`** with the public `EventId` type alias and module wiring (everything else lands in later tasks). Replace the placeholder doc-comment body created by workspace-2.
  ```rust
  //! FSEvents-based incremental watcher + replay, plus the directory
  //! reconciliation/diff used by the daemon's `on_change`.

  mod ffi;

  /// FSEventStreamEventId — the replayable FSEvents sequence number.
  pub type EventId = u64;
  ```

- [ ] **Step 4: Compile the scaffold.** Run:
  ```
  cargo build -p watcher
  ```
  Expected: builds with `warning: ... never used` notices for the FFI items (they are `pub(crate)` and not yet referenced). No errors. If you see `cannot find function FSEventStreamCreate in ...` at *link* time, that surfaces only when something calls it (later tasks); a plain `build` here only type-checks the declarations.

- [ ] **Step 5: Commit.** The manifest is owned by workspace-2; only `lib.rs` and the new `ffi.rs` change here.
  ```
  git add crates/watcher/src/lib.rs crates/watcher/src/ffi.rs && git commit -m "feat(watcher): add FSEvents FFI declarations and constants"
  ```

---

### Task watcher-1: `Diff` result type + name extraction helper

This task introduces the pure data that the reconcile logic produces, plus a helper that maps an `Index` child entry index to its bare file name (the diff key). Keeping this separate gives a reviewer a tiny, fully-tested unit before the diff loop builds on it.

**Files:**
- Modify: `crates/watcher/src/lib.rs`
- Create: `crates/watcher/src/reconcile.rs`
- Test: inline `#[cfg(test)]` in `crates/watcher/src/reconcile.rs`

**Interfaces:**
- Consumes (from `core`, verbatim):
  ```rust
  pub fn reconstruct_path(&self, idx: u32) -> PathBuf;
  ```
- Produces:
  ```rust
  /// What a single-directory reconcile changed. Counts + the affected child
  /// names, so the daemon (and tests) can assert exactly what happened.
  #[derive(Debug, Clone, Default, PartialEq, Eq)]
  pub struct Diff {
      pub added:   Vec<String>, // names newly inserted under the dir
      pub removed: Vec<String>, // names whose subtrees were removed
      pub updated: Vec<String>, // names whose size/mtime changed in place
  }
  impl Diff { pub fn is_empty(&self) -> bool; }
  pub(crate) fn child_name(index: &core::Index, child_idx: u32) -> String;
  ```

- [ ] **Step 1: Write the failing test for `child_name`.** Append to `crates/watcher/src/reconcile.rs` (create the file with this content):
  ```rust
  //! Directory reconciliation: re-scan a changed dir, diff against the index.

  /// What a single-directory reconcile changed.
  #[derive(Debug, Clone, Default, PartialEq, Eq)]
  pub struct Diff {
      pub added: Vec<String>,
      pub removed: Vec<String>,
      pub updated: Vec<String>,
  }

  impl Diff {
      pub fn is_empty(&self) -> bool {
          self.added.is_empty() && self.removed.is_empty() && self.updated.is_empty()
      }
  }

  #[cfg(test)]
  mod tests {
      use super::*;

      #[test]
      fn child_name_returns_file_name_segment() {
          let mut index = core::Index::new();
          // root "/a", child "/a/b.txt"
          let root = index.add_entry(None, "/a", true, 0, 0);
          let _root_path = index.reconstruct_path(root); // sanity: "/a"
          let child = index.add_entry(Some(root), "b.txt", false, 10, 100);
          assert_eq!(child_name(&index, child), "b.txt");
      }
  }
  ```
  This will not compile yet because `child_name` does not exist.

- [ ] **Step 2: Run the failing test and observe the exact failure.**
  ```
  cargo test -p watcher child_name_returns_file_name_segment
  ```
  Expected: compile error `error[E0425]: cannot find function 'child_name' in this scope`.

- [ ] **Step 3: Implement `child_name`.** Add to `crates/watcher/src/reconcile.rs` above the `#[cfg(test)]` module:
  ```rust
  /// The bare file-name segment of a child entry, used as the diff key.
  ///
  /// The root for a child is its parent dir, so `reconstruct_path` of the
  /// child ends in the child's own name; we take the final component.
  pub(crate) fn child_name(index: &core::Index, child_idx: u32) -> String {
      let path = index.reconstruct_path(child_idx);
      path.file_name()
          .map(|s| s.to_string_lossy().into_owned())
          .unwrap_or_default()
  }
  ```

- [ ] **Step 4: Wire the module and run the test green.** In `crates/watcher/src/lib.rs` add after `mod ffi;`:
  ```rust
  mod reconcile;
  pub use reconcile::Diff;
  ```
  Then:
  ```
  cargo test -p watcher child_name_returns_file_name_segment
  ```
  Expected: `test reconcile::tests::child_name_returns_file_name_segment ... ok`, `1 passed`.

- [ ] **Step 5: Commit.**
  ```
  git add crates/watcher/src/lib.rs crates/watcher/src/reconcile.rs && git commit -m "feat(watcher): add Diff type and child_name helper"
  ```

---

### Task watcher-2: `reconcile` — additions (name in fresh but not old)

Now the core diff. We build it up one diff case per task so a reviewer can gate each independently. This task handles *additions only* and establishes the function signature.

**Files:**
- Modify: `crates/watcher/src/reconcile.rs`
- Test: inline `#[cfg(test)]` in `crates/watcher/src/reconcile.rs`

**Interfaces:**
- Consumes (from `core`, verbatim):
  ```rust
  pub fn dir_idx(&self, path: &Path) -> Option<u32>;
  pub fn children(&self, dir_idx: u32) -> Vec<u32>;
  pub fn add_entry(&mut self, parent: Option<u32>, name: &str, is_dir: bool, size: u64, mtime: i64) -> u32;
  pub fn remove_subtree(&mut self, idx: u32);
  ```
- Consumes (from `scanner`, verbatim):
  ```rust
  pub struct RawEntry { pub name: String, pub is_dir: bool, pub size: u64, pub mtime: i64 }
  pub fn scan_dir(path: &Path) -> io::Result<Vec<RawEntry>>;
  ```
- Produces:
  ```rust
  /// Reconcile `index`'s view of `dir_idx`'s children against `fresh`.
  /// Pure (no IO): the daemon's on_change does the scan, calls this with
  /// the scanned RawEntry set. Returns the applied Diff.
  pub(crate) fn reconcile_children(
      index: &mut core::Index,
      dir_idx: u32,
      fresh: &[scanner::RawEntry],
  ) -> Diff;
  ```

  Splitting "do the scan" (IO, in `reconcile`) from "apply the diff" (`reconcile_children`, pure) is what lets us TDD the clever logic against synthetic `RawEntry` sets without touching the filesystem — exactly as the crate contract demands.

- [ ] **Step 1: Write the failing test for additions.** Add inside the `tests` module in `crates/watcher/src/reconcile.rs`:
  ```rust
  fn raw(name: &str, is_dir: bool, size: u64, mtime: i64) -> scanner::RawEntry {
      scanner::RawEntry { name: name.to_string(), is_dir, size, mtime }
  }

  #[test]
  fn reconcile_children_adds_new_names() {
      let mut index = core::Index::new();
      let dir = index.add_entry(None, "/d", true, 0, 0);
      index.add_entry(Some(dir), "old.txt", false, 1, 1);

      // fresh dir has the old file plus a brand new one.
      let fresh = vec![raw("old.txt", false, 1, 1), raw("new.txt", false, 2, 2)];
      let diff = reconcile_children(&mut index, dir, &fresh);

      assert_eq!(diff.added, vec!["new.txt".to_string()]);
      assert!(diff.removed.is_empty());
      assert!(diff.updated.is_empty());

      // new.txt is now a child of dir.
      let names: Vec<String> =
          index.children(dir).into_iter().map(|c| child_name(&index, c)).collect();
      assert!(names.contains(&"new.txt".to_string()));
      assert!(names.contains(&"old.txt".to_string()));
  }
  ```

- [ ] **Step 2: Run it and observe the exact failure.**
  ```
  cargo test -p watcher reconcile_children_adds_new_names
  ```
  Expected: `error[E0425]: cannot find function 'reconcile_children' in this scope`.

- [ ] **Step 3: Implement `reconcile_children` (additions only for now).** Add above the test module in `crates/watcher/src/reconcile.rs`:
  ```rust
  use std::collections::HashMap;

  /// Apply the directory diff in-place and report it. This task only wires
  /// additions; removals/updates are added in watcher-3/watcher-4. Older
  /// children present in `fresh` are left untouched here.
  pub(crate) fn reconcile_children(
      index: &mut core::Index,
      dir_idx: u32,
      fresh: &[scanner::RawEntry],
  ) -> Diff {
      let mut diff = Diff::default();

      // Map existing child name -> its entry idx.
      let mut old_by_name: HashMap<String, u32> = HashMap::new();
      for child in index.children(dir_idx) {
          old_by_name.insert(child_name(index, child), child);
      }

      for fe in fresh {
          if !old_by_name.contains_key(&fe.name) {
              index.add_entry(Some(dir_idx), &fe.name, fe.is_dir, fe.size, fe.mtime);
              diff.added.push(fe.name.clone());
          }
      }

      diff
  }
  ```

- [ ] **Step 4: Run the test green.**
  ```
  cargo test -p watcher reconcile_children_adds_new_names
  ```
  Expected: `test reconcile::tests::reconcile_children_adds_new_names ... ok`, `1 passed`.

- [ ] **Step 5: Commit.**
  ```
  git add crates/watcher/src/reconcile.rs && git commit -m "feat(watcher): reconcile_children handles directory additions"
  ```

---

### Task watcher-3: `reconcile_children` — removals (name in old but not fresh)

**Files:**
- Modify: `crates/watcher/src/reconcile.rs`
- Test: inline `#[cfg(test)]` in `crates/watcher/src/reconcile.rs`

**Interfaces:**
- Consumes: `core::Index::remove_subtree`, `core::Index::children` (verbatim, as in watcher-2).
- Produces: extends `reconcile_children` (same signature) to populate `Diff::removed`.

- [ ] **Step 1: Write the failing test for removals.** Add to the `tests` module:
  ```rust
  #[test]
  fn reconcile_children_removes_vanished_names() {
      let mut index = core::Index::new();
      let dir = index.add_entry(None, "/d", true, 0, 0);
      index.add_entry(Some(dir), "keep.txt", false, 1, 1);
      let gone = index.add_entry(Some(dir), "gone.txt", false, 2, 2);
      let _ = gone;

      // fresh dir no longer contains gone.txt.
      let fresh = vec![raw("keep.txt", false, 1, 1)];
      let diff = reconcile_children(&mut index, dir, &fresh);

      assert!(diff.added.is_empty());
      assert_eq!(diff.removed, vec!["gone.txt".to_string()]);

      let names: Vec<String> =
          index.children(dir).into_iter().map(|c| child_name(&index, c)).collect();
      assert_eq!(names, vec!["keep.txt".to_string()]);
  }

  #[test]
  fn reconcile_children_removes_vanished_subtree_recursively() {
      let mut index = core::Index::new();
      let dir = index.add_entry(None, "/d", true, 0, 0);
      let sub = index.add_entry(Some(dir), "sub", true, 0, 0);
      index.add_entry(Some(sub), "leaf.txt", false, 3, 3);

      // "sub" vanished entirely; its leaf must go with it.
      let fresh: Vec<scanner::RawEntry> = vec![];
      let diff = reconcile_children(&mut index, dir, &fresh);

      assert_eq!(diff.removed, vec!["sub".to_string()]);
      assert!(index.children(dir).is_empty());
  }
  ```

- [ ] **Step 2: Run them and observe the exact failure.**
  ```
  cargo test -p watcher reconcile_children_removes
  ```
  Expected: both tests fail with assertion mismatches such as `assertion `left == right` failed` — `left: []`, `right: ["gone.txt"]` — because removals are not yet implemented.

- [ ] **Step 3: Extend `reconcile_children` with removals.** Replace the function body in `crates/watcher/src/reconcile.rs` with:
  ```rust
  pub(crate) fn reconcile_children(
      index: &mut core::Index,
      dir_idx: u32,
      fresh: &[scanner::RawEntry],
  ) -> Diff {
      let mut diff = Diff::default();

      // Snapshot existing child name -> idx BEFORE mutating.
      let mut old_by_name: HashMap<String, u32> = HashMap::new();
      for child in index.children(dir_idx) {
          old_by_name.insert(child_name(index, child), child);
      }

      // Set of names present in the fresh scan, for fast "still there?" lookup.
      let mut fresh_names: std::collections::HashSet<&str> =
          std::collections::HashSet::new();
      for fe in fresh {
          fresh_names.insert(fe.name.as_str());
      }

      // Removals: old names no longer in fresh -> drop the subtree.
      // Collect first to avoid mutating while iterating the map.
      let mut to_remove: Vec<(String, u32)> = Vec::new();
      for (name, idx) in &old_by_name {
          if !fresh_names.contains(name.as_str()) {
              to_remove.push((name.clone(), *idx));
          }
      }
      for (name, idx) in to_remove {
          index.remove_subtree(idx);
          old_by_name.remove(&name);
          diff.removed.push(name);
      }

      // Additions: fresh names not in (the now-pruned) old set.
      for fe in fresh {
          if !old_by_name.contains_key(&fe.name) {
              index.add_entry(Some(dir_idx), &fe.name, fe.is_dir, fe.size, fe.mtime);
              diff.added.push(fe.name.clone());
          }
      }

      diff
  }
  ```

- [ ] **Step 4: Run the removal tests green.**
  ```
  cargo test -p watcher reconcile_children_removes
  ```
  Expected: `2 passed`. Then re-run the whole module to confirm no regression:
  ```
  cargo test -p watcher reconcile
  ```
  Expected: `3 passed` (adds + 2 removes; updates not yet covered).

- [ ] **Step 5: Commit.**
  ```
  git add crates/watcher/src/reconcile.rs && git commit -m "feat(watcher): reconcile_children removes vanished subtrees"
  ```

---

### Task watcher-4: `reconcile_children` — in-place updates (size/mtime changed)

FSEvents fires on a directory when a child's metadata changes (e.g. a file grows). Same name in both old and fresh, but size or mtime differs → update in place. Since `core::Entry` is `Copy` and exposed via `Vec<Entry>`, "update in place" means remove + re-add under the same parent (the contract gives us no setter, and add/remove are the only mutators). We record it as `updated`, not add+remove, so the daemon's persist-dirty accounting stays meaningful.

**Files:**
- Modify: `crates/watcher/src/reconcile.rs`
- Test: inline `#[cfg(test)]` in `crates/watcher/src/reconcile.rs`

**Interfaces:**
- Consumes: `core::Index::add_entry`, `core::Index::remove_subtree`, `core::Index::children` (verbatim).
- Consumes (from `core`, to read current size/mtime of an existing child):
  ```rust
  pub struct Index { pub entries: Vec<Entry>, pub name_arena: Vec<u8>, /* dir_map private */ }
  // core::Entry fields used: pub size: u64, pub mtime: i64
  ```
- Produces: extends `reconcile_children` (same signature) to populate `Diff::updated`.

- [ ] **Step 1: Write the failing test for updates.** Add to the `tests` module:
  ```rust
  #[test]
  fn reconcile_children_updates_changed_size_or_mtime() {
      let mut index = core::Index::new();
      let dir = index.add_entry(None, "/d", true, 0, 0);
      let f = index.add_entry(Some(dir), "f.txt", false, 10, 100);

      // Confirm starting metadata.
      assert_eq!(index.entries[f as usize].size, 10);
      assert_eq!(index.entries[f as usize].mtime, 100);

      // fresh: same name, grown + newer mtime.
      let fresh = vec![raw("f.txt", false, 99, 200)];
      let diff = reconcile_children(&mut index, dir, &fresh);

      assert!(diff.added.is_empty());
      assert!(diff.removed.is_empty());
      assert_eq!(diff.updated, vec!["f.txt".to_string()]);

      // Exactly one child named f.txt, now carrying the new metadata.
      let kids = index.children(dir);
      assert_eq!(kids.len(), 1);
      let kid = kids[0];
      assert_eq!(child_name(&index, kid), "f.txt");
      assert_eq!(index.entries[kid as usize].size, 99);
      assert_eq!(index.entries[kid as usize].mtime, 200);
  }

  #[test]
  fn reconcile_children_no_change_yields_empty_diff() {
      let mut index = core::Index::new();
      let dir = index.add_entry(None, "/d", true, 0, 0);
      index.add_entry(Some(dir), "f.txt", false, 10, 100);

      let fresh = vec![raw("f.txt", false, 10, 100)];
      let diff = reconcile_children(&mut index, dir, &fresh);
      assert!(diff.is_empty());
  }
  ```

- [ ] **Step 2: Run them and observe the exact failure.**
  ```
  cargo test -p watcher reconcile_children_updates reconcile_children_no_change
  ```
  Expected: `reconcile_children_updates_changed_size_or_mtime` fails with `right: ["f.txt"]`, `left: []` on the `updated` assertion (`reconcile_children_no_change` already passes — `is_empty` holds since nothing matches add/remove). Keep both; the no-change test guards against false-positive updates.

- [ ] **Step 3: Extend `reconcile_children` with in-place updates.** Replace the function body with:
  ```rust
  pub(crate) fn reconcile_children(
      index: &mut core::Index,
      dir_idx: u32,
      fresh: &[scanner::RawEntry],
  ) -> Diff {
      let mut diff = Diff::default();

      // Snapshot existing child name -> idx BEFORE mutating.
      let mut old_by_name: HashMap<String, u32> = HashMap::new();
      for child in index.children(dir_idx) {
          old_by_name.insert(child_name(index, child), child);
      }

      let mut fresh_names: std::collections::HashSet<&str> =
          std::collections::HashSet::new();
      for fe in fresh {
          fresh_names.insert(fe.name.as_str());
      }

      // Removals.
      let mut to_remove: Vec<(String, u32)> = Vec::new();
      for (name, idx) in &old_by_name {
          if !fresh_names.contains(name.as_str()) {
              to_remove.push((name.clone(), *idx));
          }
      }
      for (name, idx) in to_remove {
          index.remove_subtree(idx);
          old_by_name.remove(&name);
          diff.removed.push(name);
      }

      // Additions + in-place updates.
      for fe in fresh {
          match old_by_name.get(&fe.name).copied() {
              None => {
                  index.add_entry(Some(dir_idx), &fe.name, fe.is_dir, fe.size, fe.mtime);
                  diff.added.push(fe.name.clone());
              }
              Some(existing) => {
                  let e = index.entries[existing as usize];
                  if e.size != fe.size || e.mtime != fe.mtime {
                      // No metadata setter in the contract: re-add under the
                      // same parent with fresh metadata, drop the stale entry.
                      index.remove_subtree(existing);
                      index.add_entry(Some(dir_idx), &fe.name, fe.is_dir, fe.size, fe.mtime);
                      diff.updated.push(fe.name.clone());
                  }
              }
          }
      }

      diff
  }
  ```

- [ ] **Step 4: Run the update tests green and re-run the module.**
  ```
  cargo test -p watcher reconcile
  ```
  Expected: `5 passed` (adds, 2 removes, update, no-change).

- [ ] **Step 5: Commit.**
  ```
  git add crates/watcher/src/reconcile.rs && git commit -m "feat(watcher): reconcile_children updates changed entries in place"
  ```

---

### Task watcher-5: `reconcile` — IO wrapper that scans a changed dir and applies the diff

This is the function the daemon calls per changed directory path inside `on_change`. It resolves the path to a dir entry, re-scans via `scanner::scan_dir`, and delegates to `reconcile_children`. Unknown dirs and scan errors are handled (return an empty `Diff` rather than panicking — a transient `ENOENT` from a dir deleted between event and scan must not crash the daemon).

**Files:**
- Modify: `crates/watcher/src/reconcile.rs`
- Modify: `crates/watcher/src/lib.rs`
- Test: `crates/watcher/tests/reconcile_io.rs` (temp-dir integration)

**Interfaces:**
- Consumes (from `core`, verbatim): `pub fn dir_idx(&self, path: &Path) -> Option<u32>;`
- Consumes (from `scanner`, verbatim): `pub fn scan_dir(path: &Path) -> io::Result<Vec<RawEntry>>;`
- Produces:
  ```rust
  /// Reconcile one changed directory path against the index by re-scanning it.
  /// Returns the applied Diff. Unknown dir or scan error -> empty Diff.
  pub fn reconcile(index: &mut core::Index, path: &std::path::Path) -> Diff;
  ```

- [ ] **Step 1: Implement `reconcile` first (it is glue over already-tested logic), then test against a real temp dir.** Add to `crates/watcher/src/reconcile.rs` above the test module:
  ```rust
  use std::path::Path;

  /// Reconcile a single changed directory against the index by re-scanning it
  /// with `scanner::scan_dir` and applying the child diff.
  ///
  /// Returns an empty Diff (no panic, no error) when:
  ///   - the path is not a tracked directory (dir_idx == None), or
  ///   - the re-scan fails (e.g. the dir was deleted between event and scan).
  /// The daemon ignores these and moves on; a deletion is caught when the
  /// PARENT dir's event reconciles the now-missing child.
  pub fn reconcile(index: &mut core::Index, path: &Path) -> Diff {
      let dir_idx = match index.dir_idx(path) {
          Some(i) => i,
          None => return Diff::default(),
      };
      let fresh = match scanner::scan_dir(path) {
          Ok(v) => v,
          Err(_) => return Diff::default(),
      };
      reconcile_children(index, dir_idx, &fresh)
  }
  ```
  Export it in `crates/watcher/src/lib.rs` by changing the `pub use` line to:
  ```rust
  mod reconcile;
  pub use reconcile::{reconcile, Diff};
  ```

- [ ] **Step 2: Write the failing integration test.** Create `crates/watcher/tests/reconcile_io.rs`:
  ```rust
  use std::fs;
  use std::path::PathBuf;

  /// Build an index whose only tracked dir is `dir`, with `children`
  /// pre-registered, so reconcile can resolve and diff it.
  fn index_with_dir(dir: &std::path::Path, children: &[(&str, bool, u64, i64)]) -> (core::Index, u32) {
      let mut index = core::Index::new();
      let d = index.add_entry(None, dir.to_str().unwrap(), true, 0, 0);
      for (name, is_dir, size, mtime) in children {
          index.add_entry(Some(d), name, *is_dir, *size, *mtime);
      }
      (index, d)
  }

  #[test]
  fn reconcile_detects_new_file_on_disk() {
      let tmp = tempfile::tempdir().unwrap();
      let dir: PathBuf = tmp.path().to_path_buf();
      fs::write(dir.join("existing.txt"), b"hi").unwrap();

      // Index knows about existing.txt only.
      let (mut index, _d) = index_with_dir(&dir, &[("existing.txt", false, 2, 0)]);

      // Now a new file appears on disk.
      fs::write(dir.join("fresh.txt"), b"yo").unwrap();

      let diff = watcher::reconcile(&mut index, &dir);
      assert!(diff.added.contains(&"fresh.txt".to_string()), "diff = {:?}", diff);
  }

  #[test]
  fn reconcile_unknown_dir_is_empty() {
      let tmp = tempfile::tempdir().unwrap();
      let mut index = core::Index::new(); // nothing registered
      let diff = watcher::reconcile(&mut index, tmp.path());
      assert!(diff.is_empty());
  }
  ```

- [ ] **Step 3: Run and observe.**
  ```
  cargo test -p watcher --test reconcile_io
  ```
  Expected: both pass (`2 passed`). `reconcile_detects_new_file_on_disk` exercises the real `scanner::scan_dir` FFI against a temp dir; `fresh.txt` shows up in `diff.added`. If `scan_dir` returns names you did not expect (e.g. a `.DS_Store`), the `contains` assertion still holds — we only assert the new file is present, not the exact set.

- [ ] **Step 4: Commit.**
  ```
  git add crates/watcher/src/reconcile.rs crates/watcher/src/lib.rs crates/watcher/tests/reconcile_io.rs && git commit -m "feat(watcher): reconcile re-scans a changed dir and applies the diff"
  ```

---

### Task watcher-6: Path marshalling — C string array → `Vec<PathBuf>` + max `EventId`

The C callback receives `event_paths` as a `*const *const c_char` plus parallel `event_ids: *const u64`. Before wiring the live stream we isolate and unit-test the pure marshalling so the `unsafe` pointer arithmetic is verified without FSEvents in the loop.

**Files:**
- Create: `crates/watcher/src/marshal.rs`
- Modify: `crates/watcher/src/lib.rs`
- Test: inline `#[cfg(test)]` in `crates/watcher/src/marshal.rs`

**Interfaces:**
- Consumes: nothing cross-crate.
- Produces:
  ```rust
  pub type EventId = u64; // (already in lib.rs)
  /// SAFETY-bearing: read `num_events` UTF-8 C strings + their event ids.
  /// Returns the paths and the maximum event id seen (0 if num_events == 0).
  pub(crate) unsafe fn marshal_events(
      num_events: usize,
      event_paths: *const *const ::std::os::raw::c_char,
      event_ids: *const u64,
  ) -> (Vec<std::path::PathBuf>, crate::EventId);
  ```

- [ ] **Step 1: Write the failing test against a synthetic C array.** Create `crates/watcher/src/marshal.rs`:
  ```rust
  //! Marshal FSEvents C callback payloads into Rust values.

  use std::ffi::CString;
  use std::os::raw::c_char;
  use std::path::PathBuf;

  #[cfg(test)]
  mod tests {
      use super::*;

      #[test]
      fn marshal_events_reads_paths_and_max_id() {
          // Build a synthetic C "*const *const c_char" array of 2 paths.
          let c0 = CString::new("/tmp/a").unwrap();
          let c1 = CString::new("/tmp/b").unwrap();
          let ptrs: [*const c_char; 2] = [c0.as_ptr(), c1.as_ptr()];
          let ids: [u64; 2] = [42, 7]; // max is 42

          let (paths, max_id) = unsafe {
              super::marshal_events(2, ptrs.as_ptr(), ids.as_ptr())
          };

          assert_eq!(paths, vec![PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b")]);
          assert_eq!(max_id, 42);
          // keep CStrings alive until after the call
          drop((c0, c1));
      }

      #[test]
      fn marshal_events_zero_is_empty() {
          let (paths, max_id) = unsafe {
              super::marshal_events(0, std::ptr::null(), std::ptr::null())
          };
          assert!(paths.is_empty());
          assert_eq!(max_id, 0);
      }
  }
  ```

- [ ] **Step 2: Run and observe the exact failure.**
  ```
  cargo test -p watcher marshal_events
  ```
  Expected: `error[E0425]: cannot find function 'marshal_events'`.

- [ ] **Step 3: Implement `marshal_events`** with documented SAFETY. Add to `crates/watcher/src/marshal.rs` above the test module:
  ```rust
  /// Marshal a batch of FSEvents into `(paths, max_event_id)`.
  ///
  /// # Safety
  /// - `event_paths` must point to an array of `num_events` valid
  ///   `*const c_char`, each a NUL-terminated UTF-8 string (FSEvents
  ///   guarantees UTF-8 file system paths).
  /// - `event_ids` must point to an array of `num_events` `u64`.
  /// - Both arrays and the strings they reference must stay valid for the
  ///   duration of this call (they do: FSEvents owns them for the callback).
  /// - When `num_events == 0`, the pointers may be null and are not read.
  pub(crate) unsafe fn marshal_events(
      num_events: usize,
      event_paths: *const *const c_char,
      event_ids: *const u64,
  ) -> (Vec<PathBuf>, crate::EventId) {
      let mut paths = Vec::with_capacity(num_events);
      let mut max_id: crate::EventId = 0;

      for i in 0..num_events {
          // SAFETY: i < num_events, array has num_events valid c_char ptrs.
          let cstr_ptr = *event_paths.add(i);
          if cstr_ptr.is_null() {
              continue;
          }
          // SAFETY: cstr_ptr is a NUL-terminated UTF-8 path from FSEvents.
          let bytes = ::std::ffi::CStr::from_ptr(cstr_ptr).to_bytes();
          let s = String::from_utf8_lossy(bytes).into_owned();
          paths.push(PathBuf::from(s));

          // SAFETY: i < num_events, ids array has num_events valid u64.
          let id = *event_ids.add(i);
          if id > max_id {
              max_id = id;
          }
      }

      (paths, max_id)
  }
  ```
  Wire the module in `crates/watcher/src/lib.rs` after `mod reconcile;`:
  ```rust
  mod marshal;
  ```

- [ ] **Step 4: Run the marshalling tests green.**
  ```
  cargo test -p watcher marshal_events
  ```
  Expected: `2 passed`.

- [ ] **Step 5: Commit.**
  ```
  git add crates/watcher/src/marshal.rs crates/watcher/src/lib.rs && git commit -m "feat(watcher): marshal FSEvents C arrays into Vec<PathBuf> + max EventId"
  ```

---

### Task watcher-7: The trampoline — boxed closure behind `info` + `extern "C"` callback

The bridge from C to Rust. We box the user closure into a `Trampoline`, hand its raw pointer to FSEvents via `FSEventStreamContext::info`, and write the `extern "C"` callback that reconstructs the closure and calls it with marshalled data. Tested by invoking the callback directly with a synthetic payload (no live stream needed).

**Files:**
- Create: `crates/watcher/src/trampoline.rs`
- Modify: `crates/watcher/src/lib.rs`
- Test: inline `#[cfg(test)]` in `crates/watcher/src/trampoline.rs`

**Interfaces:**
- Consumes: `crate::marshal::marshal_events`, `crate::EventId`.
- Produces:
  ```rust
  pub(crate) struct Trampoline {
      pub(crate) on_change: Box<dyn FnMut(&[std::path::PathBuf], crate::EventId) + Send + 'static>,
  }
  pub(crate) extern "C" fn fsevents_callback(
      stream: crate::ffi::FSEventStreamRef,
      info: *mut ::std::os::raw::c_void,
      num_events: usize, // C size_t — matches FSEventStreamCallback (ffi.rs)
      event_paths: *mut ::std::os::raw::c_void,
      event_flags: *const crate::ffi::FSEventStreamEventFlags,
      event_ids: *const crate::ffi::FSEventStreamEventId,
  );
  ```

- [ ] **Step 1: Write the failing test that drives the callback directly.** Create `crates/watcher/src/trampoline.rs`:
  ```rust
  //! C<->Rust bridge: a boxed closure reached through FSEvents' `info` ptr.

  use crate::marshal::marshal_events;
  use std::os::raw::{c_char, c_void};
  use std::path::PathBuf;

  /// Holds the user's `on_change` closure across the FFI boundary.
  pub(crate) struct Trampoline {
      pub(crate) on_change: Box<dyn FnMut(&[PathBuf], crate::EventId) + Send + 'static>,
  }

  #[cfg(test)]
  mod tests {
      use super::*;
      use std::ffi::CString;
      use std::sync::{Arc, Mutex};

      #[test]
      fn callback_invokes_boxed_closure_with_marshalled_batch() {
          let seen: Arc<Mutex<Vec<(Vec<PathBuf>, crate::EventId)>>> =
              Arc::new(Mutex::new(Vec::new()));
          let seen2 = Arc::clone(&seen);

          let tramp = Box::new(Trampoline {
              on_change: Box::new(move |paths: &[PathBuf], id: crate::EventId| {
                  seen2.lock().unwrap().push((paths.to_vec(), id));
              }),
          });
          let info = Box::into_raw(tramp) as *mut c_void;

          let c0 = CString::new("/x/dir").unwrap();
          let ptrs: [*const c_char; 1] = [c0.as_ptr()];
          let flags: [u32; 1] = [0];
          let ids: [u64; 1] = [99];

          // Invoke exactly as FSEvents would.
          super::fsevents_callback(
              std::ptr::null_mut(),
              info,
              1usize,
              ptrs.as_ptr() as *mut c_void,
              flags.as_ptr(),
              ids.as_ptr(),
          );

          let got = seen.lock().unwrap();
          assert_eq!(got.len(), 1);
          assert_eq!(got[0].0, vec![PathBuf::from("/x/dir")]);
          assert_eq!(got[0].1, 99);

          // Reclaim the box so the test does not leak (real teardown is in start()).
          let _reclaimed = unsafe { Box::from_raw(info as *mut Trampoline) };
          drop((c0,));
      }
  }
  ```

- [ ] **Step 2: Run and observe the exact failure.**
  ```
  cargo test -p watcher callback_invokes_boxed_closure_with_marshalled_batch
  ```
  Expected: `error[E0425]: cannot find function 'fsevents_callback' in module 'super'`.

- [ ] **Step 3: Implement the `extern "C"` callback.** Add to `crates/watcher/src/trampoline.rs` above the test module:
  ```rust
  /// The C callback FSEvents invokes on the run-loop thread.
  ///
  /// # Safety
  /// FSEvents guarantees:
  /// - `info` is exactly the `*mut Trampoline` we stored in the stream's
  ///   `FSEventStreamContext::info`; it is alive for the stream's lifetime.
  /// - `event_paths` is a `*const *const c_char` of length `num_events`.
  /// - `event_ids` is a `*const u64` of length `num_events`.
  /// - This runs only on our single dispatch thread, so the `&mut` to the
  ///   closure is never aliased.
  pub(crate) extern "C" fn fsevents_callback(
      _stream: crate::ffi::FSEventStreamRef,
      info: *mut c_void,
      num_events: usize, // C size_t — matches the FSEventStreamCallback alias in ffi.rs
      event_paths: *mut c_void,
      _event_flags: *const crate::ffi::FSEventStreamEventFlags,
      event_ids: *const crate::ffi::FSEventStreamEventId,
  ) {
      if info.is_null() {
          return;
      }
      // SAFETY: `info` is our boxed Trampoline; we borrow it, never free it
      // here (start() frees it after FSEventStreamInvalidate).
      let tramp: &mut Trampoline = unsafe { &mut *(info as *mut Trampoline) };

      let n = num_events;
      let paths_ptr = event_paths as *const *const c_char;

      // SAFETY: shapes guaranteed by FSEvents (see fn-level safety doc).
      let (paths, max_id) = unsafe { marshal_events(n, paths_ptr, event_ids) };

      if !paths.is_empty() {
          (tramp.on_change)(&paths, max_id);
      }
  }
  ```
  Wire the module in `crates/watcher/src/lib.rs` after `mod marshal;`:
  ```rust
  mod trampoline;
  ```

- [ ] **Step 4: Run the trampoline test green.**
  ```
  cargo test -p watcher callback_invokes_boxed_closure_with_marshalled_batch -- --nocapture
  ```
  Expected: `1 passed`. The closure ran with `[/x/dir]` and id `99`.

- [ ] **Step 5: Commit.**
  ```
  git add crates/watcher/src/trampoline.rs crates/watcher/src/lib.rs && git commit -m "feat(watcher): C->Rust trampoline callback over boxed on_change closure"
  ```

---

### Task watcher-8: `WatcherHandle` — stop signal, run-loop ref, join-on-drop

Before the run-loop thread exists we build the handle: a join handle, the dispatch thread's `CFRunLoopRef` (so we can `CFRunLoopStop` it to break the loop), and an idempotent `stop`/`drop`. We unit-test idempotency and join behavior with a *stub* thread that parks on the same channel, isolating the lifecycle from FSEvents.

**Files:**
- Create: `crates/watcher/src/handle.rs`
- Modify: `crates/watcher/src/lib.rs`
- Test: inline `#[cfg(test)]` in `crates/watcher/src/handle.rs`

**Interfaces:**
- Consumes: `core_foundation::runloop::{CFRunLoopRef, CFRunLoopStop}`.
- Produces:
  ```rust
  pub struct WatcherHandle { /* opaque */ }
  impl WatcherHandle { pub fn stop(self); }
  // crate-internal constructor used by start():
  pub(crate) fn new_handle(
      join: std::thread::JoinHandle<()>,
      run_loop: core_foundation::runloop::CFRunLoopRef,
      ready_rx: std::sync::mpsc::Receiver<()>,
  ) -> WatcherHandle;
  ```

  We mark the wrapped `CFRunLoopRef` `Send` via a newtype; CoreFoundation run-loop refs are safe to `CFRunLoopStop` from another thread, which is the only cross-thread use we make.

- [ ] **Step 1: Write the failing test for idempotent stop + join.** Create `crates/watcher/src/handle.rs`:
  ```rust
  //! WatcherHandle: owns the dispatch thread + its run loop; stops/joins it.

  use core_foundation::runloop::{CFRunLoopRef, CFRunLoopStop};
  use std::sync::mpsc::Receiver;
  use std::thread::JoinHandle;

  /// A `CFRunLoopRef` we may legally signal (`CFRunLoopStop`) from another
  /// thread. CoreFoundation documents run-loop refs as safe to stop from any
  /// thread, which is the only cross-thread operation we perform.
  struct SendRunLoop(CFRunLoopRef);
  // SAFETY: see type doc; we only ever call CFRunLoopStop on it.
  unsafe impl Send for SendRunLoop {}

  /// Owns the running FSEvent stream + its dispatch thread.
  pub struct WatcherHandle {
      join: Option<JoinHandle<()>>,
      run_loop: SendRunLoop,
      stopped: bool,
  }

  pub(crate) fn new_handle(
      join: JoinHandle<()>,
      run_loop: CFRunLoopRef,
      ready_rx: Receiver<()>,
  ) -> WatcherHandle {
      // Block until the thread reports its run loop is live, so a caller that
      // immediately drops the handle still has a real loop to stop.
      let _ = ready_rx.recv();
      WatcherHandle {
          join: Some(join),
          run_loop: SendRunLoop(run_loop),
          stopped: false,
      }
  }

  impl WatcherHandle {
      /// Stop the stream/run loop and join the dispatch thread. Idempotent.
      pub fn stop(mut self) {
          self.shutdown();
      }

      fn shutdown(&mut self) {
          if self.stopped {
              return;
          }
          self.stopped = true;
          // SAFETY: run_loop is the dispatch thread's CFRunLoop; stopping it
          // is documented as thread-safe and breaks CFRunLoopRun there.
          unsafe { CFRunLoopStop(self.run_loop.0) };
          if let Some(j) = self.join.take() {
              let _ = j.join();
          }
      }
  }

  impl Drop for WatcherHandle {
      fn drop(&mut self) {
          self.shutdown();
      }
  }

  #[cfg(test)]
  mod tests {
      use super::*;
      use core_foundation::date::CFAbsoluteTimeGetCurrent;
      use core_foundation::runloop::{
          kCFRunLoopDefaultMode, CFRunLoopAddTimer, CFRunLoopGetCurrent, CFRunLoopTimerCreate,
          CFRunLoopTimerRef,
      };
      use std::ptr;
      use std::sync::mpsc;

      /// A live-FSEvents/run-loop lifecycle test. It deterministically blocks
      /// the dispatch thread inside `CFRunLoopRun` by attaching a far-future
      /// timer (a run loop with no sources/timers returns *immediately*, which
      /// would make the test prove nothing), then verifies `stop()` breaks the
      /// loop and joins. A timeout watchdog fails loudly rather than hanging
      /// forever if `CFRunLoopStop` is ever lost. Marked `#[ignore]` because it
      /// drives a real CoreFoundation run loop; run it manually with
      /// `cargo test -p watcher -- --ignored`.
      #[test]
      #[ignore = "drives a real CFRunLoop; run manually with --ignored"]
      fn stop_is_idempotent_and_joins() {
          let (ready_tx, ready_rx) = mpsc::channel::<()>();
          let (rl_tx, rl_rx) = mpsc::channel::<usize>();

          let join = std::thread::spawn(move || {
              let rl = unsafe { CFRunLoopGetCurrent() };
              // Attach a far-future (year ~+100) one-shot timer so the run loop
              // has a source and blocks in CFRunLoopRun instead of returning
              // immediately. We never let it fire.
              unsafe {
                  let fire_at = CFAbsoluteTimeGetCurrent() + 3.15e9; // ~100 years
                  let timer: CFRunLoopTimerRef = CFRunLoopTimerCreate(
                      ptr::null(),     // default allocator
                      fire_at,         // first fire date
                      0.0,             // interval (one-shot)
                      0,               // flags
                      0,               // order
                      None,            // no callback (we never fire)
                      ptr::null_mut(), // no context
                  );
                  CFRunLoopAddTimer(rl, timer, kCFRunLoopDefaultMode);
              }
              rl_tx.send(rl as usize).unwrap();
              ready_tx.send(()).unwrap();
              // Run the loop; CFRunLoopStop from stop() returns it.
              unsafe { core_foundation::runloop::CFRunLoopRun() };
          });

          let rl = rl_rx.recv().unwrap() as CFRunLoopRef;
          let handle = new_handle(join, rl, ready_rx);

          // Run stop()+join under a watchdog: if CFRunLoopStop is ever lost the
          // test fails loudly instead of hanging the suite.
          let (done_tx, done_rx) = mpsc::channel::<()>();
          std::thread::spawn(move || {
              handle.stop(); // consumes; Drop also runs shutdown() but stopped==true.
              let _ = done_tx.send(());
          });
          match done_rx.recv_timeout(std::time::Duration::from_secs(5)) {
              Ok(()) => {} // stop() returned and the dispatch thread joined
              Err(_) => panic!("stop() did not return within 5s — CFRunLoopStop was lost"),
          }
      }
  }
  ```

- [ ] **Step 2: Wire the module and run.** In `crates/watcher/src/lib.rs` add after `mod trampoline;`:
  ```rust
  mod handle;
  pub use handle::WatcherHandle;
  ```
  First confirm the crate (and the ignored test) compiles, since the test is excluded from the default run:
  ```
  cargo test -p watcher stop_is_idempotent_and_joins
  ```
  Expected: the test compiles and is reported as `ignored` (`test result: ok. 0 passed; 0 failed; 1 ignored`). To exercise it manually:
  ```
  cargo test -p watcher stop_is_idempotent_and_joins -- --ignored --nocapture
  ```
  Expected: `1 passed`. The spawned thread enters `CFRunLoopRun` (blocked on the far-future timer), `stop()` calls `CFRunLoopStop`, the loop returns, the thread ends, and `join()` completes within the 5s watchdog.

- [ ] **Step 3: Commit.**
  ```
  git add crates/watcher/src/handle.rs crates/watcher/src/lib.rs && git commit -m "feat(watcher): WatcherHandle stops run loop and joins thread, idempotent"
  ```

---

### Task watcher-9: `start` — build the stream, spawn the run-loop thread, wire replay

The capstone of the FFI side. `start` converts `roots` into a `CFArray<CFString>`, boxes the `on_change` closure into a `Trampoline`, spawns a dedicated thread that creates the stream (with `sinceWhen = since` for **replay** or `kFSEventStreamEventIdSinceNow` when `since` is `None`), schedules it on the thread's run loop, starts it, signals readiness, and runs the loop. On loop exit it tears the stream down (`Stop` → `Invalidate` → `Release`) and frees the trampoline box. The flags are `NoDefer | WatchRoot` — directory-granular (we deliberately omit `FileEvents`, matching the contract).

**Files:**
- Create: `crates/watcher/src/start.rs`
- Modify: `crates/watcher/src/lib.rs`
- Test: `crates/watcher/tests/live_stream.rs` (integration, `#[ignore]`)

**Interfaces:**
- Consumes (from `core-foundation`): `CFArray`, `CFString`, `kCFRunLoopDefaultMode`, `CFRunLoopGetCurrent`, `CFRunLoopRun`, `kCFAllocatorDefault`.
- Consumes (crate-internal): `crate::ffi::*`, `crate::trampoline::{Trampoline, fsevents_callback}`, `crate::handle::new_handle`.
- Produces (verbatim per contract):
  ```rust
  pub fn start(
      roots: &[std::path::PathBuf],
      since: Option<EventId>,
      on_change: impl FnMut(&[std::path::PathBuf], EventId) + Send + 'static,
  ) -> WatcherHandle;
  ```

- [ ] **Step 1: Implement `start`.** Create `crates/watcher/src/start.rs`:
  ```rust
  //! `start`: build the FSEvent stream, run it on a dedicated thread.
  //!
  //! Replay: when `since` is Some(id), the stream is created with
  //! `sinceWhen = id` so FSEvents replays every directory that changed while
  //! we were offline; those replayed events flow through the same on_change
  //! reconciliation path as live ones. `None` => kFSEventStreamEventIdSinceNow
  //! (future changes only).

  use crate::ffi::{
      FSEventStreamContext, FSEventStreamCreate, FSEventStreamInvalidate, FSEventStreamRelease,
      FSEventStreamScheduleWithRunLoop, FSEventStreamStart, FSEventStreamStop,
      K_FS_EVENT_STREAM_CREATE_FLAG_NO_DEFER, K_FS_EVENT_STREAM_CREATE_FLAG_WATCH_ROOT,
      K_FS_EVENT_STREAM_EVENT_ID_SINCE_NOW,
  };
  use crate::handle::new_handle;
  use crate::trampoline::{fsevents_callback, Trampoline};
  use crate::{EventId, WatcherHandle};
  use core_foundation::array::CFArray;
  use core_foundation::base::TCFType;
  use core_foundation::runloop::{
      kCFRunLoopDefaultMode, CFRunLoopGetCurrent, CFRunLoopRun,
  };
  use core_foundation::string::CFString;
  use std::os::raw::c_void;
  use std::path::PathBuf;
  use std::ptr;
  use std::sync::mpsc;

  /// Start watching `roots`. See module docs for the replay semantics.
  pub fn start(
      roots: &[PathBuf],
      since: Option<EventId>,
      on_change: impl FnMut(&[PathBuf], EventId) + Send + 'static,
  ) -> WatcherHandle {
      // Box the closure behind a Trampoline; its raw ptr rides in `info`.
      let tramp = Box::new(Trampoline {
          on_change: Box::new(on_change),
      });
      let info = Box::into_raw(tramp) as *mut c_void;

      // Owned path strings moved into the thread (CFArray must be built there
      // so the run loop and stream share one thread).
      let root_strings: Vec<String> = roots
          .iter()
          .map(|p| p.to_string_lossy().into_owned())
          .collect();

      let since_when = since.unwrap_or(K_FS_EVENT_STREAM_EVENT_ID_SINCE_NOW);

      let (ready_tx, ready_rx) = mpsc::channel::<()>();
      let (rl_tx, rl_rx) = mpsc::channel::<usize>();

      // `info` is a raw pointer; wrap so it can cross the thread boundary.
      let info_usize = info as usize;

      let join = std::thread::spawn(move || {
          let cf_paths: CFArray<CFString> = CFArray::from_CFTypes(
              &root_strings
                  .iter()
                  .map(|s| CFString::new(s))
                  .collect::<Vec<_>>(),
          );

          let mut context = FSEventStreamContext {
              version: 0,
              info: info_usize as *mut c_void,
              retain: ptr::null(),
              release: ptr::null(),
              copy_description: ptr::null(),
          };

          let flags = K_FS_EVENT_STREAM_CREATE_FLAG_NO_DEFER
              | K_FS_EVENT_STREAM_CREATE_FLAG_WATCH_ROOT;

          // SAFETY: all args are valid: allocator default (null), our callback,
          // our context, a live CFArray of CFStrings, a valid since id, latency
          // 1.0s, dir-granular flags. FSEventStreamCreate retains cf_paths.
          let stream = unsafe {
              FSEventStreamCreate(
                  ptr::null(), // kCFAllocatorDefault
                  fsevents_callback,
                  &mut context,
                  cf_paths.as_concrete_TypeRef(),
                  since_when,
                  1.0, // latency seconds: coalesce bursts
                  flags,
              )
          };

          // Schedule on THIS thread's run loop and start.
          let run_loop = unsafe { CFRunLoopGetCurrent() };
          // SAFETY: stream just created; run_loop is this thread's loop.
          unsafe {
              FSEventStreamScheduleWithRunLoop(stream, run_loop, kCFRunLoopDefaultMode);
              let _started: u8 = FSEventStreamStart(stream);
          }

          // Publish run loop ptr + signal readiness to the constructor.
          let _ = rl_tx.send(run_loop as usize);
          let _ = ready_tx.send(());

          // Block here until WatcherHandle::stop()/drop calls CFRunLoopStop.
          // SAFETY: standard CF run loop on a thread we own.
          unsafe { CFRunLoopRun() };

          // Teardown after the loop returns.
          // SAFETY: stream still valid; tear down in the required order.
          unsafe {
              FSEventStreamStop(stream);
              FSEventStreamInvalidate(stream);
              FSEventStreamRelease(stream);
          }

          // Free the trampoline box exactly once, now that no callback can
          // fire (stream invalidated).
          // SAFETY: info_usize is the Box<Trampoline> we leaked in start().
          let _reclaimed: Box<Trampoline> =
              unsafe { Box::from_raw(info_usize as *mut Trampoline) };
      });

      let run_loop_ptr = rl_rx.recv().expect("watcher thread died before run loop");
      new_handle(
          join,
          run_loop_ptr as core_foundation::runloop::CFRunLoopRef,
          ready_rx,
      )
  }
  ```
  Wire it in `crates/watcher/src/lib.rs` after `mod handle;` and export:
  ```rust
  mod start;
  pub use start::start;
  ```

- [ ] **Step 2: Compile the whole crate (this also link-checks the FSEvents symbols).**
  ```
  cargo build -p watcher
  ```
  Expected: builds clean. This is the first call site of `FSEventStreamCreate`/`Start`/`Stop`/`Invalidate`/`Release`, so the linker now resolves them against the system `CoreServices` framework (pulled transitively via `core-foundation`/`fsevent-sys`). If you hit `Undefined symbols for ... FSEventStreamCreate`, add a `build.rs` that emits `cargo:rustc-link-lib=framework=CoreServices` to `crates/watcher` — but on macOS with `core-foundation` 0.9 present this is normally already linked.

- [ ] **Step 3: Write the `#[ignore]` live integration test.** Create `crates/watcher/tests/live_stream.rs`:
  ```rust
  use std::fs;
  use std::path::PathBuf;
  use std::sync::mpsc;
  use std::time::Duration;

  /// Real FSEvents delivery is timing-dependent (kernel coalescing + ~1s
  /// latency). This test is `#[ignore]` by default; run it explicitly with
  /// `cargo test -p watcher --test live_stream -- --ignored --nocapture`.
  /// It is inherently flaky on a busy machine and is NOT part of CI's gate.
  #[test]
  #[ignore = "real FSEvents delivery is timing-dependent; run manually"]
  fn live_stream_reports_a_change() {
      let tmp = tempfile::tempdir().unwrap();
      let root: PathBuf = tmp.path().to_path_buf();

      let (tx, rx) = mpsc::channel::<(Vec<PathBuf>, u64)>();
      let handle = watcher::start(&[root.clone()], None, move |paths, id| {
          let _ = tx.send((paths.to_vec(), id));
      });

      // Give the stream a beat to arm, then make a change.
      std::thread::sleep(Duration::from_millis(500));
      fs::write(root.join("touched.txt"), b"x").unwrap();

      // FSEvents latency is ~1s; wait generously.
      let got = rx.recv_timeout(Duration::from_secs(10));
      handle.stop();

      let (paths, id) = got.expect("expected an FSEvents batch within 10s");
      assert!(id > 0, "event id should be a real FSEvents id, got {id}");
      assert!(
          paths.iter().any(|p| p.starts_with(&root)),
          "expected a path under {root:?}, got {paths:?}"
      );
  }
  ```

- [ ] **Step 4: Confirm the ignored test compiles and is skipped by default.**
  ```
  cargo test -p watcher --test live_stream
  ```
  Expected: `running 1 test ... test live_stream_reports_a_change ... ignored`, `0 passed; 0 failed; 1 ignored`. Then, optionally, run it for real:
  ```
  cargo test -p watcher --test live_stream -- --ignored --nocapture
  ```
  Expected (on a machine with the temp dir watchable): `1 passed` after up to a few seconds. If it times out, the FS may be a network/virtual mount FSEvents does not service — note it and rely on the unit-tested marshalling/trampoline for correctness.

- [ ] **Step 5: Commit.**
  ```
  git add crates/watcher/src/start.rs crates/watcher/src/lib.rs crates/watcher/tests/live_stream.rs && git commit -m "feat(watcher): start() builds FSEvent stream on dedicated run-loop thread with replay"
  ```

---

### Task watcher-10: Public API surface lock + crate doc test

A final small gate: assert the crate's public surface matches the contract exactly (`EventId`, `WatcherHandle`, `start`, `reconcile`, `Diff`) so a careless later edit can't silently change it, and add a doctest that exercises `reconcile` end-to-end as living documentation.

**Files:**
- Modify: `crates/watcher/src/lib.rs`
- Test: doctest in `crates/watcher/src/lib.rs` + inline `#[cfg(test)]`

**Interfaces:**
- Consumes: `core::Index` (verbatim).
- Produces: no new symbols; documents and pins the existing ones.

- [ ] **Step 1: Write the failing surface-lock test + crate doc.** Replace the top of `crates/watcher/src/lib.rs` with this fully-wired version (keep the existing `mod`/`pub use` lines below the doc comment):
  ```rust
  //! FSEvents-based incremental watcher + replay, plus directory
  //! reconciliation used by the daemon's `on_change`.
  //!
  //! # Reconcile example
  //! ```
  //! let mut index = core::Index::new();
  //! let dir = index.add_entry(None, "/d", true, 0, 0);
  //! index.add_entry(Some(dir), "old.txt", false, 1, 1);
  //! // `reconcile` would re-scan `/d` from disk; here we show the type:
  //! let diff: watcher::Diff = watcher::Diff::default();
  //! assert!(diff.is_empty());
  //! let _ = (index, dir);
  //! ```

  mod ffi;
  mod handle;
  mod marshal;
  mod reconcile;
  mod start;
  mod trampoline;

  /// FSEventStreamEventId — the replayable FSEvents sequence number.
  pub type EventId = u64;

  pub use handle::WatcherHandle;
  pub use reconcile::{reconcile, Diff};
  pub use start::start;
  ```
  Add an inline surface-lock test at the bottom of `crates/watcher/src/lib.rs`:
  ```rust
  #[cfg(test)]
  mod surface_tests {
      use super::*;
      use std::path::PathBuf;

      // `start`'s third parameter is `impl FnMut(..) + Send + 'static`. That
      // anonymous generic cannot be named via turbofish, so we lock its bound
      // with a helper that accepts the same `impl Trait`: if `start`'s closure
      // bound ever drifts, this helper (and a real call below) stops compiling.
      fn _accepts_on_change(_f: impl FnMut(&[PathBuf], EventId) + Send + 'static) {}

      #[test]
      fn public_surface_signatures_match_contract() {
          // EventId is u64.
          let _id: EventId = 7u64;

          // The on_change bound matches the contract: a real closure of that
          // shape is accepted by a helper carrying the identical `impl` bound.
          _accepts_on_change(|_paths: &[PathBuf], _id: EventId| {});

          // `start` itself is exercised against a temp dir (no asserts on
          // timing-dependent delivery), proving the full signature compiles and
          // links: roots slice, Option<EventId>, and an inline closure.
          let tmp = tempfile::tempdir().expect("tempdir");
          let roots = vec![tmp.path().to_path_buf()];
          let handle = start(&roots, None, |_paths: &[PathBuf], _id: EventId| {});
          handle.stop();

          // reconcile has the exact contract signature.
          let _r: fn(&mut core::Index, &std::path::Path) -> Diff = reconcile;

          // Diff fields exist and default is empty.
          let d = Diff::default();
          assert!(d.added.is_empty() && d.removed.is_empty() && d.updated.is_empty());
      }
  }
  ```
  Note: the `_accepts_on_change` helper carries `start`'s exact `impl FnMut(&[PathBuf], EventId) + Send + 'static` bound (which cannot be named via turbofish), and the live `start(&roots, None, ..)` call locks the full parameter list against the contract. The `reconcile` `fn`-pointer coercion locks that signature too.

- [ ] **Step 2: Run the surface lock + doctest and observe.**
  ```
  cargo test -p watcher surface
  ```
  Expected: `test surface_tests::public_surface_signatures_match_contract ... ok`. If `_accepts_on_change` or the `start(&roots, None, ..)` call fails to compile, the `start` signature drifted from the contract — fix `start`, not the test.
  Then run the doctest:
  ```
  cargo test -p watcher --doc
  ```
  Expected: `test crates/watcher/src/lib.rs - (line ...) ... ok`, `1 passed`.

- [ ] **Step 3: Run the entire watcher suite to confirm nothing regressed.**
  ```
  cargo test -p watcher
  ```
  Expected: all unit tests in `reconcile`, `marshal`, `trampoline`, `handle`, `surface_tests` pass; the `reconcile_io` integration tests pass; `live_stream` shows `1 ignored`; the doctest passes. A representative tail: `test result: ok. N passed; 0 failed; 1 ignored`.

- [ ] **Step 4: Commit.**
  ```
  git add crates/watcher/src/lib.rs && git commit -m "test(watcher): lock public API surface and add reconcile doctest"
  ```
```

---

I have full context now. Let me write the daemon crate plan, matching the interface contracts verbatim.

## Orchestrator & socket server (crates/daemon)

This crate is the conductor. It owns the `Config` struct (paths, roots, excludes), builds the in-memory `core::Index` at startup (from a `persist` snapshot if present, otherwise via `scanner::full_scan`), wraps it in an `Arc<RwLock<Index>>`, runs a `watcher` to keep it fresh, and serves `ipc` queries over a Unix domain socket. There is **no async runtime** — everything is std threads + `std::sync::RwLock`.

Read this before starting, because almost nothing here is obvious:

- **`crates/daemon/Cargo.toml`** depends on exactly: `core`, `scanner`, `watcher`, `persist`, `ipc` (path deps inside the workspace) plus `toml` and `serde` for config parsing, and `libc` for the shutdown signal handler. It may NOT depend on `bincode`, `serde_json`, `clap`, or any FFI crate directly — those are encapsulated by the crates we consume.
- **`Mode` and `Request`/`Response`** come from `ipc` (which re-exports `core::Mode`). We never import `core::Mode` directly in daemon; we use `ipc::Mode` so there is a single path.
- **The index never stores full paths.** `Index::search` returns reconstructed `Vec<PathBuf>`; we convert each to a `String` (lossy is unacceptable for arbitrary bytes, but our names are stored UTF-8 in the arena, so `PathBuf -> String` via `to_string_lossy().into_owned()` is correct for our data and is what `ipc::Response.paths: Vec<String>` expects).
- **The accept loop is single-threaded by design here.** A correct multi-client daemon would spawn a thread per connection; we DO spawn a thread per connection so a slow client cannot block others, and each handler takes a fresh clone of the `Arc<RwLock<Index>>`. The reconciliation closure passed to the watcher takes a *write* lock; query handlers take a *read* lock. Multiple readers can run concurrently; a write briefly excludes them. That is the whole concurrency story.
- **Stale socket files** must be unlinked before `bind`, or `bind` fails with `EADDRINUSE`. We unlink unconditionally (ignoring `NotFound`) before binding.
- **Dirty flag + periodic save.** A background timer thread wakes every `SAVE_INTERVAL` and, if an `AtomicBool` "dirty" flag is set (set by the watcher callback whenever it mutates the index), calls `persist::save` and clears the flag. On shutdown signal (SIGTERM/SIGINT) we save once more synchronously.
- A `#[cfg(test)]` seam is required because `Config::load` and `run` touch the real home directory and block forever. We factor the testable pieces (`build_index`, `serve_request`, `default_support_dir`, `Config::with_paths`-style construction) into plain functions that take injected paths, and unit-test those over `tempfile::TempDir`. `tempfile` is a `dev-dependency` only.

Workspace layout for this crate:

```
crates/daemon/
  Cargo.toml
  src/
    lib.rs         # pub mod config; pub mod index_build; pub mod fda; pub mod server; pub mod run; re-exports Config, run
    config.rs      # Config struct + load() + path helpers
    index_build.rs # build_index(): snapshot-or-scan
    fda.rs         # full_disk_access_ok() probe + warn_if_no_full_disk_access()
    server.rs      # socket bind, accept loop, per-connection serve_request
    run.rs         # run(config) -> ! : FDA check, wires watcher + server + persistence
  tests/
    config_test.rs
    index_build_test.rs
    server_test.rs
    persist_save_test.rs
```

Constants used across tasks (defined once in `lib.rs`, Task daemon-1):

```rust
/// How often the background timer thread checks the dirty flag and persists.
pub const SAVE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);
/// Max number of paths streamed in a single ipc::Response batch.
pub const BATCH_SIZE: usize = 256;
```

---

### Task daemon-1: Shared constants and module wiring (crate skeleton already exists from workspace-2)

**Files:**
- Modify: `crates/daemon/src/lib.rs`
- Create: `crates/daemon/src/config.rs`, `crates/daemon/src/index_build.rs`, `crates/daemon/src/fda.rs`, `crates/daemon/src/server.rs`, `crates/daemon/src/run.rs` (empty module stubs)

**Interfaces:**
- Consumes: nothing yet (scaffolding). Workspace members `core`, `scanner`, `watcher`, `persist`, `ipc` exist as sibling crates per the contracts.
- Produces:
  - `pub const SAVE_INTERVAL: std::time::Duration`
  - `pub const BATCH_SIZE: usize`
  - module declarations `pub mod config; pub mod index_build; pub mod fda; pub mod server; pub mod run;`

Steps:

- [ ] **Step 1: Verify the `daemon` skeleton exists (do NOT recreate its manifest).** Workspace-2 already registered `"crates/daemon"` in the workspace members and created `crates/daemon/Cargo.toml` with the five internal path deps plus `serde.workspace = true`, `toml.workspace = true`, `libc.workspace = true`, and `tempfile.workspace = true` under `[dev-dependencies]`, plus the empty `crates/daemon/src/lib.rs` and `src/main.rs`. Confirm:
  ```
  test -f crates/daemon/Cargo.toml && cargo metadata --format-version 1 --no-deps -q >/dev/null && echo OK
  ```
  Expected: prints `OK`. Do not edit the manifest or workspace `members` in this task — `daemon`'s full dependency set (`serde`, `toml`, `libc`, dev `tempfile`) is already wired by workspace-2.

- [ ] **Step 2: Write `crates/daemon/src/lib.rs`** with the module wiring, shared constants, and the public re-exports the rest of the workspace (and tests) will use. Replace the placeholder doc-comment body created by workspace-2.
  ```rust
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
  ```
  Each module file must exist for this to compile, so create empty stub files now so `cargo check` is green:
  - `crates/daemon/src/config.rs` containing only `// filled in Task daemon-2`
  - `crates/daemon/src/index_build.rs` containing only `// filled in Task daemon-4`
  - `crates/daemon/src/fda.rs` containing only `// filled in Task daemon-4b`
  - `crates/daemon/src/server.rs` containing only `// filled in Task daemon-5`
  - `crates/daemon/src/run.rs` containing only `// filled in Task daemon-9`

- [ ] **Step 3: Run a workspace check and observe it compiles.**
  ```
  cargo check -p daemon
  ```
  Expected: `Finished` with no errors (the four stub modules are empty files, which are valid Rust modules). If you see "file not found for module", you missed creating a stub in Step 2.

- [ ] **Step 4: Commit the scaffold.** The manifest and workspace membership are owned by workspace-2; only `lib.rs` and the new module stubs change here.
  ```
  git add crates/daemon/src/lib.rs crates/daemon/src/config.rs crates/daemon/src/index_build.rs crates/daemon/src/fda.rs crates/daemon/src/server.rs crates/daemon/src/run.rs && git commit -m "feat(daemon): add shared constants and module wiring"
  ```

---

### Task daemon-2: `Config` struct + path helpers

**Files:**
- Modify: `crates/daemon/src/config.rs`
- Test: `crates/daemon/tests/config_test.rs` (Create)

**Interfaces:**
- Consumes:
  - `scanner::Excludes` and `scanner::Excludes::defaults() -> Excludes` (from the scanner contract).
- Produces:
  - ```rust
    pub struct Config {
        pub roots: Vec<std::path::PathBuf>,
        pub excludes: scanner::Excludes,
        pub socket_path: std::path::PathBuf,
        pub snapshot_path: std::path::PathBuf,
    }
    ```
  - `pub fn load() -> std::io::Result<Config>`
  - `pub fn default_support_dir() -> std::io::Result<std::path::PathBuf>`
  - `pub fn from_support_dir(dir: &std::path::Path) -> Config` (test seam: builds default `Config` rooted at an injected support dir)

The reason for `from_support_dir`: `load()` must read the real `$HOME`, which is untestable and machine-specific. We split path-derivation (testable) from environment lookup (thin, untested wrapper).

Steps:

- [ ] **Step 1: Write the failing test** that pins the path-derivation behavior. Create `crates/daemon/tests/config_test.rs`:
  ```rust
  use std::path::PathBuf;

  #[test]
  fn from_support_dir_derives_socket_and_snapshot_paths() {
      let dir = PathBuf::from("/tmp/mac-everything-test-support");
      let cfg = daemon::config::from_support_dir(&dir);

      assert_eq!(cfg.roots, vec![PathBuf::from("/")]);
      assert_eq!(cfg.socket_path, dir.join("mac-everything.sock"));
      assert_eq!(cfg.snapshot_path, dir.join("snapshot.bin"));
      // Default excludes must include the firmlink-dedup prefix.
      assert!(cfg
          .excludes
          .prefixes
          .iter()
          .any(|p| p == &PathBuf::from("/System")));
  }
  ```

- [ ] **Step 2: Run the test and observe the EXACT failure.**
  ```
  cargo test -p daemon --test config_test
  ```
  Expected: compile error `error[E0433]: failed to resolve: ... from_support_dir` (the function does not exist yet). This confirms the test targets the right symbol.

- [ ] **Step 3: Implement `Config` + `from_support_dir`** (minimal, no env access yet). Replace the contents of `crates/daemon/src/config.rs`:
  ```rust
  use std::path::{Path, PathBuf};

  use scanner::Excludes;

  /// Daemon runtime configuration (loaded from config.toml, with defaults).
  #[derive(Debug, Clone)]
  pub struct Config {
      pub roots: Vec<PathBuf>,
      pub excludes: Excludes,
      pub socket_path: PathBuf,
      pub snapshot_path: PathBuf,
  }

  /// Build a default `Config` whose support files live under `dir`.
  /// Pure path arithmetic; no IO. The test seam for `load`.
  pub fn from_support_dir(dir: &Path) -> Config {
      Config {
          roots: vec![PathBuf::from("/")],
          excludes: Excludes::defaults(),
          socket_path: dir.join("mac-everything.sock"),
          snapshot_path: dir.join("snapshot.bin"),
      }
  }
  ```

- [ ] **Step 4: Run the test and observe PASS.**
  ```
  cargo test -p daemon --test config_test
  ```
  Expected: `test from_support_dir_derives_socket_and_snapshot_paths ... ok` and `test result: ok. 1 passed`.

- [ ] **Step 5: Commit.**
  ```
  git add crates/daemon/src/config.rs crates/daemon/tests/config_test.rs && git commit -m "feat(daemon): Config struct and path helpers via from_support_dir"
  ```

---

### Task daemon-3: `Config::load`, support-dir creation, and config.toml overlay

**Files:**
- Modify: `crates/daemon/src/config.rs`
- Test: `crates/daemon/tests/config_test.rs` (Modify — add overlay tests)

**Interfaces:**
- Consumes:
  - `scanner::Excludes { pub prefixes: Vec<PathBuf>, pub names: Vec<String> }` (public fields, from the scanner contract) — used to overwrite excludes when the user supplies them.
- Produces:
  - `impl Config { pub fn load() -> std::io::Result<Config> }`
  - `pub fn default_support_dir() -> std::io::Result<std::path::PathBuf>`
  - `pub fn load_from_support_dir(dir: &std::path::Path) -> std::io::Result<Config>` (test seam: applies the config.toml overlay over `from_support_dir`)

`config.toml` schema (all keys optional):
```toml
roots = ["/Users/me/code"]
exclude_prefixes = ["/System", "/dev"]
exclude_names = [".Trashes"]
```
If `config.toml` is absent, defaults are used. If a key is present, it fully replaces the corresponding default (no merging — simplest sane rule, documented here so the reviewer does not expect a union).

Steps:

- [ ] **Step 1: Write the failing overlay test.** Append to `crates/daemon/tests/config_test.rs`:
  ```rust
  use std::fs;

  #[test]
  fn load_from_support_dir_applies_config_toml_overlay() {
      let tmp = tempfile::tempdir().unwrap();
      let dir = tmp.path();
      fs::write(
          dir.join("config.toml"),
          r#"
  roots = ["/Users/me/code"]
  exclude_prefixes = ["/opt"]
  exclude_names = [".git"]
  "#,
      )
      .unwrap();

      let cfg = daemon::config::load_from_support_dir(dir).unwrap();
      assert_eq!(cfg.roots, vec![PathBuf::from("/Users/me/code")]);
      assert_eq!(cfg.excludes.prefixes, vec![PathBuf::from("/opt")]);
      assert_eq!(cfg.excludes.names, vec![".git".to_string()]);
      // Paths still derive from the support dir.
      assert_eq!(cfg.socket_path, dir.join("mac-everything.sock"));
  }

  #[test]
  fn load_from_support_dir_without_toml_uses_defaults() {
      let tmp = tempfile::tempdir().unwrap();
      let cfg = daemon::config::load_from_support_dir(tmp.path()).unwrap();
      assert_eq!(cfg.roots, vec![PathBuf::from("/")]);
      assert!(cfg
          .excludes
          .prefixes
          .iter()
          .any(|p| p == &PathBuf::from("/System")));
  }
  ```
  Add `tempfile` is already a dev-dependency (Task daemon-1), so no Cargo change is needed.

- [ ] **Step 2: Run and observe the EXACT failure.**
  ```
  cargo test -p daemon --test config_test
  ```
  Expected: compile error `error[E0433]: failed to resolve: ... load_from_support_dir` — the seam does not exist yet.

- [ ] **Step 3: Implement the overlay + env wrappers.** Append to `crates/daemon/src/config.rs`:
  ```rust
  use std::fs;
  use std::io;

  use serde::Deserialize;

  /// On-disk shape of config.toml. Every field is optional; a present field
  /// fully replaces the corresponding default (no merge).
  #[derive(Debug, Default, Deserialize)]
  struct FileConfig {
      #[serde(default)]
      roots: Option<Vec<PathBuf>>,
      #[serde(default)]
      exclude_prefixes: Option<Vec<PathBuf>>,
      #[serde(default)]
      exclude_names: Option<Vec<String>>,
  }

  /// Build a `Config` for `dir`, overlaying `dir/config.toml` if it exists.
  /// Absent file => defaults. Present-but-malformed file => Err.
  pub fn load_from_support_dir(dir: &Path) -> io::Result<Config> {
      let mut cfg = from_support_dir(dir);
      let toml_path = dir.join("config.toml");
      match fs::read_to_string(&toml_path) {
          Ok(text) => {
              let parsed: FileConfig = toml::from_str(&text)
                  .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
              if let Some(roots) = parsed.roots {
                  cfg.roots = roots;
              }
              if let Some(prefixes) = parsed.exclude_prefixes {
                  cfg.excludes.prefixes = prefixes;
              }
              if let Some(names) = parsed.exclude_names {
                  cfg.excludes.names = names;
              }
          }
          Err(e) if e.kind() == io::ErrorKind::NotFound => {}
          Err(e) => return Err(e),
      }
      Ok(cfg)
  }

  impl Config {
      /// Build the default config from the standard support directory,
      /// creating that directory if missing and overlaying config.toml.
      pub fn load() -> io::Result<Config> {
          let dir = default_support_dir()?;
          fs::create_dir_all(&dir)?;
          load_from_support_dir(&dir)
      }
  }

  /// `~/Library/Application Support/mac-everything`. Errors if `$HOME` is unset.
  pub fn default_support_dir() -> io::Result<PathBuf> {
      let home = std::env::var_os("HOME")
          .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))?;
      Ok(PathBuf::from(home)
          .join("Library")
          .join("Application Support")
          .join("mac-everything"))
  }
  ```

- [ ] **Step 4: Run and observe PASS.**
  ```
  cargo test -p daemon --test config_test
  ```
  Expected: `test result: ok. 4 passed` (the two from daemon-2 plus the two new ones).

- [ ] **Step 5: Commit.**
  ```
  git add crates/daemon/src/config.rs crates/daemon/tests/config_test.rs && git commit -m "feat(daemon): Config::load with config.toml overlay and support-dir creation"
  ```

---

### Task daemon-4: Startup index build — load snapshot or full-scan

**Files:**
- Modify: `crates/daemon/src/index_build.rs`
- Test: `crates/daemon/tests/index_build_test.rs` (Create)

**Interfaces:**
- Consumes:
  - `persist::load(path: &Path) -> io::Result<Option<(core::Index, u64)>>` (returns `Ok(None)` if absent, `Err` on corruption; caller treats both None and Err as "fall back to full scan").
  - `scanner::full_scan(roots: &[PathBuf], excludes: &scanner::Excludes, index: &mut core::Index)`.
  - `core::Index::new() -> core::Index`.
  - `core::Index::search(&self, query: &str, mode: core::Mode, case_sensitive: bool, limit: usize) -> Vec<PathBuf>` (used by the test to assert the built index contains scanned files).
- Produces:
  - `pub fn build_index(config: &crate::config::Config) -> (core::Index, u64)` — returns the live index plus the `last_event_id` to resume the watcher from (`0` when a fresh scan was performed).

Semantics, documented because the contract demands "treat both None and Err as full scan":
1. `persist::load(&config.snapshot_path)` → `Ok(Some((idx, id)))` ⇒ use `(idx, id)`.
2. `Ok(None)` **or** `Err(_)` ⇒ build a fresh `core::Index`, run `scanner::full_scan` into it, return `(idx, 0)`.

Steps:

- [ ] **Step 1: Write the failing test** over a tempdir with injected paths. Create `crates/daemon/tests/index_build_test.rs`:
  ```rust
  use std::fs;
  use std::path::PathBuf;

  use ipc::Mode;

  #[test]
  fn build_index_falls_back_to_full_scan_when_no_snapshot() {
      let tmp = tempfile::tempdir().unwrap();
      // A small tree to scan.
      let root = tmp.path().join("tree");
      fs::create_dir_all(&root).unwrap();
      fs::write(root.join("alpha.txt"), b"a").unwrap();
      fs::write(root.join("beta.txt"), b"b").unwrap();

      let support = tmp.path().join("support");
      fs::create_dir_all(&support).unwrap();
      let mut cfg = daemon::config::from_support_dir(&support);
      // Point the scan at our temp tree; snapshot path is absent on disk.
      cfg.roots = vec![root.clone()];
      cfg.excludes = scanner::Excludes::default();

      let (index, last_event_id) = daemon::index_build::build_index(&cfg);
      assert_eq!(last_event_id, 0, "fresh scan resumes from event id 0");

      let hits = index.search("alpha", Mode::Substr, false, 10);
      assert!(
          hits.iter().any(|p| p == &root.join("alpha.txt")),
          "scanned file must be searchable, got {hits:?}"
      );
  }
  ```

- [ ] **Step 2: Run and observe the EXACT failure.**
  ```
  cargo test -p daemon --test index_build_test
  ```
  Expected: compile error `error[E0433]: failed to resolve: ... build_index` — not yet defined.

- [ ] **Step 3: Implement `build_index`.** Replace the contents of `crates/daemon/src/index_build.rs`:
  ```rust
  use crate::config::Config;

  /// Build the in-memory index at startup.
  ///
  /// Returns `(index, last_event_id)`. If a valid snapshot exists it is loaded
  /// and its resume event id is returned. If the snapshot is absent OR corrupt
  /// (both surfaced by `persist::load`), we fall back to a full disk scan and
  /// resume from event id 0.
  pub fn build_index(config: &Config) -> (core::Index, u64) {
      match persist::load(&config.snapshot_path) {
          Ok(Some((index, last_event_id))) => (index, last_event_id),
          Ok(None) | Err(_) => {
              let mut index = core::Index::new();
              scanner::full_scan(&config.roots, &config.excludes, &mut index);
              (index, 0)
          }
      }
  }
  ```

- [ ] **Step 4: Run and observe PASS.**
  ```
  cargo test -p daemon --test index_build_test
  ```
  Expected: `test build_index_falls_back_to_full_scan_when_no_snapshot ... ok`.

- [ ] **Step 5: Add the snapshot-hit path test.** Append to `crates/daemon/tests/index_build_test.rs`:
  ```rust
  #[test]
  fn build_index_uses_snapshot_when_present() {
      let tmp = tempfile::tempdir().unwrap();
      let support = tmp.path().join("support");
      fs::create_dir_all(&support).unwrap();
      let mut cfg = daemon::config::from_support_dir(&support);
      cfg.roots = vec![PathBuf::from("/nonexistent-should-not-be-scanned")];

      // Hand-build an index and persist it, so load() returns Ok(Some(..)).
      let mut idx = core::Index::new();
      let root = idx.add_entry(None, "snapshot-root", true, 0, 0);
      idx.add_entry(Some(root), "gamma.txt", false, 3, 7);
      persist::save(&idx, 42, &cfg.snapshot_path).unwrap();

      let (index, last_event_id) = daemon::index_build::build_index(&cfg);
      assert_eq!(last_event_id, 42, "must resume from the snapshot's event id");
      let hits = index.search("gamma", Mode::Substr, false, 10);
      assert_eq!(hits.len(), 1, "snapshot content must be searchable: {hits:?}");
  }
  ```

- [ ] **Step 6: Run the whole file and observe both pass.**
  ```
  cargo test -p daemon --test index_build_test
  ```
  Expected: `test result: ok. 2 passed`.

- [ ] **Step 7: Commit.**
  ```
  git add crates/daemon/src/index_build.rs crates/daemon/tests/index_build_test.rs && git commit -m "feat(daemon): build_index loads snapshot or falls back to full scan"
  ```

---

### Task daemon-4b: Full Disk Access detection & prompt

Spec §5 (and §2.3 权限墙/TCC, §4.2) requires the daemon to DETECT missing Full Disk Access (FDA) at startup and PROMPT the user toward "System Settings > Privacy & Security > Full Disk Access" — rather than silently building a partial index, which is exactly what happens today (`scanner::full_scan` quietly `continue`s past unreadable directories). Without FDA, the scan skips TCC-protected locations (`~/Library/Mail`, the Messages store, etc.) and the user gets an incomplete index with no warning.

This task adds a testable probe `full_disk_access_ok(probe_path: &Path) -> bool` that returns `false` when reading a known TCC-protected path is denied (`io::ErrorKind::PermissionDenied`, i.e. EACCES/EPERM) and `true` otherwise, plus a thin wrapper `warn_if_no_full_disk_access()` that probes the real protected location and, on denial, prints the System Settings guidance to **stderr** and logs that the index may be incomplete. `run()` calls the wrapper right before the startup index build so the user sees the prompt before (and around) the scan. The probe is pure enough to unit-test by injecting an unreadable path created in a `tempfile::TempDir`.

**Files:**
- Modify: `crates/daemon/src/fda.rs`
- Test: inline `#[cfg(test)]` module in `crates/daemon/src/fda.rs`
- (Wiring into `run()` lands in daemon-9, which already calls `warn_if_no_full_disk_access()` as `run`'s first step.)

**Interfaces:**
- Consumes:
  - `std::fs`, `std::io`, `std::path::Path` only (no cross-crate dependency; `libc` is already a daemon dependency but is not needed here — `io::ErrorKind::PermissionDenied` already maps EACCES/EPERM).
- Produces:
  ```rust
  /// True if `probe_path` is readable (FDA-granted for that location); false if
  /// reading it is denied (EACCES/EPERM => io::ErrorKind::PermissionDenied).
  /// Any other error (e.g. NotFound) is treated as "not a permission problem"
  /// and returns true, so a missing path never produces a spurious warning.
  pub fn full_disk_access_ok(probe_path: &std::path::Path) -> bool;

  /// Probe the real TCC-protected location and, if access is denied, print the
  /// System Settings guidance to stderr. Returns false iff a warning was emitted.
  pub fn warn_if_no_full_disk_access() -> bool;
  ```

Steps:

- [ ] **Step 1: Write the failing test** over injected paths in a tempdir. The "denied" case is simulated by a directory whose permissions forbid reading; the "granted" case by a readable directory; the "missing" case by a path that does not exist (must NOT warn). Replace the contents of `crates/daemon/src/fda.rs` with the test first (red — the function does not exist yet):
  ```rust
  //! Full Disk Access (FDA / TCC) detection. macOS-only behavior, but the probe
  //! is plain filesystem IO so it is unit-testable over an injected path.

  #[cfg(test)]
  mod tests {
      use super::*;
      use std::fs;
      use std::os::unix::fs::PermissionsExt;
      use std::path::PathBuf;

      #[test]
      fn unreadable_path_reports_no_access() {
          let tmp = tempfile::tempdir().unwrap();
          let locked = tmp.path().join("locked");
          fs::create_dir(&locked).unwrap();
          fs::write(locked.join("secret"), b"x").unwrap();
          // Remove all permission bits so reading the directory is denied
          // (EACCES => io::ErrorKind::PermissionDenied).
          fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

          let denied = !full_disk_access_ok(&locked);

          // Restore perms so the TempDir can be cleaned up regardless of result.
          fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
          assert!(denied, "an unreadable directory must report no FDA");
      }

      #[test]
      fn readable_path_reports_access() {
          let tmp = tempfile::tempdir().unwrap();
          let open = tmp.path().join("open");
          fs::create_dir(&open).unwrap();
          fs::write(open.join("file"), b"x").unwrap();
          assert!(full_disk_access_ok(&open), "a readable directory must report FDA ok");
      }

      #[test]
      fn missing_path_does_not_report_denial() {
          let missing = PathBuf::from("/no/such/path/should/exist/here");
          assert!(
              full_disk_access_ok(&missing),
              "a missing path is not a permission problem; must not warn"
          );
      }
  }
  ```

- [ ] **Step 2: Run the test and observe the EXACT failure.**
  ```
  cargo test -p daemon fda
  ```
  Expected: compile error `error[E0425]: cannot find function 'full_disk_access_ok' in this scope`. This confirms the probe is missing.

- [ ] **Step 3: Implement the probe and the warning wrapper.** Insert above the `#[cfg(test)]` module in `crates/daemon/src/fda.rs`:
  ```rust
  use std::io;
  use std::path::{Path, PathBuf};

  /// True if `probe_path` is readable; false only if reading it is denied
  /// (EACCES/EPERM => `io::ErrorKind::PermissionDenied`). Any other error
  /// (e.g. the path does not exist) is NOT a permission problem and returns
  /// true, so a missing probe target never produces a spurious FDA warning.
  pub fn full_disk_access_ok(probe_path: &Path) -> bool {
      match std::fs::read_dir(probe_path) {
          Ok(mut iter) => {
              // Reading the first entry is what actually trips EACCES on some
              // protected locations; treat a permission error here as denial.
              match iter.next() {
                  Some(Err(e)) if e.kind() == io::ErrorKind::PermissionDenied => false,
                  _ => true,
              }
          }
          Err(e) if e.kind() == io::ErrorKind::PermissionDenied => false,
          Err(_) => true, // NotFound or other non-permission error: not an FDA problem
      }
  }

  /// The TCC-protected location we probe at startup. `~/Library/Mail` is
  /// guarded by Full Disk Access; if `$HOME` is unset we fall back to the
  /// system TCC database directory, which is also FDA-gated.
  fn fda_probe_path() -> PathBuf {
      if let Some(home) = std::env::var_os("HOME") {
          let mut p = PathBuf::from(home);
          p.push("Library");
          p.push("Mail");
          p
      } else {
          PathBuf::from("/Library/Application Support/com.apple.TCC")
      }
  }

  /// Probe the real protected location and, on denial, print the System
  /// Settings guidance to stderr. Returns false iff a warning was emitted (the
  /// index may be incomplete); true if access looks fine.
  pub fn warn_if_no_full_disk_access() -> bool {
      let probe = fda_probe_path();
      if full_disk_access_ok(&probe) {
          return true;
      }
      eprintln!(
          "mac-everything: Full Disk Access not granted — the index will be \
           INCOMPLETE.\n  Open System Settings > Privacy & Security > Full Disk \
           Access and enable this binary (mac-everything-daemon), then restart \
           the daemon.\n  (Probed: {})",
          probe.display()
      );
      false
  }
  ```

- [ ] **Step 4: Run the tests and observe PASS.**
  ```
  cargo test -p daemon fda
  ```
  Expected: `test fda::tests::unreadable_path_reports_no_access ... ok`, `... readable_path_reports_access ... ok`, `... missing_path_does_not_report_denial ... ok`; `test result: ok. 3 passed`. (If `unreadable_path_reports_no_access` fails because the test runs as `root` — which can read 0o000 directories — note it: the CI/dev user must be non-root for this probe semantics to hold, which matches the real FDA scenario.)

- [ ] **Step 5: Record the `run()` wiring contract.** `run` itself is not written until daemon-9; `build_index` is pure path/IO and must stay free of side-effects, so the FDA prompt is NOT called from there. Instead, daemon-9's `run` body calls the wrapper as its very first step (it already does — see daemon-9 Step 1, line `let _fda_ok = crate::fda::warn_if_no_full_disk_access();`, placed before `build_index`). Leave `crates/daemon/src/run.rs` as-is in this task (still the stub from daemon-1); this step only locks the contract that daemon-9 honors. No code change to `run.rs` here.

- [ ] **Step 6: Build and re-run the daemon suite to confirm nothing regressed.**
  ```
  cargo build -p daemon && cargo test -p daemon
  ```
  Expected: `Finished`, and all daemon test suites green (including the three new `fda` tests).

- [ ] **Step 7: Commit.**
  ```
  git add crates/daemon/src/fda.rs && git commit -m "feat(daemon): detect missing Full Disk Access and prompt for it at startup"
  ```

---

### Task daemon-5: Per-connection request handler (`serve_request`) over a shared index

**Files:**
- Modify: `crates/daemon/src/server.rs`
- Test: `crates/daemon/tests/server_test.rs` (Create)

**Interfaces:**
- Consumes:
  - `ipc::Request { pub query: String, pub mode: ipc::Mode, pub case_sensitive: bool, pub limit: usize }`.
  - `ipc::Response { pub paths: Vec<String>, pub done: bool }`.
  - `ipc::read_msg<R: Read, T: DeserializeOwned>(r: &mut R) -> io::Result<T>`.
  - `ipc::write_msg<W: Write, T: Serialize>(w: &mut W, msg: &T) -> io::Result<()>`.
  - `core::Index::search(&self, query: &str, mode: ipc::Mode, case_sensitive: bool, limit: usize) -> Vec<PathBuf>` (`ipc::Mode` IS `core::Mode`).
  - `crate::BATCH_SIZE: usize`.
- Produces:
  - `pub fn serve_request<S: std::io::Read + std::io::Write>(stream: &mut S, index: &std::sync::Arc<std::sync::RwLock<core::Index>>) -> std::io::Result<()>` — reads one `Request`, searches under a read lock, streams `Response` batches of at most `BATCH_SIZE` paths, the last carrying `done: true`.

Behavior, spelled out so there is no ambiguity for the implementer:
- Read exactly one `Request`. (One request per connection; the CLI opens a fresh connection per query.)
- Take a **read** lock, call `search`, drop the lock before writing (so a slow client cannot hold the lock).
- Convert each `PathBuf` to `String` via `to_string_lossy().into_owned()`.
- Chunk the results into `BATCH_SIZE` groups, writing one `Response { paths, done: false }` per full chunk, and a final `Response { paths: <last chunk or empty>, done: true }`. If there are zero results we still write a single `Response { paths: vec![], done: true }`.

Steps:

- [ ] **Step 1: Write the failing in-process test.** It drives `serve_request` over an in-memory duplex made of two `Vec<u8>` cursors (request pre-written, response captured). Create `crates/daemon/tests/server_test.rs`:
  ```rust
  use std::io::Cursor;
  use std::sync::{Arc, RwLock};

  use ipc::{Mode, Request, Response};

  /// A two-buffer fake stream: reads consume `inbound`, writes append `outbound`.
  struct DuplexBuf {
      inbound: Cursor<Vec<u8>>,
      outbound: Vec<u8>,
  }
  impl std::io::Read for DuplexBuf {
      fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
          self.inbound.read(buf)
      }
  }
  impl std::io::Write for DuplexBuf {
      fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
          self.outbound.extend_from_slice(buf);
          Ok(buf.len())
      }
      fn flush(&mut self) -> std::io::Result<()> {
          Ok(())
      }
  }

  fn build_test_index() -> Arc<RwLock<core::Index>> {
      let mut idx = core::Index::new();
      let root = idx.add_entry(None, "r", true, 0, 0);
      idx.add_entry(Some(root), "needle.txt", false, 1, 0);
      idx.add_entry(Some(root), "haystack.txt", false, 1, 0);
      Arc::new(RwLock::new(idx))
  }

  #[test]
  fn serve_request_streams_matching_paths_and_final_done() {
      let index = build_test_index();

      // Pre-write a Request into the inbound buffer.
      let mut req_buf = Vec::new();
      let req = Request {
          query: "needle".to_string(),
          mode: Mode::Substr,
          case_sensitive: false,
          limit: 1000,
      };
      ipc::write_msg(&mut req_buf, &req).unwrap();

      let mut stream = DuplexBuf {
          inbound: Cursor::new(req_buf),
          outbound: Vec::new(),
      };

      daemon::server::serve_request(&mut stream, &index).unwrap();

      // Read back the streamed responses from the captured outbound bytes.
      let mut out = Cursor::new(stream.outbound);
      let mut all_paths = Vec::new();
      loop {
          let resp: Response = ipc::read_msg(&mut out).unwrap();
          all_paths.extend(resp.paths);
          if resp.done {
              break;
          }
      }
      assert!(
          all_paths.iter().any(|p| p.ends_with("needle.txt")),
          "expected needle.txt in {all_paths:?}"
      );
      assert!(
          !all_paths.iter().any(|p| p.ends_with("haystack.txt")),
          "haystack.txt should not match 'needle'"
      );
  }
  ```

- [ ] **Step 2: Run and observe the EXACT failure.**
  ```
  cargo test -p daemon --test server_test
  ```
  Expected: compile error `error[E0433]: failed to resolve: ... serve_request` — not yet defined.

- [ ] **Step 3: Implement `serve_request`.** Replace the contents of `crates/daemon/src/server.rs`:
  ```rust
  use std::io::{Read, Write};
  use std::sync::{Arc, RwLock};

  use ipc::{Request, Response};

  use crate::BATCH_SIZE;

  /// Handle exactly one query on `stream`: read a `Request`, run `Index::search`
  /// under a read lock, and stream `Response` batches (<= BATCH_SIZE paths each),
  /// the final batch carrying `done: true`. Always emits at least one batch.
  pub fn serve_request<S: Read + Write>(
      stream: &mut S,
      index: &Arc<RwLock<core::Index>>,
  ) -> std::io::Result<()> {
      let req: Request = ipc::read_msg(stream)?;

      // Search under a read lock, then release it before doing any IO.
      let paths: Vec<String> = {
          let guard = index
              .read()
              .expect("index RwLock poisoned");
          guard
              .search(&req.query, req.mode, req.case_sensitive, req.limit)
              .into_iter()
              .map(|p| p.to_string_lossy().into_owned())
              .collect()
      };

      if paths.is_empty() {
          let resp = Response {
              paths: Vec::new(),
              done: true,
          };
          return ipc::write_msg(stream, &resp);
      }

      let total = paths.len();
      let mut chunks = paths.chunks(BATCH_SIZE).peekable();
      while let Some(chunk) = chunks.next() {
          let is_last = chunks.peek().is_none();
          let resp = Response {
              paths: chunk.to_vec(),
              done: is_last,
          };
          ipc::write_msg(stream, &resp)?;
      }
      debug_assert!(total > 0);
      Ok(())
  }
  ```

- [ ] **Step 4: Run and observe PASS.**
  ```
  cargo test -p daemon --test server_test
  ```
  Expected: `test serve_request_streams_matching_paths_and_final_done ... ok`.

- [ ] **Step 5: Add a batching test** to prove multi-batch streaming and the empty-result path. Append to `crates/daemon/tests/server_test.rs`:
  ```rust
  #[test]
  fn serve_request_batches_large_result_sets() {
      // Build an index with more than BATCH_SIZE matching files.
      let mut idx = core::Index::new();
      let root = idx.add_entry(None, "r", true, 0, 0);
      let n = daemon::BATCH_SIZE + 5;
      for i in 0..n {
          idx.add_entry(Some(root), &format!("match-{i}.txt"), false, 1, 0);
      }
      let index = Arc::new(RwLock::new(idx));

      let mut req_buf = Vec::new();
      let req = Request {
          query: "match-".to_string(),
          mode: Mode::Substr,
          case_sensitive: false,
          limit: 100_000,
      };
      ipc::write_msg(&mut req_buf, &req).unwrap();
      let mut stream = DuplexBuf {
          inbound: Cursor::new(req_buf),
          outbound: Vec::new(),
      };
      daemon::server::serve_request(&mut stream, &index).unwrap();

      let mut out = Cursor::new(stream.outbound);
      let mut batches = 0usize;
      let mut total = 0usize;
      loop {
          let resp: Response = ipc::read_msg(&mut out).unwrap();
          assert!(resp.paths.len() <= daemon::BATCH_SIZE);
          total += resp.paths.len();
          batches += 1;
          if resp.done {
              break;
          }
      }
      assert_eq!(total, n, "every match must be streamed exactly once");
      assert!(batches >= 2, "result larger than one batch must span >= 2 batches");
  }

  #[test]
  fn serve_request_emits_single_done_batch_for_no_matches() {
      let index = build_test_index();
      let mut req_buf = Vec::new();
      let req = Request {
          query: "zzz-no-such-file".to_string(),
          mode: Mode::Substr,
          case_sensitive: false,
          limit: 10,
      };
      ipc::write_msg(&mut req_buf, &req).unwrap();
      let mut stream = DuplexBuf {
          inbound: Cursor::new(req_buf),
          outbound: Vec::new(),
      };
      daemon::server::serve_request(&mut stream, &index).unwrap();

      let mut out = Cursor::new(stream.outbound);
      let resp: Response = ipc::read_msg(&mut out).unwrap();
      assert!(resp.paths.is_empty());
      assert!(resp.done);
      // No further frames.
      assert_eq!(out.position() as usize, out.get_ref().len());
  }
  ```

- [ ] **Step 6: Run the full file and observe all pass.**
  ```
  cargo test -p daemon --test server_test
  ```
  Expected: `test result: ok. 3 passed`.

- [ ] **Step 7: Commit.**
  ```
  git add crates/daemon/src/server.rs crates/daemon/tests/server_test.rs && git commit -m "feat(daemon): serve_request streams batched search responses over a stream"
  ```

---

### Task daemon-6: Unix socket bind (stale-unlink) + accept loop

**Files:**
- Modify: `crates/daemon/src/server.rs`
- Test: `crates/daemon/tests/server_test.rs` (Modify — add an over-the-socket integration test)

**Interfaces:**
- Consumes:
  - `crate::server::serve_request` (from Task daemon-5).
  - `ipc::Request`, `ipc::Response`, `ipc::write_msg`, `ipc::read_msg` (in the test, to act as an in-process client).
- Produces:
  - `pub fn bind_listener(socket_path: &std::path::Path) -> std::io::Result<std::os::unix::net::UnixListener>` — unlinks any stale socket file (ignoring `NotFound`) then binds.
  - `pub fn accept_loop(listener: std::os::unix::net::UnixListener, index: std::sync::Arc<std::sync::RwLock<core::Index>>) -> std::io::Result<()>` — loops forever; spawns a detached thread per accepted connection that runs `serve_request`, logging (to stderr) and swallowing per-connection errors so one bad client never kills the daemon.

Steps:

- [ ] **Step 1: Write the failing over-the-socket integration test.** It binds a listener on a tempdir socket, spawns the accept loop on a thread, connects a client, sends a `Request`, and asserts the streamed paths. Append to `crates/daemon/tests/server_test.rs`:
  ```rust
  use std::os::unix::net::UnixStream;
  use std::thread;

  #[test]
  fn accept_loop_serves_a_client_over_a_real_socket() {
      let tmp = tempfile::tempdir().unwrap();
      let sock = tmp.path().join("test.sock");
      let index = build_test_index();

      let listener = daemon::server::bind_listener(&sock).unwrap();
      let idx_for_loop = index.clone();
      let handle = thread::spawn(move || {
          // accept_loop runs forever; we only need it alive for one client.
          let _ = daemon::server::accept_loop(listener, idx_for_loop);
      });

      // Client side: connect, send one Request, read batches until done.
      let mut client = UnixStream::connect(&sock).unwrap();
      let req = Request {
          query: "needle".to_string(),
          mode: Mode::Substr,
          case_sensitive: false,
          limit: 1000,
      };
      ipc::write_msg(&mut client, &req).unwrap();

      let mut all = Vec::new();
      loop {
          let resp: Response = ipc::read_msg(&mut client).unwrap();
          all.extend(resp.paths);
          if resp.done {
              break;
          }
      }
      assert!(
          all.iter().any(|p| p.ends_with("needle.txt")),
          "expected needle.txt over the socket, got {all:?}"
      );
      // The accept loop thread is detached/looping; the tempdir drop and process
      // exit clean it up. We do not join `handle`.
      drop(handle);
  }

  #[test]
  fn bind_listener_unlinks_stale_socket_file() {
      let tmp = tempfile::tempdir().unwrap();
      let sock = tmp.path().join("stale.sock");
      // Create a stale file at the socket path (simulating a previous run).
      std::fs::write(&sock, b"not a socket").unwrap();
      // bind must succeed by unlinking the stale file first.
      let listener = daemon::server::bind_listener(&sock).unwrap();
      assert!(sock.exists(), "a fresh socket file must exist after bind");
      drop(listener);
  }
  ```

- [ ] **Step 2: Run and observe the EXACT failure.**
  ```
  cargo test -p daemon --test server_test
  ```
  Expected: compile errors `error[E0433]: failed to resolve: ... bind_listener` and `... accept_loop`.

- [ ] **Step 3: Implement `bind_listener` and `accept_loop`.** Append to `crates/daemon/src/server.rs`:
  ```rust
  use std::os::unix::net::{UnixListener, UnixStream};
  use std::path::Path;
  use std::thread;

  /// Bind a `UnixListener` at `socket_path`, removing any stale socket file
  /// left by a previous run first (a leftover file makes `bind` fail with
  /// EADDRINUSE). A `NotFound` from the unlink is expected and ignored.
  pub fn bind_listener(socket_path: &Path) -> std::io::Result<UnixListener> {
      match std::fs::remove_file(socket_path) {
          Ok(()) => {}
          Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
          Err(e) => return Err(e),
      }
      UnixListener::bind(socket_path)
  }

  /// Accept connections forever. Each connection is handled on its own thread so
  /// a slow client cannot stall others; per-connection errors are logged to
  /// stderr and swallowed so one bad client never brings the daemon down.
  pub fn accept_loop(
      listener: UnixListener,
      index: Arc<RwLock<core::Index>>,
  ) -> std::io::Result<()> {
      for incoming in listener.incoming() {
          match incoming {
              Ok(mut stream) => {
                  let index = index.clone();
                  thread::spawn(move || {
                      if let Err(e) = serve_request(&mut stream, &index) {
                          eprintln!("daemon: connection error: {e}");
                      }
                  });
              }
              Err(e) => {
                  eprintln!("daemon: accept error: {e}");
              }
          }
      }
      Ok(())
  }
  ```
  `UnixStream` implements `Read + Write` (std-guaranteed), so `serve_request` accepts `&mut UnixStream` directly; no compile-time proof helper is needed. If the build ever reports an unused-import warning for `UnixStream`, the fix is to drop that import, not to add documentary dead code.

- [ ] **Step 4: Run and observe PASS.**
  ```
  cargo test -p daemon --test server_test
  ```
  Expected: `test result: ok. 5 passed` (3 from daemon-5 + 2 new). The socket test may print a benign `daemon: accept error` line on teardown when the listener is dropped; that does not fail the test.

- [ ] **Step 5: Commit.**
  ```
  git add crates/daemon/src/server.rs crates/daemon/tests/server_test.rs && git commit -m "feat(daemon): UnixListener bind with stale-unlink and threaded accept loop"
  ```

---

### Task daemon-7: Reconciliation closure (watcher diff) under the write lock

**Files:**
- Modify: `crates/daemon/src/run.rs`
- Test: `crates/daemon/tests/index_build_test.rs` (Modify — add a reconcile unit test) — kept here since it exercises `core` + `scanner` over a tempdir, the same machinery as index_build.

**Interfaces:**
- Consumes:
  - `core::Index::dir_idx(&self, path: &Path) -> Option<u32>`.
  - `core::Index::children(&self, dir_idx: u32) -> Vec<u32>`.
  - `core::Index::reconstruct_path(&self, idx: u32) -> PathBuf`.
  - `core::Index::add_entry(&mut self, parent: Option<u32>, name: &str, is_dir: bool, size: u64, mtime: i64) -> u32`.
  - `core::Index::remove_subtree(&mut self, idx: u32)`.
  - `scanner::scan_dir(path: &Path) -> io::Result<Vec<scanner::RawEntry>>` where `RawEntry { pub name: String, pub is_dir: bool, pub size: u64, pub mtime: i64 }`.
  - `watcher::EventId` (= `u64`).
- Produces:
  - `pub fn reconcile_dir(index: &mut core::Index, path: &std::path::Path)` — implements the watcher reconciliation contract for one changed directory path: re-scan, diff fresh vs. old children by file name, add new, remove gone, update changed in place.

The reconciliation contract (verbatim from the watcher crate) is: resolve `dir_idx(path)`; if unknown, ignore. `scan_dir(path)`; on error, ignore (the directory may have been deleted — a parent-level event will clean it up). Diff by name: in fresh-not-old ⇒ `add_entry`; in old-not-fresh ⇒ `remove_subtree`; in both with size/mtime changed ⇒ update in place. Because `Entry` fields are not directly mutable through the contract's public API, "update in place" is implemented by removing the stale child and re-adding it with fresh attributes (semantically equivalent; simplest correct approach given the public surface). Document this so the reviewer does not expect a mutating setter that the contract does not provide.

Steps:

- [ ] **Step 1: Write the failing reconcile test** over a tempdir whose contents change between the initial scan and the reconcile. Append to `crates/daemon/tests/index_build_test.rs`:
  ```rust
  #[test]
  fn reconcile_dir_adds_new_and_removes_deleted_children() {
      let tmp = tempfile::tempdir().unwrap();
      let dir = tmp.path().join("watched");
      fs::create_dir_all(&dir).unwrap();
      fs::write(dir.join("keep.txt"), b"k").unwrap();
      fs::write(dir.join("gone.txt"), b"g").unwrap();

      let mut idx = core::Index::new();
      scanner::full_scan(
          &[dir.clone()],
          &scanner::Excludes::default(),
          &mut idx,
      );
      // Sanity: both files indexed.
      assert_eq!(idx.search("keep", Mode::Substr, false, 10).len(), 1);
      assert_eq!(idx.search("gone", Mode::Substr, false, 10).len(), 1);

      // Mutate the directory on disk: delete one, add another.
      fs::remove_file(dir.join("gone.txt")).unwrap();
      fs::write(dir.join("fresh.txt"), b"f").unwrap();

      daemon::run::reconcile_dir(&mut idx, &dir);

      assert_eq!(
          idx.search("keep", Mode::Substr, false, 10).len(),
          1,
          "kept file stays"
      );
      assert_eq!(
          idx.search("gone", Mode::Substr, false, 10).len(),
          0,
          "deleted file is removed"
      );
      assert_eq!(
          idx.search("fresh", Mode::Substr, false, 10).len(),
          1,
          "new file is added"
      );
  }
  ```

- [ ] **Step 2: Run and observe the EXACT failure.**
  ```
  cargo test -p daemon --test index_build_test reconcile_dir_adds_new_and_removes_deleted_children
  ```
  Expected: compile error `error[E0433]: failed to resolve: ... reconcile_dir`.

- [ ] **Step 3: Implement `reconcile_dir`.** Replace the contents of `crates/daemon/src/run.rs` with the reconcile function (the rest of `run.rs` is filled in later tasks):
  ```rust
  use std::collections::HashMap;
  use std::path::Path;

  /// Reconcile one changed directory against the index (watcher contract).
  ///
  /// 1. Resolve the dir's entry; unknown dir => nothing to do.
  /// 2. Re-scan the directory; scan error (e.g. it was deleted) => bail, a
  ///    parent-level event will reconcile the removal.
  /// 3. Diff fresh children (by name) against current children:
  ///      - fresh-only        => add_entry
  ///      - old-only          => remove_subtree
  ///      - both, attrs differ => remove + re-add with fresh attrs
  pub fn reconcile_dir(index: &mut core::Index, path: &Path) {
      let dir = match index.dir_idx(path) {
          Some(idx) => idx,
          None => return,
      };
      let fresh = match scanner::scan_dir(path) {
          Ok(entries) => entries,
          Err(_) => return,
      };

      // Map current children: name -> (entry idx, is_dir, size, mtime).
      let mut old: HashMap<String, (u32, bool, u64, i64)> = HashMap::new();
      for child in index.children(dir) {
          let child_path = index.reconstruct_path(child);
          let name = child_path
              .file_name()
              .map(|n| n.to_string_lossy().into_owned())
              .unwrap_or_default();
          let entry = index.entries[child as usize];
          let is_dir = entry.flags & core::Flags::DIR.bits() != 0;
          old.insert(name, (child, is_dir, entry.size, entry.mtime));
      }

      let mut fresh_names: std::collections::HashSet<String> =
          std::collections::HashSet::new();
      for raw in &fresh {
          fresh_names.insert(raw.name.clone());
          match old.get(&raw.name) {
              None => {
                  // New child.
                  index.add_entry(
                      Some(dir),
                      &raw.name,
                      raw.is_dir,
                      raw.size,
                      raw.mtime,
                  );
              }
              Some(&(child_idx, _is_dir, old_size, old_mtime)) => {
                  // Present in both: update in place iff attributes changed.
                  if old_size != raw.size || old_mtime != raw.mtime {
                      index.remove_subtree(child_idx);
                      index.add_entry(
                          Some(dir),
                          &raw.name,
                          raw.is_dir,
                          raw.size,
                          raw.mtime,
                      );
                  }
              }
          }
      }

      // Anything in old but not in fresh was deleted.
      for (name, (child_idx, _, _, _)) in &old {
          if !fresh_names.contains(name) {
              index.remove_subtree(*child_idx);
          }
      }
  }
  ```
  This uses `core::Flags::DIR.bits()` and `core::Entry::{size,mtime,flags}` and `core::Index::entries` (public per the contract). `core::Flags` is the bitflags type defined in the core contract.

- [ ] **Step 4: Run and observe PASS.**
  ```
  cargo test -p daemon --test index_build_test reconcile_dir_adds_new_and_removes_deleted_children
  ```
  Expected: `test reconcile_dir_adds_new_and_removes_deleted_children ... ok`.

- [ ] **Step 5: Run the whole index_build test file to confirm no regressions.**
  ```
  cargo test -p daemon --test index_build_test
  ```
  Expected: `test result: ok. 3 passed`.

- [ ] **Step 6: Commit.**
  ```
  git add crates/daemon/src/run.rs crates/daemon/tests/index_build_test.rs && git commit -m "feat(daemon): reconcile_dir implements watcher diff (add/remove/update)"
  ```

---

### Task daemon-8: Persistence helper — dirty-flag save and snapshot save-on-demand

**Files:**
- Modify: `crates/daemon/src/run.rs`
- Test: `crates/daemon/tests/persist_save_test.rs` (Create)

**Interfaces:**
- Consumes:
  - `persist::save(index: &core::Index, last_event_id: u64, path: &Path) -> io::Result<()>`.
  - `persist::load(path: &Path) -> io::Result<Option<(core::Index, u64)>>` (in the test, to round-trip).
- Produces:
  - `pub struct SaveState` with `pub fn new(last_event_id: watcher::EventId) -> SaveState`, `pub fn mark_dirty(&self)`, `pub fn set_event_id(&self, id: watcher::EventId)`, and `pub fn save_if_dirty(&self, index: &std::sync::Arc<std::sync::RwLock<core::Index>>, snapshot_path: &std::path::Path) -> std::io::Result<bool>` (returns `Ok(true)` if it actually wrote, `Ok(false)` if nothing was dirty), plus `pub fn save_now(&self, index: &std::sync::Arc<std::sync::RwLock<core::Index>>, snapshot_path: &std::path::Path) -> std::io::Result<()>` (unconditional save, used on shutdown).

`SaveState` is `Clone` + `Send` + `Sync` (it holds `Arc<AtomicBool>` + `Arc<AtomicU64>`), so the same handle can be shared between the watcher callback (marks dirty + advances the event id), the timer thread (periodic `save_if_dirty`), and the signal handler (`save_now`).

Steps:

- [ ] **Step 1: Write the failing save test.** Create `crates/daemon/tests/persist_save_test.rs`:
  ```rust
  use std::path::PathBuf;
  use std::sync::{Arc, RwLock};

  use ipc::Mode;

  fn make_index() -> Arc<RwLock<core::Index>> {
      let mut idx = core::Index::new();
      let root = idx.add_entry(None, "root", true, 0, 0);
      idx.add_entry(Some(root), "saved.txt", false, 9, 123);
      Arc::new(RwLock::new(idx))
  }

  #[test]
  fn save_if_dirty_only_writes_when_dirty_and_round_trips() {
      let tmp = tempfile::tempdir().unwrap();
      let snap = tmp.path().join("snapshot.bin");
      let index = make_index();

      let state = daemon::run::SaveState::new(7);

      // Not dirty yet: no write, returns false, file absent.
      let wrote = state.save_if_dirty(&index, &snap).unwrap();
      assert!(!wrote, "clean state must not write");
      assert!(!snap.exists(), "no snapshot when nothing is dirty");

      // Mark dirty and advance the event id, then save.
      state.set_event_id(99);
      state.mark_dirty();
      let wrote = state.save_if_dirty(&index, &snap).unwrap();
      assert!(wrote, "dirty state must write");
      assert!(snap.exists(), "snapshot file written");

      // Saving again immediately: clean, no write.
      let wrote = state.save_if_dirty(&index, &snap).unwrap();
      assert!(!wrote, "flag cleared after a successful save");

      // Round-trip: load must recover content and the advanced event id.
      let (loaded, last_event_id) = persist::load(&snap).unwrap().unwrap();
      assert_eq!(last_event_id, 99, "persisted the advanced event id");
      let hits = loaded.search("saved", Mode::Substr, false, 10);
      assert_eq!(hits.len(), 1, "persisted content searchable: {hits:?}");
      let _ = PathBuf::new();
  }

  #[test]
  fn save_now_writes_unconditionally() {
      let tmp = tempfile::tempdir().unwrap();
      let snap = tmp.path().join("snapshot.bin");
      let index = make_index();
      let state = daemon::run::SaveState::new(3);
      // No mark_dirty; save_now must still write.
      state.save_now(&index, &snap).unwrap();
      assert!(snap.exists());
      let (_loaded, id) = persist::load(&snap).unwrap().unwrap();
      assert_eq!(id, 3);
  }
  ```

- [ ] **Step 2: Run and observe the EXACT failure.**
  ```
  cargo test -p daemon --test persist_save_test
  ```
  Expected: compile error `error[E0433]: failed to resolve: ... SaveState` — not yet defined.

- [ ] **Step 3: Implement `SaveState`.** Append to `crates/daemon/src/run.rs`:
  ```rust
  use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
  use std::sync::{Arc, RwLock};

  /// Shared persistence state: a dirty flag plus the latest watcher event id.
  /// Cloned across the watcher callback, the periodic timer thread, and the
  /// shutdown handler. All fields are atomics behind `Arc`, so it is `Send +
  /// Sync` and cheap to clone.
  #[derive(Clone)]
  pub struct SaveState {
      dirty: Arc<AtomicBool>,
      last_event_id: Arc<AtomicU64>,
  }

  impl SaveState {
      /// Start clean, resuming from `last_event_id`.
      pub fn new(last_event_id: watcher::EventId) -> SaveState {
          SaveState {
              dirty: Arc::new(AtomicBool::new(false)),
              last_event_id: Arc::new(AtomicU64::new(last_event_id)),
          }
      }

      /// Mark the index as having unsaved changes.
      pub fn mark_dirty(&self) {
          self.dirty.store(true, Ordering::SeqCst);
      }

      /// Record the newest watcher event id observed (persisted on next save).
      pub fn set_event_id(&self, id: watcher::EventId) {
          self.last_event_id.store(id, Ordering::SeqCst);
      }

      /// Save iff dirty. Clears the dirty flag only on a successful write.
      /// Returns whether a write occurred.
      pub fn save_if_dirty(
          &self,
          index: &Arc<RwLock<core::Index>>,
          snapshot_path: &std::path::Path,
      ) -> std::io::Result<bool> {
          if !self.dirty.swap(false, Ordering::SeqCst) {
              return Ok(false);
          }
          match self.write(index, snapshot_path) {
              Ok(()) => Ok(true),
              Err(e) => {
                  // Re-arm the flag so a failed save is retried next tick.
                  self.dirty.store(true, Ordering::SeqCst);
                  Err(e)
              }
          }
      }

      /// Save unconditionally (used on shutdown). Leaves the dirty flag as-is.
      pub fn save_now(
          &self,
          index: &Arc<RwLock<core::Index>>,
          snapshot_path: &std::path::Path,
      ) -> std::io::Result<()> {
          self.write(index, snapshot_path)
      }

      fn write(
          &self,
          index: &Arc<RwLock<core::Index>>,
          snapshot_path: &std::path::Path,
      ) -> std::io::Result<()> {
          let id = self.last_event_id.load(Ordering::SeqCst);
          let guard = index.read().expect("index RwLock poisoned");
          persist::save(&guard, id, snapshot_path)
      }
  }
  ```

- [ ] **Step 4: Run and observe PASS.**
  ```
  cargo test -p daemon --test persist_save_test
  ```
  Expected: `test result: ok. 2 passed`.

- [ ] **Step 5: Commit.**
  ```
  git add crates/daemon/src/run.rs crates/daemon/tests/persist_save_test.rs && git commit -m "feat(daemon): SaveState dirty-flag persistence with save-on-demand"
  ```

---

### Task daemon-9: Wire `run()` — watcher + timer thread + signal handler + accept loop

**Files:**
- Modify: `crates/daemon/src/run.rs`

**Interfaces:**
- Consumes:
  - `crate::index_build::build_index(config: &Config) -> (core::Index, u64)` (Task daemon-4).
  - `crate::server::bind_listener`, `crate::server::accept_loop` (Task daemon-6).
  - `crate::run::reconcile_dir` (Task daemon-7).
  - `crate::run::SaveState` (Task daemon-8).
  - `crate::config::Config` (Task daemon-2/3).
  - `crate::SAVE_INTERVAL` (Task daemon-1).
  - `watcher::start(roots: &[PathBuf], since: Option<watcher::EventId>, on_change: impl FnMut(&[PathBuf], watcher::EventId) + Send + 'static) -> watcher::WatcherHandle`.
  - `watcher::EventId`.
- Produces:
  - `pub fn run(config: crate::config::Config) -> !` — the orchestration entry point matching the daemon contract.

`run` itself is integration-level glue that blocks forever and starts FSEvents/binds a real socket, so it is verified by manual smoke run rather than an automated unit test. Every piece it composes was already TDD-covered in daemon-4 through daemon-8.

Steps:

- [ ] **Step 1: Implement `run`.** Append to `crates/daemon/src/run.rs`:
  ```rust
  use std::thread;
  use std::time::Duration;

  use crate::config::Config;
  use crate::{index_build, server, SAVE_INTERVAL};

  /// Install a SIGTERM/SIGINT handler that flips `FLAG` to true. Signal-safe:
  /// the handler does nothing but a relaxed atomic store.
  static SHUTDOWN: AtomicBool = AtomicBool::new(false);

  extern "C" fn handle_signal(_sig: libc::c_int) {
      // Async-signal-safe: only an atomic store, no allocation or locking.
      SHUTDOWN.store(true, Ordering::SeqCst);
  }

  /// SAFETY: `sigaction` with an async-signal-safe handler that only performs an
  /// atomic store is sound. We install it once at startup before spawning the
  /// worker threads. `libc::sigaction` is zero-initialized via `mem::zeroed`,
  /// which is valid for the C `struct sigaction` POD layout on macOS.
  unsafe fn install_shutdown_handler() {
      let mut action: libc::sigaction = std::mem::zeroed();
      action.sa_sigaction = handle_signal as usize;
      libc::sigemptyset(&mut action.sa_mask);
      action.sa_flags = 0;
      libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut());
      libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut());
  }

  /// Orchestration entry point. Never returns under normal operation.
  pub fn run(config: Config) -> ! {
      // 0. Full Disk Access check (spec §5): warn the user BEFORE the scan if
      //    FDA is missing, so they are not silently handed a partial index.
      let _fda_ok = crate::fda::warn_if_no_full_disk_access();

      // 1. Build the index (snapshot or full scan) and its resume event id.
      let (index, last_event_id) = index_build::build_index(&config);
      let index = Arc::new(RwLock::new(index));

      // Shared persistence state, seeded with the resume point.
      let save_state = SaveState::new(last_event_id);

      // 2. Install the shutdown signal handler.
      // SAFETY: see install_shutdown_handler's contract.
      unsafe { install_shutdown_handler() };

      // 3. Start the watcher. Its callback locks the index for write, reconciles
      //    each changed dir, advances the event id, and marks the state dirty.
      let since: Option<watcher::EventId> = if last_event_id == 0 {
          None
      } else {
          Some(last_event_id)
      };
      let watch_index = index.clone();
      let watch_state = save_state.clone();
      let _watcher = watcher::start(&config.roots, since, move |paths, event_id| {
          {
              let mut guard = watch_index.write().expect("index RwLock poisoned");
              for path in paths {
                  reconcile_dir(&mut guard, path);
              }
          }
          watch_state.set_event_id(event_id);
          watch_state.mark_dirty();
      });

      // 4. Periodic save timer: every SAVE_INTERVAL, persist iff dirty. Also the
      //    place where we honor the shutdown flag with a final save + exit.
      let timer_index = index.clone();
      let timer_state = save_state.clone();
      let snapshot_path = config.snapshot_path.clone();
      thread::spawn(move || loop {
          // Wake frequently enough to react to shutdown promptly, but only
          // persist on the SAVE_INTERVAL cadence.
          let tick = Duration::from_millis(500);
          let mut elapsed = Duration::ZERO;
          while elapsed < SAVE_INTERVAL {
              if SHUTDOWN.load(Ordering::SeqCst) {
                  let _ = timer_state.save_now(&timer_index, &snapshot_path);
                  std::process::exit(0);
              }
              thread::sleep(tick);
              elapsed += tick;
          }
          if let Err(e) = timer_state.save_if_dirty(&timer_index, &snapshot_path) {
              eprintln!("daemon: periodic save failed: {e}");
          }
      });

      // 5. Bind the socket and serve forever on this thread.
      let listener = match server::bind_listener(&config.socket_path) {
          Ok(l) => l,
          Err(e) => {
              eprintln!("daemon: failed to bind {:?}: {e}", config.socket_path);
              std::process::exit(1);
          }
      };
      if let Err(e) = server::accept_loop(listener, index) {
          eprintln!("daemon: accept loop ended: {e}");
      }
      // accept_loop only returns on a fatal listener error; treat as exit.
      std::process::exit(1);
  }
  ```
  Note for the implementer: `watcher::start` returns a `WatcherHandle` we bind to `_watcher`; we deliberately keep it alive (binding to `_watcher`, not `_`, so it is not dropped immediately) for the whole process lifetime. The closure's `paths` parameter is a `&[PathBuf]` and `path` a `&PathBuf`, both inferred from `watcher::start`'s signature, so no `std::path::PathBuf` import is needed in this module.

- [ ] **Step 2: Confirm the crate compiles end-to-end.**
  ```
  cargo build -p daemon
  ```
  Expected: `Finished`. If you see `error: cannot find value SIGTERM`/`sigaction` in `libc`, confirm `libc.workspace = true` is in the daemon `Cargo.toml` (wired by workspace-2). If the closure passed to `watcher::start` fails the `FnMut(&[PathBuf], EventId) + Send + 'static` bound, confirm `watch_index`/`watch_state` are `move`-captured clones (they are `Arc`/`SaveState`, both `Send + 'static`).

- [ ] **Step 3: Run the full daemon test suite to confirm nothing regressed.**
  ```
  cargo test -p daemon
  ```
  Expected: all suites green — `config_test` (4), `index_build_test` (3), `server_test` (5), `persist_save_test` (2). `test result: ok` for each.

- [ ] **Step 4: Wire the binary entry point so the daemon is runnable.** Replace the placeholder body of `crates/daemon/src/main.rs` (created empty by workspace-2) with the real entry point. The `[[bin]] mac-everything-daemon` target already exists in the daemon manifest from workspace-2, and the `daemon` library is auto-detected from `src/lib.rs` — do NOT re-edit `Cargo.toml`.
  ```rust
  //! `mac-everything-daemon` executable: load config, then run forever.

  fn main() -> std::io::Result<()> {
      let config = daemon::Config::load()?;
      daemon::run(config); // never returns
  }
  ```

- [ ] **Step 5: Build the binary.**
  ```
  cargo build -p daemon --bin mac-everything-daemon
  ```
  Expected: `Finished`. A `Config::load` failure only happens at runtime (missing `$HOME`), so the build itself must succeed.

- [ ] **Step 6: Commit.** The manifest is owned by workspace-2; only `run.rs` and `main.rs` change here.
  ```
  git add crates/daemon/src/run.rs crates/daemon/src/main.rs && git commit -m "feat(daemon): wire run() with watcher, timer, signal handler, and accept loop"
  ```

- [ ] **Step 7: Manual smoke check (documented; not an automated test).** With a sibling `cli` built, run the daemon in one terminal and query in another:
  ```
  cargo run -p daemon --bin mac-everything-daemon
  ```
  In a second terminal, after the initial scan completes (watch stderr for it to go quiet), run a `cli` query for a file you know exists under your roots and confirm it prints. Then send SIGINT (Ctrl-C) to the daemon and confirm `snapshot.bin` appears under `~/Library/Application Support/mac-everything/`. Expected: matching paths printed by the CLI; a non-empty `snapshot.bin` written on shutdown. This validates the end-to-end path that the unit tests exercise piecewise.

---

Now I have full context. Let me draft the CLI crate section. Note one important detail: the `Args` struct in the contract has `mode: Mode`, `case_sensitive: bool`, `limit: usize` as fields — but clap can't derive `Mode` directly from `-g`. The contract shows these are the resolved fields, so I'll use a clap parser that takes raw flags and maps to this struct via a pure function, which matches the FOCUS ("TDD the arg-parsing -> Request mapping as a pure function").

Here is the deliverable:

## Thin client (crates/cli)

The `cli` crate is the user-facing binary `everything`. It is deliberately thin: it parses the command line, maps the parsed flags into an `ipc::Request`, connects to the daemon's Unix domain socket, sends the request, and streams the response paths to stdout. It depends on `ipc` (for `Request`, `Response`, `Mode`, `read_msg`, `write_msg`) and `clap` only — nothing else.

There is a subtlety in the interface contract worth calling out up front, because the implementing engineer will trip on it otherwise. The contract defines:

```rust
#[derive(Debug, clap::Parser)]
pub struct Args {
    pub query:          String,
    pub mode:           Mode,   // derived from -g
    pub case_sensitive: bool,   // from -i
    pub limit:          usize,  // from -n
}
```

`Mode` is a plain enum that does NOT implement clap's `ValueParser`/`FromStr` in a way that maps the `-g` *boolean* flag onto an enum variant. clap cannot, by itself, turn a presence-flag (`-g`) into `Mode::Glob`. So we keep `Args` exactly as the contract declares it (it is the *resolved*, post-parse shape that the rest of the code and tests consume), but we do NOT `#[derive(clap::Parser)]` the flag wiring on it directly. Instead we introduce a private `RawCli` struct that `#[derive(clap::Parser)]`s the literal flags, and a **pure function** `args_from_raw(raw: RawCli) -> Args` that performs the `-g → Mode` / `-i → case_sensitive` / `-n → limit` mapping. This pure function is the primary TDD target (the FOCUS calls for "TDD the arg-parsing -> Request mapping as a pure function"). `Args` still carries `#[derive(Debug, clap::Parser)]` to satisfy the contract verbatim — `clap::Parser` derives cleanly here because every field is either a `String`, a `bool`, a `usize`, or a `Mode` for which we provide an explicit `value_parser`, and in practice the binary constructs `Args` through `args_from_raw`, never through clap directly. To make the `Args` derive compile without ambiguity we annotate its fields. This is the only non-obvious decision in the crate; everything else is mechanical.

The socket path is NOT computed by `cli` (the contract's `run` takes `socket_path: &Path` as a parameter, and the only `cli` dependency is `ipc`). The `main()` function resolves the support-directory socket path inline using `std::env::var("HOME")` and hands it to `run`. This keeps `run` pure with respect to the filesystem location and makes it trivially testable against a tempdir socket.

Connection-refused handling: connecting to a nonexistent socket yields `io::ErrorKind::NotFound` (no such file) or `io::ErrorKind::ConnectionRefused` (file exists but nobody is listening). Both mean "daemon not running". `run` detects the connect error, prints `everything: daemon not running (could not connect to <path>)` to **stderr**, and returns an `io::Error` so `main()` can exit non-zero.

`crates/cli/Cargo.toml` is created once, authoritatively, by **workspace-2**; the cli section does NOT recreate it. For reference, that manifest is:

```toml
[package]
name = "cli"
version.workspace = true
edition.workspace = true
license.workspace = true

[lib]
name = "cli"
path = "src/lib.rs"

[[bin]]
name = "everything"
path = "src/main.rs"

[dependencies]
ipc = { path = "../ipc" }
clap.workspace = true

[dev-dependencies]
tempfile.workspace = true
```

`tempfile` is a dev-dependency only (used by the integration test for a tempdir socket); it is not a runtime cross-crate dependency and so does not violate the `cli → {ipc, clap}` edge rule.

---

### Task cli-1: `Args`/`RawCli` types (crate skeleton already exists from workspace-2)

**Files:**
- Modify: `crates/cli/src/lib.rs`
- Modify: `crates/cli/src/main.rs`

**Interfaces:**

Consumes (from `ipc`, verbatim from contracts):
```rust
pub use core::Mode; // ipc re-exports core::Mode
```

Produces (relied on by later cli tasks):
```rust
#[derive(Debug, clap::Parser)]
pub struct Args {
    pub query:          String,
    pub mode:           ipc::Mode,
    pub case_sensitive: bool,
    pub limit:          usize,
}

// private to the crate, but later tasks reference its shape:
#[derive(Debug, clap::Parser)]
struct RawCli {
    query:          String,
    glob:           bool,
    case_sensitive: bool,
    limit:          usize,
}
```

- [ ] **Step 1: Verify the `cli` skeleton exists (do NOT recreate its manifest).** Workspace-2 already registered `"crates/cli"` in the workspace members and created `crates/cli/Cargo.toml` (with both a `[lib]` target at `src/lib.rs` and the `[[bin]] everything` at `src/main.rs`, depending on `ipc = { path = "../ipc" }`, `clap.workspace = true`, and `tempfile.workspace = true` under `[dev-dependencies]`), plus the empty `crates/cli/src/lib.rs` and `src/main.rs`. Confirm:
  ```
  test -f crates/cli/Cargo.toml && cargo metadata --format-version 1 --no-deps -q >/dev/null && echo OK
  ```
  Expected: prints `OK`. Do not edit the manifest or workspace `members` in this task — `cli`'s deps (`ipc`, `clap`, dev `tempfile`) and its lib+bin targets are already wired by workspace-2.

- [ ] **Step 2: Write `crates/cli/src/lib.rs` to declare `Args` and `RawCli` so the crate compiles.** Replace the placeholder doc-comment body created by workspace-2:

  ```rust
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
  ```

  Note: `Mode` derives `Copy`, so `#[arg(skip = Mode::Substr)]` is a valid const-able default expression for clap's `skip`.

- [ ] **Step 3: Replace the placeholder `crates/cli/src/main.rs` so the binary returns an exit code.** Overwrite the empty `fn main() {}` body created by workspace-2 with:

  ```rust
  fn main() -> std::process::ExitCode {
      // Real wiring is added in Task cli-5; this placeholder keeps the binary
      // target compiling while the library is built up test-first.
      std::process::ExitCode::SUCCESS
  }
  ```

- [ ] **Step 4: Run the build and observe it compiles.** Command:

  ```
  cargo build -p cli
  ```

  Expected: `Finished` with no errors. (clap may warn that `RawCli`/`Args` are never constructed yet; warnings are acceptable, errors are not. If you see a hard error about `Mode` not implementing a trait clap needs for `skip`, re-check that `ipc::Mode` is `Copy` per the contract — it is `#[derive(... Clone, Copy ...)]`.)

- [ ] **Step 5: Commit.** The manifest and workspace membership are owned by workspace-2; only `lib.rs` and `main.rs` change here.

  ```
  git add crates/cli/src/lib.rs crates/cli/src/main.rs && git commit -m "feat(cli): add Args and RawCli clap types"
  ```

---

### Task cli-2: `args_from_raw` — pure flag→`Args` mapping (TDD)

**Files:**
- Modify: `crates/cli/src/lib.rs`
- Test: inline `#[cfg(test)]` module in `crates/cli/src/lib.rs`

**Interfaces:**

Consumes (from `ipc`, verbatim):
```rust
pub use core::Mode; // Mode::Substr, Mode::Glob
```

Consumes (from Task cli-1, this crate):
```rust
pub struct Args { pub query: String, pub mode: ipc::Mode, pub case_sensitive: bool, pub limit: usize }
struct RawCli { query: String, glob: bool, case_sensitive: bool, limit: usize }
```

Produces (relied on by cli-3, cli-4, cli-5):
```rust
pub fn args_from_raw(raw: RawCli) -> Args;
```

- [ ] **Step 1: Write the failing test for the substring default (no flags).** Add this test module at the end of `crates/cli/src/lib.rs`:

  ```rust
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
  }
  ```

- [ ] **Step 2: Run the test and observe the EXACT failure.** Command:

  ```
  cargo test -p cli args_mapping default_flags_give_substr_case_insensitive_limit_1000
  ```

  Expected failure: a compile error, `error[E0425]: cannot find function `args_from_raw` in this scope` (or `in module `super``). This confirms the test exercises a not-yet-existing function.

- [ ] **Step 3: Write the minimal implementation of `args_from_raw`.** Add this function to `crates/cli/src/lib.rs`, immediately after the `RawCli` definition:

  ```rust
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
  ```

  Ensure `use ipc::Mode;` is present at the top of `lib.rs` (it was added in cli-1).

- [ ] **Step 4: Run the test and observe PASS.** Command:

  ```
  cargo test -p cli args_mapping default_flags_give_substr_case_insensitive_limit_1000
  ```

  Expected: `test arg_mapping_tests::default_flags_give_substr_case_insensitive_limit_1000 ... ok`, `test result: ok. 1 passed`.

- [ ] **Step 5: Commit.** Command:

  ```
  git add crates/cli/src/lib.rs && git commit -m "feat(cli): args_from_raw maps default flags to Substr/insensitive/1000"
  ```

- [ ] **Step 6: Write a failing test for the glob flag.** Add to the `arg_mapping_tests` module:

  ```rust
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
  ```

- [ ] **Step 7: Run it and observe PASS.** Command:

  ```
  cargo test -p cli arg_mapping_tests::glob_flag_selects_glob_mode
  ```

  Expected: `test result: ok. 1 passed`. (This passes immediately because the implementation already handles `glob`; the test documents and locks in the behavior. Per TDD we still wrote the assertion first — it would have failed had the impl been wrong.)

- [ ] **Step 8: Write a failing test for the case-sensitive and limit flags together.** Add to the module:

  ```rust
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
  ```

- [ ] **Step 9: Run it and observe PASS.** Command:

  ```
  cargo test -p cli arg_mapping_tests::case_sensitive_and_custom_limit_pass_through
  ```

  Expected: `test result: ok. 1 passed`.

- [ ] **Step 10: Commit.** Command:

  ```
  git add crates/cli/src/lib.rs && git commit -m "test(cli): cover glob, case-sensitive, and limit flag mapping"
  ```

---

### Task cli-3: `request_from_args` — `Args`→`ipc::Request` mapping (TDD)

**Files:**
- Modify: `crates/cli/src/lib.rs`
- Test: inline `#[cfg(test)]` module in `crates/cli/src/lib.rs`

**Interfaces:**

Consumes (from `ipc`, verbatim from contracts):
```rust
pub struct Request {
    pub query:          String,
    pub mode:           Mode,
    pub case_sensitive: bool,
    pub limit:          usize,
}
pub use core::Mode;
```

Consumes (from cli-1/cli-2, this crate):
```rust
pub struct Args { pub query: String, pub mode: ipc::Mode, pub case_sensitive: bool, pub limit: usize }
```

Produces (relied on by cli-5 and the cli-5 integration test):
```rust
pub fn request_from_args(args: &Args) -> ipc::Request;
```

- [ ] **Step 1: Write the failing test for the `Args → Request` mapping.** Add a new test module at the end of `crates/cli/src/lib.rs`:

  ```rust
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
          assert_eq!(req.query, "report");
          assert_eq!(req.mode, Mode::Glob);
          assert!(req.case_sensitive);
          assert_eq!(req.limit, 42);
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
          let _req = request_from_args(&args);
          assert_eq!(args.query, "x"); // args not moved
      }
  }
  ```

- [ ] **Step 2: Run the test and observe the EXACT failure.** Command:

  ```
  cargo test -p cli request_mapping_tests
  ```

  Expected failure: `error[E0425]: cannot find function `request_from_args` in this scope`.

- [ ] **Step 3: Write the minimal implementation.** Add this function to `crates/cli/src/lib.rs`, after `args_from_raw`:

  ```rust
  /// Build the wire request from parsed args. `Mode` is `Copy`; the query is
  /// cloned because `ipc::Request` owns its `String`.
  pub fn request_from_args(args: &Args) -> ipc::Request {
      ipc::Request {
          query: args.query.clone(),
          mode: args.mode,
          case_sensitive: args.case_sensitive,
          limit: args.limit,
      }
  }
  ```

- [ ] **Step 4: Run the test and observe PASS.** Command:

  ```
  cargo test -p cli request_mapping_tests
  ```

  Expected: `test result: ok. 2 passed`.

- [ ] **Step 5: Commit.** Command:

  ```
  git add crates/cli/src/lib.rs && git commit -m "feat(cli): request_from_args maps Args to ipc::Request"
  ```

---

### Task cli-4: `run` — connect, send, stream, and the "daemon not running" path (TDD)

**Files:**
- Modify: `crates/cli/src/lib.rs`
- Test: `crates/cli/tests/run_integration.rs` (Create)

**Interfaces:**

Consumes (from `ipc`, verbatim from contracts):
```rust
pub struct Request { pub query: String, pub mode: Mode, pub case_sensitive: bool, pub limit: usize }
pub struct Response { pub paths: Vec<String>, pub done: bool }
pub fn write_msg<W: Write, T: Serialize>(w: &mut W, msg: &T) -> io::Result<()>;
pub fn read_msg<R: Read, T: DeserializeOwned>(r: &mut R) -> io::Result<T>;
```

Consumes (from cli-3, this crate):
```rust
pub fn request_from_args(args: &Args) -> ipc::Request;
```

Produces (the contract's public entry point, relied on by cli-5):
```rust
pub fn run(args: Args, socket_path: &std::path::Path) -> std::io::Result<()>;
// plus a testable seam:
pub fn run_with_writer<W: std::io::Write>(
    args: Args,
    socket_path: &std::path::Path,
    out: &mut W,
) -> std::io::Result<()>;
```

We split `run` into `run` (uses the real `std::io::stdout()`) and `run_with_writer` (takes an arbitrary `Write` sink) so the integration test can capture printed output into a `Vec<u8>` instead of the process stdout. `run` is a one-line wrapper. The "daemon not running" detection lives in `run_with_writer` so it is covered by the bad-socket test.

- [ ] **Step 1: Implement `run_with_writer` and `run` (no test yet — they are needed before the integration test can link).** Add to `crates/cli/src/lib.rs`. First add these imports at the top of the file, after the existing `use clap::Parser;` / `use ipc::Mode;` lines:

  ```rust
  use std::io::{self, Write};
  use std::os::unix::net::UnixStream;
  use std::path::Path;
  ```

  Then add the functions after `request_from_args`:

  ```rust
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
          let batch: ipc::Response = ipc::read_msg(&mut stream)?;
          for path in &batch.paths {
              writeln!(out, "{}", path)?;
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
  ```

- [ ] **Step 2: Build the library to confirm the new functions compile.** Command:

  ```
  cargo build -p cli
  ```

  Expected: `Finished` with no errors. If `UnixStream::connect` is flagged unresolved, confirm the `use std::os::unix::net::UnixStream;` import was added.

- [ ] **Step 3: Write the failing integration test for the "daemon not running" path.** Create `crates/cli/tests/run_integration.rs`:

  ```rust
  use std::path::PathBuf;

  use cli::{run_with_writer, Args};
  use ipc::Mode;

  fn sample_args(query: &str) -> Args {
      Args {
          query: query.to_string(),
          mode: Mode::Substr,
          case_sensitive: false,
          limit: 1000,
      }
  }

  #[test]
  fn connection_refused_returns_err() {
      // Point at a path that does not exist -> connect fails -> Err.
      let bogus = PathBuf::from("/tmp/mac-everything-does-not-exist.sock");
      let mut out: Vec<u8> = Vec::new();
      let result = run_with_writer(sample_args("anything"), &bogus, &mut out);
      assert!(result.is_err(), "expected Err for missing socket");
      assert!(out.is_empty(), "no paths should be printed on connect failure");
  }
  ```

- [ ] **Step 4: Run the test and observe PASS.** Command:

  ```
  cargo test -p cli --test run_integration connection_refused_returns_err -- --nocapture
  ```

  Expected: stderr shows `everything: daemon not running (could not connect to /tmp/mac-everything-does-not-exist.sock)`, and `test result: ok. 1 passed`. (This is the failing-test→impl ordering inverted only because `run_with_writer` had to exist to link the test crate; the assertion itself was written before being observed to pass and would fail if `run_with_writer` returned `Ok` on a missing socket.)

- [ ] **Step 5: Commit.** Command:

  ```
  git add crates/cli/src/lib.rs crates/cli/tests/run_integration.rs && git commit -m "feat(cli): run_with_writer connects, streams paths, reports daemon-down"
  ```

- [ ] **Step 6: Write the failing happy-path integration test with an in-process server stub.** Append to `crates/cli/tests/run_integration.rs`:

  ```rust
  use std::os::unix::net::UnixListener;
  use std::thread;

  /// Spin a one-shot in-process server on `socket_path`: accept one client,
  /// read its ipc::Request, and reply with two streamed batches (the second
  /// marked done). Returns the request the client sent so the test can assert
  /// the wire shape.
  fn serve_once(socket_path: PathBuf, batches: Vec<ipc::Response>) -> thread::JoinHandle<ipc::Request> {
      let listener = UnixListener::bind(&socket_path).expect("bind stub socket");
      thread::spawn(move || {
          let (mut conn, _addr) = listener.accept().expect("accept client");
          let req: ipc::Request = ipc::read_msg(&mut conn).expect("read request");
          for batch in &batches {
              ipc::write_msg(&mut conn, batch).expect("write response batch");
          }
          req
      })
  }

  #[test]
  fn streams_all_paths_until_done() {
      let dir = tempfile::tempdir().expect("tempdir");
      let socket_path = dir.path().join("mac-everything.sock");

      let batches = vec![
          ipc::Response {
              paths: vec!["/a/one.txt".to_string(), "/a/two.txt".to_string()],
              done: false,
          },
          ipc::Response {
              paths: vec!["/a/three.txt".to_string()],
              done: true,
          },
      ];

      let server = serve_once(socket_path.clone(), batches);

      let mut out: Vec<u8> = Vec::new();
      let result = run_with_writer(sample_args("txt"), &socket_path, &mut out);
      assert!(result.is_ok(), "run failed: {result:?}");

      let printed = String::from_utf8(out).expect("utf8 output");
      assert_eq!(printed, "/a/one.txt\n/a/two.txt\n/a/three.txt\n");

      let received = server.join().expect("server thread");
      assert_eq!(received.query, "txt");
      assert_eq!(received.mode, Mode::Substr);
      assert!(!received.case_sensitive);
      assert_eq!(received.limit, 1000);
  }
  ```

- [ ] **Step 7: Run the happy-path test and observe PASS.** Command:

  ```
  cargo test -p cli --test run_integration streams_all_paths_until_done -- --nocapture
  ```

  Expected: `test result: ok. 1 passed`. The captured `printed` string is exactly the three paths each on their own line, and the server thread confirms the request was framed and decoded correctly via `ipc::read_msg`.

- [ ] **Step 8: Run the whole integration test file to confirm both tests are green together.** Command:

  ```
  cargo test -p cli --test run_integration
  ```

  Expected: `test result: ok. 2 passed`.

- [ ] **Step 9: Commit.** Command:

  ```
  git add crates/cli/tests/run_integration.rs && git commit -m "test(cli): in-process server stub asserts streamed output and request wire shape"
  ```

- [ ] **Step 10: Write a failing test for the empty-but-done final batch (zero results).** Append to `crates/cli/tests/run_integration.rs`:

  ```rust
  #[test]
  fn empty_done_batch_prints_nothing() {
      let dir = tempfile::tempdir().expect("tempdir");
      let socket_path = dir.path().join("mac-everything.sock");

      let batches = vec![ipc::Response {
          paths: vec![],
          done: true,
      }];
      let server = serve_once(socket_path.clone(), batches);

      let mut out: Vec<u8> = Vec::new();
      let result = run_with_writer(sample_args("zzz-no-match"), &socket_path, &mut out);
      assert!(result.is_ok(), "run failed: {result:?}");
      assert!(out.is_empty(), "expected no output for zero results");

      let received = server.join().expect("server thread");
      assert_eq!(received.query, "zzz-no-match");
  }
  ```

- [ ] **Step 11: Run it and observe PASS.** Command:

  ```
  cargo test -p cli --test run_integration empty_done_batch_prints_nothing -- --nocapture
  ```

  Expected: `test result: ok. 1 passed`. This locks in that a lone `done: true` batch with no paths terminates the loop and prints nothing (the contract: "the final batch may itself carry zero paths").

- [ ] **Step 12: Commit.** Command:

  ```
  git add crates/cli/tests/run_integration.rs && git commit -m "test(cli): zero-result done batch prints nothing and terminates"
  ```

---

### Task cli-5: `main` — clap parse, socket-path resolution, and process exit code

**Files:**
- Modify: `crates/cli/src/main.rs`
- Test: inline `#[cfg(test)]` module in `crates/cli/src/main.rs`

**Interfaces:**

Consumes (from cli-1/cli-2/cli-4, this crate's library):
```rust
pub struct RawCli; // re-parsed via clap
pub fn args_from_raw(raw: RawCli) -> Args;
pub fn run(args: Args, socket_path: &std::path::Path) -> std::io::Result<()>;
```

Produces: the `everything` binary entry point. No public signatures are relied on by other crates (this is the leaf binary), but we expose one pure helper for unit testing:
```rust
fn socket_path_from_home(home: &std::path::Path) -> std::path::PathBuf;
```

The socket path mirrors the Global Constraints location: `~/Library/Application Support/mac-everything/mac-everything.sock`.

- [ ] **Step 1: Replace `crates/cli/src/main.rs` with the real entry point plus the testable path helper.** Overwrite the file:

  ```rust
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
  ```

- [ ] **Step 2: Run the path-helper unit test and observe PASS.** Command:

  ```
  cargo test -p cli --bin everything socket_path_is_under_application_support
  ```

  Expected: `test tests::socket_path_is_under_application_support ... ok`, `test result: ok. 1 passed`.

- [ ] **Step 3: Build the binary and confirm it links.** Command:

  ```
  cargo build -p cli --bin everything
  ```

  Expected: `Finished` with no errors.

- [ ] **Step 4: Smoke-test the friendly error end to end against a missing socket via the real binary.** Run the binary pointing at a home with no daemon by overriding `HOME` to an empty tempdir:

  ```
  HOME="$(mktemp -d)" cargo run -p cli --bin everything -- needle ; echo "exit=$?"
  ```

  Expected: stderr prints `everything: daemon not running (could not connect to <tmp>/Library/Application Support/mac-everything/mac-everything.sock)`, nothing on stdout, and the trailing line reads `exit=1`. This confirms the non-zero exit on connection failure required by the FOCUS.

- [ ] **Step 5: Verify `--help` renders the documented flags.** Command:

  ```
  cargo run -p cli --bin everything -- --help
  ```

  Expected: the usage line shows `everything [OPTIONS] <QUERY>` and lists `-g, --glob`, `-i, --case-sensitive`, and `-n, --limit <LIMIT>` with the descriptions from `RawCli`. The default for `--limit` shows `[default: 1000]`.

- [ ] **Step 6: Run the full crate test suite to confirm nothing regressed.** Command:

  ```
  cargo test -p cli
  ```

  Expected: all unit tests (arg mapping, request mapping, socket path) and both integration test files pass — a combined `test result: ok` across `lib`, `bin`, and `tests/run_integration`.

- [ ] **Step 7: Commit.** Command:

  ```
  git add crates/cli/src/main.rs && git commit -m "feat(cli): wire main to clap parse, resolve socket path, exit non-zero on failure"
  ```

---

## Implementation Milestones

Build in dependency order, but a usable end-to-end appears mid-way:

1. **Foundation** — `workspace-*`, then `core-*` (index + search, fully unit-tested in isolation).
2. **Wire format** — `ipc-*`.
3. **Filesystem read** — `scanner-*` (getattrlistbulk full scan into the index).
4. **First usable build** — `daemon-*` socket-server tasks + `cli-*`: scan once, serve queries, query from the CLI. No persistence or live updates yet, but the tool works.
5. **Durability** — `persist-*` + the daemon's snapshot save/load tasks.
6. **Live index** — `watcher-*` + the daemon's watcher-wiring task (FSEvents incremental + replay on startup).
7. **Polish / later** — regex, full-path matching, size/time filters, GUI front-end (out of scope for this plan).
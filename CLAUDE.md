# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## 语言约定（最高优先级）

**所有回复与生成的文档默认使用中文**（设计稿、spec、计划、提交说明、代码注释中的说明性文字等）。技术名词可保留英文（如 daemon、FSEvents、glob、Liquid Glass、`Entry`、`Response` 等）。代码标识符、命令、API 名称保持原样英文。

## What this is

`mac-everything` — a macOS-only "Everything"-style instant filename search tool. A resident **daemon** (`mac-everything-daemon`) keeps a whole-disk in-memory filename index, updates it incrementally via FSEvents, and serves queries over a Unix socket. A thin **CLI** client (`everything`) queries it. There is also an optional native SwiftUI GUI client under `ui/`.

Project docs (Chinese) are authoritative for behavior: `README.md` (user-facing) and `docs/superpowers/specs/` + `docs/superpowers/plans/` (design + implementation specs). Read the spec before changing daemon/watcher/index semantics.

## Build, test, run

```bash
cargo build --release          # -> target/release/mac-everything-daemon and target/release/everything
cargo test                     # whole workspace; live FSEvents tests are #[ignore]d (timing-dependent)
cargo test -p watcher          # one crate
cargo test -p core search      # one test (filter by name substring)
cargo test -p watcher -- --ignored   # run the live FSEvents stream test explicitly
cargo fmt && cargo clippy      # toolchain pins rustfmt + clippy (see rust-toolchain.toml, stable)
```

Run locally: start `mac-everything-daemon` (foreground, Ctrl-C for graceful shutdown) in one terminal, then `everything <query> [-g glob] [-i case-sensitive] [-n limit]`. First start does a full disk scan; subsequent starts load the snapshot + replay FSEvents.

**Full Disk Access**: indexing the whole disk requires granting FDA to the daemon binary in System Settings, or TCC-protected dirs (Desktop, Documents, Mail…) are silently skipped. The daemon warns on stderr but does not abort.

## Architecture

Cargo workspace, 7 crates layered so the data structure is pure and platform/IO sits at the edges. **macOS-only** — `scanner` and `watcher` use raw FFI (`getattrlistbulk`, FSEvents, `core-foundation`, `libc`); do not assume portability.

- **`core`** — the `Index` data structure and search. No IO. Entries are compact `#[repr(C)]` records (`Entry`) with names stored out-of-line in a single `name_arena` byte buffer; entries reference parents by index (`parent_idx`, self-referential for roots). A `dir_map` (dirs only) lets the watcher resolve a changed path back to an entry; deletions are tombstoned (private, never serialized). **All names are NFC-normalized** so APFS NFD filenames are findable. Field order in `Entry` is fixed because it backs the on-disk bincode layout — changing it breaks snapshot compatibility.
- **`scanner`** — full-disk parallel BFS walk via `getattrlistbulk`, plus single-directory rescans. Owns `RawEntry` and the `Excludes` (prefix + bare-name exclusion) defaults.
- **`watcher`** — FSEvents stream + replay-from-`EventId`, and directory reconciliation (`reconcile` returning a `Diff`). `EventId` (u64) is the replayable FSEvents sequence number.
- **`persist`** — bincode snapshot save/load, carrying the `last_event_id` resume point. A corrupt/absent snapshot is **not** an error: it falls back to a full scan resuming from event id 0 (`daemon/index_build.rs`).
- **`ipc`** — wire protocol shared by daemon and CLI: u32 big-endian length prefix + JSON body. `Request`/`Response`; responses stream in batches of `BATCH_SIZE` (256), final batch carries `done: true`. (JSON here for debuggability; bincode is used only for persistence.)
- **`daemon`** — orchestrates everything with **std threads + `RwLock`, no async**. `run.rs` builds the index, installs an async-signal-safe SIGINT/SIGTERM handler (atomic store only), starts the watcher (its callback reconciles changed dirs under a write lock, advances the event id, marks dirty), runs a periodic save timer (`SAVE_INTERVAL` = 60s, save-iff-dirty), and serves queries. Config lives under `~/Library/Application Support/mac-everything/` (`config.toml`, `snapshot.bin`, `mac-everything.sock`).
- **`cli`** — `everything` binary; clap arg parsing, connects to the socket, prints one absolute path per line. Errors with "daemon not running" + nonzero exit if the socket is dead.

Data flow: `scanner`/`watcher` → mutate `core::Index` → `persist` snapshots it → `ipc` serves `search()` results to `cli`.

Config override semantics: a present field in `config.toml` **fully replaces** the corresponding default (no merge). Malformed config → daemon exits with an error; absent config → defaults.

### Known gotcha: duplicated reconcile logic

There are **two** directory-reconcile implementations: `watcher::reconcile` (returns a `Diff`, in `crates/watcher/src/reconcile.rs`) and `daemon::run::reconcile_dir` (in `crates/daemon/src/run.rs`, used by the live watcher callback). The daemon currently uses its own copy, not the watcher's. This duplication — plus dir-update subtree loss and new-dir-not-scanned edge cases — is the subject of a planned consolidation PR. When touching reconcile behavior, change/verify both and prefer consolidating onto `watcher::reconcile`. "Update in place" is implemented as remove-subtree + re-add because `Entry` fields aren't mutable through the public API.

## SwiftUI GUI client (`ui/`)

A separate Swift Package (not an Xcode project), `swift-tools-version: 6.0`, macOS 14+. Another Unix-socket client of the daemon; its wire types must stay byte-compatible with the Rust `ipc` crate.

```bash
cd ui
swift build
swift run MacEverythingChecks    # tests — assertion-based harness, NOT XCTest
swift run MacEverythingUI        # launch the search window (needs daemon running)
```

**Tests deliberately use a custom `MacEverythingChecks` executable target (in-process FakeDaemon/StubClient), not XCTest/Testing — do not convert them to XCTest.** The check harness exits nonzero on failure. Targets: `MacEverythingKit` (wire types, `DaemonClient`, `SearchModel`), `MacEverythingUI` (the app), `MacEverythingChecks` (self-tests).

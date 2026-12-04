# Changes from upstream fff-search 0.11.1-nightly.f9760ac

Base: `fff-search` `0.11.1-nightly.f9760ac` from crates.io,
<https://github.com/dmtrKovalenko/fff>. Every modified spot in the code carries
a `HATOS:` comment, or sits in a file that opens with one.

| Area | Change | Why |
| --- | --- | --- |
| Name | Package `hatos-ff-search`, library `hatos_ff_search` (upstream: `fff-search`, `fff_search`) | A modified copy must not share the upstream name |
| `Cargo.toml` | Added `gix` 0.91 (default features off: `sha1`, `status`, `revision`, `blob-diff`, `excludes`, `dirwalk`). Removed `git2`, `heed`, `libmimalloc-sys`, `mimalloc`, `zlob`, the `zlob` and `mimalloc-collect` features, the bench/test targets, and most dev-dependencies | All C or unused. Upstream's external tests and benches are not vendored |
| `Cargo.toml` | `blake3` uses the `pure` feature | blake3 compiles C NEON code on aarch64 otherwise |
| `build.rs` | Dropped the Zig probe for `zlob` | `zlob` is removed |
| `src/git.rs` | Rewritten on `gix`. `Status` is a local flag type with libgit2's bit values; `Repository` wraps `gix::Repository` (`open`, `discover`, `path`, `commondir`, `workdir`, `is_path_ignored`, plus crate-internal status queries); `GitStatusCache` combines tree-to-index and index-to-worktree status and untracked files; `GitDiscovery` resolves linked worktrees. `StatusOptions` is a no-op builder. Label and predicate helpers are unchanged | libgit2 is C. Behavior differences: no rename detection, ignored files not listed, submodules not inspected |
| `src/git_recency.rs` | `compute_git_recency` rewritten on `gix`: same window, merge-commit skip, bulk-commit skip, sub-directory re-rooting and base-branch hiding | Revwalk and diff used libgit2 |
| `src/dbs/frecency.rs` | `FrecencyTracker` stores history in memory. Constants, decay, normalization and modification scoring are unchanged | LMDB is C |
| `src/dbs/query_tracker.rs` | `QueryTracker` stores everything in memory with the same API and behavior | LMDB is C |
| `src/dbs/store.rs` | New. A sealed `MemStore` trait replaces `LmdbStore` | |
| `src/dbs/lmdb.rs`, `env_pool.rs` | Removed | LMDB plumbing |
| `src/dbs/db_healthcheck.rs` | `DbHealthChecker` no longer needs a `heed::Env`; reports 0 bytes on disk | |
| `src/shared.rs` | `SharedDb` is bound by `MemStore`, spawns no GC thread, and `destroy` deletes nothing on disk | |
| `src/error.rs` | Removed the `heed` error variants. `Error::Git` wraps `git::GitError` | |
| `src/file_picker.rs`, `src/types.rs`, `src/index/constraints.rs`, `src/score.rs`, `src/watcher/background_watcher.rs` | `git2::` paths point at `crate::git`. The libgit2 tuning call is removed | |
| `src/watcher/background_watcher.rs` | Removed one test that created a real git repository | It needs libgit2 |
| `src/lib.rs` | Crate docs say this is the HATOS build; examples use `hatos_ff_search` | |
| Formatting | `cargo fmt` applied to the files above | The workspace enforces `cargo fmt --check` |

Added: `git.rs` and `git_recency.rs` tests that build real repositories and compare status, ignore rules, linked worktrees and recency scores with the `git` CLI's results.

- HATOS: Use atomic bigram slab updates and checked file indices for concurrent safe insertions; cap each dense builder at 128 MiB to bound the standard pair to 256 MiB.
- HATOS: Preserve non-UTF-8 operating-system path bytes when assembling absolute paths.
- HATOS: Validate truncated UTF-8 path buffers and return the valid prefix.
- HATOS: Replace shared mutable stable buffers with uniquely owned bounded vectors and copy metadata for off-lock snapshots.
- HATOS: Reject watcher admissions through symlinks or outside the root when symlink following is disabled; this is not a substitute for race-safe read-time confinement.
- HATOS: Restrict raw arena APIs to the crate and require a matching picker item for public path resolution.
- HATOS: Confine content, overlay, and binary-sniff reads using no-follow descriptor walks for each path component when symlink following is disabled; keep the policy in file snapshots.

- HATOS: Remove public raw arena pointers, storage traits, and arena-consuming path accessors; use `FilePicker::file_relative_path` for checked owned paths.
- HATOS: Preserve pinned root descriptors throughout grep and index content walks, and rebase watcher events using the configured lexical root while checking canonical containment.

- HATOS: The checked `FilePicker::file_relative_path` replaces public arena-based `FileItem::relative_path` and `FileItem::read_relative_path` for resolving item paths; the arena-based absolute-path accessors are also crate-internal. `FileItem::set_overflow`, `FilePicker::get_file_mut`, and `FilePicker::get_mut_file_by_path` are no longer public; the checked resolver does not replace these mutation APIs.
- HATOS: With symlink following enabled, open the complete path relative to a pinned root descriptor when available, or by pathname otherwise, preserving search-only parent permissions.
- HATOS: Watcher confinement on Windows is best effort and not race-safe.
- HATOS: Open followed pathnames nonblocking before rejecting non-regular files, so a FIFO without a writer cannot stall a search.
- HATOS: Lexically reject empty, absolute and prefix item paths and any `..` or leading `.` component before every confined open, including followed opens, so a crafted path cannot name a location above the root (Aikido path-traversal finding on PR #18). Followed opens still honour symlinks whose targets lie outside the root, as before.

- HATOS: Reject outside-root direct additions even when following links; reject non-directory unpinned roots, support search-only intermediate directories on Linux, and inspect every component in the non-Unix best-effort no-follow fallback.

# Changes from upstream fff-search 0.11.1-nightly.f9760ac

Base: `fff-search` `0.11.1-nightly.f9760ac` from crates.io,
<https://github.com/dmtrKovalenko/fff>. Every modified spot in the code carries
a `HATOS:` comment, or sits in a file that opens with one.

| Area | Change | Why |
| --- | --- | --- |
| Name | Package `hatos-ff-search`, library `hatos_ff_search` (upstream: `fff-search`, `fff_search`) | A modified copy must not share the upstream name |
| `Cargo.toml` | Removed `git2`, `heed`, `libmimalloc-sys`, `mimalloc`, `zlob`, the `zlob` and `mimalloc-collect` features, the bench/test targets, and most dev-dependencies | All C or unused. Upstream's external tests and benches are not vendored |
| `Cargo.toml` | `blake3` uses the `pure` feature | blake3 compiles C NEON code on aarch64 otherwise |
| `build.rs` | Dropped the Zig probe for `zlob` | `zlob` is removed |
| `src/git.rs` | Rewritten. `Status` is a local flag type with libgit2's bit values; `Repository` is an uninhabited type whose `open`/`discover` always fail; `StatusOptions` is a no-op builder; `GitDiscovery::discover` returns `None`. Label and predicate helpers are unchanged | libgit2 is C. Uninhabited `Repository` makes every git path statically unreachable instead of faked |
| `src/git_recency.rs` | `compute_git_recency` is unreachable (needs a `Repository`). `GitRecencyConfig` is unchanged | Revwalk and diff used libgit2 |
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

Added: `git.rs` tests for status labels and the no-repository behavior.

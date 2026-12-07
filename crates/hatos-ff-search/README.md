# hatos-ff-search

The HATOS build of the **FFF** search engine: fuzzy file-name search, typo
resistance, filesystem indexing with watching, and multi-mode grep.

**This is not upstream FFF.** It is a vendored, modified copy of the
`fff-search` crate, renamed so it is never mistaken for the original. Report
problems with this build to HATOS, not to the FFF project.

| | |
| --- | --- |
| Upstream | <https://github.com/dmtrKovalenko/fff>, crate `fff-search` `0.11.1-nightly.f9760ac` |
| Upstream author | Dmitriy Kovalenko and contributors |
| Upstream license | MIT (see `LICENSE-MIT`) |
| HATOS package / library | `hatos-ff-search` / `hatos_ff_search` |
| Changes from upstream | [HATOS-CHANGES.md](HATOS-CHANGES.md) |

## Why it is vendored

HATOS guest userspace is Rust-only. Upstream `fff-search` depends on three C
libraries: libgit2 (via `git2`), LMDB (via `heed`), and zlib (via libgit2). It
also builds C code in `blake3` on aarch64. None of these can be turned off with
a feature, so the crate is vendored and changed. Git now runs on
[gitoxide](https://github.com/GitoxideLabs/gitoxide) (`gix`), which is pure Rust. The companion crates
`fff-grep`, `fff-query-parser` and `fff-notify-debouncer-full` are used
unmodified from crates.io.

## What is different

- **Git on `gix`.** The `git` and `git_recency` modules are rewritten on
  gitoxide with the same public API: file status (index and working tree,
  untracked files), ignore checks, linked-worktree discovery, and commit
  recency scoring. `Status` keeps libgit2's bit values. Limits: no rename
  detection, ignored files are not listed, submodule status is not computed, and
  the `gix` build has no network transport.
- **No persistence.** `FrecencyTracker` and `QueryTracker` keep the same API and
  scoring but store history in memory only. `open(path)` does not touch the
  disk and history is lost when the tracker is dropped.
- **No `zlob`, `mimalloc-collect`.** Those optional features are C and removed.
- **`blake3` uses its `pure` Rust implementation.**

Everything else, including ranking, indexing, the watcher and grep, is upstream
code. 262 tests (upstream's inline tests plus new git tests that compare against the `git` CLI) pass in this build. 253 of upstream's inline unit tests pass in this build.

## Merging upstream

Copy the new `fff-search` `src/` over this one, re-apply the changes in
[HATOS-CHANGES.md](HATOS-CHANGES.md) (each is marked `HATOS:` in the code), and
update the versions in this README, `Cargo.toml` and
`config/licenses/fff.txt`. The `git`, `git_recency` and `dbs` modules are
replaced wholesale, so a merge there means porting upstream's behavior changes by
hand.

The content prefilter limits each dense bigram builder to 128 MiB; when either
allocation would exceed that budget, indexing falls back to searching without
the dense prefilter.

With symlink following disabled, watcher admission rejects symlink components
and paths outside the search root. Unix content reads open each path component relative to the previous
directory descriptor with no-follow flags and require a regular file on Linux.
Grep and index passes reuse their pinned root descriptor; other reads reopen the
root by path and can be redirected if it is replaced. The HATOS Rust kernel
currently does not enforce `O_NOFOLLOW` or anchor
descriptor-relative opens against replacement, so these reads are not yet
race-safe there. On
non-Unix platforms the canonical-path fallback does not prevent replacement races.

Watcher confinement on Windows is best effort and not race-safe.

## Development

From the repository root, run `cargo nextest run --locked -p hatos-ff-search`. The [project README](../../README.md) describes guest builds and kernel limitations. Keep upstream attribution and the change log above when updating the vendored engine.

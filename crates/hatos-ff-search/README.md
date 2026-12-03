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
a feature, so the crate is vendored and changed. The companion crates
`fff-grep`, `fff-query-parser` and `fff-notify-debouncer-full` are used
unmodified from crates.io.

## What is different

- **No git.** `Repository::open` always fails, so git status never boosts or
  filters results, and git-recency scoring never runs. The `git` module keeps
  its public types (`Status` has libgit2's bit values) so callers compile
  unchanged.
- **No persistence.** `FrecencyTracker` and `QueryTracker` keep the same API and
  scoring but store history in memory only. `open(path)` does not touch the
  disk and history is lost when the tracker is dropped.
- **No `zlob`, `mimalloc-collect`.** Those optional features are C and removed.
- **`blake3` uses its `pure` Rust implementation.**

Everything else, including ranking, indexing, the watcher and grep, is upstream
code. 253 of upstream's inline unit tests pass in this build.

## Merging upstream

Copy the new `fff-search` `src/` over this one, re-apply the changes in
[HATOS-CHANGES.md](HATOS-CHANGES.md) (each is marked `HATOS:` in the code), and
update the versions in this README, `Cargo.toml` and
`config/licenses/fff.txt`. The `git`, `git_recency` and `dbs` modules are
replaced wholesale, so a merge there means porting upstream's behavior changes by
hand.

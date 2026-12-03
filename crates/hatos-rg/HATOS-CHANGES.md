# Changes from upstream ripgrep 16.0.0

Base: `ripgrep` 16.0.0 from crates.io, <https://github.com/BurntSushi/ripgrep>.
Every modified spot in the code carries a `HATOS:` comment.

| Area | Change | Why |
| --- | --- | --- |
| Name | Package `hatos-rg`, binary `hrg` (upstream: `ripgrep`, `rg`) | A modified copy must not share the upstream name |
| `src/main.rs` | Removed the `tikv-jemallocator` global allocator | jemalloc is C; HATOS guest userspace is C-free |
| `Cargo.toml` | Removed the `tikv-jemallocator` dependency, the `pcre2` feature, `build.rs`, the integration test harness, and the packaging metadata | C dependency removed; the rest is not used by HATOS |
| `build.rs` | Removed | It only embedded a git hash and a Windows manifest. It ran `git` during builds |
| `src/flags/doc/version.rs` | Version output is `hrg 16.0.0 (HATOS build of ripgrep)` from a constant | The package version is the HATOS workspace version, not ripgrep's |
| `Cargo.toml` `[lints]` | Workspace lints do not apply; clippy is allowed | Keeps vendored code close to upstream for merging |
| `tests/search.rs` | New HATOS tests that run the built binary | Upstream's integration suite needs the full upstream repository layout |

Unchanged: all search, ignore, printing and flag-parsing code, and all
dependencies other than the one removed (`grep`, `ignore`, etc. are the
unmodified crates.io releases).

# hatos-rg (`hrg`)

`hrg` is the HATOS build of [ripgrep](https://github.com/BurntSushi/ripgrep),
the line-oriented recursive search tool by Andrew Gallant (BurntSushi) and
contributors.

**This is not upstream ripgrep.** It is a vendored copy of the `ripgrep`
**16.0.0** binary crate (crates.io release, `crates/core` sources), modified for
HATOS and renamed so it is never mistaken for the original. Report problems
with this build to HATOS, not to the ripgrep project.

| | |
| --- | --- |
| Upstream | <https://github.com/BurntSushi/ripgrep> (16.0.0) |
| Upstream license | Unlicense OR MIT (see `UNLICENSE`, `LICENSE-MIT`, `COPYING`) |
| HATOS package / binary | `hatos-rg` / `hrg` |
| Changes from upstream | [HATOS-CHANGES.md](HATOS-CHANGES.md) |

## Why it is vendored

HATOS guest userspace is Rust-only. Upstream ripgrep installs the C allocator
jemalloc (`tikv-jemallocator`) on every 64-bit musl target, which is the HATOS
guest target. The only way to remove it is to change the crate's own source and
dependency list, so the binary crate is vendored. The search libraries
(`grep`, `ignore`, and the crates beneath them) are still the unmodified
upstream releases from crates.io.

## Use

`hrg` accepts ripgrep's flags and behavior. Examples in the guest:

```sh
hrg -n listening /run/network.ready      # search file contents
hrg --files --sort path /etc/hatos/units # list files
hrg --version                            # hrg 16.0.0 (HATOS build of ripgrep)
```

See `hrg --help` and the upstream
[user guide](https://github.com/BurntSushi/ripgrep/blob/master/GUIDE.md).

## Limits

- PCRE2 (`-P`) is not available: it is C code.
- No `rg` man page, shell completion scripts, or upstream integration tests
  are shipped. `hrg --generate` still prints them on request.
- musl's allocator is used instead of jemalloc, so heavy parallel searches can
  be slower than upstream ripgrep on musl.

## Merging upstream

Copy the new release's `crates/core/*` over `src/`, re-apply the changes listed
in [HATOS-CHANGES.md](HATOS-CHANGES.md) (each is marked `HATOS:` in the code),
and update the version in `src/flags/doc/version.rs`, `Cargo.toml`, and the
license text in `config/licenses/ripgrep.txt`.

## Development

From the repository root, run `cargo nextest run --locked -p hatos-rg`. The [project README](../../README.md) describes guest builds. Preserve the upstream notices and HATOS change log when updating this vendored binary.

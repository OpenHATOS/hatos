# POSIX Utilities Inventory (Issue 8 / XCU)

[Wiki home](README.md) · [Command reference](commands.md) · [Networking and SSH](networking-ssh.md) · [Testing](testing.md)

## Baseline and conformance scope

HATOS tracks the **POSIX.1-2024 / Open Group Base Specifications Issue 8**
Shell and Utilities (**XCU**) index
(`https://pubs.opengroup.org/onlinepubs/9799919799/idx/utilities.html`), which
contains **155** utilities (`admin` through `zcat`, including `c17` which
replaced Issue 7 `c99`).

> **Important:** Packaging a binary or shell builtin in the guest image does
> **not** claim full POSIX.1-2024 conformance or flag-for-flag parity. Full
> conformance testing is tracked separately in
> [#92](https://github.com/kerryhatcher/hatos/issues/92), `/bin/sh` is tracked
> in [#89](https://github.com/kerryhatcher/hatos/issues/89), and the POSIX
> system environment (devices, directories, variables) is tracked in
> [#91](https://github.com/kerryhatcher/hatos/issues/91).

All guest packages must satisfy the HATOS guest policies:

1. **C-free guest builds:** Verified by `just check-no-c`
   ([`scripts/check-no-c.py`](../scripts/check-no-c.py)), which replaces the
   AArch64 musl C compiler with `/bin/false`. Only musl libc itself is an
   accepted C dependency.
2. **Licence policy:** Checked against [`deny.toml`](../deny.toml) by
   `just check-licenses`. Permissive and weak-copyleft licences plus GPLv2
   are allowed; the GPLv3 family is excluded.

## Guest placement inventory

HATOS builds three guest execution contexts from
[`scripts/guest-tools.sh`](../scripts/guest-tools.sh),
[`scripts/build-rust-kernel.sh`](../scripts/build-rust-kernel.sh),
[`scripts/build-qemu.sh`](../scripts/build-qemu.sh),
[`scripts/sd-root-manifest.py`](../scripts/sd-root-manifest.py), and
[`scripts/sd-boot-manifest.py`](../scripts/sd-boot-manifest.py):

- **Full initramfs & SD root (`PATH` utilities):**
  - Initramfs places binaries and applet symlinks in `/bin`; the SD root
    manifest moves `/bin/*` to `/usr/bin/*` with `/bin -> usr/bin`.
  - Ships `brush` (`0.5.0`), `coreutils` (`0.13.0`, selected C-free applets),
    `diffutils` (`0.6.0`: `cmp`, `diff`), and HATOS tools (`hff`, `hgit`, `hrg`,
    `hatos-*`, `hatosctl`).
  - Licence texts are installed under `/etc/hatos/licenses/` (including
    [`config/licenses/diffutils.txt`](../config/licenses/diffutils.txt)).
- **Recovery boot initramfs (`initramfs-boot.list`):**
  - Includes `/bin/brush`, `/bin/coreutils`, all `coreutils` applet symlinks,
    `/bin/hatos-console`, `/bin/hatos-mount`, `/bin/hatos-shell`,
    `/bin/hatosctl`, and `brush.txt` / `coreutils.txt`.
  - Intentionally omits `diffutils` (`diff`, `cmp`), `hff`, `hgit`, `hrg`, and
    their licences to keep the embedded boot/recovery archive minimal.
- **Brush `0.5.0` shell builtins:**
  - Interactive Console and SSH sessions run `/bin/brush` (a Bash-style Rust
    shell), **not** POSIX `/bin/sh` ([#89](https://github.com/kerryhatcher/hatos/issues/89)).
  - Builtins marked `builtin-only` below are available inside Brush scripts and
    interactive sessions, but have no standalone `/bin/<utility>` executable for
    direct `execve` lookup in `PATH`.
  - Builtins `echo`, `false`, `printf`, `pwd`, `test`, and `true` are provided
    both as Brush builtins and as standalone `/bin/<utility>` symlinks via
    `uutils coreutils`.
- **Non-XCU guest tools (for reference):**
  - `uutils coreutils` also ships non-XCU applets (`arch`, `base32`, `base64`,
    `basenc`, `dir`, `dircolors`, `factor`, `fmt`, `hostid`, `mktemp`,
    `numfmt`, `printenv`, `ptx`, `seq`, `shred`, `shuf`, `stat`, `sum`, `sync`,
    `tac`, `truncate`, `vdir`, `whoami`, `yes`).
  - `hrg` (`crates/hatos-rg`, modified ripgrep 16.0.0) is a fast search tool,
    not POSIX `grep`; `hff` is fuzzy path search; `hgit` is a small Git client.

## Rust provider evaluation

| Candidate | Version | Licence | C-free `aarch64-unknown-linux-musl` result | Decision |
| --- | --- | --- | --- | --- |
| `uutils/coreutils` (`coreutils`) | `0.13.0` | MIT | Selected 75-applet set passes `just check-no-c`. Adding `--features cksum` **fails** (exit 101) in `blake3 v1.8.7` (`cc-rs` invokes C compiler on `c/blake3_neon.c` for AArch64). | Keep current 75 C-free applets (51 XCU); defer `cksum` and C/utmpx-dependent applets (`chgrp`, `chown`, `df`, `id`, `kill`, `logname`, `mkfifo`, `more`, `nice`, `nohup`, `stty`, `timeout`, `who`). |
| `uutils/diffutils` (`diffutils`) | `0.6.0` | `MIT OR Apache-2.0` | **Passes** `cargo install --locked` with `CC_aarch64_unknown_linux_musl=/bin/false` (`just check-no-c`). Produces static AArch64 binary (`2,160,200` B unstripped) dispatching `diff` and `cmp` by `argv[0]`. | **Packaged** (`/bin/diffutils`, symlinks `/bin/diff`, `/bin/cmp`, licence `diffutils.txt`). Verified functionally in QEMU. |
| `uutils/findutils` (`findutils`) | `0.11.0` | MIT | **Fails** (exit 101) `cargo install --locked --bin find --bin xargs` with `CC_aarch64_unknown_linux_musl=/bin/false` in `onig_sys` custom build (`onig ^6.5` is an unconditional normal dependency). | **Defer (blocked)** until upstream drops `onig_sys` or a vetted C-free Rust `find`/`xargs` exists. |
| `uutils/procps` (`procps`) | `0.0.1` | MIT | Crates.io `0.0.1` is **yanked** and only lists `pwdx`, `free`, `w`, `watch`, `pmap` (no `ps`). | **Defer (blocked)** — no usable published Rust crate. |
| `uutils/sed` | — | — | No published crate on crates.io (`uutils-sed` / `uu_sed` not found). | **Defer (blocked)** — no published crates.io release. |
| `brush-shell` (`brush`) | `0.5.0` | MIT | **Passes** `just check-no-c`. | **Packaged** (`/bin/brush`); provides shell builtins, not `/bin/sh` ([#89](https://github.com/kerryhatcher/hatos/issues/89)). |

## Complete POSIX Issue 8 (XCU) checklist

Status values:
- `packaged`: standalone binary or multicall symlink in `/bin` (full initramfs and SD root).
- `builtin-only`: available inside Brush `0.5.0` only; no `/bin/<utility>` binary.
- `not-provided`: not shipped in the guest.

Decision values for gaps (`not-provided`):
- `accept as limitation`: out of scope for HATOS's small research OS / compositor.
- `defer (blocked)`: desired, but blocked by missing C-free Rust crate or kernel/subsystem work.
- `write`: planned to implement in-tree or via HATOS-owned crate (e.g., `/bin/sh` in `#89`).
- `vendor`: candidate for future HATOS-modified vendoring if C dependencies are removed.

| Utility | Status | HATOS Provider | Placement | Decision | Notes |
| --- | --- | --- | --- | --- | --- |
| `admin` | `not-provided` | — | — | `accept as limitation` | XCU SCCS development utility; not needed in HATOS. |
| `alias` | `builtin-only` | `brush 0.5.0` | Brush builtin | `accept as limitation` | Available in Brush shell; no standalone `PATH` binary. |
| `ar` | `not-provided` | — | — | `accept as limitation` | Development option (`ar`); guest has no on-device toolchain ([#72](https://github.com/kerryhatcher/hatos/issues/72)). |
| `asa` | `not-provided` | — | — | `accept as limitation` | Legacy Fortran carriage-control filter. |
| `at` | `not-provided` | — | — | `accept as limitation` | Batch scheduler daemon/queue not present in HATOS. |
| `awk` | `not-provided` | — | — | `defer (blocked)` | No vetted C-free Rust POSIX `awk` crate evaluated yet. |
| `basename` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/basename -> coreutils`. |
| `batch` | `not-provided` | — | — | `accept as limitation` | Batch scheduler (`at`/`batch`) not present in HATOS. |
| `bc` | `not-provided` | — | — | `accept as limitation` | Arbitrary-precision calculator; no C-free Rust provider packaged. |
| `bg` | `builtin-only` | `brush 0.5.0` | Brush builtin | `accept as limitation` | Available in Brush; Rust kernel job-control signals tracked in [#78](https://github.com/kerryhatcher/hatos/issues/78). |
| `c17` | `not-provided` | — | — | `accept as limitation` | Development option C compiler (replaced Issue 7 `c99`); guest has no compiler. |
| `cal` | `not-provided` | — | — | `accept as limitation` | Calendar display utility; low priority for embedded OS. |
| `cat` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/cat -> coreutils`. |
| `cd` | `builtin-only` | `brush 0.5.0` | Brush builtin | `accept as limitation` | Shell-state builtin in Brush (also in diagnostic `hatos-shell`). |
| `cflow` | `not-provided` | — | — | `accept as limitation` | Development option C call-graph utility. |
| `chgrp` | `not-provided` | — | — | `defer (blocked)` | In `coreutils 0.13.0` (`feat_require_unix_core`); not yet audited/enabled under Rust kernel UID/GID ([#85](https://github.com/kerryhatcher/hatos/issues/85)). |
| `chmod` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/chmod -> coreutils`. |
| `chown` | `not-provided` | — | — | `defer (blocked)` | In `coreutils 0.13.0` (`feat_require_unix_core`); deferred pending ownership/privilege review. |
| `cksum` | `not-provided` | — | — | `defer (blocked)` | `coreutils 0.13.0 --features cksum` fails `check-no-c` in `blake3 v1.8.7` (`c/blake3_neon.c`). |
| `cmp` | `packaged` | `uutils diffutils 0.6.0` | Full, SD root | `packaged` | Symlink `/bin/cmp -> diffutils`; functionally verified in QEMU. |
| `comm` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/comm -> coreutils`. |
| `command` | `builtin-only` | `brush 0.5.0` | Brush builtin | `accept as limitation` | Available in Brush shell; no standalone `PATH` binary. |
| `compress` | `not-provided` | — | — | `accept as limitation` | Legacy LZW `.Z` compressor. |
| `cp` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/cp -> coreutils`. |
| `crontab` | `not-provided` | — | — | `accept as limitation` | Cron daemon not present in HATOS. |
| `csplit` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/csplit -> coreutils`. |
| `ctags` | `not-provided` | — | — | `accept as limitation` | Development option tag generator. |
| `cut` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/cut -> coreutils`. |
| `cxref` | `not-provided` | — | — | `accept as limitation` | Development option C cross-reference utility. |
| `date` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/date -> coreutils`. |
| `dd` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/dd -> coreutils`. |
| `delta` | `not-provided` | — | — | `accept as limitation` | XCU SCCS development utility. |
| `df` | `not-provided` | — | — | `defer (blocked)` | In `coreutils 0.13.0` (`feat_Tier1`); deferred for separate kernel/VFS `statfs`/`/proc/mounts` audit. |
| `diff` | `packaged` | `uutils diffutils 0.6.0` | Full, SD root | `packaged` | Symlink `/bin/diff -> diffutils`; functionally verified in QEMU. |
| `dirname` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/dirname -> coreutils`. |
| `du` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/du -> coreutils`. |
| `echo` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/echo -> coreutils` (also Brush builtin). |
| `ed` | `not-provided` | — | — | `accept as limitation` | Interactive line editor; no C-free Rust provider packaged. |
| `env` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/env -> coreutils`. |
| `ex` | `not-provided` | — | — | `accept as limitation` | Screen/line editor (`ex`/`vi`); no C-free Rust provider packaged. |
| `expand` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/expand -> coreutils`. |
| `expr` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/expr -> coreutils`. |
| `false` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/false -> coreutils` (also Brush builtin). |
| `fc` | `builtin-only` | `brush 0.5.0` | Brush builtin | `accept as limitation` | Available in Brush shell; no standalone `PATH` binary. |
| `fg` | `builtin-only` | `brush 0.5.0` | Brush builtin | `accept as limitation` | Available in Brush; Rust kernel job-control signals tracked in [#78](https://github.com/kerryhatcher/hatos/issues/78). |
| `file` | `not-provided` | — | — | `accept as limitation` | Magic-database file classifier; no C-free Rust provider packaged. |
| `find` | `not-provided` | — | — | `defer (blocked)` | `uutils findutils 0.11.0` fails `check-no-c` in `onig_sys` (`onig ^6.5`). |
| `fold` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/fold -> coreutils`. |
| `fuser` | `not-provided` | — | — | `accept as limitation` | Process-by-file inspector; not packaged. |
| `gencat` | `not-provided` | — | — | `accept as limitation` | XCU i18n message catalog compiler. |
| `get` | `not-provided` | — | — | `accept as limitation` | XCU SCCS development utility. |
| `getconf` | `not-provided` | — | — | `defer (blocked)` | System configuration query; depends on POSIX system environment ([#91](https://github.com/kerryhatcher/hatos/issues/91)). |
| `getopts` | `builtin-only` | `brush 0.5.0` | Brush builtin | `accept as limitation` | Available in Brush shell; no standalone `PATH` binary. |
| `gettext` | `not-provided` | — | — | `accept as limitation` | XCU i18n message translation utility (added in Issue 8). |
| `grep` | `not-provided` | — | — | `defer (blocked)` | `hrg` (`crates/hatos-rg`) is ripgrep, **not** POSIX `grep` (`-G`/`-E`/`-F` CLI compatibility differs). |
| `hash` | `builtin-only` | `brush 0.5.0` | Brush builtin | `accept as limitation` | Available in Brush shell; no standalone `PATH` binary. |
| `head` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/head -> coreutils`. |
| `iconv` | `not-provided` | — | — | `accept as limitation` | Codeset conversion utility; HATOS uses UTF-8 only. |
| `id` | `not-provided` | — | — | `defer (blocked)` | In `coreutils 0.13.0` (`feat_require_unix_core`); deferred pending supplementary-group kernel work ([#85](https://github.com/kerryhatcher/hatos/issues/85)). |
| `ipcrm` | `not-provided` | — | — | `accept as limitation` | XSI IPC utility; SysV IPC is disabled (`#88`). |
| `ipcs` | `not-provided` | — | — | `accept as limitation` | XSI IPC utility; SysV IPC is disabled (`#88`). |
| `jobs` | `builtin-only` | `brush 0.5.0` | Brush builtin | `accept as limitation` | Available in Brush; Rust kernel job-control signals tracked in [#78](https://github.com/kerryhatcher/hatos/issues/78). |
| `join` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/join -> coreutils`. |
| `kill` | `builtin-only` | `brush 0.5.0` | Brush builtin | `defer (blocked)` | Available as Brush builtin; standalone `/bin/kill` (`coreutils 0.13.0` `feat_Tier1`) deferred. |
| `lex` | `not-provided` | — | — | `accept as limitation` | Development option lexical analyzer generator. |
| `link` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/link -> coreutils`. |
| `ln` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/ln -> coreutils`. |
| `locale` | `not-provided` | — | — | `accept as limitation` | POSIX locale query; HATOS targets `C`/`UTF-8` only. |
| `localedef` | `not-provided` | — | — | `accept as limitation` | POSIX locale definition compiler. |
| `logger` | `not-provided` | — | — | `accept as limitation` | Syslog CLI; HATOS services log to `hatos-init` / `hatosctl logs`. |
| `logname` | `not-provided` | — | — | `defer (blocked)` | In `coreutils 0.13.0` (`feat_require_unix_core`); deferred pending `getlogin`/utmpx review. |
| `lp` | `not-provided` | — | — | `accept as limitation` | Line-printer spooler; HATOS has no printing subsystem. |
| `ls` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/ls -> coreutils`. |
| `m4` | `not-provided` | — | — | `accept as limitation` | Macro processor; no C-free Rust provider packaged. |
| `mailx` | `not-provided` | — | — | `accept as limitation` | Mail user agent; HATOS has no local mail spool. |
| `make` | `not-provided` | — | — | `accept as limitation` | Development option build tool; no on-device C/build toolchain. |
| `man` | `not-provided` | — | — | `accept as limitation` | Manual page viewer; guest ships no manpages or roff formatter. |
| `mesg` | `not-provided` | — | — | `accept as limitation` | Terminal write-permission toggle; multi-user TTY messaging unused. |
| `mkdir` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/mkdir -> coreutils`. |
| `mkfifo` | `not-provided` | — | — | `defer (blocked)` | In `coreutils 0.13.0` (`feat_require_unix_core`); Rust kernel named-FIFO support tracked in [#81](https://github.com/kerryhatcher/hatos/issues/81). |
| `more` | `not-provided` | — | — | `defer (blocked)` | In `coreutils 0.13.0` (`feat_Tier1`); deferred pending terminal/TTY line discipline review ([#79](https://github.com/kerryhatcher/hatos/issues/79)). |
| `msgfmt` | `not-provided` | — | — | `accept as limitation` | XCU i18n message catalog compiler (added in Issue 8). |
| `mv` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/mv -> coreutils`. |
| `newgrp` | `not-provided` | — | — | `accept as limitation` | Supplementary/primary group switcher ([#85](https://github.com/kerryhatcher/hatos/issues/85)). |
| `ngettext` | `not-provided` | — | — | `accept as limitation` | XCU i18n plural message translation utility (added in Issue 8). |
| `nice` | `not-provided` | — | — | `defer (blocked)` | In `coreutils 0.13.0` (`feat_Tier1`); deferred pending scheduler priority verification. |
| `nl` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/nl -> coreutils`. |
| `nm` | `not-provided` | — | — | `accept as limitation` | Development option object symbol lister. |
| `nohup` | `not-provided` | — | — | `defer (blocked)` | In `coreutils 0.13.0` (`feat_Tier1`); deferred. |
| `od` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/od -> coreutils`. |
| `paste` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/paste -> coreutils`. |
| `patch` | `not-provided` | — | — | `defer (blocked)` | No vetted C-free Rust `patch` crate evaluated yet. |
| `pathchk` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/pathchk -> coreutils`. |
| `pax` | `not-provided` | — | — | `accept as limitation` | Portable archive interchange; no C-free Rust `pax` crate packaged. |
| `pr` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/pr -> coreutils`. |
| `printf` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/printf -> coreutils` (also Brush builtin). |
| `prs` | `not-provided` | — | — | `accept as limitation` | XCU SCCS development utility. |
| `ps` | `not-provided` | — | — | `defer (blocked)` | `procps 0.0.1` on crates.io is yanked and lacks `ps`. |
| `pwd` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/pwd -> coreutils` (also Brush builtin). |
| `read` | `builtin-only` | `brush 0.5.0` | Brush builtin | `accept as limitation` | Available in Brush shell; no standalone `PATH` binary. |
| `readlink` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/readlink -> coreutils` (added in Issue 8). |
| `realpath` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/realpath -> coreutils` (added in Issue 8). |
| `renice` | `not-provided` | — | — | `accept as limitation` | Priority adjustment utility; no Rust provider packaged. |
| `rm` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/rm -> coreutils`. |
| `rmdel` | `not-provided` | — | — | `accept as limitation` | XCU SCCS development utility. |
| `rmdir` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/rmdir -> coreutils`. |
| `sact` | `not-provided` | — | — | `accept as limitation` | XCU SCCS development utility. |
| `sccs` | `not-provided` | — | — | `accept as limitation` | XCU SCCS development utility. |
| `sed` | `not-provided` | — | — | `defer (blocked)` | No published `uutils` `sed` crate on crates.io. |
| `sh` | `not-provided` | — | — | `write` | Tracked in [#89](https://github.com/kerryhatcher/hatos/issues/89); guest ships `/bin/brush`, not `/bin/sh`. |
| `sleep` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/sleep -> coreutils`. |
| `sort` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/sort -> coreutils`. |
| `split` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/split -> coreutils`. |
| `strings` | `not-provided` | — | — | `accept as limitation` | Printable-strings extractor; no C-free Rust provider packaged. |
| `strip` | `not-provided` | — | — | `accept as limitation` | Development option ELF symbol stripper. |
| `stty` | `not-provided` | — | — | `defer (blocked)` | In `coreutils 0.13.0` (`feat_require_unix_core`); Rust kernel TTY line discipline tracked in [#79](https://github.com/kerryhatcher/hatos/issues/79). |
| `tabs` | `not-provided` | — | — | `accept as limitation` | Terminal tab-stop setter; no `terminfo` database in guest. |
| `tail` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/tail -> coreutils`. |
| `talk` | `not-provided` | — | — | `accept as limitation` | Interactive multi-user terminal chat; unused. |
| `tee` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/tee -> coreutils`. |
| `test` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/test -> coreutils` (also Brush builtin). |
| `time` | `not-provided` | — | — | `accept as limitation` | Brush parses `time` as a shell reserved word/keyword rather than an `enable` builtin; no standalone `/bin/time` binary. |
| `timeout` | `not-provided` | — | — | `defer (blocked)` | In `coreutils 0.13.0` (`feat_Tier1`); deferred (added in Issue 8). |
| `touch` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/touch -> coreutils`. |
| `tput` | `not-provided` | — | — | `accept as limitation` | Terminal capability query; no `terminfo` database in guest. |
| `tr` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/tr -> coreutils`. |
| `true` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/true -> coreutils` (also Brush builtin). |
| `tsort` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/tsort -> coreutils`. |
| `tty` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/tty -> coreutils`. |
| `type` | `builtin-only` | `brush 0.5.0` | Brush builtin | `accept as limitation` | Available in Brush shell; no standalone `PATH` binary. |
| `ulimit` | `builtin-only` | `brush 0.5.0` | Brush builtin | `accept as limitation` | Available in Brush shell; no standalone `PATH` binary. |
| `umask` | `builtin-only` | `brush 0.5.0` | Brush builtin | `accept as limitation` | Available in Brush shell; no standalone `PATH` binary. |
| `unalias` | `builtin-only` | `brush 0.5.0` | Brush builtin | `accept as limitation` | Available in Brush shell; no standalone `PATH` binary. |
| `uname` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/uname -> coreutils`. |
| `uncompress` | `not-provided` | — | — | `accept as limitation` | Legacy LZW `.Z` decompressor. |
| `unexpand` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/unexpand -> coreutils`. |
| `unget` | `not-provided` | — | — | `accept as limitation` | XCU SCCS development utility. |
| `uniq` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/uniq -> coreutils`. |
| `unlink` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/unlink -> coreutils`. |
| `uucp` | `not-provided` | — | — | `accept as limitation` | Legacy UUCP file transfer. |
| `uudecode` | `not-provided` | — | — | `accept as limitation` | Legacy `uuencode`/`uudecode` utility. |
| `uuencode` | `not-provided` | — | — | `accept as limitation` | Legacy `uuencode`/`uudecode` utility. |
| `uustat` | `not-provided` | — | — | `accept as limitation` | Legacy UUCP status utility. |
| `uux` | `not-provided` | — | — | `accept as limitation` | Legacy UUCP remote execution. |
| `val` | `not-provided` | — | — | `accept as limitation` | XCU SCCS development utility. |
| `vi` | `not-provided` | — | — | `accept as limitation` | Screen editor (`ex`/`vi`); no C-free Rust provider packaged. |
| `wait` | `builtin-only` | `brush 0.5.0` | Brush builtin | `accept as limitation` | Available in Brush shell; no standalone `PATH` binary. |
| `wc` | `packaged` | `uutils coreutils 0.13.0` | Full, SD root, Recovery | `packaged` | Symlink `/bin/wc -> coreutils`. |
| `what` | `not-provided` | — | — | `accept as limitation` | XCU SCCS development utility. |
| `who` | `not-provided` | — | — | `accept as limitation` | In `coreutils 0.13.0` (`feat_require_unix_utmpx`); no `utmpx` database in HATOS. |
| `write` | `not-provided` | — | — | `accept as limitation` | Multi-user terminal messaging; unused. |
| `xargs` | `not-provided` | — | — | `defer (blocked)` | `uutils findutils 0.11.0` fails `check-no-c` in `onig_sys` (`onig ^6.5`). |
| `xgettext` | `not-provided` | — | — | `accept as limitation` | XCU i18n string extractor (added in Issue 8). |
| `yacc` | `not-provided` | — | — | `accept as limitation` | Development option parser generator. |
| `zcat` | `not-provided` | — | — | `accept as limitation` | Legacy `.Z` decompress-to-stdout utility. |

## Deferred follow-up candidates

The following material deferred items are recorded for future work (no new
issues are opened by this inventory):

- **Pure-Rust `find` / `xargs`:** Either track upstream `uutils/findutils`
  removing its unconditional `onig_sys` dependency or evaluate a pure-Rust
  alternative.
- **Pure-Rust `sed`, `awk`, `grep`, `ps`:** Track published crates.io releases
  for `uutils` `sed` / `procps` or evaluate pure-Rust POSIX-compatible crates
  under `deny.toml` and `check-no-c`.
- **Additional `uutils coreutils` applets:** Re-evaluate `df`, `id`, `kill`,
  `mkfifo`, `more`, `nice`, `nohup`, `stty`, and `timeout` once corresponding
  kernel subsystems ([#79](https://github.com/kerryhatcher/hatos/issues/79),
  [#81](https://github.com/kerryhatcher/hatos/issues/81),
  [#85](https://github.com/kerryhatcher/hatos/issues/85)) land, and `cksum` if
  `blake3` pure-Rust NEON or a C-free feature path becomes available.

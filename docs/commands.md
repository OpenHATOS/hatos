# Command reference

[Wiki home](README.md) · [User guide](user-guide.md)

## Host recipes

Run these from the repository root. The [justfile](../justfile) is authoritative;
`just --list` lists the recipes available in your checkout.

| Command | Builds first? | Result |
| --- | --- | --- |
| `just build` | Yes | ARM64 Rust binaries, initramfs, Linux Image, DTBs |
| `just gui` | Yes | Builds and replaces the graphical QEMU session |
| `just boot-gui` | No | Replaces the graphical QEMU session using existing artifacts |
| `just run` | Yes | Starts interactive headless serial shell |
| `just boot` | No | Starts serial shell using existing artifacts |
| `just smoke-launcher` | Yes | Checks clicks, scrolling, Super navigation, distinct PIDs, and retained app state |
| `just bench-ui` | Yes | Runs the multi-app workload and writes emulator CPU/focus measurements |
| `just check` | No guest image | Rust format, Clippy, nextest workspace tests, doctests, rustdoc (needs `cargo-nextest`; CI selects profile `ci`) |
| `just check-no-c` | No | Fails if the listed C-free guest packages or the crates.io guest tools (brush, coreutils) compile any C code |
| `just coverage` | No guest image | Writes LCOV coverage to `build/sonar/lcov.info` (needs `cargo-nextest`, `cargo-llvm-cov`, `llvm-tools-preview`) |
| `just smoke` | Yes | Boots and verifies the headless guest, then stops that test VM |
| `just smoke-wayland` | Yes | Verifies Wayland, USB input, terminal output, and System Monitor gauges |

`JOBS=8 just build` limits kernel make parallelism. It does not configure Cargo's
job count. `CROSS_COMPILE=aarch64-linux-gnu-` selects the kernel tool prefix;
Cargo uses the linker from [.cargo/config.toml](../.cargo/config.toml) separately.
Do not assume changing one changes the other.

The GUI recipes require a graphical host session. Headless tests use QEMU's
`-display none`; they do not need a host display server. The GUI PID is written
to `build/qemu-gui.pid`. Both GUI recipes stop the QEMU process that owns this
checkout’s PID file before launching a replacement. Guest state in RAM is lost
on replacement. See [troubleshooting](troubleshooting.md).

## Fuzzy file search with `hff`

Console and SSH include `hff QUERY [DIRECTORY]`, a one-shot CLI built on
[hatos-ff-search](../crates/hatos-ff-search/README.md), the HATOS build of the
[FFF search engine](https://github.com/dmtrKovalenko/fff). It is based on
upstream `fff-search` 0.11.1-nightly.f9760ac but modified: renamed, and built
without libgit2, LMDB and zlib so the guest stays C-free. The
[change list](../crates/hatos-ff-search/HATOS-CHANGES.md) has the details. For
example:

```sh
hff hatos /bin
cd /etc
hff resolv
```

Matches are ranked and printed as paths relative to the search directory, up to
100 per invocation. Quote a query containing spaces. The directory defaults to
the current directory. From the initial guest prompt at `/`, supply a narrower
directory explicitly. The CLI scans on each run and does not keep a background
index or history. Inside a Git repository, changed files rank higher (status and recent
commits are read with pure Rust gitoxide). History is not kept. The command
was `fff` before the engine was vendored.

## Git with `hgit`

Console and SSH include `hgit`, a small Git client written for HATOS on pure
Rust [gitoxide](https://github.com/GitoxideLabs/gitoxide). It is not `git`. It
supports `init`, `status`, `add`, `commit`, `log`, `diff`, `show`, `restore`,
`rm`, `mv`, `tag`, `branch`, `checkout`, and anonymous `clone`, `remote` and `fetch`
over HTTP(S), with no pull or push. Set the commit identity with `user.name` and
`user.email` in the repository's `.git/config`, or with the `GIT_AUTHOR_NAME`,
`GIT_AUTHOR_EMAIL`, `GIT_COMMITTER_NAME` and `GIT_COMMITTER_EMAIL` variables.

```sh
cd /tmp && hgit init demo && cd demo
echo hello > a.txt
hgit add . && hgit commit -m first
echo more >> a.txt && hgit add a.txt && hgit commit -m second
hgit diff HEAD~1
hgit tag v1
hgit show v1
hgit restore a.txt
```

```sh
hgit clone https://example.org/project.git && cd project
hgit remote -v
hgit fetch
```

Guest HTTPS needs a correct clock (`hatos.clock_unix=` or a synced clock) and
DNS from `hatos-net`. Without these, use an HTTP IP address such as
`http://10.0.2.2` for the QEMU host.

The [package README](../crates/hatos-git/README.md) lists the exact scope and limits.

## Content search with `hrg`

Console and SSH include `hrg`, the HATOS build of
[ripgrep](https://github.com/BurntSushi/ripgrep). It is based on ripgrep 16.0.0
but modified: renamed, and built without the jemalloc C allocator so the guest
stays C-free. It accepts ripgrep's flags:

```sh
hrg -n address /run/network.ready
hrg --files --sort path /etc/hatos/units
hrg --version
```

PCRE2 (`-P`) is not available. See
[hatos-rg](../crates/hatos-rg/README.md) and its
[change list](../crates/hatos-rg/HATOS-CHANGES.md).

The graphical [Files app](user-guide.md#files-search) uses the same FFF engine.

## Serial diagnostic commands

For the graphical Brush terminal, see the [user guide](user-guide.md). For SSH
and the bundled utilities, see [networking and SSH](networking-ssh.md).

The diagnostic interpreter implementation is [hatos-shell](../crates/hatos-shell/src/main.rs).

| Command | Behavior |
| --- | --- |
| `help` | Lists built-ins and basic limitations |
| `uname` | Prints `/proc/version`; it does not accept ordinary GNU uname flags |
| `cpuinfo` | Prints `/proc/cpuinfo` |
| `meminfo` | Prints `/proc/meminfo` |
| `pid` | Prints this shell process's PID |
| `pwd` | Prints the process's working directory |
| `cd PATH` | Changes that process's working directory; defaults to `/` |
| `ls PATH` | Lists sorted paths in one directory; defaults to `.` |
| `cat PATH` | Reads a UTF-8 text file; no multi-file or binary mode |
| `echo WORDS` | Prints whitespace-separated words joined by spaces |
| `exit` | Exits an interactive non-PID-1 shell; init then restarts it |
| `reboot`, `poweroff` | Refused unless this shell is PID 1; unavailable in normal boot |
| `/bin/PROGRAM ARGS` | Spawns and waits for an embedded executable |

These built-ins are intentionally small, not GNU coreutils replacements.
Unsupported flags are not interpreted as they would be on Fedora. Use one
command per line. There is no `sh`, Bash, BusyBox, Cargo, or compiler in the
default guest image.

## One-command mode

Run `/bin/hatos-shell --command "echo hello"` to invoke the diagnostic
interpreter for a single command. The surrounding quotes pass the command as
one process argument.

In a host terminal you can exercise the native executable with:

```sh
cargo run --locked -p hatos-shell -- --command 'echo hello'
```

This is a host process: `uname`, memory, and filesystem reads refer to the host
when run this way. It is not evidence about the VM.

One-command mode reports execution errors on stderr and returns a failure
status. The diagnostic interpreter handles `exit` only in its interactive loop.

Related: [testing](testing.md) · [crate tutorial](creating-crates.md)

## SSH commands (host)

- `just ssh`: log into the running VM using the generated key and pinned host key.
- `HATOS_SSH_PORT=2223 just gui`: forward an alternative localhost port.
- `HATOS_SSH_PORT=2223 just ssh`: connect to that port.
- `just smoke-ssh`: build and run an isolated end-to-end network/SSH test.

See [networking and SSH](networking-ssh.md) for remote command syntax.

## System administration (guest)

Use `/bin/hatosctl status [UNIT]`, `start UNIT`, `stop UNIT`, `restart UNIT`, or
`isolate TARGET`. Commands queue changes; inspect status for completion.
Use `/bin/hatosctl logs [UNIT] [OPTIONS]` to read or follow the current boot’s
service journal. Run `/bin/hatosctl poweroff` to shut down the guest gracefully.
On the host, `just journal-install` installs the systemd user collector, and
`just run-forwarding` or `just gui-forwarding` opts the guest into TLS syslog.
See [services and targets](services.md#read-the-service-journal) for retention,
dependencies, and shutdown effects.
`just smoke-services` on the host verifies the lifecycle in an isolated QEMU.

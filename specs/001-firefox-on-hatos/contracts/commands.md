# Contract: commands, files and log formats

These are the interfaces maintainers, developers and tests use. Names are proposals
until the implementing pull request lands; `docs/commands.md` is authoritative afterwards.

## `just` recipes

| Recipe | Purpose | Passes when |
|---|---|---|
| `just build-firefox-package` | Build the Firefox Hat Rack package and a signed offline catalog from the pinned recipe in `config/firefox/`. It does not build or change a system image. | The package builds, every library needed by a payload binary is in the payload, every contributing package has a licence record, and two runs give identical bytes. |
| `just smoke-x86-firefox` | In QEMU: import the catalog, install Firefox with `rack`, start it in the COSMIC session and load a local test page (FR-028). | The in-guest test server logs the page request and the request made by the page's script, within the time limit; the serial log has no kernel exception line; the base is still read-only and unchanged. |
| `just smoke-x86-firefox-crash` | Force a content-process failure, then a whole-browser failure (FR-028, Story 2). | A second application answers after each failure, a failure record is logged each time, and Firefox starts again. |
| `just smoke-x86-firefox-lifecycle` | Install, update to a second package version, roll back, apply a base system update, remove (Story 5). | Firefox starts after each step that should leave it installed; the profile survives; after removal no Firefox file remains and the base is unchanged. |
| `just firefox-gaps` | Run the bring-up scenario with the diagnostic option and write the gap list. | A gap list file is written. It does not judge the content. |
| `just build-firefox-dev-bundle` | Build the pinned developer bundle for on-device builds (Story 4). It is installed on the data volume, not in the base. | As the first recipe, for the developer set. |
| `just smoke-x86-firefox-build STAGE` | Run one on-device build stage in QEMU. `STAGE` is one of the stages in [data-model.md](../data-model.md#build-environment). | The stage's check passes on HATOS. |

All recipes use the Rust kernel by default. `HATOS_KERNEL=linux` runs the same scenario
on the fallback kernel as a control where the scenario supports it. Outputs go under
`build/firefox/`.

The base image recipes (`build-x86-cosmic` and the installer) are **not** changed to
include Firefox. A check in the package smoke confirms that the base contains no
Firefox file.

The existing x86 UEFI smoke (`just smoke-x86-rust-uefi`) gains one fixture per clause of
[kernel-abi.md](./kernel-abi.md).

## The Firefox package

A Hat Rack package as defined in [docs/hat-rack-format.md](../../../docs/hat-rack-format.md),
with these additions to that format (to be made there, with an ADR):

- Package size and entry limits raised, or a large-package class added, to fit a
  measured Firefox package.
- Third-party applications permitted, with origin and licence fields required.

Package layout (proposal):

```text
manifest.json
payload/
├── bin/firefox                 # static launcher: the declared entry point
├── lib/                        # complete private library set, including the C library and loader
├── firefox-esr/                # Alpine's application directory, unmodified
│   └── browser/defaults/preferences/hatos.js
├── share/                      # schemas, fonts carried by the package, icons, licences
└── etc/                        # fontconfig, asound.conf
```

Rules:

- The launcher is a static executable. It sets the library path, the schema, font and
  data paths and the HATOS environment, then starts Firefox with the payload's own
  loader. It passes its arguments through.
- Nothing in the payload refers to a base path for a library. The build checks this.
- `config/firefox/packages.lock` names every contributing Alpine package with its
  exact version and checksum. The build fails if the repository serves anything else.
- The manifest declares the base API the package needs. `rack` refuses to activate it
  on an incompatible base.
- The user's profile is outside the package, in the user's home.
- Symbolic links are not carried. Hat Rack v1 rejects them, so the payload stores each one as a
  copy of the file it resolves to (research R14). `config/firefox/packages.lock` records
  each link with its target.

## User-facing commands

Firefox is installed, updated, rolled back and removed from a terminal with the existing
`rack` commands (FR-009a). This feature adds no new user command. Graphical install
from the COSMIC application store is #356 and is outside this feature.

- After install, Firefox appears in the COSMIC launcher with its name and icon, without
  a session restart, and disappears after removal (FR-009). This feature delivers that.
- It is also startable from a terminal by its declared CLI name (FR-009).

## HATOS defaults file

- Shipped inside the package as `browser/defaults/preferences/hatos.js` in the Firefox
  application directory, beside the distribution's own `vendor.js`.
- One `pref(...)` per line, each preceded by a comment giving the reason and, where
  relevant, the limitation issue.
- Source: `config/firefox/hatos-prefs.js`.

## Gap-list log line

One line per refused request, on the serial console, when the diagnostic option is set:

```text
HATOS gap: kind=<syscall|option|path|fault|process> name=<name-or-number> result=<errno-name> pid=<n> comm=<name>
```

- `name` for `kind=option` is `<call>:<level>:<option>` in decimal. For a call with no level the
  level is 0 (`ioctl`, `prctl`, `arch_prctl`, `sendmsg` and `recvmsg` use level 0, as in
  `16:0:21657` or `46:0:64`). For `fcntl` the level slot holds the command
  (`72:<command>:<argument>`). `getitimer` (36) and `setitimer` (38) refused with `EINVAL` for
  `ITIMER_VIRTUAL` or `ITIMER_PROF` are named `36:0:<which>` and `38:0:<which>` (K29). A bad
  timeval for `ITIMER_REAL` is not logged.
- `name` for `kind=fault` is the fatal signal number in decimal (for example `11` for `SIGSEGV`)
  with `result=EFAULT` (#455).
- `name` for `kind=process` is `<call>:<reason>`: the call number (56 clone, 57 fork, 59 execve)
  and a reason class from `kernel_core::gap_log::reason` (for example `57:vfork-pending`).
  The `result` is the errno the call returned. Such a line is written for each refusal of
  those calls, whatever the errno.
- Lines are rate-limited per (pid, kind, name); the final count is printed when the
  process exits.
- The final count is the same line with ` count=<n>` appended, one per rate-limited
  (pid, kind, name). `n` is the total for that key, including the lines that were not printed.
  Without such a line, each printed line counts once.
- Encoding (implemented by `kernel_core::gap_log`): a path is written with each byte
  outside `0x21`-`0x7e`, and each `%`, as `%XX` in uppercase hex, so it has no spaces;
  an empty path is `%00`; `comm` is the last component of the executable path, with
  each byte outside `0x21`-`0x7e` written as `_`. The kernel cuts long values to the
  limits below.
- Field limits: `pid` is an unsigned 32-bit decimal; `comm` is 1 to 15 printable ASCII
  characters without spaces; `name` is 1 to 4096 printable ASCII characters without spaces;
  `result` is an errno name (`E` followed by uppercase letters or digits); `count`, when
  present, is 1 or more. A line that starts with `HATOS gap: ` and breaks these rules is
  malformed, and the converter refuses the whole log.
- The grammar is implemented twice, by `scripts/firefox_gaps.py` and by `crates/hatos-gap-line`,
  and both read `tests/fixtures/firefox_gap_lines.txt`.

## Gap list file

`build/firefox/gaps/<run>.json`: the fields of
[data-model.md](../data-model.md#gap-list). `scripts/` contains the tool that turns a
serial log into this file; it has host unit tests. Each entry's `disposition` is `null` until a person triages it.

## Failure record log line

```text
HATOS fault: pid=<n> tid=<n> comm=<name> signal=<NAME> cause=<kind> address=<hex> pc=<hex>
```

Written once per fatal user-mode fault (kernel-abi K1). It replaces the current
`exception vector=` line for user-mode faults; that line remains for kernel faults.

## Documentation

- `docs/firefox.md` (new): what is tested and where, how to build the package, how
  to install, update, roll back and remove it, how to start Firefox, the defaults, every limitation with its issue, how to update to a new
  upstream release, and the on-device build steps with measured minimums.
- `docs/user-guide.md`: a short section that points to it and states the missing
  sandbox and the usage advice (FR-016).

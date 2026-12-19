# Hat Rack v1 package and offline catalog format

This is the interoperability contract for implementing Hat Rack. The
[Hat Rack RFC](https://github.com/OpenHATOS/hatos/wiki/Hat-Rack-RFC) describes
the manager, generation transactions and release gates. The first version
handles optional applications on x86-64: first-party applications, and third-party
applications that name their origin and licence (see [Origin and licence fields](#origin-and-licence-fields)). The RFC’s earlier
Pi target informs a later ARM64 port. The immutable base image and its A/B
updater use the separate [system release format](system-updates.md). Hat Rack
packages do not supply base files, service units, install scripts or shared
runtime dependencies.

## Common encoding

- JSON documents use UTF-8 without a byte-order mark. Each document contains one
  object, with optional trailing JSON whitespace. Reject duplicate object keys,
  unknown fields and fields of the wrong type. Integers use decimal JSON
  integer tokens in the ranges specified below.
- IDs, repository names and CLI command names match
  `[a-z][a-z0-9]*(-[a-z0-9]+)*` and are at most 64 ASCII bytes. IDs are case
  sensitive. The name `rack` and names already provided by the base are reserved
  for CLI dispatch. IDs used by the built-in session are reserved for GUI launch.
- A digest is exactly 64 lowercase hexadecimal characters representing SHA-256.
  All sizes are bytes. Versions use SemVer 2.0.0, with prereleases supported and
  build metadata omitted. Use the nonnegative 32-bit `revision` to distinguish
  rebuilds. Sort by SemVer precedence and then by revision, in increasing order.
  A release identity comprises the repository, ID, version, revision and target.
  Within a repository a release identity always maps to the same archive digest
  and length, including across catalog revisions.
- V1 targets `x86_64-unknown-linux-musl`. An app API level is an unsigned
  32-bit integer published by the running base. `base_api.min` and
  `base_api.max` form an inclusive range. Reject inverted ranges. Evaluate
  the range for the current base before selecting a package.

## Package archive

A package is one gzip member containing a POSIX ustar archive. It has one
`manifest.json` file as its first entry and regular files under `payload/`.
Directory entries may be omitted and created from validated file paths.
Reject concatenated gzip members, trailing data outside the gzip member,
nonzero bytes after the tar end marker, format extensions, sparse entries,
special files, hard links and symbolic links. The ustar end marker consists of
two zero blocks. Additional zero padding inside the member is permitted.

Symbolic links are refused in the archive and in the installed tree. A package
that needs a link carries a copy of the file the link resolves to instead, and
its build records each link with its target (the Firefox package does this).
The copy is chosen over validated relative links because a link is a new kind
of entry in a signed archive, which would need its own containment checks
during extraction; the cost of the copies is within the raised limits. See
[ADR 0004](adr/0004-firefox-as-a-hat-rack-package-outside-the-atomic-base.md).

A payload path is relative to `payload/` and comprises one or more nonempty
slash-separated ASCII components. Components contain only letters, digits,
dots, underscores, hyphens and plus signs (`+`, for upstream names such as
`libstdc++.so.6`). Reject `.` and `..` as components, leading or
trailing slashes, duplicate paths and directory/file conflicts. A path can have
at most 240 bytes and each component at most 100 bytes. Validate the effective
ustar name after joining the prefix and name fields. Directory headers may
end in one slash and are checked using the normalized directory name. Every
regular payload file must occur exactly once in the manifest and archive.
Paths are case sensitive.

File modes in the manifest are strings. V1 accepts `"0644"` and `"0755"`.
Check that the payload headers carry the corresponding mode. Ignore ownership
from the archive and apply local ownership policy. Validate the actual file
length and SHA-256 before publishing the payload. A launch entry must reference
a declared `0755` static x86-64 musl executable. Use an absolute installed
executable path when dispatching it. CLI commands keep the caller’s working
directory. The Wayland launcher uses the payload root. V1 entry points carry no interpreter, shell command or extra
arguments.

An app that needs shared libraries can supply a static entry point that
starts its private runtime from the payload. The package must include that
runtime's complete library set and any app-specific trust material it needs.

### Origin and licence fields

Two optional manifest fields say who made the payload. A manifest that has
neither is first-party, as in the original v1 format. The new fields keep
`schema_version` at 1. A reader that predates them refuses the package, because
v1 refuses unknown fields.

* `origin` is an object. Its `kind` is `first-party`, which carries no other
  fields, or `third-party`. A third-party origin must carry `name` (the upstream
  project, at most 128 bytes), `version` (at most 64 bytes) and `source` (where
  the upstream artifact came from, with its SHA-256, at most 512 bytes). Each
  must be nonempty text with no control characters. Any other `kind` is refused.
* `license_files` is an array of up to 64 payload paths. Each must name a file
  listed in `files`. A third-party package must list at least one, and those
  files are its licence records. Any package may list them.
* `origin.built` is optional, and only a third-party origin may carry it. It is the
  upstream build date, in Unix seconds: an integer from 1 to 253402300799
  (9999-12-31). Rack shows it as the package date (`rack info`). Use the date the
  upstream published, not the time of the Rack build, so the same inputs give the
  same bytes. A first-party origin that carries it is refused.

`licenses` (the SPDX expression) stays required for every package. The host
publisher refuses a third-party package without a licence file, and the guest
refuses a package whose licence file is not in the payload when it is installed.

```json
"origin": {"kind": "third-party", "name": "Mozilla Firefox ESR", "version": "153.8.0esr", "source": "https://cdn.alpinelinux.org/v3.25/community/x86_64/firefox-esr-153.8.0-r0.apk sha256:dc0f150c541c58377f675b84c4abee8a8ceb16363490004039240cbba63afc7c", "built": 1795540815},
"license_files": ["share/licenses/packages.spdx"]
```

### Manifest example

This example shows the shape of the manifest. Its sample length and digest
must be replaced by the values of the actual executable before packaging.

```json
{
  "schema_version": 1,
  "id": "notes",
  "version": "1.2.0",
  "revision": 0,
  "target": "x86_64-unknown-linux-musl",
  "base_api": {"min": 1, "max": 1},
  "files": [
    {
      "path": "bin/notes",
      "size": 4096,
      "sha256": "0000000000000000000000000000000000000000000000000000000000000000",
      "mode": "0755"
    }
  ],
  "entry_points": {
    "cli": [{"name": "notes", "executable": "bin/notes"}],
    "wayland": {"name": "Notes", "executable": "bin/notes"}
  },
  "licenses": "MIT OR Apache-2.0",
  "source_revision": "b0ade04"
}
```

Both entry point fields are required. Use an empty CLI array or JSON null for
the Wayland entry when absent. A Wayland entry uses the package ID as its app ID.
The Wayland display name is a nonempty UTF-8 string of at most 128 bytes with
no control characters. A manifest must contain at least one launch entry.
`licenses` is an SPDX expression. `source_revision` identifies the source
revision and is a nonempty printable string of at most 256 UTF-8 bytes.
Every declared executable must also pass the runtime's target and executable
validation. Paths inside two different private payloads may match. Declared
CLI names and GUI IDs must be unique in the assembled generation.

Publishers produce deterministic bytes by sorting payload paths by ASCII
order, omitting directory headers, fixing ustar UID, GID and mtime to zero,
and emitting gzip with mtime zero and no original name or comment. Pin the
compression implementation and level in the builder. The manifest writer
uses stable field order, compact JSON and exactly one final LF. Verification
uses the actual bytes and has no dependency on reserializing JSON.

## Offline catalog bundle

The offline bundle is an **uncompressed POSIX ustar archive** with these files,
in order. It has no directory headers or unrelated entries.

1. `catalog.json` — the catalog bytes.
2. `catalog.sig` — one raw 64-byte signature: Ed25519, or, for a `p256_public_key` trust
   file, ECDSA over NIST P-256 with SHA-256 as `r || s` (32 bytes each, big-endian).
3. `packages/<sha256>.tar.gz` — one archive per distinct digest referenced in
   the catalog, ordered by ascending digest. Reject missing files, extra files,
   and duplicate paths. An empty catalog has no packages.

The catalog is an object containing `schema_version` (1), `repository` (an ID),
`revision` (a positive unsigned 64-bit integer), `expires_unix` (Unix UTC
seconds, positive and no greater than 253402300799), and `releases` (an array).
Each release contains `id`, `version`, `revision`, `target`, `base_api`,
`sha256` and `size`. It binds the complete gzip package bytes to the release.
Packages can also declare `data_schema` as a positive 32-bit integer in the
manifest. The publisher copies it into the release record. The verifier
requires the manifest's identity, target, base API range, and data schema
declaration to match the catalog entry. Omission means schema 1 at launch.

The message is the ASCII string `HATOS-RACK-CATALOG`, a NUL byte, and the
exact contents of `catalog.json`, for either algorithm. The verifier looks up
the repository named in the bounded catalog using independently provisioned
trust configuration and verifies with that repository's configured public key:
a raw 32-byte Ed25519 key (strict verification), or a 65-byte SEC1 uncompressed
NIST P-256 point (ECDSA with SHA-256; the signature must be exactly 64 bytes).
A signature of another length, or one that does not verify, is refused. The
bundle carries no
authority to introduce a trust anchor. Rotate the key through authenticated
operator provisioning and continue the repository revision sequence.
A different key does not reset the local revision floor.

Verify the signature before using catalog claims to accept releases. Require
credible UTC at import and when using the catalog to install or upgrade.
At `now >= expires_unix`, the catalog is expired. Fail the operation if the
trust configuration or credible current time is unavailable. Preserve the
highest accepted revision, its catalog SHA-256, and accepted release identity
bindings independently of generations. Reject a lower revision or different
catalog bytes at the same revision. Reimport of the exact, still-valid catalog
is idempotent. Advance the durable trust record only after successful bundle
and artifact verification. Existing accepted generations can run or be
restored according to local recovery policy after catalog expiry. A rollback
does not lower the catalog floor.

### Catalog example

```json
{
  "schema_version": 1,
  "repository": "hatos",
  "revision": 1,
  "expires_unix": 1893456000,
  "releases": [
    {
      "id": "notes",
      "version": "1.2.0",
      "revision": 0,
      "target": "x86_64-unknown-linux-musl",
      "base_api": {"min": 1, "max": 1},
      "sha256": "1111111111111111111111111111111111111111111111111111111111111111",
      "size": 2048
    }
  ]
}
```

Replace the illustrative size and digest with the full package values, then
sign the resulting catalog. A correctly signed catalog is rejected if it
contains two records with the same release identity, if a known identity maps
to changed bytes, or if the named bundle file differs from the declared digest
or length. Package examples that fail validation include two headers for
`payload/bin/notes`, a manifest that lists `bin/notes` as `0644` and launches
it, and a second app declaring a `notes` CLI name in the same generation.

## V1 format limits

| Item | Limit |
| --- | ---: |
| Manifest JSON | 1 MiB |
| Catalog JSON | 1 MiB |
| Releases in one catalog | 256 |
| CLI entries in one package | 32 |
| Files and directories in one package | 8,192 tar entries including the manifest |
| Complete package gzip bytes | 256 MiB |
| Decoded package bytes including headers and padding | 768 MiB |
| Complete offline bundle bytes including headers and padding | 1 GiB |

The package limits were raised for the measured Firefox package (research R14, measured
2026-12-18: 204.8 MiB gzipped, 538.2 MiB decoded, 1,746 entries). They are the same in
`crates/hatos-rack/src/package.rs` and `scripts/rack_format.py`. The limits
apply to counts and bytes actually read. Use checked size arithmetic
and stream archives to bound memory use. Declare an error on exceeding a limit
before activation. These are wire limits. The installer still preflights free
space for the incoming artifacts and retained generations. The size budget
covers the package fixtures measured on the Pi while bounding parsing
for the initial x86-64 target. [Pi measurements](https://github.com/OpenHATOS/hatos/wiki/Packaging-Spike-344)

## Host package builder

Run the builder on an x86-64 host with Python 3.11 or newer. Prepare a private
payload tree containing the target executables and assets. The command checks
the launch entry's ELF target and linkage fields, then writes the package.
Guest execution still needs separate verification, including any libraries an
application opens at runtime.

```sh
just rack-package --id notes --version 1.2.0 \
  --base-min 1 --base-max 1 --licenses 'MIT OR Apache-2.0' \
  --source-revision "$(git rev-parse HEAD)" --wayland Notes bin/notes \
  --payload path/to/staged-payload --output build/notes-1.2.0.tar.gz
```

`just rack-package` runs `scripts/rack-pack.py`. For a third-party package, the
upstream is given with `--third-party NAME VERSION SOURCE`, and each licence record
with `--license-file PATH` (repeatable). The Firefox build passes these from
`scripts/build-firefox-package.sh`, which is the reference invocation. The command
requires `--third-party` and a `--license-file` for it, and refuses a licence file
that is not in the payload.

Combine app archives into an offline bundle with the host catalog publisher.
Use an Ed25519 PEM key, or a NIST P-256 key in a YubiKey PIV slot, and the
desired UTC expiry as Unix seconds. Signing runs on the publishing host and is
separate from app build automation. With `--key` the publisher uses OpenSSL and
supplies the opened key through standard input. With `--piv-slot` and
`--piv-certificate` it calls `yubico-piv-tool` through
[scripts/rack_piv.py](../scripts/rack_piv.py); the PIN is typed at the tool's
prompt, and the signature is checked with OpenSSL before it is written.

```sh
just rack-catalog --repository hatos --revision 1 --expires-unix 1893456000 \
  --key /path/to/publisher-key.pem --output build/hatos-apps.tar \
  build/notes-1.2.0.tar.gz
```

With a PIV slot instead of `--key` (the slot must hold an ECCP256 key):

```sh
just rack-catalog --repository hatos --revision 1 --expires-unix 1893456000 \
  --piv-slot 9c --piv-certificate /path/to/slot-public-key.pem \
  --output build/hatos-apps.tar build/notes-1.2.0.tar.gz
```

The publisher writes an uncompressed tar bundle. Both host tools stage
their output in a private temporary directory under the chosen directory.
They publish the archive with an atomic rename using open descriptors for
the staging and destination directories.

## Offline import library

The `hatos-rack` crate verifies the signed catalog and streams its package
archives into temporary files under a manager-owned store. The caller supplies
the repository ID, independently provisioned public key and credible UTC.
The library validates the signature before accepting claims, checks package
lengths, hashes and manifest identity, and makes the catalog visible only after
the referenced files have been synchronized. It persists the repository
revision and immutable release identities in a record separate from app
generations. The record is bounded at 16 MiB. An import that would exceed
that bound fails before changing the accepted catalog.

The x86-64 guest staging workflow builds `/bin/rack`. The importer reads
`/etc/local/rack/trust.json` by default and stores accepted catalogs and
archives under `/var/lib/hatos/rack`. Provision trust independently of the
bundle, using this JSON shape with your actual key and trusted UTC floor.

```json
{
  "repository": "hatos",
  "ed25519_public_key": "<64 lowercase hex characters for the raw 32-byte public key>",
  "not_before_unix": 1767225600
}
```

Name exactly one key. `ed25519_public_key` takes the 32-byte Ed25519 key as
64 hex characters. `p256_public_key` takes the NIST P-256 public key as 130 hex
characters: the 65-byte SEC1 uncompressed point, which starts with `04`. The
importer refuses a point that is not uncompressed, not 65 bytes, or not on the
curve. A file that names both keys, or neither, is refused.

```json
{
  "repository": "hatos",
  "p256_public_key": "<130 lowercase hex characters: 04 followed by X and Y>",
  "not_before_unix": 1767225600
}
```

`python3 scripts/rack_piv.py public-key --certificate FILE` prints the value for
a PIV slot's certificate or public key PEM.

Set the system clock from a trusted source before importing. The provisioned
floor rejects obviously unset or older clocks. It does not establish that
a running wall clock is accurate. To verify an import against a temporary
store, pass explicit trust and storage paths.

```sh
rack --store /path/to/test-store --trust /path/to/trust.json import /path/to/hatos-apps.tar
```

The host can run the x86-64 musl binary from a locked Cargo build. The importer
has been exercised on x86-64 Linux with a signed bundle containing Tuido and
RustyWX, including a repeated import and refusal below the clock floor. The guest image build and boot checks remain separate. Run the package
and catalog unit tests with `cargo test --locked -p hatos-rack`.


## Application generation commands

The initial command supports `import`, `list`, `install`, `upgrade`, `remove`,
`rollback`, catalog browsing through `search` and `info`, retained generation
listing through `history`, and explicit CLI
dispatch through `run`. For a temporary host
store, also pass `--base-api-file config/app-api`. The x86-64 guest reads the
base app API level from the immutable `/etc/hatos/app-api` file.

```sh
rack search tui
rack info tuido
rack --plan install tuido
rack install tuido
rack run tuido --help
rack launch tuido
rack remove tuido
rack rollback
```

To review a plan before applying it, save the JSON and provide it back with
the same command and arguments.

```sh
rack --plan install tuido > tuido-plan.json
rack --expect-plan tuido-plan.json install tuido
```

`--expect-plan` supports install, upgrade, remove, and rollback. Rack resolves
the transaction again under the writer lock and compares the plans before
staging files. The JSON includes the running base API, active generation,
catalog digest, changes, compatibility-checked rollback target, download bytes
(zero for this offline workflow), and estimated additional bytes. A changed
plan exits with status 3. Invalid command syntax
exits with status 2, and other failures exit with status 1.

`--json` emits one JSON object on stdout for successful Rack commands.
Plans, transaction results, and `history` already include `schema_version`
and keep their existing fields. Other commands return `schema_version`
and a `result` object.

| Command | Fields in `result` |
| --- | --- |
| `search` | `base_api`, `ids` |
| `info` | `repository`, `base_api`, `selected`, `package_date`, `releases` |
| `list` | `selection`, `apps` |
| `import` | `repository`, `revision`, `release_count` |
| `verify` | `verified` |
| `gc` | `plan_only`, `paths` |

`info` reports the effective installed entry in `selected`, or `null`
when the app is absent, and `package_date` as `YYYY-MM-DD` from the installed
manifest's `origin.built`, or `null` when the package does not record one.
`list` includes any fallback reason in the selection.
Errors use stderr and the exit status. `rack launch <id>` resolves an
installed Wayland entry from the effective generation. It runs from the
package payload directory in the caller’s graphical session and passes
the app’s persistent data directory in `HATOS_APP_DATA_DIR`.
`rack run` hands control to the
application and accepts the application's own output options after the command name.

`search` prints sorted app IDs with a release compatible with the running base.
The optional substring filters by ID. Both commands read the accepted catalog and
require the configured trust and time.

`info` prints the installed version and package date first. Text output has
`installed: <version>-r<revision>, package date <YYYY-MM-DD>` (or
`package date not recorded`), or `installed: no` when the app is absent. Then it
prints one `available: <version>-r<revision> (base API <min>-<max>)` line for each
release in the accepted catalog. Before this change, text output was the release
metadata as JSON; use `--json` for the full release fields. Package dates come from
the upstream release, so an update shows the date of the Alpine release that the
catalog was built from.

Install and upgrade use the accepted, unexpired catalog. An exact version
request such as `tuido@0.1.0` keeps that version pinned during later upgrades.
The transaction checks entry-point ownership before staging. It verifies and
syncs the package files, writes a complete generation, then replaces the
active record and syncs its containing directory. Removal changes the active
app set and leaves user data and earlier payloads available. The default
rollback selects the previous generation and checks its base API. CLI launch
uses the effective generation and leaves the caller’s working directory and
environment intact.

`rack history` emits a versioned JSON object with `selection` and
`generations`. The selection reports the requested, previous, and effective
generation IDs and a reason when Rack falls back. Each retained generation
includes its base compatibility or an error if its record cannot be read.
`rack list` lists effective apps and sends the fallback diagnostic to stderr.
If the active generation is damaged or incompatible, Rack uses the previous
generation when it is readable and compatible. Otherwise it exposes an empty
app set. Reading the selection leaves the active record untouched.
Pass a compatible ID to `rack rollback <generation>` to select that snapshot
explicitly. This also recovers from an invalid active pointer.

`rack verify` checks every app selected for the running base. Pass an app ID
to check one app. It compares the retained archive digest with the generation
record, then checks the installed manifest, entry points, and each payload
file's size, mode, and digest. It reports missing or unexpected files and
leaves the installation untouched.

`rack --plan gc` lists the store-relative paths eligible for cleanup.
`rack gc` removes interrupted staging directories, extracted objects that no
generation references, and cached archives referenced by neither a retained
generation nor an accepted catalog. Both commands take the store lock and
validate the retained generation records before selecting any objects.
Every retained generation stays available for rollback.

### Desktop entries

A package may ship freedesktop desktop entries in `share/applications/*.desktop`
and icons under `share/icons/`. Rack publishes them into
`<store>/share/applications` (`/var/lib/hatos/rack/share/applications` on the
guest) when a generation is applied, so the COSMIC session finds them through
`XDG_DATA_DIRS` (`config/cosmic-vm/session.sh` exports `<store>/share` first).

* Each entry must start with a `[Desktop Entry]` group and have `Type=Application`.
  It may set only `Name`, `GenericName`, `Comment`, `Keywords`, `Categories`,
  `NoDisplay`, `Hidden` and `Icon`. Localised keys (`Name[fr]`) are dropped, and a
  duplicate key is refused.
* `Exec`, `TryExec` and `Path` are refused. A package cannot name a command or a
  directory. Rack writes `Exec=/bin/rack launch <id>` and `Terminal=false` itself,
  so a desktop entry starts the package's Wayland entry point and nothing else. A
  package with desktop entries must have a Wayland entry point.
* `Icon` must be a relative path under `share/icons/` that ends in `.png`, `.svg` or
  `.xpm`, with no `..`. Rack publishes the absolute path of the installed file.
* An entry file is at most 64 KiB. Entry file names must be unique among the apps
  in a generation.
* Install and upgrade write each entry with mode 0644, through a temporary file and
  a rename, and skip an entry whose content is unchanged. Remove and rollback
  withdraw every entry the new generation does not list. Rack never follows a
  symbolic link out of the store, and it refuses a store `share` or `applications`
  directory that is a link.
* Publication runs before the active record is replaced. If it fails, the
  transaction fails and Rack restores the previous generation's entries, best effort.

The decision is recorded in
[ADR 0009](adr/0009-publish-hat-rack-desktop-entries-from-the-store.md).

### App data compatibility

Rack creates each app's persistent directory under
`$XDG_DATA_HOME/hatos/rack/apps/<id>` and passes the absolute path as
`HATOS_APP_DATA_DIR` to CLI and Wayland apps. Package authors can set
`--data-schema N` when an app can write state older versions cannot open.
An app must manage its own data format and use the supplied directory for
Hat Rack-managed state. The environment also preserves any existing
app-specific data location settings.

Before starting a process, Rack records the newest data schema authorized
to run in that directory. An older release is blocked if it declares a lower
schema, even after app or base rollback. The marker advances before launch,
including if starting the new executable subsequently fails. Existing
processes can continue to run. Remove and rollback preserve the data and the
marker. Recovery for older binaries requires restoring compatible app data
and its matching marker through the app's recovery procedure.

Run `just smoke-rack-x86 --accel tcg` to exercise this policy in a disposable
x86-64 Linux QEMU guest. The smoke signs two versions of an Iced fixture
with a temporary key, uses the normal Wayland launcher, and checks that
the older version stays blocked after rollback and reboot. Logs and the
guest disk are saved under `build/x86-linux/`.

The static x86-64 build passed a two-boot QEMU test with the Linux kernel.
The guest installed Tuido from a signed bundle with the base mounted read-only,
added a todo, and read it back after reboot and again after removal and rollback.
The launcher reads the same effective generation and presents its Wayland
entries. The compositor resolves a requested package ID to the validated
executable and tracks running instances by app ID and payload digest. New
requests follow the active generation while an earlier instance can keep
running. The compositor checks the digest again before spawning to catch an
activation between lookup and launch.

In the x86-64 Linux QEMU guest, the launcher opened a signed, packaged Iced
fixture with keyboard input. The compositor logged the package digest and
process ID and focused the Wayland surface. The captured frame showed the
fixture's Console prompt.

RustyWX's Fedora and Ubuntu packages passed signed import, installed-file
verification, and normal launcher selection in the x86-64 Linux QEMU guest.
The package uses a static entry point to start RustyWX with private Wayland,
XKB, and libc libraries and software rendering. It carries a CA bundle for
HTTPS initialization. The compositor focused the RustyWX window and the
captured frame showed the radar controls. Both app build scripts produced packages in a local Ubuntu 24.04 container.
The hosted packaging workflows still need their first run.

A native x86-64 Rust-kernel QEMU probe used a bounded tmpfs store to import
the signed Tuido catalog, install and verify Tuido, run its help command,
remove the app, and verify it again after rollback. This probe runs within a
single boot and keeps its store in memory. The native VirtIO block smoke
verifies sector reads, writes, and flush against a disposable backing file.
A separate native QEMU probe used a journaled VirtIO ext4 image to persist
a signed Tuido installation and its configuration across a VM stop and
reboot. After rollback, `rack --plan gc` listed an interrupted staging
tree and `rack gc` removed it. The retained Tuido installation still passed
verification. The packaged RustyWX also installed and verified after reboot
on native ext4 with both Fedora and Ubuntu builds. The stock session
started both builds. The stock process exhausted its mapping window.
The Ubuntu package rendered through the normal launcher under the larger
native desktop memory profile. The package includes XKB layout data for
its bundled libxkbcommon. The native QEMU test used an offline guest. See the
[native x86 build guide](kernel-build.md#experimental-x86-64-rust-kernel)
for the opt-in disk recipe. A signed Tuido package using exclusive WAL
and a socket in `XDG_RUNTIME_DIR` created and listed a todo on native ext4
after Rack launched the CLI and Tuido started its daemon automatically.
After an abrupt VM stop, the CLI started a new daemon and read back the
same todo. The package uses a single-threaded async runtime for both
processes under Rack.

Run `just smoke-rack-x86-native` for the native CLI persistence smoke. It
builds a minimal x86-64 guest, signs two catalog revisions with a temporary
key, and checks install, upgrade, execution, removal, and rollback through
the shipped CLI. It verifies installed payloads, then stops QEMU and boots
the same disposable ext4 disk to check the selected application and retained
user data. Add `--gui` to boot the stock native desktop from that disk,
select the signed fixture through the launcher, and check that the active
release receives Wayland focus and renders a frame. The recipe saves serial
logs and any captured frames under `build/rack-x86-native/`. Add
`--full-disk` to check that Rack refuses a transaction on a nearly full copy,
retains the active generation, and succeeds after reclaiming space. The
recipe boots the copy again to verify the restored package and user data.
Add `--base-fallback` to boot a separate copy under API 2, API 1, and API 2
again. It checks that the older base runs the retained compatible release
without rewriting the active generation or user data. The newer base then
runs the newer release again. This fixture switches the base API by
booting separate EFI images. Signed base-update rollback on x86-64 is
still a separate acceptance check. The QEMU smoke workflow runs the
native CLI recipe with both `--full-disk` and `--base-fallback`.
Run `just smoke-rack-x86 --accel tcg` for the Linux fallback's graphical
launcher and data schema rollback smoke.

Run `cargo test --locked -p hatos-rack` for the signed fixture tests and
the CLI integration test. The integration test runs the shipped `rack`
binary through catalog browsing, verified install, stale-plan rejection,
launch, removal, rollback, and cleanup in a temporary store.

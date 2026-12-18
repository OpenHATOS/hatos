# Phase 1 Data Model: Firefox on HATOS

**Date**: 2026-12-15 | **Spec**: [spec.md](./spec.md) | **Research**: [research.md](./research.md)

This feature stores little application data. Most "entities" are records that the build,
the kernel log or the documentation must carry. File formats are in
[contracts/](./contracts/).

## Firefox build

One specific Firefox that a package contains or that a developer produced.

| Field | Type | Rule |
|---|---|---|
| `origin` | `prebuilt` or `built-on-hatos` | Required. |
| `upstream_version` | text, for example `153.8.0esr` | Required. Must be on the current extended-support line (FR-001). |
| `source` | package name and release, or source tag | Required. Names the exact upstream artifact. |
| `checksum` | SHA-256 | Required for `prebuilt`. Recorded after the build for `built-on-hatos`. |
| `branding` | `official` or `unbranded` | `official` is allowed only when `hatos_changes` is empty (FR-025, research R8). |
| `hatos_changes` | list of change records | Empty for an unmodified binary. Each entry names the file and the reason. |
| `product_name` | text | A HATOS name when `hatos_changes` is not empty. |

Relationships: carried by one **Firefox package**; has one **supporting file set**; has
many **limitation records**.

## Firefox package

The installable unit. A Hat Rack package ([docs/hat-rack-format.md](../../docs/hat-rack-format.md))
kept in the Rack store on the data volume. It is never part of the base image (FR-024).

| Field | Type | Rule |
|---|---|---|
| `id` | Hat Rack application ID | Unique in a generation. |
| `version` | SemVer | Derived from the upstream version plus a HATOS package revision. |
| `entry` | static launcher | A static executable, as the format requires. It sets library, schema, font and data paths to the payload and starts Firefox. |
| `payload` | Firefox build + supporting file set | Self-contained: no file is taken from the base except what the declared base API promises (FR-024a). |
| `base_api` | required base API range | Rack refuses to activate the package on an incompatible base. |
| `digest`, `signature` | as the format defines | |
| `size`, `entries` | measured | Exceed the v1 limits; the raised limits are set from these measurements. |

State transitions (Hat Rack generations): `not installed` → `installed (generation N)`
→ `updated (generation N+1)` → optionally `rolled back (generation N)` → `removed`.
A base system update changes none of these states (FR-024b). Removing the package keeps
the browser profile.

## Supporting file set

Everything Firefox needs at run time that is not in its own directory. It is carried
inside the Firefox package, not staged into the base.

| Field | Type | Rule |
|---|---|---|
| `entries` | list of file entries | Each has a source path, a payload path and a mode. |
| `package` | text per entry | The package and exact version that supplies the file. |
| `licence` | SPDX expression per package | Must have a matching file in `config/licenses/` (FR-026). |
| `loaded_at_run_time` | flag per entry | Marks files that are not found by following library dependencies (root certificates module, fonts, schemas, settings). They need an explicit entry. |

Validation: the package build fails if any listed file is missing, if a library needed
by any payload binary is not in the payload, or if any package has no licence record.
Two builds from one revision must give identical packages (FR-024c, SC-008).

## HATOS defaults

The settings HATOS applies to Firefox without rebuilding it.

| Field | Type | Rule |
|---|---|---|
| `preferences` | list of name, value, reason | Each preference must exist in the shipped Firefox version. Each has a one-line reason and, where it hides a gap, the limitation it belongs to. |
| `environment` | list of name, value, reason | Set by the launcher entry. |

A default that works around a HATOS gap is removed when the gap closes; the reason
field says which.

## Browser profile

One user's Firefox data. Firefox owns the format.

| Field | Rule |
|---|---|
| Location | Inside the user's home on the persistent data volume (FR-005). |
| Lock | At most one running browser per profile. A second start joins the first or reports clearly. |
| Durability | Survives a restart and an unclean power-off (SC-006). |

HATOS adds no fields and does not read the profile.

## Failure record

Written by the kernel when a process ends because of a fault (FR-012), or by a signal it does not
handle, such as SIGKILL or SIGTERM with its default action (K26).

| Field | Type |
|---|---|
| `time` | system log timestamp |
| `pid`, `tid` | integers |
| `command` | short process name |
| `signal` | signal number and name |
| `cause` | fault kind: bad address, protection, illegal instruction, arithmetic, abort, stack; `killed` for a signal that is not a fault (K26) |
| `address` | faulting address, when the fault has one |
| `pc` | instruction address |

State: a fault is either **handled** (a handler ran; no record), or **fatal to the
process** (one record; other processes unaffected). There is no state in which a
user-mode fault stops the system.

## Gap list

The measured replacement for the research predictions (FR-014).

| Field | Type | Rule |
|---|---|---|
| `run` | identifier | Names the package, kernel revision and scenario. |
| `kernel` | `rust` or `linux` | The Linux run is the control. |
| `entries` | list | One per distinct refused request. |
| entry `kind` | `syscall`, `option`, `path`, `fault` | |
| entry `name` | text | Call name or number, option name, or path. |
| entry `result` | error name | What HATOS returned. |
| entry `count` | integer | How often it occurred in the run. |
| entry `process` | text | Which program asked. |
| entry `disposition` | `implement`, `tolerated`, `limitation` | Set by a person after triage. |

State transitions for an entry: `new` → triaged (`implement` / `tolerated` /
`limitation`) → `closed` when a later run no longer shows it or the limitation is
documented.

## Limitation record

| Field | Rule |
|---|---|
| `summary` | One sentence a user understands. |
| `issue` | A GitHub issue with the `limitation` label (FR-016, SC-009). |
| `doc_anchor` | The line in the user documentation. |
| `workaround_default` | The HATOS default that hides it, if any. |

Known from the start: no content sandbox; software rendering only; no hardware video
decoding; no camera or microphone; no protected media; no printing; no IPv6.

## Build environment

What an on-device build needs (FR-019 to FR-023).

| Field | Type | Rule |
|---|---|---|
| `toolchain_set` | supporting file set | The developer bundle. Pinned and licensed like the run-time set, and installed outside the base. |
| `source` | upstream tag and checksum | |
| `configuration` | build settings | Listed in full; each difference from Alpine's recipe has a reason. |
| `minimum_memory`, `minimum_storage` | measured values | Published after the first complete build (FR-022). |
| `measured_time` | duration | Full build and one-file rebuild (SC-007, Story 4 scenario 3). |
| `stage_reached` | one of the R11 stages | Records progress while the full build is not yet possible. |

Stages, in order: `c-compile`, `rust-compile`, `cargo-project`, `script-runtimes`,
`configure`, `js-shell`, `browser`. A stage is reached only when its check passes on
HATOS.

## Acceptance record

One recorded measurement of a success criterion on the mini PC. Delivery of an
increment is the set of these records, not the QEMU results.

| Field | Type | Rule |
|---|---|---|
| `criterion` | SC identifier | One of SC-001 to SC-010. |
| `increment` | 1 or 2 | SC-007 belongs to Increment 2. |
| `target` | `mini-pc` | A QEMU result is recorded as a regression result, not as an acceptance record. |
| `date`, `hatos_revision`, `package_version` | | All required. |
| `measured` | value and unit, or pass count | |
| `result` | `met`, `not met` | `not met` blocks the increment unless the spec is changed. |
| `evidence` | capture, log or note path | |

Kept in `docs/firefox.md` and summarised in `docs/x86-mini-pc.md`.

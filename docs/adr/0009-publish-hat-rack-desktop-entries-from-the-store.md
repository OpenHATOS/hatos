---
number: 9
title: Publish Hat Rack desktop entries from the store
status: proposed
date: 2026-12-18
---

# Publish Hat Rack desktop entries from the store

## Context and Problem Statement

A Hat Rack app such as Firefox (ADR 0004) must appear in the COSMIC launcher with its name and icon, and disappear when it is removed (FR-009). The launcher reads freedesktop desktop entries from `XDG_DATA_DIRS`, and the base image is immutable, so an entry cannot be placed under `/usr/share`. A package could ship its own `Exec=` line, but then a package would name the command the session runs, and an upstream entry such as Alpine's `org.mozilla.firefox-esr.desktop` names a binary that is not on the guest.

Where do desktop entries come from, who writes the command line, and where does the session look for them?

## Decision Drivers

* The launcher must find an installed app's entry without a reboot or a base update (FR-009, FR-024).
* A package must not choose the command the session runs. The only command a package can launch is its own Wayland entry point through `rack launch`.
* Entries must follow the generation: installed on install, replaced on upgrade, withdrawn on removal and rollback.
* Writes must be atomic, and a symbolic link must never send a write outside the store.
* The format must stay strict and fail closed (ADR 0004).

## Considered Options

* Rack publishes entries from `share/applications` in the package, under `<store>/share/applications`, and writes the `Exec` line itself (chosen).
* The package ships a complete entry, `Exec` included, and Rack copies it unchanged.
* Rack writes entries into `$XDG_DATA_HOME/applications` for the session user.
* A separate launcher directory per package, found through a configured list of paths.

## Decision Outcome

Chosen option: "Rack publishes entries from the package into `<store>/share/applications`, and writes `Exec=/bin/rack launch <id>` itself", because it is the only option that keeps the command under Rack's control, keeps the entries in the same generation as the app, and needs only one `XDG_DATA_DIRS` entry, which the COSMIC session exports (`config/cosmic-vm/session.sh`).

The rules that follow, each implemented in `crates/hatos-rack/src/desktop.rs` and `crates/hatos-rack/src/store.rs` and described in `docs/hat-rack-format.md`:

1. A package entry may set only the display keys (`Name`, `GenericName`, `Comment`, `Keywords`, `Categories`, `NoDisplay`, `Hidden`, `Icon`). `Exec`, `TryExec` and `Path` are refused, and any other key is dropped.
2. `Icon` must be a payload path under `share/icons/` ending in `.png`, `.svg` or `.xpm`. Rack publishes it as the absolute path of the installed file in the store.
3. Publication happens before the active record is replaced. Withdrawal happens when a generation no longer lists the entry. Both use a temporary file and a rename, and never follow a symbolic link out of the store.

### Consequences

* Good, because a package cannot name a command, so the desktop entry cannot run anything but the package's own Wayland app through `rack launch`.
* Good, because entries follow the generation, so rollback and removal leave no stale launcher entry.
* Bad, because a package that wants a custom `Exec` line (for example, one with extra arguments) cannot have one; it must ship a Wayland entry point and use `rack launch`.
* Bad, because the COSMIC launcher's handling of an absolute `Icon` path and of a new entry without a restart is not yet verified (see `docs/firefox.md`, Limits).

### Confirmation

Unit tests in `desktop.rs` and `store.rs` cover the refusals, the atomic writes, the symbolic-link refusal, the withdrawal on remove and rollback, and the Wayland-entry requirement. The CLI test `info_prints_the_installed_version_and_the_package_date` covers the reporting. The launcher's acceptance of a published entry needs a COSMIC run in QEMU, which is not yet done.

## Pros and Cons of the Options

### A complete entry shipped by the package

* Good, because a package author controls the entry exactly.
* Bad, because a package can name any command, including the upstream binary that is not on the guest, as Alpine's entry does.

### Entries in the session user's `$XDG_DATA_HOME/applications`

* Good, because the launcher reads this directory by default.
* Bad, because it is per user, so the entries would not follow the store's generations, and a second user would see nothing.

## More Information

The publication directory is fixed by the store path, `/var/lib/hatos/rack` (`STORE` in `crates/hatos-rack/src/main.rs`). If the store moves, this ADR, `config/cosmic-vm/session.sh` and `docs/hat-rack-format.md` must change together.

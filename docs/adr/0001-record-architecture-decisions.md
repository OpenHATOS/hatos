---
number: 1
title: Record architecture decisions
status: accepted
date: 2026-12-15
---

# Record architecture decisions

## Context and Problem Statement

HATOS makes long-lived architecture choices across the kernel, PID 1, services,
the compositor, and apps. Until now the reasons were scattered across dated
design specs in `docs/superpowers/specs/`, implementation plans, commit
messages, GitHub issues, and the retired `worklog.md`. Contributors and agents
cannot reliably find why a choice was made, which alternatives were rejected,
or whether a decision still holds. Spec Kit (`specs/NNN-*/research.md`) adds a
third place where decisions can be recorded.

Where and in what format do we record significant architecture decisions?

## Decision Drivers

* One discoverable, numbered location for decisions, linked from the docs home.
* A structured format that records options considered, the outcome, and its
  consequences.
* Status tracking (proposed, accepted, deprecated, superseded) and links
  between related decisions.
* Rust-native tooling that agents and humans can script without an editor.
* Plain Markdown that renders on GitHub and in the wiki.

## Considered Options

* MADR 4.0.0 in `docs/adr/`, managed with the `adrs` CLI
* Nygard-format ADRs in `docs/adr/`, managed with `adrs` or `adr-tools`
* Keep recording decisions only in design specs, plans, commits, and issues

## Decision Outcome

Chosen option: "MADR 4.0.0 in `docs/adr/`, managed with the `adrs` CLI",
because it gives structured options, pros and cons, and confirmation sections,
stores metadata as YAML front matter, and has a Rust CLI that can create, list,
link, supersede, check, and index records non-interactively.

The repository-root `adrs.toml` sets the directory (`docs/adr`), the MADR
template, NextGen (front matter) mode, and non-interactive creation. Records are
named `NNNN-kebab-case-title.md`. `docs/adr/README.md` is the index.

### Consequences

* Good, because every significant decision has one numbered, linkable record
  with its alternatives and status.
* Good, because `adrs doctor` checks the records and `adrs generate toc`
  keeps the index current.
* Good, because design specs, Spec Kit plans, and PRs can link to an ADR
  instead of restating its rationale.
* Neutral, because `just check` and CI need `adrs` installed
  (`cargo install adrs`); the files remain plain Markdown.
* Bad, because there is one more document to write for significant changes.

### Confirmation

The project constitution (Principle VII) requires an ADR for significant
architecture decisions. Pull request review checks that such changes add or
update an ADR. `just check-adr`, part of `just check` and the required CI
`check` job, fails on `adrs doctor` warnings or a stale index.

## Pros and Cons of the Options

### MADR 4.0.0 in `docs/adr/`, managed with the `adrs` CLI

* Good, because the template records drivers, options, and pros and cons.
* Good, because YAML front matter makes status and dates machine-readable.
* Good, because `adrs` is a Rust tool with scripting (`--no-edit`) and MCP
  support.
* Bad, because the full template is longer than the Nygard format.

### Nygard-format ADRs

* Good, because the format is short and widely known.
* Good, because `adr-tools` and `adrs` both support it.
* Bad, because it has no structured place for the options considered or their
  trade-offs.

### Keep decisions in specs, plans, commits, and issues

* Good, because it needs no new process.
* Bad, because rationale stays scattered and has no status or supersession.
* Bad, because there is no single index of decisions.

## More Information

* [MADR](https://adr.github.io/madr/) by the ADR organization.
* [adrs](https://github.com/joshrotenberg/adrs) by Josh Rotenberg.
* Michael Nygard,
  [Documenting Architecture Decisions](https://www.cognitect.com/blog/2011/11/15/documenting-architecture-decisions).
* Design specs in `docs/superpowers/specs/` and Spec Kit plans in `specs/`
  remain the place for detailed designs. They link to the ADRs that record their
  key decisions.

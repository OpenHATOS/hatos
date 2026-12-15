# Firefox on HATOS

Documentation home: [docs/README.md](README.md). Feature specification:
[specs/001-firefox-on-hatos](../specs/001-firefox-on-hatos/plan.md).

This page is a skeleton. Each section below will be filled from tested behaviour as the
feature lands. Until then, nothing here describes a working install.

## Status

**Not implemented.** The feature is planned in two increments. Increment 1 (run and
install) is in progress. Increment 2 (build Firefox on HATOS) follows it.

The `just` recipes for the feature are stubs that fail with "not implemented":
`build-firefox-package`, `smoke-x86-firefox`, `smoke-x86-firefox-crash`,
`smoke-x86-firefox-lifecycle` and `firefox-gaps`.

The package recipe is in [config/firefox/](../config/firefox/README.md). It is not part
of the base image.

## Install

*Planned, not yet available.* Firefox will be installed from a terminal with Hat Rack,
from a signed, offline catalog. It will not be part of the base image, so it does not
change the base system. A launcher entry will appear in the COSMIC desktop after install.

Install steps will be documented here once they are tested on the mini PC.

## Update

*Planned, not yet available.* Firefox ESR from Alpine Linux 3.25 will be updated by a
manual procedure within 14 days of an Alpine security update. The procedure will live in
`config/firefox/UPDATING.md`. Updates will keep the previous package so that a rollback
is possible.

## Limits

*To be completed.* Each limit will be listed here with its tracking issue, and
`README.md` will be kept in step. Known so far:

- No content sandbox. This is a maintainer decision recorded in the feature plan.
- Software rendering only.
- Firefox follows Alpine 3.25's ESR build, which can lag upstream ESR.

## What was tested and where

*Not yet run.* Results will be recorded here, with the command or check that produced
each one. Hardware results (the mini PC) and QEMU regression results are reported
separately.

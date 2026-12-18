# Quickstart: validating Firefox on HATOS

**Date**: 2026-12-15 | **Plan**: [plan.md](./plan.md)

This is the validation guide for the feature. The recipes named here do not exist yet;
they are defined in [contracts/commands.md](./contracts/commands.md) and are created by
the implementation. Until then this file describes the intended checks.

Nothing below has been run. Record each result with the target it was seen on (QEMU or
mini PC). A QEMU result must not be reported as a mini PC result.

## Prerequisites

- The host tools already needed for the x86-64 COSMIC image
  ([docs/testing.md](../../docs/testing.md), [docs/x86-mini-pc.md](../../docs/x86-mini-pc.md)):
  QEMU x86-64 with KVM, OVMF, podman.
- A COSMIC image that boots on the Rust kernel. Firefox is **not** in it: Firefox is a
  Hat Rack package installed on the data volume.
- A persistent data disk for the guest, as in the existing native Rack smoke.
- For hardware runs: the mini PC bench with HDMI capture and the USB input injector.

**Where results count**: sections run in QEMU are regression checks. Delivery of Increment 1
is measured on the physical mini PC, in section 7 (spec, Success Criteria).

## 1. Measure the gaps (research R1)

```sh
just build-firefox-package
just firefox-gaps
HATOS_KERNEL=linux just firefox-gaps        # control
```

Expected: a package and a signed catalog under `build/firefox/`, with the package's
size and entry count printed, and two gap list files under `build/firefox/gaps/`. The Linux run
should reach a Firefox window. The Rust-kernel run stops at the first gap; fix or work
around it and repeat. Compare the two lists to separate kernel gaps from packaging gaps. If the Linux run
does not reach a window, the relocated package is at fault, not the kernel.

## 2. Kernel behaviour (contract K1 to K8)

```sh
just check
just smoke-x86-rust-uefi
```

Expected: `just check` passes, including the new `kernel-core` unit tests. The UEFI
smoke reports PASS for each new fixture: fault ends only the process; handler runs and
can change the instruction pointer; 8 GiB reservation succeeds; read-only memfd reopen
and shared mapping work; an 8 MiB stack is usable and its limit is reported; process
information files exist; feature probes return the contracted errors.

## 3. Firefox starts and loads a page (Story 1)

```sh
just smoke-x86-firefox
```

Expected: PASS. Firefox was installed with `rack` from the signed catalog onto the data
volume. The in-guest test server logged the page request and the script's request. No
kernel exception line in the serial log. The base is read-only and has no Firefox file.

Manual check in `just run-x86-cosmic`: start Firefox from the launcher and from a
terminal, load a public HTTPS site, scroll, follow a link, go back, close the window.
The desktop keeps working (Story 1, scenarios 1 to 4).

## 4. A browser failure stays contained (Story 2)

```sh
just smoke-x86-firefox-crash
```

Expected: PASS. After the content-process failure the other tabs answer. After the
whole-browser failure the second application still answers and Firefox starts again.
The serial log has one `HATOS fault:` line per failure and no system halt.

For SC-002, run the manual variant 20 times on the mini PC (10 tab, 10 browser) with an
editor holding unsaved text, and record 20 of 20.

## 5. Everyday use (Story 3)

Run the 15-task checklist in `docs/firefox.md` on the mini PC. Pass: at least 13 tasks
succeed and every failure matches a documented limitation (SC-003). Then:

- Leave ten tabs open for two hours of use; no halt (SC-004).
- Measure scrolling on a text-heavy page and record the baseline in `docs/baselines/`
  (SC-005).
- Restart ten times, three by cutting power; bookmarks, history and one changed setting
  survive (SC-006).
- Open Firefox's own diagnostics page and confirm that it shows the content sandbox as
  not active, as the documentation says (FR-016).

## 6. Install, update, roll back, remove (Story 5)

```sh
just build-firefox-package     # twice, from the same revision
just smoke-x86-firefox-lifecycle
```

Expected: both package builds are byte-identical (SC-008). The lifecycle smoke passes:
install, start, update, start, roll back, start, apply a base system update, start,
remove. The profile is intact throughout and after removal. The base image is unchanged
by any step. Each contributing package has a licence record, and `docs/firefox.md` names
the upstream version and every HATOS change.

On the mini PC, repeat "apply a base system update, then start Firefox" five times
(SC-008).

## 7. Increment 1 acceptance on the mini PC

Delivery is judged here, not in QEMU. Use the installed NVMe system on the Rust kernel
([docs/x86-mini-pc.md](../../docs/x86-mini-pc.md)), wired Ethernet, the speakers on the front jack and the monitor's built-in speaker.
(HDMI audio is out of scope since 2026-12-18, #560; check the front jack only.) Detect audio from the front jack with the
webcam microphone ([research R16](./research.md)).

1. Copy the signed catalog to the machine and install Firefox with `rack` from a
   terminal. Firefox appears in the COSMIC launcher.
2. Time first and later starts to a loaded public HTTPS page (SC-001).
3. Force 10 tab failures and 10 whole-browser failures with a second application open
   (SC-002).
4. Run the 15-task checklist; sound, download and session restore must pass, with
   sound heard from the front jack and from HDMI (SC-003, FR-026b).
5. Run the two-hour, ten-tab session (SC-004) and record the scrolling rate (SC-005).
6. Restart 10 times, 3 of them by cutting power, and check the profile (SC-006).
7. Update the base system and confirm Firefox and the profile, five times; remove
   Firefox and confirm the base is unchanged (SC-008).
8. Record the results in `docs/firefox.md` and `docs/x86-mini-pc.md` with the date, the
   HATOS revision and the package version. File an issue for every limitation (SC-009).

Increment 2 is accepted the same way with section 8 on the mini PC (SC-007).

## 8. Build Firefox on HATOS (Increment 2, Story 4)

```sh
just build-firefox-dev-bundle
just smoke-x86-firefox-build c-compile
just smoke-x86-firefox-build rust-compile
just smoke-x86-firefox-build cargo-project
just smoke-x86-firefox-build script-runtimes
just smoke-x86-firefox-build configure
just smoke-x86-firefox-build js-shell
```

Expected: each stage reports PASS on the Rust kernel. Stages are independent claims:
report the highest stage reached.

The full browser build runs on the mini PC, not in CI. Follow `docs/firefox.md`,
starting from a clean source tree on the data volume. Pass: the build finishes with no
step done on another system, the result is installed as a local package outside the
base and passes sections 3 and 4, and the time, peak
memory and storage are recorded (SC-007, FR-022). Then change one source file and
rebuild; record the time.

## When a check fails

- A `HATOS gap:` line names what Firefox asked for. Add it to the gap list and triage it.
- A `HATOS fault:` line names the process that ended. The system should still be up.
- A system halt during any check is itself a failure of Story 2 and takes priority.
- Run the same scenario with `HATOS_KERNEL=linux`. If it fails there too, the cause is
  in the payload or the test, not in the Rust kernel.

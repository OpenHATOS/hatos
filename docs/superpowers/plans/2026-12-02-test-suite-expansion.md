# HATOS Test Suite Expansion Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Pin what "correct" means for every HATOS crate with positive tests (valid input, expected outcome), negative tests (invalid input or conditions, expected rejection or failure), and robustness tests (hostile, malformed, extreme, randomized, and injected-fault conditions the code was not written around), so a regression shows up in `just check` and CI rather than in a QEMU boot.

**Architecture:** Tests live beside the code in `#[cfg(test)] mod tests`, split into `positive`, `negative`, and `robustness` submodules so `cargo nextest run negative` (a name filter) selects one class, and likewise `robustness`. The three classes say what a test checks. Property-based testing, fuzzing, boundary values, and fault injection are techniques for producing inputs and conditions; they appear inside the classes, mostly `robustness`, and are not classes themselves (see "Test terminology" below). Binary-only crates get small, behavior-preserving seams (a pure function or an injected path) instead of heavier integration harnesses. The two larger harnesses are an in-process Wayland client/server pair for the compositor and a loopback SSH client for `hatos-sshd`. Both run on a CI runner with no root, no QEMU, and no fixed ports.

**Tech Stack:** Rust 2024 / 1.100.0, `cargo-nextest` (as the project's Rust guide, `rusty-dev` `testing.md`, recommends; `cargo test --doc` stays for doctests), `cargo llvm-cov nextest`, dev-only crates `proptest` and `tempfile`, `wayland-client` (already a `hatos-ui` dependency) and `russh` (already pinned `=0.65.4`) as dev-dependencies of the crates under test.

**Spec:** The 2026-12-02 request ("more useful and valuable tests … positive … negative … unexpected outcomes"; "unexpected" is named `robustness` here, see below), `AGENTS.md`, and `docs/testing.md`. The coverage baseline is the 27.75% line / 31.22% region figure from PR #1, measured with `just coverage`.

## Global Constraints

- Rust Edition 2024, rust-toolchain 1.100.0; workspace lints apply (`clippy::pedantic` warn, run with `-D warnings`; `unsafe_code = "deny"`). Any test needing `unsafe` uses `#[expect(unsafe_code, reason = "...")]` with a `// SAFETY:` comment, the same as production code.
- **No new production dependencies.** Only `[dev-dependencies]` change: `proptest = "1"` and `tempfile = "3"`, plus the dev-dependencies named in individual tasks.
- Tests are hermetic: no root, no `/run`, no `/dev/fb0`, no QEMU, no network except loopback on port 0, no fixed paths outside a `tempfile` directory, no `std::env::set_var` (it is `unsafe` in Edition 2024). Each test finishes in under about 3 s. Host-only process fixtures (`/bin/sleep`, `/bin/true`, `/bin/false`, `/bin/sh`) are allowed, as the existing `process_tests` already do.
- **Runner is `cargo-nextest`** (Task 0). It runs each test in its own process, so a test that calls `process::reap()` (`waitpid(-1)`), changes the working directory, or installs signal state cannot disturb another test. No shared mutex is needed. Plain `cargo test` is not a supported runner for these tests; `waitpid(-1)` tests can steal other tests' children there. Doctests are not run by nextest and not measured by `cargo llvm-cov nextest` (`rusty-dev` #28), so `just check` keeps a separate `cargo test --doc` step.
- **Characterization rule.** Tests are written against current behavior first. A test that fails because the behavior is wrong is recorded in the "Suspected defects" list below and fixed in its own commit (`fix:`, test first). A test that fails because the plan guessed wrong is corrected in the plan task, not bent to pass.
- Per `AGENTS.md`: update `docs/testing.md`, `README.md`, and any other affected documentation in the same commit as the change. Commit on the current branch (`standards`); do not create or switch branches or worktrees.
- After each task: `just check` passes. After tasks that touch the compositor, UI, init, or sshd production code, also run `just smoke-wayland`, `just smoke-launcher`, `just smoke-services`, and `just smoke-ssh` where the QEMU toolchain is available, and say in the commit message if they were not run.

## Review Focus

Inputs and conditions the code implies but no current test exercises, most likely to bite first:

1. **PID 1 control datagrams** that are oversized (more than 4096 bytes, truncated at 4097 by the receive buffer), empty, non-UTF-8, unknown-field JSON, from an unbound sender, or queued more than 16 deep. PID 1 must answer or drop them and never block or panic (Task 6).
2. **A Wayland client that shrinks or closes its shm file after creating a buffer**, or sends hostile damage integers (`i32::MIN`, `i32::MAX`, negative sizes). The compositor must raise a protocol error and keep serving other clients (Tasks 13–14).
3. **A service whose `exec` is missing, exits before `READY=1`, ignores SIGTERM, or sends `READY=1\n`.** The restart limit, the kill deadline, and process-group cleanup must hold with no leaked children (Task 5).
4. **Absent or garbage `/proc`, `/sys`, `/run/hatos/running`, and `/proc/uptime`.** Gauges must say "Unavailable" and the clock must not display a plausible-looking `00:00:00` (Tasks 3 and 9).
5. **SSH misuse:** wrong user, wrong key, password or `none` auth, a ninth channel, a 4097-byte command, a non-UTF-8 command, direct-tcpip or subsystem requests, a client disconnecting mid-command (the child must die), and 10 MB of output (no deadlock) (Task 12).

## Suspected defects the new tests will confirm or refute

Each becomes a red test first. Each fix is its own small commit, and the ones marked **decision** need your call before fixing.

| # | Where | Observation | Proposed behavior |
| --- | --- | --- | --- |
| D1 | `hatosctl` | A leftover `client-<pid>.sock` from a killed run makes every later run with that PID fail at `bind`. | Remove a stale socket before binding. |
| D2 | `hatos-ui/src/apps.rs` | The launcher status hard-codes `"6 applications"` instead of `APPS.len()`. | Derive from `APPS.len()`. |
| D3 | `hatos-ui/src/apps.rs` | Unreadable or garbled `/proc/uptime` shows `00:00:00`, the "absent reading masquerades as zero" failure that `hatos-telemetry` explicitly avoids. | Show `--:--:--`. |
| D4 | `hatos-compositor/src/output.rs` | `present()` slice-panics on a `Rect` outside the display. | Return `Err` for out-of-range rects. |
| D5 | `hatos-sshd`, `hatos-compositor` | Children inherit `HATOS_NOTIFY_SOCKET` from their notify-type parent. | `env_remove("HATOS_NOTIFY_SOCKET")` on spawned shells and apps. |
| D6 | **decision** `hatos-compositor/src/main.rs` | A failed app spawn, an unexpected Wayland client PID, or a failed respawn of the launcher returns `Err` from `main` and ends the entire graphical session. | Log and reject the one request or client; keep I/O failures (framebuffer, status file) fatal. |
| D7 | **decision** `hatos-compositor` launch loop | `launch_requests` drains the control socket without a per-tick cap, unlike PID 1's 16-datagram cap. | Cap at 32 requests per loop iteration. |
| D8 | **decision** `hatos-init/src/main.rs` | `hatos.target=` (empty) or `hatos.target=bogus` leaves PID 1 parked with no session. | Tests pin the current "refuse partial startup" behavior. Fallback to `console.target` is optional and not planned. |

## Test terminology

Positive and negative testing are established terms. "Unexpected" is not one, so the third class is called robustness testing. This is based on a web search (third-party sources only; the official ISTQB glossary entries were not retrieved, so the definitions are not checked against ISTQB itself). Sources: [TechTarget](https://www.techtarget.com/searchsoftwarequality/tip/Positive-vs-negative-testing-Differences-and-examples), [Wikipedia: Robustness testing](https://en.wikipedia.org/wiki/Robustness_testing), [Wikipedia: Fault injection](https://en.wikipedia.org/wiki/Fault_injection), [SEI/CMU](https://www.sei.cmu.edu/library/robustness-testing-of-software-intensive-systems-explanation-and-guide).

| Class (module) | Also called | Checks | Example in this plan |
| --- | --- | --- | --- |
| `positive` | happy-path testing | Valid input and normal conditions produce the specified result. | `hatosctl status` against a fake PID 1 prints the documented line format. |
| `negative` | error-path or "unhappy path" testing | Invalid input or conditions are rejected or fail in the specified way. | `shm` pool of size 0 gives the protocol error "invalid pool size". |
| `robustness` | robustness testing | The code survives, and stays correct, under input or conditions it was not written around. | A client disconnects mid-command and the child process is killed. |

Techniques, used inside the classes:

- **Property-based testing** (`proptest`): state a rule that must hold for all inputs and let the tool generate them, such as "a clipped rectangle is always inside the display". Usually `robustness`.
- **Fuzzing**: random or invalid data thrown at an interface to find crashes. The `proptest` cases over arbitrary bytes (control datagrams, input events, TOML) are the in-suite form. A coverage-guided fuzzer (`cargo-fuzz`) is out of scope here and a possible follow-up for the parsers.
- **Boundary-value analysis**: test at and just beyond each limit (15 versus 16 interface-name bytes, 4096 versus 4097 byte datagrams). Boundary cases that are valid are `positive`; the ones just past the limit are `negative`.
- **Fault injection**: introduce a failure on purpose so error-handling code runs (missing `exec`, truncated shm file, unreadable `/proc`, a failing app spawner). Usually `robustness`.

A test goes in the class matching what it checks, not the technique that generated its input. When a case could fit two classes, `negative` wins if the input is invalid by specification and `robustness` wins if the specification is silent and the test pins survival or cleanup.

**Naming rule.** Test names state the scenario and the expectation, for example `rejects_a_pool_larger_than_16_mib` or `ten_megabytes_of_output_complete_without_deadlock`. Property tests are named for the property, such as `clip_is_always_inside_the_display`. Avoid vague names like `works` or `test_1`.

## Task map

| Phase | Tasks | Needs production change? |
| --- | --- | --- |
| 0. Runner | 0 adopt cargo-nextest | No |
| A. Pure-logic crates | 1 graphics, 2 service, 3 telemetry, 4 apps | No |
| B. PID 1 | 5 service manager, 6 control socket, process, boot target | No |
| C. Small seams | 7 hatosctl, 8 hatos-net, 9 hatos-ui, 10 hatos-shell | Yes, tiny and behavior-preserving |
| D. SSH | 11 keys, pty, command builder, 12 server end to end | Yes: injectable shell path and `serve()` |
| E. Compositor | 13 library split and protocol harness, 14 protocol violations, 15 input, output, and launching | Yes: library split and spawner injection |
| F. Wrap-up | 16 CI, docs, mutation check, coverage report | No |

Task 0 comes first because every later verification command uses nextest. Tasks 1 to 10 are independent of each other, apart from Task 1's dev-dependency and doc setup. Task 12 depends on 11. Tasks 14 and 15 depend on 13.

---

### Task 0: Adopt `cargo-nextest`

The project's own Rust guide (`rusty-dev` `testing.md`) recommends nextest for the main suite, and it removes the `waitpid(-1)` cross-test hazard in `hatos-init` by running one process per test.

**Files:**
- Create: `.config/nextest.toml`
- Modify: `justfile` (`check` and `coverage` recipes), `.github/workflows/sonarcloud.yml`, `README.md`, `docs/testing.md`, `docs/commands.md`, `docs/development.md` (line about `cargo test`), `docs/creating-crates.md` (the `cargo test --locked -p hatos-example-core` example)

**Interfaces:**
- Produces: `just check` = `cargo fmt --check`, Clippy, `cargo nextest run --workspace --locked`, `cargo test --doc --workspace --locked`, rustdoc with warnings denied; `just coverage` = `cargo llvm-cov nextest --workspace --locked --lcov --output-path build/sonar/lcov.info`. `.config/nextest.toml` sets `[profile.default] slow-timeout = { period = "30s", terminate-after = 4 }` so a hung socket or process test is killed after two minutes instead of stalling CI, and `[profile.ci] fail-fast = false` so one run reports every failure.

- [ ] **Step 1: Install and baseline.** `cargo install cargo-nextest --locked`. Run `cargo nextest run --workspace --locked` and expect the same 24 existing tests to pass (the count from `grep -r '#\[test\]' crates`; note any difference). Run `cargo test --doc --workspace --locked` and expect it to pass or report no doctests.
- [ ] **Step 2: Edit** `justfile`, `.config/nextest.toml`, and the SonarCloud workflow (install nextest and `cargo-llvm-cov` with `taiki-e/install-action@v2`, `tool: cargo-nextest,cargo-llvm-cov`; run `cargo llvm-cov nextest ...`).
- [ ] **Step 3: Verify.** `just check` passes, `just coverage` writes `build/sonar/lcov.info`, and the coverage total is within a point of the PR #1 baseline (27.75% lines). A drop means nextest is not running something `cargo test` ran; investigate before continuing.
- [ ] **Step 4: Docs.** Replace the `cargo test` examples with `cargo nextest run`, keep `cargo test --doc` where doctests are discussed, and state that nextest is required for `just check`.
- [ ] **Step 5: Commit** `build: run tests with cargo-nextest; coverage via cargo llvm-cov nextest`

### Task 1: `hatos-graphics` plus test conventions

**Files:**
- Modify: `crates/hatos-graphics/Cargo.toml` (`[dev-dependencies] proptest = "1"`), `crates/hatos-graphics/src/lib.rs` (tests only)
- Modify: `docs/testing.md` (new "Test classes and conventions" section: `positive` / `negative` / `robustness` modules, the terminology table below, naming rule, characterization rule, hermetic rules, `cargo test negative` and `cargo test robustness`)

**Interfaces:**
- Consumes: `Rect::{clip, union, intersects, FULL}`, `wait_for_input(&[BorrowedFd], Duration) -> io::Result<()>`
- Produces: the test-module convention every later task follows

- [ ] **Step 1: Write the tests**
  - `positive::clip_inside_display_is_identity`: `clip(10,20,30,40) == Some(Rect{10,20,30,40})`.
  - `positive::union_covers_both_inputs`: union of two disjoint rects contains both; union with self is self.
  - `positive::wait_returns_promptly_when_readable`: a `UnixStream::pair()` with a byte written returns in under 500 ms.
  - `negative::clip_rejects_empty_and_offscreen`: zero and negative width/height, `x=1024`, `y=768`, and a rect entirely left of or above the display give `None`.
  - `negative::wait_times_out_when_nothing_is_readable`: a 30 ms timeout returns `Ok` after at least 25 ms (no upper bound, to avoid flakiness).
  - `robustness::clip_is_always_inside_the_display` (proptest over all `i32`): when `Some(r)`, `r.width>0 && r.height>0 && r.x+r.width<=1024 && r.y+r.height<=768`.
  - `robustness::union_is_commutative_and_intersects_is_symmetric` (proptest on clipped rects).
  - `robustness::wait_with_no_descriptors_and_huge_timeout`: `wait_for_input(&[], Duration::from_millis(1))` is `Ok`; `Duration::MAX` with a readable fd returns at once (saturates to `i32::MAX` ms); a closed descriptor reports `POLLNVAL` and returns `Ok` (pin current behavior).
- [ ] **Step 2: Run** `cargo nextest run --locked -p hatos-graphics` and expect all PASS. Any failure goes in the defects table.
- [ ] **Step 3: Write the `docs/testing.md` section** and link it from `docs/README.md`.
- [ ] **Step 4: Commit** `test(graphics): property and boundary tests; document test classes`

### Task 2: `hatos-service` (unit model and readiness)

**Files:**
- Modify: `crates/hatos-service/Cargo.toml` (dev-deps `tempfile`, `proptest`), `crates/hatos-service/src/unit.rs`, `crates/hatos-service/src/lib.rs` (tests only)

**Interfaces:**
- Consumes: `load(&Path) -> io::Result<BTreeMap<String, Unit>>`, `validate(&BTreeMap)`, `ready()`, `Request`/`Response`/`Status` (serde)
- Produces: none

- [ ] **Step 1: Write the tests**
  - `positive::defaults_match_documented_values`: a minimal service parses with `Kind::Simple`, `Restart::No`, `restart_ms == 1000`, `timeout_start_ms == 30_000`, `console == false`.
  - `positive::kebab_case_enums_parse`: `kind="notify"`, `restart="on-failure"`.
  - `positive::load_ignores_non_unit_files`: a `README.txt` and a `.service.bak` in the directory are skipped.
  - `positive::ready_sends_ready_to_the_notify_socket`: bind a `UnixDatagram` in a tempdir. `ready()` reads `HATOS_NOTIFY_SOCKET`, which cannot be set safely in-process. So extract `fn ready_to(path: Option<&OsStr>) -> io::Result<()>` and test it, with `ready()` as a one-line wrapper. The test asserts the socket receives exactly `READY=1`.
  - `positive::request_and_response_roundtrip_json`.
  - `positive::shipped_units_have_expected_graph`: `graphical.target` requires `compositor.service` and not `console.service`; `compositor` and `console` conflict with each other; `sshd` requires and is ordered after `network`; `network` is a oneshot with `on-failure`.
  - `positive::every_shipped_exec_names_a_workspace_crate`: for each `config/units` service, the basename of `exec[0]` equals a directory name in `crates/`. This catches rename drift.
  - `negative::validation_rejections` (table-driven, one assertion per row, checking the error message): empty set; 129 units; name with a space, a slash, or more than 96 characters; `.service` file without `[service]`; `.target` with `[service]`; relative `exec`; empty `exec`; `exec` with NUL; `timeout_start_ms=0`; `restart_ms=0`; `kind="oneshot"` with `restart="always"`; `conflicts`, `requires`, or `after` naming a missing unit; self-dependency; a three-unit cycle.
  - `negative::load_rejects_bad_toml_unknown_field_and_unreadable_directory` (the error names the file).
  - `negative::ready_to_unreachable_socket_is_an_error` and `ready_to(None)` is `Ok(())`.
  - `negative::request_with_unknown_field_is_rejected` (`deny_unknown_fields`).
  - `robustness::arbitrary_toml_never_panics` (proptest over arbitrary strings into `toml::from_str::<Unit>`; only `Ok` or `Err` allowed).
  - `robustness::random_graphs_validate_without_panic_and_cycles_are_always_rejected` (proptest over up to 8 units with random `requires` and `after` edges; if a cycle exists in a reference DFS, `validate` is `Err`, otherwise `Ok`).
- [ ] **Step 2: Run** `cargo nextest run --locked -p hatos-service` and expect PASS.
- [ ] **Step 3: Commit** `test(service): unit parsing, validation, readiness, shipped-unit consistency`

### Task 3: `hatos-telemetry`

**Files:**
- Modify: `crates/hatos-telemetry/Cargo.toml` (dev-deps `tempfile`, `proptest`), `crates/hatos-telemetry/src/lib.rs` (tests only)

**Interfaces:**
- Consumes: private `cpu`, `cpu_usage`, `field`, `memory`, `filesystem`, and `Sampler { root, previous_cpu }`
- Produces: none

- [ ] **Step 1: Write the tests**
  - `positive::sampler_reads_a_fake_root_end_to_end`: build `proc/stat`, `proc/meminfo`, `sys/class/thermal/thermal_zone0/{type,temp}`, and `run/` under a tempdir. The first sample gives CPU `available==false` ("Waiting for two valid samples"). After rewriting `proc/stat` with larger ticks, the second sample gives CPU `available==true`, a value `"x.y%"`, and a fraction in 0..=1. RAM, temperature (`"42.5 C"` for `42500`), and the runtime filesystem are all available.
  - `positive::temperature_skips_non_cpu_zones`: a `gpu-thermal` zone sorted first is skipped; the later `cpu-thermal` zone is used.
  - `negative::cpu_rejects_malformed_lines`: fewer than 8 numeric fields, a non-numeric field, only `cpu0 ...` lines (the `cpu ` prefix is required), and a sum that overflows `u64` all give `None`.
  - `negative::field_rejects_nan_inf_negative_and_empty_values`.
  - `negative::garbage_temperature_falls_through_to_unavailable` (`"abc"`, `""`, `"99999999999"`, which overflows `i32`).
  - `negative::memory_available_greater_than_total_is_rejected`.
  - `robustness::temperature_extremes_are_clamped`: `-5000` and `200000` millidegrees give fractions of exactly `0.0` and `1.0`, and the value string still shows the true number.
  - `robustness::cpu_counter_wrap_or_reset_is_unavailable_not_negative`: a second sample with smaller totals gives `available==false`.
  - `robustness::fractions_are_always_in_unit_range` (proptest: random `Cpu` pairs through `cpu_usage` give `None` or a value in 0..=1; random meminfo text through `memory` gives `used<=total`).
  - `robustness::unreadable_files_leave_other_gauges_intact`: only `proc/stat` removed, and RAM stays available.
- [ ] **Step 2: Run** `cargo nextest run --locked -p hatos-telemetry` and expect PASS.
- [ ] **Step 3: Commit** `test(telemetry): fake-root sampler, malformed counters, clamping properties`

### Task 4: `hatos-apps`

**Files:**
- Modify: `crates/hatos-apps/src/lib.rs` (tests only)

**Interfaces:**
- Consumes: `APPS: [AppSpec; 6]`, `find(&str) -> Option<&AppSpec>`
- Produces: none

- [ ] **Step 1: Write the tests**
  - `positive::every_app_resolves_to_itself`: `find(app.id)` returns the same entry.
  - `positive::ids_are_launch_safe`: non-empty, lowercase ASCII letters only, at most 32 characters.
  - `positive::name_and_description_are_present_and_trimmed`.
  - `negative::lookups_reject_variants`: `""`, `"Console"`, `"console "`, `"console\0"`, `"launcher"` (the launcher is intentionally not in the catalog), `"../console"`, and a 10 KB string all give `None`.
- [ ] **Step 2: Run** `cargo nextest run --locked -p hatos-apps` and expect PASS.
- [ ] **Step 3: Commit** `test(apps): catalog identity and allowlist rejection`

### Task 5: `hatos-init` service manager

**Files:**
- Modify: `crates/hatos-init/Cargo.toml` (dev-dep `proptest`), `crates/hatos-init/src/services.rs` (tests only)

**Interfaces:**
- Consumes: `Manager::{new, activate, request, tick, exited}`, private `start`, `stop`, `advance`, `failed`, `process::{reap, signal_group}`, `ExitStatus::from_raw`
- Produces: none (nextest isolates reaping tests; no shared lock)

- [ ] **Step 1: Write the tests**
  - `positive::status_lists_all_units_and_filters_by_name`: `request(status)` returns 7 units and the target string; `status sshd.service` returns one.
  - `positive::start_stop_restart_isolate_return_ok_and_queue`.
  - `positive::oneshot_exit_zero_becomes_active_and_unblocks_requirers`: set the pid, call `exited(pid, from_raw(0))`, and expect `State::Active` with detail "completed successfully".
  - `positive::target_activates_only_after_all_requirements_are_active`, and `after` ordering is honored.
  - `negative::unknown_commands_units_and_missing_arguments`: `("frobnicate", None)`, `("start", None)`, `("stop", "nope")`, `("restart", "nope")`, `("status", "nope")`, and `("isolate", "console.service")`, which fails with "isolate requires a target". Each returns `ok:false` with a non-empty message.
  - `negative::conflicting_units_are_rejected_in_both_directions` (synthetic units).
  - `negative::missing_executable_hits_the_start_limit_without_ever_starting`: `exec=["/nonexistent/x"]` with `restart=always` ends `Failed`, "start limit", `starts == 0`.
  - `negative::notify_service_that_exits_before_ready_is_failed`.
  - `negative::oneshot_nonzero_exit_with_on_failure_schedules_restart`.
  - `negative::ready_must_be_exactly_ready_equals_one`: `"READY=1\n"`, `"READY=1 "`, `"ready=1"`, and an empty datagram leave the state `Starting`.
  - `robustness::exit_of_an_unknown_pid_is_ignored` (the pid is not owned by any unit, and nothing changes).
  - `robustness::sigterm_ignoring_service_is_killed_at_the_deadline_with_its_children`: `/bin/sh -c 'trap "" TERM; sleep 30 & wait'`. Set `deadline = now` instead of waiting 2 s. The process group is gone afterwards (`kill(-pgid, 0)` is `ESRCH`) and the state is `Inactive`.
  - `robustness::state_invariants_hold_for_random_operation_sequences` (proptest, no processes): over up to 20 operations (`start`, `stop`, `restart`, `isolate` on random unit names from a 6-unit synthetic graph with `requires` and `conflicts`), assert after each: `stop X` makes X and everything that transitively requires X `desired==false`; a successful `start X` makes the whole `requires` closure `desired`; no unit and a conflicting unit are both `desired` after a successful activate.
- [ ] **Step 2: Run** `cargo nextest run --locked -p hatos-init` and expect PASS (D8 is pinned in Task 6).
- [ ] **Step 3: Commit** `test(init): service manager commands, failure paths, kill deadline, state invariants`

### Task 6: `hatos-init` control socket, process helpers, boot target

**Files:**
- Modify: `crates/hatos-init/Cargo.toml` (dev-dep `tempfile`), `crates/hatos-init/src/control.rs`, `crates/hatos-init/src/process.rs`, `crates/hatos-init/src/main.rs` (tests only)

**Interfaces:**
- Consumes: `control::{bind, poll}`, `process::{reap, signal_group}`, `boot_target(&str) -> &str`, `Manager` from Task 5's fixture
- Produces: none

- [ ] **Step 1: Write the tests**
  - `control::positive::bind_creates_a_private_nonblocking_socket`: directory mode `0o700`, `control.sock` exists, `recv_from` on an empty socket is `WouldBlock`.
  - `control::positive::status_and_start_roundtrip_over_a_real_socket`: a client socket bound in the tempdir sends JSON and gets back a parsed `Response`; `start sshd.service` returns `ok:true` containing "queued".
  - `control::negative::malformed_requests_get_error_responses_not_silence`: invalid JSON, an empty datagram, non-UTF-8 bytes, and a `{"command":"status","extra":1}` all get `ok:false` with a non-empty message.
  - `control::negative::oversized_datagrams_are_rejected`: 4097 and 6000 bytes get "request exceeds 4096 bytes"; exactly 4096 valid bytes of JSON is accepted.
  - `control::negative::unbound_sender_gets_no_reply_and_changes_nothing`: send from `UnixDatagram::unbound()`, then call `poll` twice. No panic, and the manager is unchanged.
  - `control::negative::second_bind_in_the_same_directory_fails`: pins the "stale socket" behavior; `/run` is a fresh tmpfs each boot.
  - `control::robustness::at_most_sixteen_requests_are_handled_per_poll`: queue 40 and expect 16 replies after the first poll and 32 after the second. A client that closed before the reply is ignored without panic.
  - `process::positive::signal_group_of_a_dead_group_is_ok`; `reap_returns_none_when_there_are_no_children`.
  - `process::negative::signal_group_refuses_pid_0_1_and_values_above_i32_max`.
  - `main::positive::boot_target_cases`: `""` and `"quiet"` give `console.target`; `"hatos.gui=1"` gives `graphical.target`; the first `hatos.target=` wins.
  - `main::negative::boot_target_does_not_match_lookalikes`: `"xhatos.target=y"`, `"hatos.target"`, and `"hatos.gui=10"` fall back to `console.target`.
  - `main::robustness::empty_or_unknown_target_value_is_passed_through_as_is` (pins D8: `"hatos.target="` returns `""`, and `Manager::activate("")` is `Err`, which is what makes PID 1 refuse startup).
- [ ] **Step 2: Run** `cargo nextest run --locked -p hatos-init` and expect PASS.
- [ ] **Step 3: Commit** `test(init): control socket hostile input, signal and reap guards, boot target parsing`

### Task 7: `hatosctl`

**Files:**
- Modify: `crates/hatosctl/Cargo.toml` (dev-dep `tempfile`), `crates/hatosctl/src/main.rs`

**Interfaces:**
- Produces, as a behavior-preserving extraction:
  - `fn parse(args: &[String]) -> Result<Request, String>`
  - `fn render(response: &Response) -> String`
  - `fn run_with(runtime: &Path, args: &[String], timeout: Duration) -> Result<String, Box<dyn std::error::Error>>`
  - `run()` becomes `run_with(Path::new(RUNTIME), &args, Duration::from_secs(3))`, and `main` prints the result.

- [ ] **Step 1: Write failing tests first**
  - `positive::parse_accepts_every_documented_form`: no args gives `status`; `status UNIT`; `start|stop|restart UNIT`; `isolate TARGET`.
  - `positive::render_matches_the_documented_line_format`: `"sshd.service active pid=12 starts=1 desired=true — ready notification received"`; `pid=None` renders as `pid=-`.
  - `positive::run_with_talks_to_a_fake_pid1`: a thread binds `control.sock` in a tempdir, answers one request, and the result is the rendered text. The client socket file is removed afterwards.
  - `negative::parse_rejects_usage_errors`: three arguments, `start` with no unit, `status a b`, unknown command, and empty-string command. The message begins `usage:`.
  - `negative::run_with_surfaces_server_refusal`: `ok:false` becomes `Err(message)`.
  - `negative::no_server_malformed_reply_and_silent_server_all_error`: a missing socket, a non-JSON reply, and a server that never answers (100 ms timeout) give `Err`, not a hang.
  - `robustness::stale_client_socket_does_not_block_the_next_run` (D1; this test is red until the fix).
- [ ] **Step 2: Run** `cargo nextest run --locked -p hatosctl`. Expect the stale-socket test to FAIL, and the extraction to compile.
- [ ] **Step 3: Implement** the extraction and the D1 fix (remove an existing client socket path before `bind`, ignoring `NotFound`).
- [ ] **Step 4: Run** the same command and expect PASS. Update `docs/commands.md` if the usage text changed (it should not).
- [ ] **Step 5: Commit** `test(hatosctl): parse, render, fake-server round trips; fix stale client socket`

### Task 8: `hatos-net`

**Files:**
- Create: `crates/hatos-net/tests/probe.rs`
- Modify: `crates/hatos-net/src/interface.rs` (tests only), `crates/hatos-net/Cargo.toml` (dev-dep none)

**Interfaces:**
- Consumes: private `request`, `sockaddr`, `number`, public `up`/`address`/`gateway`; binary `hatos-net --probe HOST:PORT` and `--udp-probe HOST:PORT` via `env!("CARGO_BIN_EXE_hatos-net")`

- [ ] **Step 1: Write the tests**
  - `positive::interface_name_boundaries`: 15 characters is `Ok`; 16 is `Err`.
  - `positive::sockaddr_encodes_family_and_network_order_bytes`: `sockaddr(10.0.2.15)` has `sa_family == AF_INET` and the address bytes `[10,0,2,15]` in memory order.
  - `positive::tcp_probe_prints_the_server_reply`: a loopback `TcpListener` on port 0 replies `"pong"`; the binary prints it and exits 0. `udp_probe` is likewise.
  - `negative::operations_on_a_missing_interface_fail_cleanly`: `up("hatos-none0")` and `address("hatos-none0", ...)` return `Err` (`ENODEV`) without root.
  - `negative::probe_usage_and_refused_connection`: `--probe` with no argument exits non-zero with a message containing `usage`; a closed loopback port exits non-zero.
  - `robustness::tcp_probe_truncates_oversized_replies_at_65536_bytes`: the server sends 200 000 bytes and stdout has exactly 65 536.
  - `robustness::number_conversion_overflow_is_an_error_not_a_wrap`.
- [ ] **Step 2: Run** `cargo nextest run --locked -p hatos-net` and expect PASS.
- [ ] **Step 3: Commit** `test(net): ioctl argument encoding, probe binary behavior`

### Task 9: `hatos-ui` pure helpers

**Files:**
- Modify: `crates/hatos-ui/Cargo.toml` (dev-deps `tempfile`, `proptest`), `crates/hatos-ui/src/apps.rs`, `crates/hatos-ui/src/display.rs`, `crates/hatos-ui/src/wayland.rs`

**Interfaces:**
- Produces, as behavior-preserving extractions:
  - `apps::parse_running(text: &str) -> BTreeMap<&str, &str>`
  - `apps::request_to(socket: &Path, id: &str) -> io::Result<()>`, with `request(id)` calling it with `/run/hatos/launch`
  - `apps::launcher_status(running: &str) -> String`
  - `apps::format_uptime(seconds: u64) -> String`
  - `apps::parse_uptime(text: &str) -> Option<u64>`
  - `wayland::key_event(key: u32, down: bool, shift: &mut bool) -> Option<WindowEvent>`
  - `wayland::toplevel_active(states: &[u8]) -> bool`
  - Private `directory(path)` is tested directly.

- [ ] **Step 1: Write failing tests first**
  - `positive::request_to_sends_exactly_the_id_bytes`: bind a datagram socket in a tempdir and expect `b"notes"`; `"launcher"` is allowed even though it is not in `APPS`.
  - `positive::parse_running_maps_ids_to_pids` and `launcher_status_counts_running_excluding_launcher` (the text includes `APPS.len()`).
  - `positive::format_uptime`: `0` gives `00:00:00`, `3661` gives `01:01:01`, `360000` gives `100:00:00`.
  - `positive::directory_listing_is_sorted_and_capped_at_16_entries`.
  - `positive::key_table_is_complete`: every code in `2..=13`, `16..=27`, `30..=41`, `44..=53` yields exactly one printable character in both shift states, and shift differs for letters.
  - `negative::request_to_rejects_unknown_ids_without_touching_the_socket` (`"bogus"`, `"/bin/sh"`, `"console --x"`, `""`); a missing socket path is `Err`, not a panic.
  - `negative::parse_running_ignores_malformed_lines` (no pid, blank, extra whitespace, duplicate ids: pin which wins).
  - `negative::directory_reports_errors_as_text` (missing path and a file path).
  - `negative::parse_uptime_rejects_garbage` (`""`, `"abc"`, `"-5.0"`, `"1e99"`).
  - `negative::key_event_ignores_codes_above_u16_and_unmapped_keys` (`70000`, `0`, `255`).
  - `robustness::key_text_never_panics_for_any_code` (loop over `0..=u16::MAX`, both shift states, no NUL result).
  - `robustness::shift_state_tracks_press_and_release_and_resets_independently` (`key_event` with codes 42 and 54).
  - `robustness::toplevel_active_handles_odd_lengths`: `[]`, three bytes, and `Activated` among other states; a truncated trailing chunk is ignored.
  - `robustness::uptime_unreadable_is_not_displayed_as_zero` (D3, red first) and `launcher_status_uses_catalog_length` (D2, red first).
- [ ] **Step 2: Run** `cargo nextest run --locked -p hatos-ui`. Expect the D2 and D3 tests to FAIL, and the extractions to compile.
- [ ] **Step 3: Implement** the extractions and fixes D2 and D3 (`--:--:--` for an unavailable uptime).
- [ ] **Step 4: Run** the same command and expect PASS. Update `docs/user-guide.md` or `docs/launcher.md` if the displayed strings are quoted there.
- [ ] **Step 5: Commit** `test(ui): launcher IPC, running-file parsing, clock, keyboard and activation translation; fix status count and uptime masking`

### Task 10: `hatos-shell` binary behavior

**Files:**
- Modify: `crates/hatos-shell/tests/console.rs` (add `tempfile` as a dev-dep in `crates/hatos-shell/Cargo.toml`)

**Interfaces:**
- Consumes: `env!("CARGO_BIN_EXE_hatos-shell")` with `--command LINE` and interactive stdin

- [ ] **Step 1: Write the tests**
  - `positive::ls_prints_sorted_entries`, `cat_prints_file_contents`, `cd_then_pwd_in_one_session`, `pid_and_uname_succeed`.
  - `positive::every_command_in_help_is_handled_internally`: for each name in the `help` text, `--command NAME` does not fail with "No such file".
  - `negative::command_mode_exit_codes`: an unknown command, `cat` of a missing file, `ls` of a missing directory, `cd` of a missing path, and an external command that exits non-zero (`false`) all give a non-zero status and a message on stderr.
  - `negative::nul_byte_in_a_command_is_an_error_not_a_panic`.
  - `negative::interactive_session_survives_errors_and_continues`: a bad line followed by `echo still-here` prints `still-here`.
  - `robustness::command_flag_without_a_value_falls_through_to_interactive_mode`: `--command` alone with closed stdin exits 0 (pins current behavior).
  - `robustness::quoting_and_pipes_are_not_interpreted`: `echo "a  b"` outputs `"a b"` with the quotes kept; `echo a | cat` prints `a | cat`.
  - `robustness::very_long_line_is_handled`: a 1 MB `echo` line completes with the right length.
  - `robustness::eof_without_newline_still_runs_the_last_command`.
- [ ] **Step 2: Run** `cargo nextest run --locked -p hatos-shell` and expect PASS.
- [ ] **Step 3: Commit** `test(shell): command semantics, exit codes, hostile input`

### Task 11: `hatos-sshd` keys, PTY, and command construction

**Files:**
- Modify: `crates/hatos-sshd/Cargo.toml` (dev-deps `tempfile`, `proptest`, and `tokio` with `rt`, `macros`, `time` already available), `crates/hatos-sshd/src/keys.rs`, `crates/hatos-sshd/src/pty.rs`, `crates/hatos-sshd/src/process.rs`

**Interfaces:**
- Consumes: `keys::{generate, authorized}`, `pty::{open, resize, Size, Master}`, private `process::shell_command`
- Produces: `shell_command(shell: &Path, command: Option<String>, has_pty: bool) -> tokio::process::Command` (adds the shell path as a parameter; `process::run` passes `/bin/brush`)

- [ ] **Step 1: Write failing tests first**
  - `keys::positive::generate_creates_keys_pubkeys_and_known_hosts`: `host_key`, `id_ed25519` (mode `0600`), both `.pub`, and `known_hosts` of the form `hatos ssh-ed25519 ...`; the directory mode is `0700`.
  - `keys::positive::generate_is_idempotent_and_never_rotates_existing_keys` (the private key bytes are identical after a second run).
  - `keys::positive::authorized_parses_keys_and_skips_comments_and_blanks`.
  - `keys::negative::authorized_rejects_the_whole_file_on_one_bad_line` (fails closed) and a missing file is `Err`.
  - `keys::negative::generate_fails_when_the_target_is_a_file_or_a_key_is_corrupt`.
  - `keys::robustness::empty_authorized_file_parses_to_no_keys`: `authorized` returns `Ok(vec![])`, which `run()` then refuses ("no authorized SSH keys"). Pin both.
  - `pty::positive::open_applies_the_requested_size` (`TIOCGWINSZ` on the slave reads `100x40`) and `resize_changes_it`.
  - `pty::positive::master_reads_eof_when_the_slave_closes` (the `EIO` to EOF mapping, under `tokio::time::timeout(1s)`).
  - `pty::negative::size_zero_and_oversize_clamp` (`Size::new(0, 0)`, `(1, 1)`, `(4097, 4097)`, `u32::MAX`).
  - `pty::robustness::size_new_never_panics_and_stays_in_range` (proptest).
  - `process::positive::exec_command_is_one_argument_to_dash_c`: args are exactly `["--noprofile","--norc","--no-config","-c",CMD]`.
  - `process::positive::pty_shell_adds_input_backend_vt` and the plain no-pty shell has no extra arguments. Env includes `PATH=/bin`, `HOME=/`, `USER=hatos`, `HISTFILE=""`; the current directory is `/`.
  - `process::negative::hostile_command_text_is_never_split_or_expanded` (`"$(reboot); rm -rf /"`, a leading `-`, and a 4096-byte string each stay a single argument).
  - `process::robustness::notify_socket_does_not_leak_into_shells` (D5: the command's `get_envs()` contains `("HATOS_NOTIFY_SOCKET", None)`; red until the fix).
- [ ] **Step 2: Run** `cargo nextest run --locked -p hatos-sshd`. Expect the D5 test to FAIL, and the new `shell_command` signature to compile.
- [ ] **Step 3: Implement** the `shell` parameter and the `env_remove("HATOS_NOTIFY_SOCKET")` fix.
- [ ] **Step 4: Run** the same command and expect PASS.
- [ ] **Step 5: Commit** `test(sshd): key lifecycle, PTY sizing and EOF, shell command construction; stop leaking notify socket`

### Task 12: `hatos-sshd` server end to end

**Files:**
- Modify: `crates/hatos-sshd/src/server.rs`, `crates/hatos-sshd/src/process.rs`, `crates/hatos-sshd/Cargo.toml` (dev-dep `russh` client usage needs no extra crate)
- Create: `crates/hatos-sshd/src/testing.rs` (`#[cfg(test)]` harness)

**Interfaces:**
- Produces: `async fn serve(listener: TcpListener, config: Arc<server::Config>, authorized: Arc<Vec<PublicKey>>, shell: PathBuf) -> Result<(), Box<dyn Error>>`; `run()` builds the real config and calls `hatos_service::ready()` after bind, then `serve(...)` with `/bin/brush`. `Connection` carries `shell: PathBuf`, which `process::run` uses.
- Harness: `TestServer::start(authorized: &[PublicKey]) -> TestServer { addr, shell_script }`. It writes a fixture shell script to a tempdir that strips leading `--*` flags and then `exec /bin/sh "$@"`, standing in for brush, which does not exist on the host. A client helper wraps `russh::client` with an accept-any host key check.

- [ ] **Step 1: Write failing tests first** (all use loopback and port 0)
  - `positive::authorized_key_runs_exec_and_returns_output_and_status`: `echo hi` gives stdout `"hi\n"` and status 0; `exit 7` gives 7; `echo err 1>&2` arrives as extended data.
  - `positive::pty_shell_session`: `pty-req`, then `shell`, send `echo pty-ok\nexit\n`, and read `pty-ok` and a status; a `window-change` request afterwards does not break the session.
  - `negative::authentication_rejections`: an unauthorized key, a valid key with user `root`/`HATOS`/`hatos `/empty, password auth, and `none` auth are all rejected; six bad attempts get the connection closed (`max_auth_attempts` is 5).
  - `negative::channel_and_request_limits`: the ninth session channel open is refused; a 4097-byte exec and a non-UTF-8 exec get channel failure; a second `exec` on the same channel fails; a `pty-req` with a `TERM` containing NUL or longer than 128 bytes fails.
  - `negative::forwarding_and_subsystems_stay_disabled`: `direct-tcpip` open, `tcpip-forward`, and subsystem `sftp` are rejected.
  - `robustness::client_disconnect_kills_the_child`: exec `sh -c 'echo $$ > PIDFILE; sleep 30'`; after the client drops, `kill(pid, 0)` becomes `ESRCH` within 2 s.
  - `robustness::ten_megabytes_of_output_complete_without_deadlock` (`head -c 10000000 /dev/zero`; the client receives all of it; the test has a 10 s timeout).
  - `robustness::signal_death_reports_status_255` (`kill -9 $$`).
  - `robustness::unauthenticated_peer_cannot_open_channels` (open before auth gives a disconnect or refusal).
- [ ] **Step 2: Run** `cargo nextest run --locked -p hatos-sshd -j 4`. Expect a compile failure until `serve()` exists.
- [ ] **Step 3: Implement** the `serve()` split and the `shell` plumbing with no behavior change to `run()`.
- [ ] **Step 4: Run** the same command and expect PASS. Re-run it three times to catch flakiness (`--stress-count 3` if the installed nextest supports it).
- [ ] **Step 5: Run** `just smoke-ssh` if QEMU is available, because this task changes production code that smoke covers.
- [ ] **Step 6: Commit** `test(sshd): loopback end-to-end auth, limits, forwarding, cleanup, backpressure`

### Task 13: Compositor library split and Wayland protocol harness (positive)

**Files:**
- Create: `crates/hatos-compositor/src/lib.rs` (holds `State`, `Window`, `Pool`, `Buffer`, all `Dispatch` and `GlobalDispatch` impls, `input`, `output::{read_damage, present, cursor_rect}`, `launch_requests`, `reap_apps`, `Running`), `crates/hatos-compositor/src/testing.rs` (`#[cfg(test)]` harness)
- Modify: `crates/hatos-compositor/src/main.rs` (keeps `console::graphics_mode`, `Framebuffer`, device discovery, and the main loop), `crates/hatos-compositor/Cargo.toml` (dev-deps `wayland-client`, `wayland-protocols` with `client` feature, `tempfile`, `proptest`)

**Interfaces:**
- Produces: `TestSession::new(app: &str) -> TestSession` with fields `display: Display<State>`, `state: State`, and a client `Connection` and `EventQueue`. The server side is created with `UnixStream::pair()` and `display.handle().insert_client(...)`, then `state.windows.insert(client.id(), Window { app, ..Default::default() })` (this replaces the PID-credential lookup that `main` does). `pump(&mut self) -> Result<(), wayland_client::DispatchError>` alternates client flush, `dispatch_clients`, `flush_clients`, and a nonblocking client read, at least three times. Helpers: `memfd_pool(bytes: usize) -> File`, `shm_buffer(&mut self, format) -> WlBuffer`.
- This task is a mechanical move. No logic change.

- [ ] **Step 1: Move the code** into `lib.rs` and `testing.rs` and keep `main.rs` as the thin binary. Run `just check` and expect PASS with unchanged behavior. Run `just smoke-wayland` and `just smoke-launcher` if QEMU is available.
- [ ] **Step 2: Write the tests**
  - `positive::globals_and_versions`: the registry advertises `wl_compositor` v4, `wl_shm` v1, `wl_seat` v7, and `xdg_wm_base` v1, and nothing else; `wl_shm` announces `Rgb565`, `Argb8888`, and `Xrgb8888`.
  - `positive::handshake_to_first_frame`: create surface, xdg surface, and toplevel, then commit. The client receives a 1024x768 `configure` without `Activated`. After `ack_configure`, attach an `Rgb565` buffer and commit. The frame callback fires and the buffer is released. The window becomes active and receives an `Activated` configure, `state.frame_count == 1`, and `state.damage == [Rect::FULL]`.
  - `positive::later_commits_report_only_the_damaged_rect`: `damage_buffer(10,10,5,5)` gives `state.damage` containing exactly that rect.
  - `positive::argb8888_and_rgb565_pixels_land_in_the_cache_correctly`: write a known red pixel (`0xFFFF0000` ARGB gives `0xF800`) and a known RGB565 pixel into the pool, commit, and assert the cache bytes at that position.
  - `positive::focus_moves_between_two_clients`: the old client gets keyboard and pointer `leave` and a configure without `Activated`; the new client gets `enter` and `Activated`; `focus_app` returns `true` only for an app with presented pixels.
  - `positive::keyboard_and_pointer_events_reach_only_the_active_client`.
- [ ] **Step 3: Run** `cargo nextest run --locked -p hatos-compositor` and expect PASS.
- [ ] **Step 4: Commit** `refactor(compositor): split library from binary; test(compositor): in-process Wayland harness and happy-path protocol tests`

### Task 14: Compositor protocol violations (negative and robustness)

**Files:**
- Modify: `crates/hatos-compositor/src/lib.rs` (tests, and fix D-items only if a test proves a defect)

**Interfaces:**
- Consumes: Task 13's `TestSession`. Protocol errors surface from `pump()` as `DispatchError::Backend(WaylandError::Protocol(..))`; assert the object, code, and a message substring.

- [ ] **Step 1: Write the tests** (each asserts the exact protocol error, and that a second healthy session on the same `Display` still works afterwards)
  - `negative::invalid_pool_sizes`: `0`, `-1`, and `16 MiB + 1` give "invalid pool size"; a file shorter than the declared size gives "pool file too short".
  - `negative::invalid_buffers`: width 1023, height 767, stride not `1024*bpp`, negative offset, `offset + stride*768 > pool.size`, and an unsupported format (`Abgr8888`) each produce their specific error.
  - `negative::pool_resize_is_refused`.
  - `negative::buffer_before_configure_ack`: commit with a buffer before any ack gives "buffer committed before configure ack"; an `ack_configure` with a wrong serial leaves `configured == false`, and the next buffer commit gives the same error.
  - `negative::second_xdg_surface_popup_and_touch_are_refused` ("one surface per app supported", "popups unsupported", "touch not advertised").
  - `negative::client_with_no_window_entry_gets_unknown_session`, and surface requests from it are ignored without panic.
  - `robustness::hostile_damage_values_are_clipped`: `i32::MIN`, `i32::MAX`, `(0,0,-1,-1)`, and `(i32::MAX, i32::MAX, i32::MAX, i32::MAX)` never panic, and every rect left in `state.damage` lies inside 1024x768.
  - `robustness::client_truncates_its_pool_file_after_buffer_creation`: commit gives a read error reported as a protocol error (not a crash), and the other session keeps working.
  - `robustness::client_disconnects_mid_frame_with_pending_callbacks`: no panic on the next dispatch and present.
  - `robustness::two_sessions_for_the_same_app_id_do_not_cross_deliver_input`.
- [ ] **Step 2: Run** `cargo nextest run --locked -p hatos-compositor` and expect PASS. If the truncation test finds a crash, treat it as a defect and fix with a `fix:` commit.
- [ ] **Step 3: Commit** `test(compositor): protocol violations, hostile damage, truncated shm, disconnects`

### Task 15: Compositor input, output, and app launching

**Files:**
- Modify: `crates/hatos-compositor/src/lib.rs` (input and output tests; `launch_requests` and `reap_apps` take `runtime: &Path` and `spawn: &mut dyn FnMut(&str) -> io::Result<Running>`), `crates/hatos-compositor/src/main.rs` (passes `Path::new("/run/hatos")` and the real `spawn_app`)

**Interfaces:**
- Produces: `launch_requests(control, apps, state, runtime, spawn) -> io::Result<()>`; `reap_apps(apps, state, runtime, spawn) -> io::Result<()>`; `status_file(apps, runtime) -> io::Result<()>`; `present(...) -> io::Result<()>` that now returns `Err` for out-of-range rects (D4).

- [ ] **Step 1: Write failing tests first**
  - `input::positive::absolute_axes_map_to_display_corners`: `ABS_X=0` gives `0.0`; `ABS_X=32767` gives `1023.0`; `ABS_Y=32767` gives `767.0`.
  - `input::positive::super_keys_request_the_launcher_and_are_never_forwarded`, both left and right (125, 126), press and release; with a live launcher session the focus moves.
  - `input::positive::held_keys_are_suppressed_across_a_focus_change`: key down in app A, focus B, key up is not delivered to B.
  - `input::negative::out_of_range_and_unknown_events_are_ignored`: negative and above-32767 values clamp; key codes of 256 or more, unknown event types, and `BTN_RIGHT` (0x111) leave `state` unchanged.
  - `input::robustness::any_24_byte_event_keeps_the_pointer_in_bounds_and_never_panics` (proptest over arbitrary bytes, plus `serial == u32::MAX` wrap).
  - `output::negative::present_rejects_wrong_buffer_lengths_and_out_of_range_rects` (D4, red first).
  - `output::robustness::present_matches_a_naive_pixel_model` (proptest: random clipped rect sets and cursor positions; compare against a per-pixel reference that copies cache to framebuffer and then draws the cursor).
  - `output::robustness::cursor_rect_handles_nan_negative_and_infinite_positions` (pins current behavior: NaN gives a 10x18 cursor at the origin; (-1,-1) clips to 9x17; fully off-screen and infinite positions fall back to a 1x1 rect).
  - `launch::positive::request_spawns_once_and_writes_the_running_file`: `"notes"` spawns one `/bin/sleep 30` fixture and the file contains `notes <pid>`; a repeat request resumes instead of respawning; `"launcher"` is allowed.
  - `launch::negative::unknown_oversized_and_non_utf8_requests_do_not_spawn` (`"bogus"`, `"/bin/sh"`, 129 bytes, invalid UTF-8).
  - `launch::negative::spawn_failure_rejects_the_request_and_keeps_the_session` (D6: the spawner returns `Err`; `launch_requests` returns `Ok`, `apps` is unchanged; red until fixed).
  - `launch::robustness::request_flood_is_bounded_per_tick` (D7: 100 queued datagrams handle at most 32 per call).
  - `reap::positive::active_app_exit_returns_focus_to_launcher`; `launcher_exit_respawns_and_requests_focus`.
  - `reap::negative::pending_app_that_dies_before_its_first_frame_falls_back_to_launcher`.
  - `reap::robustness::failed_launcher_respawn_is_reported_without_ending_the_session` (D6).
  - `launch::robustness::children_do_not_inherit_the_notify_socket` (D5, via the spawn helper's `Command`).
- [ ] **Step 2: Run** `cargo nextest run --locked -p hatos-compositor`. Expect the D4, D5, D6, and D7 tests to FAIL, and the signatures to compile.
- [ ] **Step 3: Implement** the injection seams and fixes D4, D5, D6, D7. D6 and D7 need your confirmation first (see the defects table).
- [ ] **Step 4: Run** the same command and expect PASS. Run `just smoke-wayland` and `just smoke-launcher` (QEMU) and record the result in the commit message.
- [ ] **Step 5: Commit** `test(compositor): input, presentation model, launch and reap paths; fix present panics and launch failure handling`

### Task 16: CI gate, documentation, mutation check, coverage report

**Files:**
- Create: `.github/workflows/ci.yml` (runs `just check`; installs `just`, `cargo-nextest` with `taiki-e/install-action@v2`, `tool: just,cargo-nextest`; uses the `ci` nextest profile; same trigger set as the SonarCloud workflow)
- Modify: `docs/testing.md`, `docs/commands.md`, `README.md`, `docs/development.md`, `sonar-project.properties` (only if a coverage exclusion is justified, see Step 4)

- [ ] **Step 1: Add the CI workflow** so the negative tests gate pull requests independently of SonarCloud. Verify by opening a draft PR and reading the run.
- [ ] **Step 2: Measure.** Run `just coverage` and `cargo llvm-cov report --summary-only`. Record the per-file table in `docs/testing.md` ("Coverage by crate, measured <date>") and update the README testing paragraph. My estimate before measuring is that overall line coverage lands around 65–75%. The remainder is code that needs a display, a kernel, or root: `hatos-ui` `main.rs` and the Wayland client event loop, the compositor `main` loop, `hatos-net::configure`, `hatos-console`, the PID 1 mount code, and the shell's reboot path. Those stay covered by the QEMU smoke scripts, which do not feed `llvm-cov`. Replace this estimate with the measured number.
- [ ] **Step 3: Mutation check (non-gating).** `cargo install cargo-mutants --locked`, then `cargo mutants --test-tool nextest -p hatos-service -p hatos-telemetry -p hatos-graphics -p hatos-apps`. List surviving mutants in `docs/testing.md` as a known-gaps section, and add tests for any survivor in validation or parsing logic. `.gitignore` already ignores `mutants.out*/`.
- [ ] **Step 4: Decide the SonarCloud gate.** If the measured number is below 80%, present the choice: lower the new-code coverage condition in SonarCloud to a measured threshold, or add `sonar.coverage.exclusions` for the display and kernel glue listed above. Exclusions hide real gaps, so the recommendation is to adjust the gate rather than exclude. Make no change without your approval.
- [ ] **Step 5: Verify docs.** Every command in `docs/testing.md`, `docs/commands.md`, and the README runs as written (`just check`, `just coverage`, `cargo nextest run negative`).
- [ ] **Step 6: Commit** `ci: run just check on pull requests; docs: coverage table and test conventions`

---

## Self-review

- **Coverage of the request:** positive tests are in every task; negative tests are named in every task (rejections, usage errors, protocol errors, hostile input); robustness tests are proptest properties, boundary and extreme values, concurrency and cleanup, and resource-exhaustion cases in Tasks 1–3, 5–6, 9–10, 12, and 14–15. The user's own examples map as follows: expected outcome is `positive`, expected failure is `negative`, and unexpected outcome is `robustness`.
- **Production-code changes** are limited to named seams (Tasks 7, 9, 11, 12, 13, 15), the D1–D7 fixes, and the library split. Every fix is test-first, in its own commit, and the decision items (D6, D7, D8) need your approval.
- **Types and names** match across tasks: `TestSession` (Tasks 13–15), `serve`/`shell_command` (Tasks 11–12), and `launch_requests`/`reap_apps`/`status_file` (Task 15).
- **Known risks:** the compositor harness (Task 13) is the largest unknown, because it assumes `insert_client` over a socketpair plus a nonblocking client pump behaves deterministically; if it proves flaky, fall back to asserting on `State` directly and keep protocol-error assertions only. The SSH fixture shell relies on `/bin/sh` on the CI runner. The Wayland and SSH harness tests need `memfd`, a pty, and loopback, which ubuntu runners provide but a restrictive sandbox may not.

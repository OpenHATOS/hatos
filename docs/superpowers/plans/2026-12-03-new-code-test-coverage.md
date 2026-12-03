# HATOS New-Code Test Coverage Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give the code merged from `main` after the 2026-12-02 test expansion the same positive, negative and robustness host coverage as the rest of the workspace. This covers journal forwarding (`hatos-init/src/forward.rs`), the collector (`hatos-logd`), RFC 5425 framing and TLS configuration (`hatos-syslog`), the boot clock and shutdown path in PID 1, FFF search (`hatos-fff`), and the graphical Console, Files and Wayland client logic in `hatos-ui`. The tests also confirm or refute the suspected defects listed below.

**Architecture:** Tests live beside the code in `#[cfg(test)] mod tests`, split into `positive` / `negative` / `robustness` (see `docs/testing.md`, "Test classes and conventions"). Code that reaches the host (clock, poweroff, `/etc/hatos/syslog`, `/bin/brush`, the PTY, Slint `App`, Wayland sockets) first gets a small seam that keeps behavior unchanged, in a `refactor:` commit. The tests then drive the seam. No task uses real X.509 material: T1 is rejected, Task 7 is dropped, and TLS handshakes are covered only by `just smoke-forwarding`.

**Tech Stack:** Rust 2024 / 1.100.0, `cargo-nextest`, `cargo llvm-cov nextest`. The dev-dependencies are `tempfile`, `proptest` and `serde_json`. Each one is already in `Cargo.lock`. Each task names the crate that gets it, and the task records the new dependency edge in `Cargo.lock` before it uses `--locked` (see "Lockfile edges" below). `flate2` and `rusqlite` are already production dependencies of `hatos-logd`, and its tests use them to read archives and query the database.

**Spec:** `.superpowers/sdd/new-code/planner-brief.md`, `AGENTS.md`, `docs/testing.md`, and the format of `docs/superpowers/plans/2026-12-02-test-suite-expansion.md`. Revised after `.superpowers/sdd/new-code/plan-review.md`.

## Global Constraints

These constraints are copied verbatim from the brief. They override anything else in this plan.

1. Tests live in `mod positive` / `mod negative` / `mod robustness` inside the module's `#[cfg(test)] mod tests`. Classify strictly: invalid-by-specification input -> `negative`; survival, cleanup and unspecified conditions -> `robustness`; happy path -> `positive`. Test names state scenario and expectation.
2. Every test asserts an observable outcome (value, error, state equal to a snapshot, absence of a side effect). A test that only checks "did not panic" is a defect. Negative tests assert the SPECIFIC diagnostic, status or error with literal expected values written independently of the code under test (never derived by calling the function being tested). Do not replace explicit assertions with a loop that weakens them.
3. Each fixture isolates exactly ONE cause (a fixture must not also fail for a second reason).
4. Hermetic: no real `/dev`, `/run`, framebuffer, input devices, host clock changes, reboot/poweroff, or port 22; no reliance on kernel sysctl values or socket-buffer sizes; no fixed-length sleeps (use handshakes or bounded polling with one shared deadline); loopback port 0 only; temp dirs only; never signal a process the test does not own; liveness checks use `/proc/<pid>` (gone or state `Z` counts as terminated), never `libc::kill`. Anything that could change the host (`seed_clock`, `poweroff`, mounts, syscalls) needs an injected seam so the test cannot reach the real syscall.
5. No new `unsafe`, no new dependencies. A dev-dependency is allowed only if the plan names it and justifies it; `tempfile`, `proptest` (with `failure_persistence: None` and boundary-weighted generators) and `serde_json` are already available where noted in each crate's Cargo.toml.
6. Seams for testability (a pure decision function, an injected clock/syscall/socket) keep production behavior byte-for-byte identical and land in their own `refactor:` commit BEFORE the tests that need them. If a protocol or syscall path cannot be driven from the host, extract a pure function and test it; say which line of glue stays untested.
7. A production defect found by a test gets a failing test shown RED first and its own `fix:` commit. If a plan expectation contradicts current behavior and the behavior is not a defect, the test characterizes current behavior.
8. Regression tests exercise the PRODUCTION path (not a formatter fed a precomputed value) and must fail when the original defect returns.
9. Documentation accompanies code: each task updates README/docs in the same commit when behavior, commands or coverage statements change. `just check` must pass before every commit; use `cargo nextest run --locked -p <crate>` for focused runs.
10. Do not change `sonar-project.properties`, workflows, or the SonarCloud gate. Do not push.
11. TLS/crypto: if `forward.rs`/`hatos-syslog` use TLS, plan how to test it hermetically (loopback listener, test certificates generated at test time with an already-present crate, or an injected transport); if that is impossible without a new dependency, say so and plan the pure parts (framing, backoff, queueing, formatting) instead.

Rules carried over from the previous plan:

- Commit on the current branch (`standards`). Do not create or switch branches or worktrees.
- "No new `unsafe`" means the number of `unsafe` blocks does not grow. A seam may move an existing `unsafe` call into a closure that is written inside the same `unsafe` block of the same `#[expect(unsafe_code)]` function, and the block keeps its `// SAFETY:` comment.
- Literal expectations that come from an external crate (rustls, rustls-pki-types, Slint, clap, the std `ParseIntError` and `AddrParseError` text) are marked **(characterize)**. Run the test once, check that the observed text is the external crate's own message, and write that observed literal into the assertion. Never compute the expected value by calling the code under test.

Rules added by this revision:

- **Commit gate.** Every commit step below runs `just check` and must see it pass before `git commit`. The focused `cargo nextest run --locked -p <crate>` runs are for iteration only.
- **One RED at a time.** A task commits its passing characterization tests first. Each defect regression is then added alone: show it RED with the focused run, write the fix, run `just check` until it is green, and commit test, fix and docs together in one `fix:` commit. No commit contains a failing test, and no two unfixed regressions exist at the same time.
- **Guest checks.** After a production change (a `refactor:` or `fix:` commit), run the guest smoke that exercises that path, and record the actual result in the commit message. If a prerequisite is missing (QEMU, kernel build, journal collector credentials), record which one was unavailable. The mapping is: `hatos-syslog` or `hatos-logd` → `just smoke-forwarding`; `hatos-init` → `just smoke-services` and `just smoke-forwarding`; `hatos-ui` → `just smoke-launcher`; `hatos-fff` → `just smoke-ssh` and `just smoke-launcher`.
- **Lockfile edges.** Tasks 1, 2 and 13 add dev-dependency edges for packages that are already locked. Before the first `--locked` run in such a task, run `cargo check --offline -p <crate> --tests` once without `--locked`. Then check that `git diff Cargo.lock` changes only that package's `dependencies` list, and include `Cargo.lock` in the task's commit.
- **Clock rule.** "No host clock changes" means that no test sets the clock and that no assertion depends on the wall clock. Production code that reads `SystemTime::now` (for example `Journal::record` at `journal.rs:30-36` and `Store::insert` at `store.rs:41-42`) can still run in tests, but the asserted values never depend on it. Where a test asserts a time-dependent decision, the time is injected.
- **PTY rule.** `openpty` opens `/dev/ptmx` and a devpts slave, so it breaks the "no real `/dev`" rule. No host test in this plan opens a PTY. The Console tests drive `Session` through an in-memory I/O seam, and the PTY lifecycle is guest evidence only (`just smoke-launcher`).

## Review Focus

These five input classes are the most likely to cause a problem for a user:

1. **Re-delivered forwarding pages.** `forward::start` resends a page after any error, and logd commits frames even when the connection then fails. Each retry reads the journal again at the same cursor (`forward.rs:40-67`), so the resent page can have more entries at the end or fewer at the start (evicted entries), but each entry keeps its sequence. Deduplication on `(host, sequence)` is the only guard against duplicates, and today it does not apply to HATOS hosts (D1). Tasks 3 and 8.
2. **Hostile or malformed frames from an authenticated peer.** Examples: a length of `0`, a leading `0`, `8193`, EOF inside the length or the body, out-of-range or signed PRI, oversize or empty header fields, unterminated structured data, and non-UTF-8 messages. Tasks 1, 2 and 4.
3. **Retention boundaries and crash recovery.** These are the row-count limit (keep N versus N+1 rows), the 7-day age limit (age exactly at the limit versus one second over), a crash between publishing an archive and deleting its rows, a stale `.archive.partial` file, and pruning by 256 MiB or 30 days. Task 5.
4. **Boot command-line values and shutdown.** These are `hatos.clock_unix=` below 2020, non-numeric values, a leading `+` (accepted by `i64` parsing), negative values (rejected by the epoch check), a malformed `hatos.journal_forward=`, repeated `poweroff`, and requests after shutdown starts. In each case the host clock must not change and the host must not power off. Tasks 9 and 10.
5. **Console terminal input.** These are Ctrl and Shift combinations, application-cursor mode, the 4096-byte input cap, short writes and `WouldBlock` on the terminal, a child that exits (`EIO` or EOF), and session teardown. Tasks 11 and 12.

## Suspected defects the new tests will confirm or refute

Each item to be fixed becomes a RED test first, then a separate `fix:` commit. The controller rulings below decide which items are fixed and which are only characterized.

| # | Where | Observation (code reference) | Exposing test | Ruled behavior |
| --- | --- | --- | --- | --- |
| D1 | `hatos-init/src/forward.rs:37` vs `hatos-logd/src/store.rs:215-225` and `schema.sql:15-16` | The guest hostname is `hatos-{:032x}`, which is 32 lowercase hex digits. logd extracts a `sequenceId` only when the part after `hatos-` is exactly 36 characters, each a hex digit or `-`. It does not check the UUID layout. So `sequence` is always `NULL` for real guests. `UNIQUE(host, sequence)` allows repeated `NULL` values, so a retried page is stored twice. The smoke test checks only `host.startswith('hatos-')`. | `store::positive::a_retried_frame_from_a_boot_hostname_is_stored_once` (Task 3). It inserts the same frame twice with host `hatos_syslog::boot_hostname([0x00, 0x11, …, 0xff])`. Task 3's refactor moves the formatter there, unchanged, and `forward.rs` already calls it. It expects 1 row and `sequence == 7`. It is RED before the fix: 2 rows, sequence `NULL`. | **Fix.** `hatos_syslog::is_boot_hostname(&str) -> bool` accepts exactly `hatos-` plus 32 lowercase hex digits, and `store.rs` uses it. **Compatibility change:** a 36-character hex-and-hyphen suffix is no longer recognized. Frames with that suffix are still stored, but with `sequence NULL`. No HATOS sender produces it. A test pins this, and `docs/services.md` states it. |
| D2 | `hatos-logd/src/store.rs:189-194, 223-225` | `u8::from_str` and `u32::from_str` accept a leading `+`. So `<+14>1` is accepted as PRI 14, and `sequenceId="+7"` is stored as 7. RFC 5424 allows only digits. `sequenceId` (1..=2147483647) also accepts `0` and values above `2147483647`. | D2a (Task 4): `<+14>1` gives the error `invalid RFC 5424 syslog header`, and `sequenceId="+7"` gives a stored row with `sequence IS NULL`. D2b (Task 4): `sequenceId="0"` and `"2147483648"` each give a stored row with `sequence IS NULL`. The endpoints `1` and `2147483647` are stored as given. | **Fix** signs and sequence bounds only. D2 does not add the RFC 5424 rule against a leading zero in a nonzero PRIVAL: `<014>1` is still accepted as PRI 14. A test pins this current tolerance, and the docs state it. |
| D3 | `hatos-logd/src/main.rs:21-53` vs `hatos-init/src/forward.rs:92-98` | `read_frame` returns a read timeout (`WouldBlock`/`TimedOut`) as an error. It does this whether the timeout came between frames or inside a frame. The receive loop inserts the complete frames (lines 35-38), then sends `close_notify` for either timeout kind (lines 39-49). The forwarder treats `close_notify` after its writes as proof that all frames are stored (`forward.rs:94-95`). If logd times out inside a frame, the client marks the whole page delivered, and the partial frame and any later frames are lost. | `main::robustness::a_stall_inside_a_frame_is_not_acknowledged` (Task 6). A scripted reader gives one complete frame, then part of a frame, then a timeout. It expects 1 stored row and no acknowledgement. It is RED before the fix. Timeouts between frames keep their acknowledgement. | **Fix the acknowledgement only.** The ingestion loop records whether the failed read had consumed bytes of a frame. A timeout inside a frame closes without `close_notify`, and the forwarder retries. A timeout between frames still gets `close_notify`, which keeps RFC 5425 §4.4 idle closure. No wire-format change. |
| D4 | `hatos-logd/src/store.rs:41-65` and `main.rs:29-38` | One unparseable frame makes `insert` return `Err` before the transaction commits. This rolls back the whole batch, including the valid frames before it, and `receive` drops the connection without `close_notify`. The HATOS formatter (`forward.rs:102-125`) builds every header field from a validated ASCII unit name (`hatos-service/src/unit.rs:87-93`), a numeric pid, a fixed stream name, an RFC 3339 or nil timestamp, and a generated hostname. Unit validation removes one source of bad headers. It is not proof against arbitrary input. | `store::negative::one_invalid_frame_rejects_its_whole_batch` (Task 2). | **Characterize only.** No fix. |
| D5 | `hatos-ui/src/display.rs:24-31` | Left and right Shift (42, 54) share one `bool`, and so do left and right Ctrl (29, 97). Releasing one key clears the modifier while the other key is still held. | `display::positive::a_modifier_stays_held_until_both_keys_are_released` (Task 14), through `wayland::key_event`. It is RED before the fix. | **Fix.** Track each physical key, and derive `shift = left \|\| right` and `control = left \|\| right`. |
| D6 | `hatos-ui/src/terminal.rs:71-82, 138-142` | The shell runs `setsid()` and takes the PTY as its controlling terminal. `Session::drop` kills and waits for the shell's PID only. Descendants of the shell are not signaled by `drop`. When the session leader exits, Linux sends SIGHUP to the foreground process group of its terminal ([setsid(2)](https://man7.org/linux/man-pages/man2/setsid.2.html)). So whether a background job survives depends on its job group and its SIGHUP disposition, and the code does not decide it. | `terminal::robustness::dropping_a_session_kills_and_reaps_only_its_direct_child` (Task 12), through an injected child handle. | **Characterize only.** The known gap ("descendants of the Console shell can survive a session restart") goes in `docs/testing.md` next to the Console coverage. |

The following are not defects and are not tested:

- `forward::message` with `sequence == 0` underflows at `forward.rs:120`. Journal sequences start at 1, because `Journal::record` increments `latest` before it stores the entry (`journal.rs:23-29`). So this case cannot happen.
- `Journal::page` with `limit == 0` would panic at `journal.rs:60`. It has two production callers: `services.rs:205-209` passes `CONTROL_PAGE_SIZE == 8`, and `forward.rs:41-44` passes 64. Neither caller can pass 0.

## Decisions the implementer cannot make alone

These decisions are closed by the controller rulings below. They are kept here for the record.

- **T1 (TLS fixtures).** No crate in `Cargo.lock` generates certificates; `rcgen` is absent. The rejected option was to commit static, test-only PEM fixtures (a CA, a server certificate for `IP:127.0.0.1`, a client certificate, and an untrusted CA with its own client) generated by a committed script. **Closed: rejected.**
- **D1–D6** as listed in the defects table. **Closed:** D1, D2, D3 and D5 are fixed; D4 and D6 are characterized only.
- **F1 (FFF hermeticity).** It is unknown whether `fff_search::FilePicker` writes caches, frecency data or other state outside `base_path`, or whether it skips hidden or ignored files. This plan does not inspect the external crate. **Closed:** no host test calls into the FFF engine.

## Controller rulings on the decisions above

These bind the implementers and reviewers. Each is reversible and listed for the final report.

- **T1 (TLS fixtures): rejected. Task 7 is dropped.** Committed private keys, even test-only ones, risk SonarCloud security-hotspot and secret-scanner findings that would fail the quality gate. TLS handshakes stay covered by `just smoke-forwarding`. Tasks 1, 6 and 8 cover framing, decision logic and configuration errors without certificates. State this limit in the docs.
- **D1: fix.** Duplicate storage of retried pages is a data defect and is clearly unintended. The test-first RED test uses the production hostname formatter.
- **D2: fix** (digits only; sequence in 1..=2147483647).
- **D3: fix only the acknowledgement:** logd must not send `close_notify` after a read timeout that left a partial frame; complete frames received before it are still committed. No wire-format change. RED test first.
- **D4: characterize only.** No fix.
- **D5: fix** (track each physical Shift/Ctrl key; `shift = left || right`). Low risk, own `fix:` commit.
- **D6: characterize only.** The surviving background jobs are recorded as a known gap in `docs/testing.md`; changing session teardown is out of scope here.
- **F1: no positive search test against the external search crate.** Test only the repository's own wrapper logic in `hatos-fff` and `files.rs`.
- Defects the plan does not list but a test exposes follow the standing rule: RED test, then a separate `fix:` commit, and report it.

## Plan amendments after the second review (binding; they override the task text where they differ)

1. **Collector test wiring (Tasks 2, 3, 6).** `Store::insert_at` (the clock-injected insert) is `pub(super)`, so parent-module tests can call it. Task 6 defines its own complete-frame fixtures locally, each with a distinct valid row (distinct sequence IDs or messages) so deduplication cannot change asserted counts; the `F1` name in Task 6 is a local fixture, not the FFF ruling. Task 6 follows Task 3 when it uses the 32-digit host form. The positive 64-row batching case uses a valid frame stream with an insert/read checkpoint; a case that supplies an invalid header is `negative`.
2. **Shutdown process ownership (Task 10).** No test signals a process group whose numeric ID the fixture no longer owns. Use synthetic states with signalling excluded (the `u32::MAX` and other out-of-range sentinels that `signal_group_with` rejects before the syscall, or an injected signal seam), or keep each real child unreaped until its final group signal, under ONE shared fixture deadline with kill-and-reap cleanup on failure. The status assertion first activates the expected target (`activate(name, true)`), because `Manager::new` starts with an empty target. A shutdown-poweroff error case asserts that completion was recorded before the error is returned, and also the error itself.
3. **Console output ordering (Tasks 11, 12).** `Session::pump` must publish the view (`read_screen`) before attempting the write of pending input, exactly as the current code does at `terminal.rs:121-133`; the refactor preserves that order, keeps the snapshot on a write error, and keeps the immediate flush on accepted input. The optional real-child teardown fixture is bounded by one deadline and cleans up through a fixture-owned guard; otherwise use only the recording child.
4. **D5 placement and API (Task 14).** The regression test lives in `wayland::tests::positive` (the private `key_event` is called there). Keep the public `Modifiers` fields as derived values (`shift = left || right`, `control = left || right`) so `hatos-ui/src/main.rs` and the existing Wayland tests keep working; if a field becomes a method, update every caller and list the files.
5. **Smoke evidence scope (Tasks 8, 12, 15).** Task 15 lists as known gaps: the collector's 60-second periodic maintenance firing, and PTY session drop/reap in the Console. It credits `just smoke-forwarding` only for startup, valid delivery and initial-connection recovery, and the launcher smoke only for Console startup and I/O. The D3 row uses the same qualification as Task 6: the host test pins the decision, and guest page loss is inferred. Task 15 Step 4 verifies the commands the work changed and inspects the rest against their recipes; it does NOT execute `sudo dnf install`, `just gui` (replaces the running VM), or `just journal-install`.
6. **Commit staging and docs (Tasks 3, 4).** Task 3's seam lands in the `refactor:` commit first and the dependent tests after it. Task 4's D2a and D2b fix commits also update `docs/testing.md` (regression coverage notes) in the same commit as the code change.
7. **Task 13 sizing.** Task 13 is executed as two commits in one task: Part A, the Files decisions (`files.rs` worker refactor and its tests); Part B, the `hatos-fff` wrapper and CLI tests. Part B captures the child's stdout and stderr through pipes (never `Stdio::null()`, which opens `/dev/null`), under one deadline with a cleanup guard.

## Task map

| Phase | Tasks | Needs production change? |
| --- | --- | --- |
| A. Data path (loss and duplication) | 1 syslog framing and config; 2 logd parse and insert characterization (D4); 3 shared boot hostname (D1); 4 numeric header fields (D2); 5 logd retention and archives; 6 logd receive loop and arguments (D3) | Seams in 2, 3, 5 and 6. Fixes in 3, 4 and 6. |
| B. PID 1 | 8 forward formatting and delivery decisions; 9 clock, poweroff and boot options; 10 manager shutdown requests and lifecycle | Seams in 8 and 9 |
| C. TLS loopback | 7: **dropped** by ruling T1 | None |
| D. UI and search | 11 terminal key, queue and screen decisions; 12 terminal session I/O and teardown (D6); 13 Files and FFF; 14 Wayland and display logic (D5) | Seams in 11–14. Fix in 14. |
| E. Wrap-up | 15 coverage table, known gaps, README | Docs only |

Dependencies: Task 2 depends on Task 1 (the `hatos-syslog` dev-dependencies and framing tests come first). Task 3 depends on Task 2 (it changes the fixture host `H` and the D1 test lives in `store.rs`). Task 4 depends on Task 3 (its fixtures use the 32-digit host). Tasks 5 and 6 depend on Task 2's `insert_at` seam. Task 8 uses `hatos_syslog::boot_hostname` from Task 3. Task 12 depends on Task 11. Task 15 runs last. No live task depends on Task 7. Tasks 9–14 are otherwise independent.

---

### Task 1: `hatos-syslog` framing and configuration errors

**Files:**
- Modify: `crates/hatos-syslog/Cargo.toml` (`[dev-dependencies] proptest = "1"`, `tempfile = "3"`. Both are already in `Cargo.lock`. proptest drives the framing properties, and tempfile holds the credential placeholders.)
- Modify: `Cargo.lock` (the new dev-dependency edges only)
- Modify: `crates/hatos-syslog/src/lib.rs`. Move the existing `framing_counts_bytes_and_rejects_bad_lengths` test into the class modules (keep its assertions and split them by class).
- Modify: `docs/testing.md`

**Interfaces:**
- Consumes: `write_frame(&mut impl Write, &str) -> io::Result<()>`, `read_frame(&mut impl Read) -> io::Result<Option<Vec<u8>>>`, `client_config(&Path) -> io::Result<ClientConfig>`, `server_config(&Path) -> io::Result<ServerConfig>`, private `roots(&Path) -> io::Result<RootCertStore>`, private `MAX_FRAME = 8192`
- Produces: none (no seam needed)

The credential fixtures need no real key material. A placeholder is a PEM block with the tag `CERTIFICATE` or `PRIVATE KEY` around arbitrary base64. `identity` (lines 19-27) only decodes PEM, so placeholders pass it, but they are not valid identities. Each config test changes one file from the "placeholder layout": `client.pem`, `client.key`, `server.pem`, `server.key` and `ca.pem`, all placeholders.

- [ ] **Step 1: Lockfile edges.** Run `cargo check --offline -p hatos-syslog --tests`, then check `git diff Cargo.lock` (see "Lockfile edges").
- [ ] **Step 2: Write the tests**
  - `positive::frames_round_trip_in_order`: `"é\nlog"` (6 bytes) then `"next"`. The wire bytes equal `b"6 \xc3\xa9\nlog4 next"`, and `read_frame` returns both frames and then `None`.
  - `positive::a_frame_of_exactly_8192_bytes_is_accepted_both_ways`: the wire starts with `b"8192 "`, and the frame read back equals the input.
  - `negative::write_frame_rejects_empty_and_oversize_messages`: `""` and 8193 bytes each give `InvalidData` with `"invalid syslog frame length"`, and nothing is written (the output `Vec` stays empty).
  - `negative::read_frame_rejects_bad_length_prefixes`, one assertion per row:
    - `b"0 "` gives `"invalid syslog frame length"`;
    - `b"01 a"` gives `"invalid syslog frame length"`;
    - `b"8193 "` gives `"syslog frame too large"`;
    - `b"99999999999999999999 "` gives `"syslog frame too large"`;
    - `b"x "` gives `"invalid syslog frame length"`;
    - `b" 1 a"` gives `"invalid syslog frame length"`;
    - `b"12"` (EOF inside the length) gives `"invalid syslog frame length"`;
    - `b"3 ab"` (EOF inside the body) gives `ErrorKind::UnexpectedEof`.
  - `negative::configs_fail_when_the_role_certificate_is_missing`: an empty temp directory makes `client_config` and `server_config` each fail with exactly `"I/O error: No such file or directory (os error 2)"` **(characterize: rustls-pki-types prints the file-open error without the path)**. This case fails at the first file lookup.
  - `negative::configs_fail_when_the_role_key_is_missing`: the placeholder layout without `client.key` (for `client_config`) or without `server.key` (for `server_config`) gives the same literal. This case fails at the key lookup only.
  - `negative::roots_rejects_an_empty_trust_store`: `roots` on a directory with an empty `ca.pem` gives exactly `"empty syslog trust store"`.
  - `negative::roots_rejects_a_certificate_that_is_not_der`: `ca.pem` holds a `CERTIFICATE` block of non-DER bytes. The webpki parse error is reported **(characterize)**.
  - `negative::configs_check_the_trust_store_before_the_identity`: the placeholder layout with an empty `ca.pem`. Both configs fail with exactly `"empty syslog trust store"`. This documents the builder order: `identity` only decodes PEM, and `roots` runs (line 52 for the client, line 64 for the server) before rustls validates the identity. The two config tests use the same role placeholders.
  - `robustness::any_nonempty_message_up_to_8192_bytes_round_trips` (proptest, `failure_persistence: None`). The generator has a UTF-8 **byte** budget: it draws a byte length weighted to 1, 2, 8191 and 8192 (plus uniform 1..=8192) and builds a string of exactly that many bytes from a mix of 1-, 2-, 3- and 4-byte characters, with ASCII padding at the end. Every message is nonempty and at most 8192 bytes.
  - `robustness::read_frame_on_arbitrary_bytes_returns_a_frame_none_or_a_named_error` (proptest, `failure_persistence: None`, over `Vec<u8>` of 0..=8300 bytes, half of them starting with a valid decimal prefix). The result is one of: `Ok(Some(bytes))` with `bytes.len() <= 8192`; `Ok(None)` only for empty input; `InvalidData` with exactly `"invalid syslog frame length"` or `"syslog frame too large"`; or `ErrorKind::UnexpectedEof`.
- [ ] **Step 3: Run** `cargo nextest run --locked -p hatos-syslog` and expect PASS.
- [ ] **Step 4: Docs.** In `docs/testing.md`, add a sentence on syslog framing and configuration-error tests (no certificate material; handshakes are covered by `just smoke-forwarding` only), and add the crate to the focused-run list.
- [ ] **Step 5: Commit.** Run `just check`, then commit `test(syslog): framing boundaries, round-trip properties, credential errors` with `Cargo.lock`, `Cargo.toml`, `lib.rs` and `docs/testing.md`.

### Task 2: `hatos-logd` frame parsing and insertion characterization (D4)

**Files:**
- Modify: `crates/hatos-logd/Cargo.toml` (`[dev-dependencies] tempfile = "3"` for state directories, `proptest = "1"` for parser properties). Both are already locked.
- Modify: `Cargo.lock` (the new dev-dependency edges only)
- Modify: `crates/hatos-logd/src/store.rs`
- Modify: `docs/testing.md`

**Interfaces:**
- Seam (`refactor:` commit): `fn insert_at(&mut self, frames: &[Vec<u8>], received: i64) -> Result<()>`. `pub fn insert` becomes `self.insert_at(frames, now())`, so production still reads the clock once for each inserted batch.
- Tests may call the private `parse(&[u8]) -> io::Result<ParsedFrame>` and `split_data(&str) -> Option<(&str, &str)>` directly. `ParsedFrame` has no structured-data field, so structured-data bytes are asserted through `split_data`. Tests may query `recent.sqlite3` with `rusqlite` to read rows.

The fixture frame `F(host, seq)` is:

```
<14>1 2023-11-14T22:13:20.000Z {host} sshd.service 42 stdout [meta sequenceId="{seq}"] \u{feff}hello
```

The fixture host `H` is `hatos-00112233-4455-6677-8899-aabbccddeeff`. This is the 36-character form that the collector recognizes before D1. Task 3 changes `H` in the same commit that changes recognition. Every test that depends on deduplication uses a host that the collector recognizes at that stage.

- [ ] **Step 1: Lockfile edges.** Run `cargo check --offline -p hatos-logd --tests`, then check `git diff Cargo.lock`.
- [ ] **Step 2: `refactor(logd): inject receive time into Store::insert`.** Run `just check`, run `just smoke-forwarding` (record the result or the missing prerequisite), then commit with `Cargo.toml` and `Cargo.lock`.
- [ ] **Step 3: Write the tests** (all pass on current behavior)
  - `positive::open_creates_schema_and_archive_directory`: `archives/` exists, and `sqlite_master` lists `logs`, `logs_fts` and `archive_queue`. Reopening the same directory keeps a previously inserted row.
  - `positive::insert_stores_each_header_field`: `F(H, 7)` with `received = 1_700_000_000` gives the row `(received_at 1700000000, timestamp "2023-11-14T22:13:20.000Z", host H, unit "sshd.service", pid "42", kind "stdout", message "hello", sequence 7)`. The BOM is stripped from `message`, and `raw` equals the frame bytes exactly.
  - `positive::messages_are_full_text_searchable`: `SELECT rowid FROM logs_fts WHERE logs_fts MATCH 'hello'` returns the inserted id.
  - `positive::nil_structured_data_and_message_forms_parse`: `… stdout -` gives message `""`; `… stdout - text` gives `"text"`.
  - `positive::split_data_returns_the_structured_data_bytes`, one assertion per row on `split_data`:
    - `[a x="\]"][b] tail` gives `("[a x=\"\\]\"][b]", "tail")` (an escaped `]`, valid by RFC 5424 §6.3.3);
    - `[a x="\""] tail` gives `("[a x=\"\\\"\"]", "tail")` (an escaped quote stays in one element);
    - `[meta sequenceId="7"]` gives `("[meta sequenceId=\"7\"]", "")`.
  - `positive::a_duplicate_host_and_sequence_is_ignored`: `F(H, 7)` inserted twice gives 1 row.
  - `positive::maximum_field_lengths_are_accepted`: a timestamp of 32 characters, a host of 255, a unit of 48, a pid of 128, a kind of 32, and PRI `<191>1` and `<0>1`. Each frame is stored. A 32-character timestamp of arbitrary graphic characters shows only the parser's length check, not timestamp validation.
  - `negative::malformed_headers_are_rejected`. Each row is a frame that differs from a valid one in exactly one field, and each gives `ErrorKind::InvalidData` with `"invalid RFC 5424 syslog header"`:
    - PRI `<192>1`, a missing `<`, version `<14>2`, and `<14>10`;
    - an empty field (two spaces);
    - a timestamp of 33 characters, a host of 256, a unit of 49, a pid of 129, and a kind of 33;
    - a header field containing `\t` or byte `0x7f`;
    - a missing structured-data field;
    - unterminated structured data `[meta`;
    - structured data not followed by a space (`[a]x`);
    - structured data not starting with `[` or `-` (`meta`).
  - `negative::one_invalid_frame_rejects_its_whole_batch` (D4, characterize): `insert_at(&[F(H,1), b"garbage".to_vec()], 0)` gives an error that downcasts to `io::Error` with kind `InvalidData` and text `"invalid RFC 5424 syslog header"`. After it, `SELECT count(*) FROM logs` is 0 and `SELECT count(*) FROM logs_fts` is 0.
  - `robustness::a_bare_bracket_inside_a_quoted_value_is_tolerated` (current tolerance, not RFC-valid): `split_data` on `[a x="]"][b] tail` gives `("[a x=\"]\"][b]", "tail")`.
  - `robustness::frames_from_other_hosts_are_never_deduplicated`: `F("collector", 7)` twice gives 2 rows, both with `sequence IS NULL`.
  - `robustness::non_utf8_messages_are_stored_lossily_with_exact_raw_bytes`: the message bytes `b"bad\xff"` give message `"bad\u{fffd}"`, and `raw` keeps `0xff`.
  - `robustness::arbitrary_frames_parse_or_fail_with_the_header_error` (proptest, `failure_persistence: None`, `Vec<u8>` of 0..=9000 bytes, half of them starting with a valid header prefix): the result is `Ok`, or `Err` with kind `InvalidData` and exactly `"invalid RFC 5424 syslog header"`.
- [ ] **Step 4: Run** `cargo nextest run --locked -p hatos-logd` and expect PASS.
- [ ] **Step 5: Docs.** Add a `docs/testing.md` sentence on collector parsing, field limits, deduplication within one host and batch atomicity (D4 characterized).
- [ ] **Step 6: Commit.** Run `just check`, then commit `test(logd): RFC 5424 parsing, field limits, deduplication, batch atomicity` with `docs/testing.md`.

### Task 3: Shared boot hostname for forwarder and collector (D1)

**Files:**
- Modify: `crates/hatos-syslog/src/lib.rs`, `crates/hatos-init/src/forward.rs`, `crates/hatos-logd/src/store.rs`
- Modify: `docs/services.md` (forwarding section), `docs/testing.md`

**Interfaces:**
- Refactor produces `pub fn boot_hostname(id: [u8; 16]) -> String` in `hatos-syslog`, whose body is the expression from `forward.rs:37` without change (`format!("hatos-{:032x}", u128::from_be_bytes(id))`). `forward.rs:37` calls it.
- Fix produces `pub fn is_boot_hostname(host: &str) -> bool` in `hatos-syslog`, and `store.rs:215-222` uses it in place of the inline check.

- [ ] **Step 1: `refactor(syslog): move the boot hostname format into hatos-syslog`.** Add `boot_hostname`, call it at `forward.rs:37`, and add `syslog::positive::boot_hostname_is_hatos_and_32_lowercase_hex_digits`: `boot_hostname([0x00,0x11,0x22,0x33,0x44,0x55,0x66,0x77,0x88,0x99,0xaa,0xbb,0xcc,0xdd,0xee,0xff]) == "hatos-00112233445566778899aabbccddeeff"`, and `boot_hostname([0; 16]) == "hatos-00000000000000000000000000000000"`. Run `just check`, run `just smoke-forwarding`, then commit.
- [ ] **Step 2: RED.** Add `store::positive::a_retried_frame_from_a_boot_hostname_is_stored_once`. The host is `hatos_syslog::boot_hostname([0x00, 0x11, …, 0xff])`, the frame is `F(host, 7)` inserted twice with `insert_at`, and the test expects 1 row with `sequence == 7`. Run `cargo nextest run --locked -p hatos-logd` and record the failure (2 rows, `sequence NULL`).
- [ ] **Step 3: Fix.** Add `is_boot_hostname` and use it in `store.rs`. Add these tests:
  - `syslog::positive::is_boot_hostname_accepts_the_generated_form`: `"hatos-00112233445566778899aabbccddeeff"` is `true`.
  - `syslog::negative::is_boot_hostname_rejects_other_forms`, one assertion per row, each `false`: a 31- and a 33-digit suffix, an uppercase hex digit, the 36-character UUID form, a missing `hatos-` prefix, and `"hatos-"` alone.
  - `store::negative::the_uuid_form_is_no_longer_deduplicated` (compatibility pin): `F("hatos-00112233-4455-6677-8899-aabbccddeeff", 7)` inserted twice gives 2 rows, both with `sequence IS NULL`.
  - Change the fixture host `H` in `store.rs` to `hatos-00112233445566778899aabbccddeeff`.
- [ ] **Step 4: Docs.** In `docs/services.md`, describe the boot hostname format, deduplication on `(host, sequenceId)`, the fact that a retried page is read again at the same cursor, and the compatibility change (a 36-character suffix is stored without a sequence). In `docs/testing.md`, note that the deduplication test uses the production formatter.
- [ ] **Step 5: Commit.** Run `just check`, run `just smoke-forwarding` (record the result), then commit `fix(syslog): share the boot hostname format between forwarder and collector` with the tests and docs.

### Task 4: Digits-only numeric header fields (D2)

**Files:**
- Modify: `crates/hatos-logd/src/store.rs`, `docs/services.md`, `docs/testing.md`

Every fixture in this task uses the 32-digit host `H` from Task 3, so the collector recognizes the host. Each invalid sequence fixture changes only the `sequenceId` value. As an oracle, the same fixture with `sequenceId="7"` is stored with `sequence == 7`.

- [ ] **Step 1: Characterization.** Add `positive::sequence_endpoints_are_stored_as_given` (`"1"` gives 1, `"2147483647"` gives 2147483647) and `robustness::a_leading_zero_in_pri_is_tolerated` (`<014>1` is stored; RFC 5424 §6.2.1 forbids it, and D2 does not change it). Run `just check`, then commit `test(logd): pin sequenceId endpoints and leading-zero PRI tolerance` with a `docs/testing.md` line.
- [ ] **Step 2: D2a RED.** Add `negative::signed_numeric_fields_are_rejected`: `<+14>1` gives `InvalidData` with exactly `"invalid RFC 5424 syslog header"`, and `sequenceId="+7"` is stored with `sequence IS NULL`. Run the focused test and record the failure.
- [ ] **Step 3: D2a fix.** Accept only ASCII digits in PRI and `sequenceId` before parsing. Run `just check`, run `just smoke-forwarding`, update `docs/services.md` (accepted PRI and sequenceId forms), and commit `fix(logd): accept digits only in PRI and sequenceId`.
- [ ] **Step 4: D2b RED.** Add `negative::sequence_ids_outside_the_rfc_range_are_not_used`: `sequenceId="0"` and `"2147483648"` are each stored with `sequence IS NULL`. Run it and record the failure.
- [ ] **Step 5: D2b fix.** Accept a sequence only in 1..=2147483647. Run `just check`, run `just smoke-forwarding`, update `docs/services.md`, and commit `fix(logd): use sequenceId only in 1..=2147483647`.

### Task 5: `hatos-logd` retention, archives and pruning

**Files:**
- Modify: `crates/hatos-logd/src/store.rs`, `docs/testing.md`

**Interfaces:**
- Seam (`refactor:` commit). The module constants become the fields of `Retention::DEFAULT`, and the clock becomes a parameter. Each clock read stays in the same place as today: `archive_range` reads it each time it selects new rows (line 103), and `prune_archives` reads it after it collects and sorts the archive metadata (line 172).
  ```rust
  struct Retention { recent_seconds: i64, recent_rows: i64, batch_rows: i64, passes: usize,
                     archive_age: Duration, archive_bytes: u64 }
  impl Retention { const DEFAULT: Self = /* 7*86_400, 50_000, 2000, 8, ARCHIVE_AGE, ARCHIVE_BYTES */; }
  fn unix_seconds(time: SystemTime) -> i64            // body of today's now(); now() = unix_seconds(SystemTime::now())
  pub fn maintain(&mut self) -> Result<()>            // = self.maintain_with(&Retention::DEFAULT, &SystemTime::now)
  fn maintain_with(&mut self, retention: &Retention, clock: &dyn Fn() -> SystemTime) -> Result<()>
  fn archive_range(&self, retention: &Retention, clock: &dyn Fn() -> SystemTime) -> Result<Option<(i64, i64)>>   // SQL: LIMIT ?3
  fn prune_archives(&self, retention: &Retention, clock: &dyn Fn() -> SystemTime) -> Result<()>
  ```
  Production output and clock-read order are unchanged.

Every fixture row is inserted with `insert_at` at an explicit time. Every archive file used in an age check gets an explicit mtime through `File::set_modified`. Each test makes one limit binding and sets the others so they cannot apply: `recent_seconds: i64::MAX / 2` and `recent_rows: 1_000_000` when nonbinding, `archive_age: 36_500 days` and `archive_bytes: u64::MAX` when nonbinding.

- [ ] **Step 1: `refactor(logd): parameterize retention limits and inject the maintenance clock`.** Run `just check`, run `just smoke-forwarding`, then commit.
- [ ] **Step 2: Write the tests.** Helpers: `rows(store) -> Vec<i64>` returns the ids in `logs`, and `members(path) -> Vec<i64>` decodes an archive with `flate2::read::GzDecoder` and `serde_json` and returns its `id` values. The clock is a closure that returns a fixed `UNIX_EPOCH + n s`.
  - `positive::default_retention_matches_documented_limits`: `Retention::DEFAULT` equals `{604800, 50000, 2000, 8, 2_592_000 s, 268_435_456}`.
  - `positive::rows_beyond_the_row_limit_are_archived_oldest_first` (row limit binding): `recent_rows: 3`. Four frames received at the clock time give one archive, `logs-0000000000000001-0000000000000001.jsonl.gz`, with `members == [1]`, and `rows == [2, 3, 4]`. With exactly 3 frames, there is no archive and all three rows remain.
  - `positive::rows_older_than_the_age_limit_are_archived` (age limit binding): `recent_seconds: 100`, clock `UNIX_EPOCH + 10_000 s`. A row received at `9_899` is archived. A row received at `9_900`, which is exactly at the limit, is kept, because the comparison is strict `<`.
  - `positive::archive_lines_hold_every_column`: each JSON line has exactly the keys `id, received_at, timestamp, host, unit, pid, kind, message, wire_hex` with the inserted values. `wire_hex`, decoded by a small hex decoder written in the test, equals the raw frame.
  - `positive::archiving_removes_rows_from_full_text_search`: after archiving, an FTS `MATCH 'hello'` returns no rows.
  - `positive::excess_archive_bytes_are_pruned_oldest_first` (byte limit binding, age nonbinding): three `logs-…` files of 100 MiB, made sparse with `File::set_len`, with mtimes 3, 2 and 1 hours before the clock. The oldest is removed (300 MiB > 256 MiB), and the other two are kept.
  - `positive::archives_older_than_the_age_limit_are_pruned` (age limit binding, bytes nonbinding): 1-byte files with mtimes 31 days and 29 days before the clock. The 31-day file is removed, and the 29-day file is kept.
  - `negative::open_fails_when_the_state_path_is_a_file`: the error is `ErrorKind::AlreadyExists` or `NotADirectory` from `create_dir_all` **(characterize)**.
  - `robustness::a_pending_queue_is_resumed_with_the_same_rows_and_name` (crash after the queue is persisted): rows 1 to 5 inserted with nonbinding limits, and `archive_queue` filled through SQL with ids 1 and 3 only. After `maintain_with`, the archive is `logs-0000000000000001-0000000000000003.jsonl.gz`, `members == [1, 3]`, the queue is empty, and `rows == [2, 4, 5]`. A reconstruction by id range would include row 2 and fail this test.
  - `robustness::an_already_published_archive_is_not_rewritten` (crash after rename, before delete): rows 1 and 2, a queue for ids 1 and 2, and a real gzip file at `logs-0000000000000001-0000000000000002.jsonl.gz` whose lines have ids 1 and 2 and the marker message `"published"`. After maintenance, the file bytes are unchanged, `members == [1, 2]`, and the rows and queue are gone.
  - `robustness::a_stale_partial_file_is_overwritten_not_published`: a pre-existing `.archive.partial` containing `b"junk"` is replaced. The published archive decompresses to the expected lines, and no `.archive.partial` remains.
  - `robustness::each_maintenance_call_archives_at_most_passes_times_batch_rows`: `batch_rows: 2, passes: 3, recent_rows: 0`. Ten rows leave `rows == [7, 8, 9, 10]` after one call and no rows after the second call.
  - `robustness::prune_ignores_foreign_names_directories_and_future_mtimes`: `notes.txt`, a directory `logs-x.jsonl.gz/`, and a `logs-…` file with an mtime 1 day after the clock are all still present after pruning with `archive_age: 1 s`.
- [ ] **Step 3: Run** `cargo nextest run --locked -p hatos-logd` and expect PASS. A failure here is a new defect: add it to the table and use the RED-then-`fix:` sequence.
- [ ] **Step 4: Docs.** Add a `docs/testing.md` sentence for collector retention, archive and crash-recovery tests with an injected clock. `docs/services.md` needs no change unless a limit changed.
- [ ] **Step 5: Commit.** Run `just check`, then commit `test(logd): retention boundaries, archive format, crash recovery, pruning`.

### Task 6: `hatos-logd` receive loop and arguments (D3)

**Files:**
- Modify: `crates/hatos-logd/src/main.rs`, `docs/services.md`, `docs/testing.md`

**Interfaces:**
- Seam (`refactor:` commit):
  ```rust
  fn parse_args(args: &[OsString]) -> Result<(PathBuf, PathBuf, u16)>     // run() calls it (today main.rs:57-68)
  struct Received { read: io::Result<()>, partial: bool }  // partial: the failed read had consumed bytes of a frame
  /// Outer Err: store failure (connection dropped without close_notify).
  fn receive_frames(input: &mut impl Read, insert: impl FnMut(&[Vec<u8>]) -> Result<()>) -> Result<Received>
  fn acknowledges(received: &Received) -> bool
  ```
  `receive_frames` is the real ingestion loop. It wraps `input` in a small counting reader that records the bytes consumed since the last complete frame, so it can set `partial`. It keeps the batch of 64 and the tail insert before it returns. `receive` passes `|batch| store.lock().expect("store available").insert(batch)`, so production still samples the time once for each inserted batch. Tests pass `|batch| store.insert_at(batch, 1_700_000_000)`. In the refactor, `acknowledges` returns what the code does today: `true` for `Ok` and for `WouldBlock`/`TimedOut` whatever `partial` is, and `false` otherwise. `receive` keeps the timeouts, `StreamOwned`, `send_close_notify` and `flush` around these functions. Untested glue: the accept loop, the TLS construction, the maintenance timer and the 25 ms accept sleep in `run()` (`main.rs:56-104`), and the TLS stream setup in `receive` (`main.rs:21-24`).

The `Read` fixtures are a byte slice, and a scripted reader that returns given chunks and then a given `io::Error`.

- [ ] **Step 1: `refactor(logd): separate frame ingestion and acknowledgement from TLS`.** Run `just check`, run `just smoke-forwarding`, then commit.
- [ ] **Step 2: Write the characterization tests** (all pass on current behavior)
  - `positive::parse_args_defaults_the_port_to_6514`: `["t", "s"]` gives port 6514, and `["t", "s", "0"]` gives port 0.
  - `positive::frames_until_clean_eof_are_committed_and_acknowledged`: 3 frames and then EOF give 3 rows and `acknowledges == true`.
  - `positive::batches_commit_every_64_frames_before_the_terminal_read`: 64 valid frames, then a 65th frame with valid framing and an invalid RFC 5424 header, then EOF. The result is an outer `Err`, 64 rows are visible, and the call never reaches the acknowledgement. If inserts were deferred to the end of the stream, no row would be visible.
  - `negative::parse_args_rejects_usage_errors`: `[]`, `["t"]` and `["t","s","1","x"]` each give `"usage: hatos-logd TLS_DIRECTORY STATE_DIRECTORY [PORT]"`. `"65536"` and `"abc"` give the std `ParseIntError` texts `"number too large to fit in target type"` and `"invalid digit found in string"` **(characterize)**.
  - `negative::a_framing_error_commits_earlier_frames_and_is_not_acknowledged`: one valid frame, then `b"0 "`, gives 1 row, `read` is `Err` with `"invalid syslog frame length"`, and `acknowledges == false`.
  - `negative::a_store_rejection_drops_the_connection_without_acknowledgement`: one frame with an invalid header gives an outer error that downcasts to `io::Error` with kind `InvalidData` and text `"invalid RFC 5424 syslog header"`, and 0 rows.
  - `robustness::a_reset_after_complete_frames_commits_the_tail`: 65 valid frames, then `ConnectionReset`, give 65 rows and `acknowledges == false`.
  - `robustness::a_timeout_between_frames_is_acknowledged`: for each of `WouldBlock` and `TimedOut`, one complete frame and then the timeout give 1 row, `partial == false`, and `acknowledges == true`.
  - `robustness::other_read_errors_are_not_acknowledged`: `ConnectionReset` and `UnexpectedEof` after zero bytes each give `acknowledges == false`.
- [ ] **Step 3: Commit.** Run `just check`, then commit `test(logd): argument parsing, batch ingestion and acknowledgement decisions` with a `docs/testing.md` sentence.
- [ ] **Step 4: D3 RED.** Add `robustness::a_stall_inside_a_frame_is_not_acknowledged`, with one row per case, for both `WouldBlock` and `TimedOut`:
  - a stall inside the length prefix (`F1` then `b"12"` then the timeout);
  - a stall inside the body (`F1` then `b"30 abc"` then the timeout).

  Each case gives 1 row, `partial == true`, and `acknowledges == false`. Run it and record the failure (`acknowledges == true` today).
- [ ] **Step 5: D3 fix.** `acknowledges` returns `true` for `Ok` and for a timeout with `partial == false`, and `false` otherwise. Run `just check`, run `just smoke-forwarding` (record the result; it covers the ordinary TLS flow, not a stall). Update `docs/services.md`: a timeout between frames is an RFC 5425 §4.4 idle closure and is acknowledged; a timeout inside a frame closes without `close_notify`, so the forwarder resends the page, and D1 deduplication drops the frames already stored. In `docs/testing.md`, state that the host test shows the receiver's decision, and that the loss of a page under the shipped timeouts (client 2 s, server 5 s) is an inference that no test shows. Commit `fix(logd): acknowledge only a clean end of stream or an idle timeout`.

### Task 7: TLS loopback for forwarder and collector (DROPPED by ruling T1; do not execute)

> Dropped: committed key material is rejected. Nothing in this task is to be implemented, and no live task depends on it. TLS handshakes, mutual authentication and graceful delivery are covered only by `just smoke-forwarding`.

### Task 8: `hatos-init` journal forwarding (`forward.rs`)

**Files:**
- Modify: `crates/hatos-init/src/forward.rs`, `docs/testing.md`

**Interfaces:**
- Consumes: private `message(&JournalEntry, &str) -> String`, `hatos_syslog::{boot_hostname, write_frame}` (Task 3).
- Seam (`refactor:` commit):
  ```rust
  enum Step { Idle, Delivered { cursor: u64, expired: bool }, Failed(io::Error) }
  /// One loop pass: an empty page sends nothing; the cursor advances only after a successful send.
  fn step(cursor: u64, page: &JournalPage, send: impl FnOnce(&[JournalEntry]) -> io::Result<()>) -> Step
  fn wait_delivered(progress: &AtomicU64, sequence: u64, deadline: Instant,
                    now: impl FnMut() -> Instant, pause: impl FnMut()) -> bool
  pub fn flush(progress: &AtomicU64, sequence: u64)
      // = if !wait_delivered(progress, sequence, Instant::now() + 8 s, Instant::now,
      //                      || thread::sleep(50 ms)) { eprintln!(same text) }
  ```
  The thread body in `start` calls `step`. It sleeps 200 ms on `Idle`. On `Delivered` it prints the same messages, then stores the cursor and the progress, in the same order as today. On `Failed` it prints the same message and sleeps. Untested glue: the thread spawn, the random ID, the 200 ms and 1 s sleeps, the `/etc/hatos/syslog` path (lines 24-72), and `send` (lines 74-100), which is covered by `just smoke-forwarding` only.

The test fixtures never set the clock, and no assertion depends on the wall clock. Pages for the `step` tests are synthetic `JournalPage` values, except where a test says it uses a real `Journal`.

- [ ] **Step 1: `refactor(init): extract the forwarding step and the shutdown wait`.** Run `just check`, run `just smoke-services` and `just smoke-forwarding`, then commit.
- [ ] **Step 2: Write the tests.** The fixture entry `E` is `{sequence 7, unix_ms 1_700_000_000_000, unit "sshd.service", pid 42, stream "stdout", message "hello", truncated false}`, and the hostname is `hatos-00112233445566778899aabbccddeeff`.
  - `positive::message_formats_an_rfc5424_frame`: `message(&E, host) == "<14>1 2023-11-14T22:13:20.000Z hatos-00112233445566778899aabbccddeeff sshd.service 42 stdout [meta sequenceId=\"7\"] \u{feff}hello"`.
  - `positive::stderr_is_priority_11_and_truncation_is_marked`: the output starts with `<11>1 ` and ends with `hello [truncated]`.
  - `positive::the_first_timestamp_in_2020_is_formatted`: `unix_ms 1_577_836_800_000` gives `2020-01-01T00:00:00.000Z`.
  - `positive::a_48_byte_unit_is_used_whole`: a 48-byte unit is the app name and there is no prefix. A 49-byte ASCII unit gives the first 48 bytes as the app name and the message prefix `"<full unit>: "`.
  - `positive::a_successful_send_advances_to_the_page_cursor`: `step(0, page{entries seq 1..=3, cursor 3, skipped false}, ok)` gives `Delivered { cursor: 3, expired: false }`, and `send` received the three entries.
  - `negative::pre_2020_and_unrepresentable_times_use_the_nil_timestamp`: `unix_ms` values `0`, `1_577_836_799_999` and `u64::MAX` each give the field `-`.
  - `negative::a_failed_send_keeps_the_cursor`: `send` returns `io::Error::other("down")`, which gives `Failed` with that message. The caller's cursor is not changed (`step` returns no cursor).
  - `robustness::an_empty_page_sends_nothing`: `step(4, page{no entries, cursor 4}, send)` gives `Idle`, and `send` is never called.
  - `robustness::expired_history_is_reported_after_a_successful_send`: `step(0, first entry seq 5, ok)` gives `expired == true`, and `step(10, skipped true, ok)` gives `expired == true`.
  - `robustness::a_real_journal_page_with_evicted_entries_reports_expired_history`: a `Journal` with `4096 + 3` records, read with `page(0, None, 64)`, gives `entries[0].sequence == 4` and `step(0, &page, ok)` gives `Delivered { cursor: 67, expired: true }`.
  - `robustness::sequence_ids_stay_within_the_rfc_range`: sequences `2_147_483_647`, `2_147_483_648` and `u64::MAX` give `sequenceId="2147483647"`, `"1"` and `"3"`. The last value is hand-computed: 2^64 − 2 ≡ 2 (mod 2^31 − 1).
  - `robustness::a_unit_is_cut_on_the_char_boundary_before_byte_48`: the unit is 47 × `"a"`, then `"é"` (bytes 47 and 48), then `"x"`, which is 50 bytes. The app name is 47 × `"a"`, and the message starts with `"\u{feff}"`, then the full unit, then `": hello"`. Without the boundary check, the slice at byte 48 would panic.
  - `robustness::the_largest_journal_entry_still_fits_one_frame`: a 96-character unit and a 1024-byte line of `0xff` lossily decoded to 1024 × U+FFFD, with `truncated` set and the `boot_hostname` host. `message(..).len()` is at most 8192, and `write_frame` returns `Ok`. Limit: this does not show that logd ingests the frame. That path is covered only by `just smoke-forwarding`, with ordinary entries.
  - `robustness::wait_delivered_returns_at_once_when_already_delivered`: `progress = 9`, `sequence = 9` gives `true`, and `pause` is never called.
  - `robustness::wait_delivered_sees_progress_made_between_polls`: `progress = 0`, `sequence = 3`, and `pause` adds 1 to `progress`. The result is `true` after exactly 3 pauses.
  - `robustness::wait_delivered_gives_up_at_the_deadline`: `progress = 0`, `sequence = 1`, a base instant `t0` taken once by the test, the deadline `t0 + 200 ms`, and a fake clock whose n-th call (from n = 1) returns `t0 + 50 ms × n`. The loop keeps today's order (check progress, then the deadline, then pause). The result is `false` after exactly 3 pauses: the readings at 50, 100 and 150 ms are before the deadline, and the reading at 200 ms is not.
- [ ] **Step 3: Run** `cargo nextest run --locked -p hatos-init` and expect PASS.
- [ ] **Step 4: Docs.** Add a `docs/testing.md` sentence on forwarding format, cursor and shutdown-wait tests, and state that `send` and the TLS session are guest evidence only.
- [ ] **Step 5: Commit.** Run `just check`, then commit `test(init): syslog message formatting, sequence wrap, cursor and shutdown-wait decisions`.

### Task 9: `hatos-init` clock, poweroff and boot options

**Files:**
- Modify: `crates/hatos-init/src/process.rs`, `crates/hatos-init/src/main.rs`, `docs/testing.md`

**Interfaces:**
- Seams (`refactor:` commit). Both production syscalls stay in their existing `unsafe` block, inside the closures passed to the seam. `poweroff` keeps the order sync, then reboot, then `last_os_error()`.
  ```rust
  // process.rs
  pub fn seed_clock(seconds: i64) -> io::Result<()>   // = seed_clock_with(seconds, |time| /* existing clock_settime in the existing unsafe block */)
  fn seed_clock_with(seconds: i64, set: impl FnOnce(&libc::timespec) -> io::Result<()>) -> io::Result<()>
  pub fn poweroff() -> io::Result<()>                 // = poweroff_with(|| sync(), || { reboot(RB_POWER_OFF); io::Error::last_os_error() }) in the existing unsafe block
  fn poweroff_with(sync: impl FnOnce(), reboot: impl FnOnce() -> io::Error) -> io::Result<()>
  // main.rs
  fn seed_clock_from(cmdline: &str, seed: impl FnOnce(i64) -> io::Result<()>) -> Option<io::Error>
  fn start_forwarding(cmdline: &str, manager: &services::Manager,
      start: impl FnOnce(SocketAddr, Arc<Mutex<journal::Journal>>) -> io::Result<Arc<AtomicU64>>)
      -> Option<Arc<AtomicU64>>
  fn finish_shutdown(manager: &services::Manager, progress: Option<&AtomicU64>,
      wait: impl FnOnce(&AtomicU64, u64), poweroff: impl FnOnce() -> io::Result<()>) -> io::Result<()>
  ```
  `run()` calls these with `process::seed_clock`, `forward::start`, `forward::flush` and `process::poweroff`. The `eprintln!` text is unchanged. The minimum-epoch check is tested in `process` only. The `main` tests check that `seed_clock_from` passes the parsed value on and returns the seed's error, with a recording `seed`. Untested glue: `platform::mount_virtual_filesystems`, `control::bind` on `/run`, `/proc/cmdline` reading, the main loop's 50 ms sleep, and `main`'s park loop after a fatal error (no host test and no guest smoke reaches it).

- [ ] **Step 1: `refactor(init): inject clock, poweroff and boot-option side effects`.** Run `just check`, run `just smoke-services` and `just smoke-forwarding`, then commit.
- [ ] **Step 2: Write the tests**
  - `process::positive::seed_clock_sets_whole_seconds`: `1_577_836_800` calls `set` once with `tv_sec 1577836800` and `tv_nsec 0`, and returns `Ok`.
  - `process::negative::seed_clock_refuses_times_before_2020`: `1_577_836_799`, `-1`, `0` and `i64::MIN` give `InvalidInput` with `"invalid Unix time"`, and `set` is never called.
  - `process::negative::poweroff_syncs_before_reboot_and_returns_the_reboot_error`: the call order is `["sync", "reboot"]`. The result is `Err` with `raw_os_error() == Some(libc::EPERM)`, which is the value the injected `reboot` returns.
  - `process::robustness::a_failing_clock_syscall_is_returned`: `set` returns `EPERM`, and the result carries `EPERM`.
  - `main::positive::clock_option_seeds_the_parsed_value`: `"quiet hatos.clock_unix=1764720000"` calls `seed` with `1764720000` and returns `None`.
  - `main::positive::a_leading_plus_is_accepted_by_i64_parsing`: `"hatos.clock_unix=+1577836800"` calls `seed` with `1577836800`.
  - `main::positive::forwarding_starts_with_the_parsed_endpoint`: `"hatos.journal_forward=10.0.2.2:6514"` calls `start` with `10.0.2.2:6514` and returns `Some`.
  - `main::positive::shutdown_records_completion_waits_for_it_then_powers_off`: on a fresh manager, the journal's last entry is `("hatos-init", 1, "manager", "System shutdown complete")`. `wait` receives that entry's sequence, and `poweroff` runs after `wait`.
  - `main::negative::a_non_numeric_clock_value_is_reported_and_not_applied`: `abc` gives `"invalid digit found in string"` **(characterize)**, and `seed` is not called.
  - `main::negative::a_seed_error_is_returned`: `"hatos.clock_unix=-1"` calls `seed` with `-1`. The recording `seed` returns `io::Error::new(InvalidInput, "invalid Unix time")`, and `seed_clock_from` returns that error.
  - `main::negative::a_malformed_forward_address_disables_forwarding_and_is_journaled`: `"hatos.journal_forward=10.0.2.2"` gives `None`, `start` is not called, and the last journal entry is `"Syslog forwarding disabled: invalid socket address syntax"` **(characterize the std text)**.
  - `main::negative::a_failed_forwarder_start_is_journaled`: `start` returns `io::Error::other("no credentials")`, which gives `None` and the entry `"Syslog forwarding disabled: no credentials"`.
  - `main::negative::a_poweroff_error_is_returned_after_shutdown_is_recorded`: `poweroff` returns `EPERM`, and `finish_shutdown` returns an error with `raw_os_error() == Some(libc::EPERM)`.
  - `main::robustness::absent_options_have_no_side_effects`: `""` calls neither `seed` nor `start`, and `journal.latest()` is the same before and after.
  - `main::robustness::shutdown_without_forwarding_does_not_wait`: `progress = None`, so `wait` is not called and `poweroff` is called once.
- [ ] **Step 3: Run** `cargo nextest run --locked -p hatos-init` and expect PASS.
- [ ] **Step 4: Docs.** Add a `docs/testing.md` PID 1 sentence: clock seeding, poweroff and forwarding options are tested through injected seams, and no test sets the clock or powers off the host. Journal entries still record the wall-clock time, and no assertion depends on it.
- [ ] **Step 5: Commit.** Run `just check`, then commit `test(init): clock seeding, poweroff ordering, boot options`.

### Task 10: `hatos-init` manager shutdown requests and lifecycle

**Files:**
- Modify: `crates/hatos-init/src/services.rs` (tests only), `docs/testing.md`

**Interfaces:**
- Consumes: `Manager::{request, system_event, shutdown_complete, exited, activate}` and the existing test helpers `request`, `unit`, `service` and `synthetic` (`services.rs:536` onwards).

Each test builds a fresh manager with `synthetic`, so the journal starts empty. The fixture is a target `t.target` that requires a service `a.service`. No test calls `tick`, because `tick` can signal the process groups of the units it stops. Before writing each test, check the existing tests from `services.rs:536` onwards and skip any case that is already covered.

- [ ] **Step 1: Write the tests**
  - `positive::poweroff_queues_shutdown_once`: `activate("t.target", true)` makes both units `desired == true`. `poweroff` gives `ok: true` and `"System shutdown queued"`, and every unit is then `desired == false`. A second `poweroff` also gives `ok: true` and `"System shutdown queued"`, and the journal holds exactly one `"System shutdown requested"`.
  - `positive::system_events_get_increasing_sequences`: on a fresh manager, `system_event` returns 1, then 2. Each entry has `unit "hatos-init"`, `pid 1` and `stream "manager"`.
  - `positive::logs_accept_the_manager_pseudo_unit_and_page_by_eight`: after 10 system events, `logs hatos-init` returns 8 entries with sequences 1 to 8 and `cursor == 8`.
  - `positive::status_and_logs_still_answer_during_shutdown`: after `poweroff`, `status` gives `ok: true`, the message `"HATOS PID 1 target=t.target"`, and both units with `desired == false`. `logs hatos-init` gives `ok: true`, message `""`, and the entry `"System shutdown requested"`.
  - `positive::isolate_with_a_valid_target_succeeds_before_shutdown`: `isolate t.target` gives `ok: true` and `"operation queued; use status to observe completion"`. This shows that the next test's denial comes from the shutdown.
  - `negative::requests_after_shutdown_are_refused`: after `poweroff`, `start a.service`, `stop a.service`, `restart a.service` and `isolate t.target` each give `ok: false` with `"system is shutting down"`.
  - `negative::poweroff_with_a_unit_argument_is_unknown`: `("poweroff", Some("a.service"))` gives `ok: false` with `"unknown command or unit"` before shutdown.
  - `negative::logs_for_an_unknown_unit_are_refused`: `ok: false` with `"unknown unit"`.
  - `robustness::shutdown_completes_only_after_every_process_exits`. The test owns two children, `/bin/sleep 30`, each spawned with `process_group(0)`, and a guard whose `Drop` kills and waits for every child it still holds, on every exit path. Two service units get the children's PIDs as `pid`. Then:
    - after `poweroff`, `shutdown_complete() == false`;
    - the test kills and waits for the first child, then calls `exited(first, status)`; `shutdown_complete() == false`;
    - the test does the same for the second child; `shutdown_complete() == true`.

    `exited` signals the group of a PID that the test owns and has already reaped. No wait polls, so there is no deadline.
- [ ] **Step 2: Run** `cargo nextest run --locked -p hatos-init` and expect PASS.
- [ ] **Step 3: Docs.** Add a `docs/testing.md` sentence on shutdown request handling and completion.
- [ ] **Step 4: Commit.** Run `just check`, then commit `test(init): shutdown request handling and completion`.

### Task 11: `hatos-ui` Console key translation, input queue and screen snapshot

**Files:**
- Modify: `crates/hatos-ui/src/terminal.rs`, `docs/testing.md`

**Interfaces:**
- Seam (`refactor:` commit):
  ```rust
  fn key_bytes(code: u16, shift: bool, control: bool, application_cursor: bool) -> Option<Vec<u8>>
  fn queue(input: &mut Vec<u8>, bytes: &[u8]) -> bool          // false and unchanged if over BUFFER_SIZE
  fn poll_timeout(pending_input: bool, timeout: Duration) -> Duration
  struct ScreenView { rows: Vec<String>, cursor_row: u16, cursor_column: u16, cursor_visible: bool }
  fn screen_view(screen: &vt100::Screen) -> ScreenView
  ```
  `Console::key` uses `key_bytes`, then `queue_input`, which still flushes at once after each accepted append (lines 209-214). `wait_for_input` uses `poll_timeout`. `read_screen` uses `screen_view` and applies it to `App`. Untested glue: `install`, `update`, `Console::start` (Slint `App` setters), and the `hatos_graphics` poll in `wait_for_input`.

- [ ] **Step 1: `refactor(ui): separate terminal key translation, input queue and screen snapshot from Slint`.** Run `just check`, run `just smoke-launcher`, then commit.
- [ ] **Step 2: Write the tests**
  - `positive::special_keys_send_vt100_sequences`, a table with one assertion per row: `1 → 1b`, `14 → 7f`, `15 → 09`, `28 → 0d`, `102 → 1b 5b 48`, `107 → 1b 5b 46`, `111 → 1b 5b 33 7e`, and arrows `103/108/106/105` → `ESC [ A/B/C/D`.
  - `positive::application_cursor_mode_changes_arrow_sequences`: `ESC O A/B/C/D`.
  - `positive::control_letters_map_to_c0_codes`: `46` (c) with Ctrl gives `[0x03]`, and `30` with Ctrl+Shift gives `[0x01]`.
  - `positive::printable_keys_follow_shift`: `30` gives `b"a"`, and with Shift gives `b"A"`.
  - `positive::screen_view_tracks_text_and_cursor`: a `vt100::Parser` (36 × 96) fed `"hello\r\n"` gives `rows[0] == "hello"`, cursor `(1, 0)`, and visible. Feeding `"\x1b[?25l"` makes it not visible.
  - `negative::unmapped_or_non_letter_control_keys_send_nothing`: `0`, `255`, and Ctrl with `2` (the digit 1) give `None`.
  - `negative::input_over_4096_bytes_is_refused_whole`: a buffer of 4096 bytes `b'a'..` (a known pattern) accepts nothing more. `queue(&mut input, b"x")` returns `false`, and `input` still equals the 4096-byte pattern. A buffer of 4095 bytes accepts `b"x"`, and its last byte is then `b'x'`.
  - `robustness::poll_timeout_is_capped_while_input_is_pending`: `(false, 1 s) → 1 s`, `(true, 1 s) → 16 ms`, `(true, 5 ms) → 5 ms`.
  - `robustness::a_full_width_line_hides_the_cursor`: 96 single-cell characters on row 0 give `cursor_row == 0`, `cursor_column == 96` and `cursor_visible == false`.
- [ ] **Step 3: Run** `cargo nextest run --locked -p hatos-ui` and expect PASS.
- [ ] **Step 4: Docs.** Add the Console key and screen sentence to `docs/testing.md`'s UI paragraph.
- [ ] **Step 5: Commit.** Run `just check`, then commit `test(ui): terminal key translation, bounded input queue, screen snapshot`.

### Task 12: `hatos-ui` Console session I/O and teardown (D6)

**Files:**
- Modify: `crates/hatos-ui/src/terminal.rs`, `docs/testing.md`

**Interfaces:**
- Seam (`refactor:` commit). `Session` becomes generic over its terminal I/O and its child handle. Production uses `Session<File, Child>`, built by `Session::start()` exactly as today. Tests build a `Session` directly from a scripted master and a recording child, so no test opens a PTY or `/dev`.
  ```rust
  trait ShellProcess { fn kill(&mut self) -> io::Result<()>; fn wait(&mut self) -> io::Result<ExitStatus>; }
  impl ShellProcess for Child { /* forwards to Child::kill and Child::wait */ }
  struct Session<M: Read + Write = File, C: ShellProcess = Child> { master: M, child: C, screen: vt100::Parser, input: Vec<u8> }
  struct Pump { view: Option<ScreenView>, closed: bool, write_error: Option<io::Error> }
  impl<M: Read + Write, C: ShellProcess> Session<M, C> {
      fn pump(&mut self) -> io::Result<Pump>   // the read loop of today's read_screen (lines 99-135); a read error is the outer Err
  }
  ```
  `read_screen` calls `pump`, applies `view` to `App` when it is `Some`, and only then returns `Err(write_error)`. This keeps today's order, in which the changed rows and cursor reach `App` (lines 121-129) before the input flush can fail (lines 131-133). `Drop` still calls `kill`, then `wait`, on the direct child only. Untested glue: `Session::start` (`openpty`, `FD_CLOEXEC`, `O_NONBLOCK`, the `pre_exec` `unsafe` block, which is unchanged, and the spawn of `/bin/brush`). The PTY lifecycle is covered only by `just smoke-launcher`.

The scripted master returns a given list of read results (`Ok(bytes)`, `Ok(0)`, `WouldBlock`, or `EIO` through `io::Error::from_raw_os_error(libc::EIO)`) and a given list of write results (`Ok(n)`, `WouldBlock`, or an error). It records every byte written.

- [ ] **Step 1: `refactor(ui): make the Console session generic over its terminal and child`.** Run `just check`, run `just smoke-launcher`, then commit.
- [ ] **Step 2: Write the tests**
  - `positive::output_updates_the_view_and_flushes_pending_input`: reads `Ok(b"ready")` then `WouldBlock`, and `input == b"abc\r"` with one write result `Ok(4)`. `pump` gives `view.rows[0] == "ready"`, `closed == false`, `write_error == None`. The master recorded `b"abc\r"`, and `input` is empty.
  - `positive::eof_closes_the_session`: reads `Ok(0)` gives `closed == true`, and no write is attempted, even with pending input.
  - `robustness::eio_closes_the_session`: a read of `EIO` gives `closed == true`.
  - `robustness::a_short_write_keeps_the_unwritten_suffix`: `input == b"0123456789"` and the write result `Ok(3)` give `input == b"3456789"`.
  - `robustness::a_blocked_write_keeps_all_input`: `input == b"0123456789"` and the write result `WouldBlock` give `input == b"0123456789"` and `write_error == None`.
  - `robustness::a_write_error_still_delivers_the_screen`: reads `Ok(b"x")` then `WouldBlock`, pending input, and the write result `io::Error::from_raw_os_error(libc::EIO)`. `pump` gives `view.rows[0] == "x"` and `write_error` with `raw_os_error() == Some(libc::EIO)`.
  - `negative::a_read_error_is_returned`: a read of `io::Error::other("bad")` gives the outer `Err` with that text.
  - `robustness::dropping_a_session_kills_and_reaps_only_its_direct_child` (D6, characterize): a recording child sees exactly `["kill", "wait"]` on `drop`, and the session has no other process handle to signal. The test comment and `docs/testing.md` state that descendants of the shell are not signaled by `drop`, and that whether they survive depends on their job group and SIGHUP disposition.
  - `robustness::dropping_a_session_reaps_a_real_child`: the test owns a `/bin/sleep 30` child, with no PTY. Wrap it in a `Session` with a scripted master and drop the session. Then `/proc/<pid>` is gone, because `drop` killed it and `wait` reaped it.
- [ ] **Step 3: Run** `cargo nextest run --locked -p hatos-ui` and expect PASS.
- [ ] **Step 4: Docs.** In `docs/testing.md`'s UI paragraph, add the Console session I/O sentence. Next to it, add the D6 known gap: descendants of the Console shell can survive a session restart, and the PTY lifecycle is guest evidence only.
- [ ] **Step 5: Commit.** Run `just check`, then commit `test(ui): terminal session I/O, write back-pressure and teardown`.

### Task 13: `hatos-ui` Files and `hatos-fff` wrapper

**Files:**
- Modify: `crates/hatos-ui/src/files.rs`, `crates/hatos-fff/src/lib.rs` (tests only), `crates/hatos-fff/src/main.rs`, `crates/hatos-fff/Cargo.toml` (`[dev-dependencies] tempfile = "3"`, already locked, for directory fixtures)
- Modify: `Cargo.lock` (the new dev-dependency edge only), `docs/testing.md`
- Create: `crates/hatos-fff/tests/cli.rs`

**Interfaces:**
- Seams (`refactor:` commit):
  ```rust
  // files.rs
  enum Browse { List(String), Search { path: String, query: String } }
  fn browse(path: &str, query: &str) -> Browse          // a blank or whitespace query lists the directory
  fn search_text(result: Result<Vec<String>, Box<dyn Error>>) -> String
  // hatos-fff main.rs
  fn report(result: Result<(), Box<dyn Error>>) -> Option<String>   // None: success or BrokenPipe; Some("fff: …")
  ```
  Untested glue: `files::install` (the Slint timer and the worker thread), covered by `just smoke-launcher`, and the call into `fff_search` (`lib.rs:19-36`), covered by `just smoke-ssh` (a successful CLI search) and `just smoke-launcher` (the Files worker path). `main`'s clap parsing is tested by `tests/cli.rs`.

The root rejection at `lib.rs:11-14` only canonicalizes `/` and checks `is_dir` and `parent()`. It never lists or indexes the root, so the test that passes `/` reads no files outside its temp directory.

- [ ] **Step 1: Lockfile edges.** Run `cargo check --offline -p hatos-fff --tests`, then check `git diff Cargo.lock`.
- [ ] **Step 2: `refactor(ui,fff): extract browse decision, search result text and exit reporting`.** Run `just check`, run `just smoke-launcher` and `just smoke-ssh`, then commit with `Cargo.toml` and `Cargo.lock`.
- [ ] **Step 3: Write the tests**
  - `files::positive::blank_queries_list_the_directory`: a temp directory holds the files `b` and `a`. `""` and `"   "` give `Browse::List("a\nb")`.
  - `files::positive::a_query_starts_a_search_with_the_untrimmed_text`: `" a "` gives `Search { path, query: " a " }`.
  - `files::positive::search_text_joins_paths_by_newline`: `Ok(["a", "b/c"])` gives `"a\nb/c"`.
  - `files::positive::search_text_reports_an_empty_result`: `Ok([])` gives `"No matching files."`.
  - `files::negative::search_text_formats_errors`: `Err("boom")` gives `"Search failed: boom"`.
  - `files::negative::a_rejected_root_uses_the_wrapper_message` (production path): `search_text(hatos_fff::search(Path::new("/"), "x", 16))` gives `"Search failed: choose a search directory below the filesystem root"`.
  - `fff::negative::search_rejects_the_root_and_regular_files`: `/` and a temp file each give `"choose a search directory below the filesystem root"`.
  - `fff::negative::search_reports_a_missing_directory`: the path `<tempdir>/missing` gives an `io::Error` with kind `NotFound`.
  - `fff::negative::search_rejects_a_non_utf8_directory`: a temp subdirectory named `OsStr::from_bytes(b"bad\xff")` gives `"the search directory must be UTF-8"`. This check runs before any FFF call.
  - `fff::positive::report_treats_success_as_success`: `Ok(())` gives `None`.
  - `fff::robustness::report_treats_a_broken_pipe_as_success`: `io::Error::from(ErrorKind::BrokenPipe)` gives `None`.
  - `fff::negative::report_prefixes_other_errors`: `io::Error::other("x")` gives `Some("fff: x")`.
  - `tests/cli.rs`. Each test runs `env!("CARGO_BIN_EXE_fff")` through a guard that owns the `Child`. A single 10 s deadline covers the whole test, with bounded polling of `try_wait`. The guard's `Drop` kills and waits for the child on every exit path, including a failed assertion.
    - `negative::missing_query_is_a_usage_error`: no arguments give exit status 2, and stderr contains `"required"` **(characterize clap text)**.
    - `negative::root_directory_exits_1_with_the_message`: `fff x /` exits 1, and stderr is exactly `"fff: choose a search directory below the filesystem root\n"`.
- [ ] **Step 4: Run** `cargo nextest run --locked -p hatos-ui -p hatos-fff` and expect PASS.
- [ ] **Step 5: Docs.** Add `hatos-fff` to `docs/testing.md` (the focused runs, and a sentence that says what is covered and that the FFF engine is guest evidence only).
- [ ] **Step 6: Commit.** Run `just check`, then commit `test(ui,fff): Files search results, wrapper rejections, CLI exit status`.

### Task 14: `hatos-ui` Wayland client and display logic (D5)

**Files:**
- Modify: `crates/hatos-ui/src/wayland.rs`, `crates/hatos-ui/src/display.rs`, `docs/testing.md`, and for the D5 fix `docs/` text that describes keyboard input (check `docs/testing.md` and `README.md`; change only text that states modifier behavior)

**Interfaces:**
- Seam (`refactor:` commit):
  ```rust
  fn frame_ready(configured: bool, frame: FrameState, active: bool) -> bool
  fn idle_timeout(active: bool, animating: impl FnOnce() -> bool,
                  next_timer: impl FnOnce() -> Option<Duration>) -> Duration
  fn damage_span(x: i32, y: i32, width: u32, height: u32) -> Option<(hatos_graphics::Rect, Range<usize>)>
  fn activation(previously_active: bool, states: &[u8]) -> (bool, bool)   // (active, bump epoch)
  fn pointer_event(event: wl_pointer::Event, pointer: &mut slint::LogicalPosition) -> Option<WindowEvent>
  ```
  `idle_timeout` keeps the short circuit at lines 399-407: when inactive, it calls neither closure, and when animating, it does not call `next_timer`. `damage_span` keeps the fallbacks `1024` and `768` (lines 363-364) for sizes that do not fit `i32`, before `Rect::clip`. `pointer_event` handles `Motion`, `Button` and `Axis`. `Enter` and `Leave` carry a `WlSurface` that cannot be built without a connection, so they stay in the `Dispatch` impl. Also untested glue: `install`, registry and seat binding, `run_event_loop` I/O, and `graphics_mode`.

- [ ] **Step 1: `refactor(ui): extract Wayland client frame, damage, activation and pointer decisions`.** Run `just check`, run `just smoke-launcher`, then commit.
- [ ] **Step 2: Write the tests** (all pass on current behavior)
  - `wayland::positive::frame_readiness_allows_the_first_frame_while_inactive`, one assertion per row:
    - configured, `Initial`, inactive → `true`;
    - configured, `Initial`, active → `true`;
    - configured, `Available`, active → `true`;
    - configured, `Available`, inactive → `false`;
    - configured, `InFlight`, active → `false`;
    - configured, `InFlight`, inactive → `false`;
    - not configured, `Initial`, active → `false`.
  - `wayland::positive::idle_timeout_rules`: inactive → `3600 s`, and neither closure is called (each closure panics). Active and animating → `16 ms`, and `next_timer` is not called. Active, not animating: `None → 3600 s`, `Some(5 ms) → 5 ms`, `Some(2 h) → 3600 s`.
  - `wayland::positive::damage_covers_whole_rows_of_the_buffer`: `(0,0,1024,768)` gives the range `0..1_572_864`, and `(10,767,5,1)` gives the rect `(10,767,5,1)` and the range `1_570_816..1_572_864`.
  - `wayland::positive::activation_bumps_the_epoch_only_on_a_rising_edge`. The states are built from native-endian `u32` values: `(false, [Activated]) → (true, true)`, `(true, [Activated]) → (true, false)`, `(true, []) → (false, false)`. Keep the existing truncated-state assertions in `toplevel_active_handles_odd_lengths`.
  - `wayland::positive::pointer_motion_button_and_scroll`: `Motion(3.5, 4.0)` gives `PointerMoved(3.5, 4.0)` and updates `pointer`. Button `0x110` pressed or released gives Left pressed or released at the stored position. Vertical axis `10.0` gives `delta_y == -10.0`.
  - `wayland::negative::offscreen_damage_is_skipped`: `(1024,0,1,1)` and `(0,0,0,0)` give `None`.
  - `wayland::robustness::unsupported_buttons_and_horizontal_scroll_are_ignored`: button `0x111` and the horizontal axis give `None`, and `pointer` is unchanged.
  - `wayland::robustness::oversized_damage_falls_back_to_the_display_size_before_clipping`: `(-100, -100, u32::MAX, u32::MAX)` gives the rect `(0, 0, 924, 668)` and the range `0..1_368_064`. Saturating at `i32::MAX` would give `(0, 0, 1024, 768)`.
  - `display::positive::special_keys_map_to_slint_key_characters`: `14 → "\u{8}"`, `15 → "\t"`, `28 → "\n"`, `103 → "\u{f700}"`, `108 → "\u{f701}"`, `105 → "\u{f702}"`, `106 → "\u{f703}"`, and `43` gives `"\\"`, or `"|"` with Shift.
  - `display::positive::modifier_updates_report_consumption`: `42`, `54`, `29` and `97` return `true` and set their flag. `30` returns `false` and leaves both flags unchanged.
- [ ] **Step 3: Commit.** Run `just check`, then commit `test(ui): Wayland client frame, damage, activation and pointer decisions` with a `docs/testing.md` sentence.
- [ ] **Step 4: D5 RED.** Add `display::positive::a_modifier_stays_held_until_both_keys_are_released`, driven through `wayland::key_event` with a recording `terminal_key` that returns `false`. One table row for Shift `(42, 54)` and one for Ctrl `(29, 97)`, each in both release orders:
  - press the first key, press the second key, release the first key;
  - then key `30` is pressed: for Shift the window event text is `"A"`, and for Ctrl the terminal saw `control == true`;
  - release the second key, then press `30`: for Shift the text is `"a"`, and for Ctrl the terminal saw `control == false`.

  Run it and record the failure (the modifier clears after the first release).
- [ ] **Step 5: D5 fix.** `Modifiers` tracks each physical key, and `shift` and `control` become derived values (`left || right`). Change the existing test at `wayland.rs:535-538`, which builds `Modifiers { shift: true, control: true }`, so that it presses 42 and 29 through `key_event`. Its assertion `seen == Some((30, true, true, true))` stays the same. Run `just check`, run `just smoke-launcher`, document the modifier behavior in `docs/testing.md` (and any doc that describes keyboard modifiers), and commit `fix(ui): track left and right modifier keys separately`.

### Task 15: Coverage table, known gaps, README

**Files:**
- Modify: `docs/testing.md` (a new dated coverage section, plus the known gaps), `README.md` (testing paragraph and its dated link)

- [ ] **Step 1: Measure.** Run `just coverage`, then `cargo llvm-cov report --summary-only`. Add a new dated section, "Coverage by crate, measured <date of the run>", with the measured per-file numbers. The table must include these rows: `hatos-logd/src/{main,store}.rs`, `hatos-init/src/{forward,journal}.rs`, `hatos-syslog/src/lib.rs`, `hatos-fff/src/{lib,main}.rs` and `hatos-ui/src/{terminal,files}.rs`. State the overall line percentage exactly as measured. Keep the old section and its measurement labels, and keep the old mutation results under their own labels. This plan does not rerun `cargo-mutants`.
- [ ] **Step 2: Known gaps.** Keep `docs/testing.md`'s split between host coverage and guest smoke evidence. For each path that stays untested on the host, list its file and line range, then the host evidence (if any), then the guest scenario that exercises it, or "gap" if none does:
  - `hatos-logd/src/main.rs:56-104` (`run`: TLS construction, accept loop, maintenance timer) and `:21-24` (TLS stream setup). Guest: `smoke-forwarding` (connection, handshake, valid delivery, reconnect).
  - `hatos-logd` acknowledgement after a stall inside a frame. Host: Task 6 decision tests. Guest: gap (no smoke scripts a stall).
  - Deduplication of a page that was already committed and then resent. Host: Task 3. Guest: gap (no smoke forces a resend after a commit).
  - `hatos-init/src/forward.rs:24-100` (thread, random ID, `send`, TLS session). Guest: `smoke-forwarding`.
  - `hatos-init/src/main.rs` mounts, `control::bind`, `/proc/cmdline`, the 50 ms loop. Guest: `smoke-services`. The fatal-error park loop in `main` is a gap.
  - `hatos-syslog` TLS handshake and mutual authentication. Guest: `smoke-forwarding`. Host: configuration errors only (Task 1).
  - `hatos-ui/src/terminal.rs` `Session::start` and the PTY lifecycle, plus the D6 gap. Guest: `smoke-launcher`.
  - `hatos-ui/src/files.rs` `install` and the worker thread. Guest: `smoke-launcher`.
  - `hatos-ui/src/apps.rs:6-8` (`request` to `/run/hatos/launch`) and `:57-117` (`entries`, `install`, `update`: runtime file reads, Slint setters and callback dispatch). Guest: `smoke-launcher`.
  - `hatos-ui/src/wayland.rs` `install`, registry binding and `run_event_loop` I/O, and `display::graphics_mode`. Guest: `smoke-launcher`.
  - `hatos-fff/src/lib.rs:19-36` (the FFF engine call). Guest: `smoke-ssh` (successful CLI search) and `smoke-launcher` (Files).
  - `hatos-init/src/journal.rs`: the coverage report gives a rounded per-file figure. Name the uncovered lines from the measured report, and do not claim that the `limit == 0` panic is the only one unless the report shows it.

  Also list the rulings and their effect: T1 rejected (no host handshake tests), F1 closed (no host FFF engine tests), D4 characterized (whole-batch rollback), D6 characterized (descendant survival), and D2's remaining leading-zero tolerance.
- [ ] **Step 3: README.** Update the testing paragraph's coverage figure and crate list to the measured values, and point its dated link to the new coverage section.
- [ ] **Step 4: Verify** that every command quoted in `docs/testing.md` and the README runs as written.
- [ ] **Step 5: Commit.** Run `just check`, then commit `docs: refresh coverage table and known gaps after new-code tests`.

---

## Self-review

- **Brief coverage:** every module the brief lists has a task:
  - `hatos-logd` `store.rs` and `main.rs`: Tasks 2–6;
  - `hatos-init` `forward.rs`, `main.rs`, `process.rs`, and the new code in `services.rs` and `journal.rs`: Tasks 8–10. `journal.rs` has a rounded 96% from the coverage brief. Task 15 names its uncovered lines from the measured report;
  - `hatos-syslog`: Tasks 1 and 3;
  - `hatos-fff`: Task 13;
  - `hatos-ui` `terminal.rs`, `files.rs`, `apps.rs`, `display.rs` and `wayland.rs`: Tasks 11–14. `apps.rs`'s uncovered lines (`request` at 6-8, and `entries`, `install` and `update` at 57-117) do runtime file I/O, Slint setters and callback dispatch. They are listed as guest-only glue in Task 15. No further extraction is worth its cost.
- **Seams** come before tests in `refactor:` commits (Tasks 2, 3, 5, 6, 8, 9 and 11–14), and the glue that stays untested is named in each task and in Task 15.
- **Staging:** each fix (D1 in Task 3, D2a and D2b in Task 4, D3 in Task 6, D5 in Task 14) has its own RED step after a green characterization commit. Each fix commit includes its test and docs. No commit contains a failing test.
- **TLS** (constraint 11): the framing, configuration errors, acknowledgement decision and message formatting are tested without certificates. A real handshake would need committed fixtures (T1, rejected). Generating certificates at test time is not possible without a new dependency.
- **Task 7** stays dropped. No live task depends on it, and no task says that it covers anything.
- **Review findings applied:** all 12 Important and 3 Minor findings in `.superpowers/sdd/new-code/plan-review.md`. One refinement is listed below.
- **Reviewer disagreement (finding 7, synthetic process states):** the review offers "two safe synthetic process states" as an option for the shutdown-completion test. But `Manager::exited` sends `SIGKILL` to the process group of the PID it is given (`services.rs:374`), and `tick` signals groups through `stop` (`services.rs:403-404`). A synthetic PID would therefore signal a process group that the test does not own. So Task 10 uses two owned children with a kill-and-reap guard, and it never calls `tick`.
- **Risks:**
  - The sparse-file pruning test assumes the temp filesystem supports `set_len` holes; tmpfs and ext4 do.
  - Task 10's and Task 12's real-child tests spawn `/bin/sleep`, as the existing process tests do.
  - The literals marked **(characterize)** come from locked crate versions. A dependency update can change them, and the test then shows the change.

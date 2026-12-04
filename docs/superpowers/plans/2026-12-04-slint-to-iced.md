# Replace Slint with Iced, and Reject GPL-3.0-only Dependencies: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Remove every Slint crate from HATOS by porting `crates/hatos-ui` to Iced
0.14 with its tiny-skia software renderer. Also add a `cargo-deny` licence gate to
`just check` that fails on any third-party crate that can only be used under
GPL-3.0-only.

**Architecture:** Iced runs headless inside our own event loop, the same way Slint
does now. We build an `iced_runtime::UserInterface` each frame, draw it with an
`iced_tiny_skia::Renderer` into an RGBA pixmap, convert the damaged rectangles to
RGB565, and hand them to the backends we already have (the `/dev/fb0` loop and the
`wl_shm` Wayland client). Iced's windowing shell (`iced_winit`) is not used. The
UI follows the Elm pattern: a plain `State`, a `Message` enum, a pure
`update(&mut State, Message) -> Effect`, and a `view(&State) -> Element`. Effects
(socket requests, serial logging, search threads) run in the shell, outside
`update`, so `update` stays unit-testable.

**Test strategy:** Test first, then swap. Phase A (Tasks 2-6) puts characterization
tests around the current Slint UI through a toolkit-neutral `UiHarness`
(scenarios, layout probes, QEMU metrics and coverage baselines). Phase B (Tasks
7-12) ports to Iced, and the Iced UI has to pass the same scenarios and probes,
then the QEMU comparison, before Slint is deleted.

**Tech Stack:** `iced_core`, `iced_widget` (`svg`), `iced_runtime`,
`iced_graphics`, `iced_renderer` (`tiny-skia`) and `iced_tiny_skia` (`svg`,
`wayland`), all `=0.14.x` with `default-features = false`. Also `tiny-skia 0.11`,
`cargo-deny 0.20`.

**Spec:** This plan has no separate spec. The requirements are the user request
("replace slint with Iced across the repo; add a configuration to reject any
library that is GPLv3 only") plus the AGENTS.md rules. The spike findings below
are part of the spec.

## Spike findings (2026-12-04, verified in a scratch crate)

- With `iced_tiny_skia = { default-features = false }`, `softbuffer 0.4.8` does not
  compile, because it has no backend. Enabling the `wayland` feature, which turns
  on `softbuffer/wayland-dlopen`, does compile. It pulls in `wayland-sys` and
  `libloading` (dlopen only, no C code) and makes the linker look for `-ldl`. The
  aarch64 musl sysroot has no `libdl.a`, but an **empty** `libdl.a` on the link
  search path is enough, because musl's `libc.a` already has `dlopen`. We never use
  softbuffer (`iced_tiny_skia::window`), so nothing calls `dlopen` at run time.
  With the stub, the spike built a static 6.8 MB aarch64 binary and rendered text
  into a pixmap on the host.
- `iced_widget` always depends on `iced_renderer`, and `iced_renderer` fails to
  build in release mode unless it has `features = ["tiny-skia"]`.
- These APIs are public in 0.14.1: `iced_tiny_skia::Renderer::new(Font, Pixels)`,
  `Renderer::layers() -> &[Layer]`,
  `Renderer::draw(&mut PixmapMut, &mut Mask, &Viewport, &[Rectangle], Color)`,
  `Layer::damage(&Layer, &Layer)`, `iced_graphics::damage::{diff, group}`,
  `iced_graphics::text::font_system().write().load_font(Cow<'static,[u8]>)`,
  `iced_core::widget::operation::scrollable::scroll_to`. Use
  `iced_tiny_skia::window::compositor::present` (0.14.1, lines 149-217) as the
  model for damage handling.
- Licences: under the allow-list in Task 1, the whole Iced tree passes. The current
  userspace tree fails only on the 13 `slint`/`i-slint-*` crates
  (`GPL-3.0-only OR LicenseRef-Slint-*`). The kernel tree fails only on
  `hatos-uartboot`, which has no `publish = false`. `tools/xiao-uart-bridge` and
  `tools/esp32s3-hid-injector` pass.

## Global Constraints

- Rust Edition 2024, workspace lints (`clippy::pedantic` warns and CI turns
  warnings into errors with `-D warnings`), `unsafe_code = "deny"`.
- Guest target is `aarch64-unknown-linux-musl`, with static binaries and no C code
  compiled (`just check-no-c` must pass with `hatos-ui` listed).
- Display is 1024×768, RGB565, with a stride of 2048 bytes in both `/dev/fb0` and
  `wl_shm`.
- Keep the palette exactly, because the smoke scripts count mint pixels:
  background `#101922`, panel `#172530`, panel-hover `#233b49`, field `#1c2b38`,
  border `#344554`, track `#263947`, terminal bg `#0d151d`, accent/mint `#76e4c0`,
  text `#e1eaf0`, muted `#a7bac8`.
- Fonts are only the bundled `DejaVuSans.ttf` (UI) and
  `LiberationMono-Regular.ttf` (terminal, files). The guest has no system fonts.
- Keep the serial markers byte-for-byte: `TELEMETRY UPDATE {n}: …` and
  `NOTES EDIT: {n} bytes`, written to `/dev/ttyAMA0`.
- Pin Iced crates with `=` to the exact 0.14 patch versions in `Cargo.lock`, as
  Slint was pinned.
- Licence policy (owner, 2026-12-04): GPLv2, MIT, Apache, BSD and similar are allowed; the GPLv3 family (`GPL-3.0-only`, `-or-later`, LGPL/AGPL-3.0) is rejected.
  HATOS itself is now `GPL-2.0-or-later` (relicensed on branch
  `chore/relicense-gpl-2.0-or-later`; issue #40 tracks a possible move to
  GPL-2.0-only, which would also mean rejecting Apache-2.0-only crates). HATOS's
  own crates are exempt through `publish = false` and
  `[licenses.private] ignore = true`.
- Documentation, README "Limits" and an **append-only** `worklog.md` entry go in
  the same commit as the code they describe (AGENTS.md).
- Work on a topic branch, and merge through a PR after `check`, SonarCloud
  (80% coverage on new lines) and CodeRabbit pass. Never push to `main`.

## Review Focus

1. **Typing in a focused text field must not also drive the launcher or the
   terminal.** Arrow keys or Enter typed in the Files path box must not move a
   launcher selection or send bytes to Brush. Only events the `UserInterface`
   reports as `Status::Ignored` go to `keyboard_message`. Test:
   `focused_text_input_captures_arrows` in Task 10.
2. **An unchanged frame produces no damage.** If it doesn't, an idle app redraws
   1024×768 at 60 Hz and wastes the Pi's CPU. Test: `identical_frames_report_no_damage`
   in Task 7.
3. **A Files search that is still running when the user presses Enter again**
   must be ignored, as `files_searching` does today. Test:
   `browse_while_searching_is_ignored` in Task 8.
4. **The Super key and focus loss while a key is held down.** Modifiers reset on
   `wl_keyboard` Enter/Leave, and no stuck Shift reaches Iced. Test:
   `keyboard_leave_resets_modifiers` in Task 10.
5. **Text longer than the box:** a long Files listing must clip inside its area
   (Slint used `overflow: elide`), and a long note must wrap. Test:
   `long_details_stay_inside_files_panel` in Task 9.

---

### Task 1: cargo-deny licence gate (lands first, as its own PR)

**Files:**
- Create: `deny.toml`
- Create: `scripts/check-licenses.sh`
- Create: `tools/license-fixtures/gpl3-only-dep/{Cargo.toml,src/lib.rs}` (publishable crate, `license = "GPL-3.0-only"`)
- Create: `tools/license-fixtures/consumer/{Cargo.toml,src/lib.rs}` (path dependency on the crate above, `publish = false`, its own `[workspace]`)
- Modify: `kernel/crates/hatos-uartboot/Cargo.toml` (add `publish = false`)
- Modify: `justfile` (new `check-licenses` recipe, and add it to `check`)
- Modify: `.github/workflows/ci.yml:24` (`tool: just,cargo-nextest,cargo-deny`)
- Modify: `README.md`, `docs/testing.md`, `docs/development.md`, `CONTRIBUTING.md` (licence policy and command), `worklog.md` (append)

**Interfaces:**
- Produces: `just check-licenses` (exit 0 = policy holds), called by `just check`.
  Task 11 removes the temporary Slint exception.

- [ ] **Step 1: Write the fixtures.** `consumer` depends on `gpl3-only-dep`
  through a path dependency. The fixture crate leaves out `publish = false`, so
  cargo-deny treats it as a third-party crate. Then add a positive fixture:
  `tools/license-fixtures/gpl2-only-dep` (`license = "GPL-2.0-only"`) and
  `tools/license-fixtures/allowed-consumer`, which depends only on it and must
  pass.

- [ ] **Step 2: Write `deny.toml`:**

```toml
# Licence policy (owner decision 2026-12-04): GPLv2, MIT, Apache, BSD and similar
# permissive/weak-copyleft licences are allowed. GPL-3.0-only is rejected, and so
# is the rest of the v3 family (GPL-3.0-or-later, LGPL-3.0-*, AGPL-3.0-*), which
# this list leaves out. HATOS's own publish=false crates are exempt via
# [licenses.private].
[licenses]
confidence-threshold = 0.93
unused-allowed-license = "allow"
allow = [
  # permissive
  "0BSD", "Apache-2.0", "Apache-2.0 WITH LLVM-exception", "BSD-1-Clause",
  "BSD-2-Clause", "BSD-3-Clause", "BSL-1.0", "CC0-1.0", "CDLA-Permissive-2.0",
  "ISC", "MIT", "MIT-0", "Unicode-3.0", "Unlicense", "Zlib",
  # weak copyleft
  "MPL-2.0", "LGPL-2.0-only", "LGPL-2.0-or-later", "LGPL-2.1-only", "LGPL-2.1-or-later",
  # GPLv2
  "GPL-2.0-only", "GPL-2.0-or-later",
]

[licenses.private]
ignore = true

# TEMPORARY: removed by the Slint→Iced migration (plan Task 11).
[[licenses.exceptions]]
crate = "slint"            # repeat one entry per crate: slint, slint-build, slint-macros,
allow = ["GPL-3.0-only"]   # i-slint-{backend-linuxkms,backend-selector,backend-testing,
                           # backend-winit,common,compiler,core,core-macros,renderer-skia,renderer-software}
```

- [ ] **Step 3: Write `scripts/check-licenses.sh`.** It runs
  `cargo deny --manifest-path <m> --config deny.toml --workspace check licenses`
  for `Cargo.toml`, `kernel/Cargo.toml`, `tools/xiao-uart-bridge/Cargo.toml` and
  `tools/esp32s3-hid-injector/Cargo.toml`, and needs every run to succeed. Then it
  runs the same command on `tools/license-fixtures/consumer/Cargo.toml` and
  **needs it to fail** with `rejected`. If the fixture passes, the script exits 1
  with `licence gate no longer rejects GPL-3.0-only`. It also runs the command on
  `tools/license-fixtures/allowed-consumer/Cargo.toml` and needs that to pass.
  If it fails, the script exits 1 with `licence gate rejects GPL-2.0-only`.

- [ ] **Step 4: Run it.** `just check-licenses`. Expected: four `licenses ok`
  lines, then `fixture rejected as expected`, and exit 0. To confirm the gate
  bites, delete one Slint exception and run again. Expected: a `rejected` error
  naming that crate. Put the exception back.

- [ ] **Step 5: Add the recipe to `check`.** Change it to
  `check: check-userspace check-kernel check-licenses`. Update the docs: what the
  gate allows, why GPL-3.0-only is excluded, how the `publish = false` exemption
  works, and the rule that new HATOS crates must set `publish = false`.

- [ ] **Step 6: Commit and open the PR.** Use branch `ci/license-gate` and the
  message `ci: reject GPL-3.0-only dependencies with cargo-deny`.

---

## Phase A: Characterization tests on the current Slint UI (Tasks 2-6)

Tasks 2-6 change no user-visible behaviour. They record what the Slint UI does
now, in tests that do not depend on the toolkit, so the same tests run unchanged
against Iced in Task 11. Each one lands as a PR on `main` before any Iced code.
Phase A is done when `cargo nextest run -p hatos-ui` passes on Slint and the
baselines in Tasks 5 and 6 are committed.

### Task 2: Injectable I/O seams (no behaviour change)

Today `hatos-ui` hard-codes `/run/hatos/{launch,running,rejected}`, `/proc/{uptime,version}`,
`/dev/ttyAMA0`, the Files start directory `/` and the shell `/bin/brush`. Host
tests can't control or watch any of these.

**Files:**
- Create: `crates/hatos-ui/src/env.rs`
- Modify: `apps.rs`, `files.rs`, `terminal.rs`, `main.rs` (read every path through `Env`)
- Modify: `docs/testing.md` (seams and how tests use them)

**Interfaces:**
- Produces:
  - `pub struct Env { pub run_dir: PathBuf, pub proc_dir: PathBuf, pub files_root: PathBuf, pub shell: PathBuf, pub serial: Rc<RefCell<dyn Write>> }`
  - `impl Env { pub fn guest() -> Env; pub fn launch_socket(&self) -> PathBuf; pub fn running(&self) -> String; pub fn rejected(&self) -> String; pub fn uptime(&self) -> Option<String>; pub fn kernel_version(&self) -> String; pub fn serial_line(&self, line: &str); }`
  - `guest()` gives the paths in use today. `serial` is `/dev/ttyAMA0`, or
    `io::sink()` if it can't be opened. That matches today's silent
    `if let Ok(..)`.
  - `apps::request_to(&Path, &str)` becomes `pub(crate)`.
  - `install`/`update` functions take `&Env`.

- [ ] **Step 1: Write the tests** in `env.rs`:
  - `guest_env_uses_current_paths`: `launch_socket() == "/run/hatos/launch"`,
    `proc_dir == "/proc"`, `files_root == "/"`, `shell == "/bin/brush"`.
  - `missing_files_read_as_empty`: on a `tempdir`, `running() == ""` and
    `uptime() == None`.
  - `serial_line_appends_newline`: with a `Vec<u8>` writer,
    `serial_line("X")` writes `b"X\n"`.
- [ ] **Step 2: Run** `cargo nextest run -p hatos-ui env::`. Expected: FAIL.
- [ ] **Step 3: Implement `Env`, then thread it through.** `main` builds
  `Env::guest()`.
- [ ] **Step 4: Run** `cargo nextest run -p hatos-ui`: all existing tests still
  pass. Then `just smoke-gui` passes, which shows the guest behaves as before.
- [ ] **Step 5: Commit** `refactor(ui): inject guest paths and serial output for host tests`.

### Task 3: Toolkit-neutral UI harness, implemented on Slint

**Files:**
- Create: `crates/hatos-ui/src/harness/mod.rs` (`#[cfg(test)]` only)
- Create: `crates/hatos-ui/src/harness/slint.rs`
- Create: `crates/hatos-ui/src/harness/geometry.rs`
- Modify: `crates/hatos-ui/src/main.rs` (`#[cfg(test)] mod harness;`)

**Interfaces:**
- Produces (`harness`):
  - `pub struct Snapshot { pub mode: String, pub title: String, pub entries: Vec<(String, Option<String>)>, pub selected: usize, pub launch_status: String, pub details: String, pub note: String, pub big_value: String, pub readings: Vec<(String, String, bool)>, pub terminal_rows: Vec<String>, pub terminal_status: String, pub cursor: Option<(u16, u16)>, pub files_searching: bool }`.
    Entries are `(id, pid)`; readings are `(title, value, available)`.
  - `pub trait UiHarness { fn start(role: &str, env: Env) -> Self where Self: Sized; fn key(&mut self, evdev: u16, down: bool); fn type_text(&mut self, text: &str); fn click(&mut self, x: f32, y: f32); fn scroll(&mut self, x: f32, y: f32, dy: f32); fn set_active(&mut self, active: bool); fn advance(&mut self, by: Duration); fn frame(&mut self) -> Frame; fn snapshot(&self) -> Snapshot; }`
  - `pub struct Frame { pub pixels: Vec<u16>, pub damaged: bool }` (1024×768 RGB565)
  - `pub fn fixture_env(dir: &Path) -> (Env, Rc<RefCell<Vec<u8>>>)`: makes
    `run/`, a `proc/` holding `uptime` = `"3661.42 100.00\n"` and `version` =
    `"Linux version test\n"`, and a `files/` tree holding `alpha.txt`,
    `beta/gamma.rs` and `zeta.md`. `shell` is `/bin/sh`. It returns the serial
    buffer too.
  - `pub fn unix_listener(dir: &Path) -> UnixDatagram`: binds `run/launch` and
    sets a 2 s read timeout.
  - `geometry`: `pub fn tile_rect(index: usize) -> Rect`, `pub fn home_button(mode: &str) -> Rect`,
    `pub fn gauge_rect(i: usize) -> Rect`, `pub fn terminal_panel() -> Rect`,
    `pub fn path_input() -> Rect`, `pub fn query_input() -> Rect`. All values
    come from `ui/main.slint` (padding 16/32, header 32/48, row pitch 228, tile
    height 214, gutter 12, scrollbar 14).
  - `pub struct SlintHarness`. It installs a `MinimalSoftwareWindow` platform
    (nextest runs each test in its own process, so the one-platform-per-process
    rule holds), and drives `apps`, `files` and `terminal` exactly as `main.rs`
    does. `advance` moves a mock clock that `Platform::duration_since_start`
    reads, then calls `update_timers_and_animations`.
  - `pub fn run_until(h: &mut impl UiHarness, limit: Duration, done: impl Fn(&Snapshot) -> bool) -> bool`
    steps 16 ms at a time.

  **Required refactor:** to share timer and telemetry logic with the harness,
  move the timer closure body out of `main.rs` into
  `pub fn telemetry_tick(app: &App, env: &Env, state: &mut TelemetryState)`.
  The harness and `main` must call the same code.

- [ ] **Step 1: Write the harness self-tests:**
  `slint_harness_renders_a_frame` (`frame().pixels.len() == 1024*768`) and
  `snapshot_reports_role` (`start("clock")` gives `mode == "clock"`).
- [ ] **Step 2: Run** them and watch them fail. Then implement, and run them
  again: PASS.
- [ ] **Step 3: Commit** `test(ui): add toolkit-neutral UI harness backed by Slint`.

### Task 4: Behaviour scenarios (the parity suite)

**Files:**
- Create: `crates/hatos-ui/src/harness/scenarios.rs`

Write each scenario once as `fn name<H: UiHarness>()`. Then a macro
`parity_tests!(SlintHarness)` turns every scenario into a `#[test]`. Task 11
adds `parity_tests!(IcedHarness)`, so both toolkits run the identical bodies.
The assertions below are what Slint does today. If a scenario fails on Slint,
fix the scenario, not the UI, and write the finding in the worklog.

- [ ] **Step 1: Write the launcher scenarios:**
  - `launcher_lists_catalog_in_order`: the entry ids equal the ids in
    `hatos_apps::APPS`.
  - `launcher_arrows_move_in_two_column_grid`: from 0, the keys
    Down, Down, Down, Up, Left, Right, Right, Right give `selected`
    2, 4, 5, 3, 2, 3, 4, 5.
  - `launcher_enter_sends_selected_id`: Down, then Enter makes the socket
    receive `APPS[2].id`.
  - `launcher_space_also_launches`.
  - `launcher_click_tile_launches_and_selects`: clicking the centre of
    `tile_rect(3)` sends `APPS[3].id`, and `selected == 3`.
  - `launcher_status_counts_running_and_rejected`: write `run/running` and
    `run/rejected` fixtures, advance 1 s, and `launch_status` equals
    `launcher_status(..)`.
  - `launcher_entries_refresh_on_running_change`: add a pid line, advance 1 s,
    and the entry shows that pid.
  - `launcher_wheel_scroll_reveals_last_row`: scroll -400. Mint pixels appear
    inside `tile_rect(5)` shifted by the scroll offset, or `tile_rect(5)` comes
    into view.
  - `launcher_keyboard_selection_scrolls_into_view`: press Down 3 times. Tile 5's
    border is inside the viewport.
- [ ] **Step 2: Write the app-chrome scenarios:**
  - `app_title_comes_from_catalog`, for every non-launcher role.
  - `home_button_requests_launcher`: clicking the centre of `home_button(mode)`
    sends `"launcher"`, in both console and notes.
- [ ] **Step 3: Write the scenarios for each app:**
  - Monitor:
    - `monitor_starts_with_four_readings`.
    - `monitor_logs_telemetry_on_ticks_2_and_3_only`: advance 1 s five times.
      The serial buffer holds exactly two lines, starting
      `TELEMETRY UPDATE 2: ` and `TELEMETRY UPDATE 3: `.
    - `monitor_pauses_while_inactive`: with `set_active(false)` and 3 s of
      advance, no new serial lines appear and the readings don't change.
  - Clock:
    - `clock_formats_proc_uptime`: `big_value == format_uptime(3661)`.
    - `clock_shows_placeholder_when_uptime_unreadable`: `"--:--:--"`.
  - Notes:
    - `notes_typing_updates_note_and_logs_bytes`: typing `héllo` makes
      `note == "héllo"`, and the last serial line is `NOTES EDIT: 6 bytes`.
    - `notes_backspace_edits`.
  - Files:
    - `files_starts_with_sorted_root_listing`: `details` equals
      `"alpha.txt\nbeta\nzeta.md"`.
    - `files_enter_in_path_lists_that_directory`: click `path_input()`, replace
      the text with `<root>/beta`, press Enter, and `details == "gamma.rs"`.
    - `files_query_runs_search`: type `gam` in the query field and press Enter.
      `run_until(!files_searching)` holds, and `details` contains `gamma.rs`.
    - `files_inputs_ignore_typing_while_searching`.
    - `files_arrows_in_input_do_not_change_anything_else`.
  - About:
    - `about_shows_kernel_version`: `details` contains `Linux version test`.
  - Console (uses `/bin/sh` from the fixture):
    - `console_echo_round_trip`: type `echo hatos-$((40+2))` and press Enter.
      `run_until` sees `hatos-42` in `terminal_rows`.
    - `console_cursor_tracks_input`.
    - `console_exit_shows_restart_status`: type `exit` and press Enter. The
      status contains `Press Enter to start a new shell`, and `cursor == None`.
    - `console_enter_restarts_after_exit`.
    - `console_ctrl_c_sends_etx`: run `cat`, press Ctrl+C, and the prompt
      returns.
- [ ] **Step 4: Write the rendering scenarios:**
  - `every_mode_has_mint_and_light_text`: at least 100 mint pixels and at least
    500 pixels brighter than `#a0a0a0`. These are the thresholds in
    `scripts/smoke-rust-gui.py`.
  - `idle_second_frame_is_not_damaged`: `frame().damaged == false`.
  - `state_change_damages_frame`.
- [ ] **Step 5: Run** `cargo nextest run -p hatos-ui harness::`. Every scenario
  passes on Slint. Run it 5 times with `--retries 0` to show that no test is
  flaky.
- [ ] **Step 6: Commit** `test(ui): add parity scenarios characterizing the Slint UI`.

### Task 5: Visual layout probes

Iced and Slint rasterize text differently, so pixel-exact goldens can't carry
over. Probes check layout instead: what colour a region is, and where.

**Files:**
- Create: `crates/hatos-ui/src/harness/probes.rs`
- Create: `crates/hatos-ui/src/harness/snapshots.rs` (a test marked `#[ignore]`
  that writes PPMs)
- Modify: `justfile` (`ui-snapshots` recipe), `docs/testing.md`

**Interfaces:**
- Produces:
  - `pub enum Expect { Fill(u16), Border(u16), ContainsColour(u16, usize), NotColour(u16) }`
  - `pub struct Probe { pub name: &'static str, pub rect: Rect, pub expect: Expect }`
  - `pub fn probes(mode: &str, snapshot: &Snapshot) -> Vec<Probe>`
  - `pub fn check(frame: &Frame, probes: &[Probe]) -> Vec<String>` (empty means
    pass). Each rect is inset by 3 px, so a 2 px drift between toolkits passes.
  - `pub fn write_ppm(path: &Path, frame: &Frame) -> io::Result<()>`

- [ ] **Step 1: Write the probes for each mode.** Cover these, using the palette
  constants:
  - Background `#101922` at the 4 corners.
  - The header title has mint text inside its rect.
  - The home button fill is `#1c2b38`, and the home button is absent in the
    launcher.
  - Each tile is filled `#172530`. The selected tile has a `#76e4c0` border and
    the others a `#344554` border.
  - The scrollbar track is `#263947`, with a mint thumb.
  - Each gauge is filled `#172530` with a track of `#344554`. The bar is mint up
    to `fraction` (±4 px).
  - The terminal panel is `#0d151d`, and the cursor is a mint 9×2 bar at
    `(12 + col*10, 28 + row*18)` inside the panel.
  - The notes panel is `#172530`.
  - The Files inputs are `#1c2b38`.
  - The divider is a 1 px `#344554` line, outside the launcher and console.
- [ ] **Step 2: Add a scenario** `layout_probes_hold_in_every_mode` to Task 4's
  parity suite. Run it. It passes on Slint.
- [ ] **Step 3: Add `just ui-snapshots`.** It runs
  `cargo nextest run -p hatos-ui --run-ignored only snapshots` and writes
  `build/ui-snapshots/<toolkit>/<mode>.ppm` for side-by-side human review. These
  files are not committed.
- [ ] **Step 4: Commit** `test(ui): add layout probes and UI snapshot export`.

### Task 6: QEMU and coverage baselines

**Files:**
- Modify: `scripts/smoke-launcher.py`. Add
  `--metrics-out PATH`: open each app and write per-app
  `analyze_hatos_ui_pixels` metrics (import from `smoke-rust-gui.py`), plus
  cold-start and focus latencies, as JSON. Add `--compare PATH`: fail if
  `mint_pixels` or `light_text` falls outside 0.6×–1.6× of the baseline, if any
  app is missing, or if latency is above 1.5× the baseline.
- Create: `docs/baselines/qemu-ui-slint.json` (committed)
- Create: `docs/baselines/hatos-ui-coverage-slint.txt` (line and region coverage
  for each file in `hatos-ui`)
- Modify: `justfile` (`ui-baseline` and `ui-compare` recipes), `docs/testing.md`

- [ ] **Step 1: Implement the two flags.** Add a unit test for the comparison
  function in the script with doctest-style `assert`s: equal metrics pass, and
  0.5× mint pixels fails.
- [ ] **Step 2: Run** `just ui-baseline` on QEMU (Rust kernel). Commit the JSON.
- [ ] **Step 3: Run**
  `cargo llvm-cov nextest -p hatos-ui --summary-only > docs/baselines/hatos-ui-coverage-slint.txt`.
  Write a note on any file under 70% in `worklog.md`, and add scenarios for it in
  Task 4 before going on.
- [ ] **Step 4: Commit** `test(ui): record Slint QEMU and coverage baselines`.

## Phase B: Iced port (Tasks 7-12)

Gate for each task: everything that passed before still passes. Iced code is
exercised through the same probes and scenarios as early as possible (Tasks 9 and
11).

---

### Task 7: Iced dependencies, link stub, and the render surface

**Files:**
- Modify: `crates/hatos-ui/Cargo.toml` (add the Iced crates listed under Tech
  Stack, plus `tiny-skia = "0.11"`; keep Slint for now)
- Modify: `crates/hatos-ui/build.rs` (add the musl `libdl.a` stub; keep the Slint
  compile step until Task 11)
- Create: `crates/hatos-ui/src/render.rs`
- Modify: `crates/hatos-ui/src/main.rs` (add
  `#[expect(dead_code, reason = "wired in by the Iced cut-over")] mod render;`)
- Modify: `Cargo.toml` (add `[profile.release.package.iced_tiny_skia]` and
  `[profile.release.package.tiny-skia]` with `opt-level = 3`)

**Interfaces:**
- Produces, in `render.rs`:
  - `pub const WIDTH: u32 = 1024; pub const HEIGHT: u32 = 768;`
  - `pub const SANS: iced_core::Font` (`Font::with_name("DejaVu Sans")`) and
    `pub const MONO: iced_core::Font` (`Font::with_name("Liberation Mono")`)
  - `pub fn load_fonts()`: loads both `include_bytes!` TTFs once, through a
    `std::sync::Once`
  - `pub type Renderer = iced_tiny_skia::Renderer;`
    `pub type Element<'a, M> = iced_core::Element<'a, M, iced_core::Theme, Renderer>;`
  - `pub fn rgb565(rgba: [u8; 4]) -> u16`
  - `pub struct Surface { /* renderer, viewport, clip mask, Vec<u32> rgba, Vec<u16> rgb565, last: Option<Vec<Layer>>, last_background */ }`
  - `impl Surface { pub fn new() -> Self; pub fn renderer(&mut self) -> &mut Renderer; pub fn present(&mut self, background: iced_core::Color) -> Vec<hatos_graphics::Rect>; pub fn rgb565_pixels(&self) -> &[u16]; }`.
    `present` runs after `UserInterface::draw`. It computes damage against the
    previous frame's layers, draws only that damage, converts those rectangles to
    RGB565, and returns them in physical pixels, clipped to 1024×768. The first
    frame, or a change of background, gives one full-screen rectangle.

- [ ] **Step 1: Write the failing tests** in `render.rs` `#[cfg(test)]`:
  - `rgb565_packs_known_colours`: `rgb565([0x76,0xe4,0xc0,0xff]) == 0x7738`,
    `rgb565([0x10,0x19,0x22,0xff]) == 0x10c4`, `rgb565([0,0,0,0xff]) == 0`,
    `rgb565([0xff,0xff,0xff,0xff]) == 0xffff`
  - `first_frame_damages_whole_screen`: build a `UserInterface` over
    `container(text("HATOS")).style(bg #101922)`, draw it, then `present`. Assert
    the result is `[Rect{x:0,y:0,width:1024,height:768}]` and that at least one
    pixel is not the background.
  - `identical_frames_report_no_damage`: draw and present the same element twice.
    The second `present` returns `vec![]`.
  - `changed_text_damages_only_its_region`: change the text and present again.
    Every damage rectangle lies inside the text's layout bounds plus 2 px.
  - `mint_quad_reaches_rgb565_buffer`: a 10×10 `#76e4c0` container at (0,0) makes
    `rgb565_pixels()[0] == 0x7738`. This fixes the RGBA channel order.

- [ ] **Step 2: Run.** `cargo nextest run -p hatos-ui render::`. Expected: FAIL
  (the module is empty).

- [ ] **Step 3: Implement `render.rs`.** The tiny-skia pixmap is premultiplied
  RGBA, and our background is opaque, so `rgb565` drops alpha. Then add the
  `build.rs` stub: when `CARGO_CFG_TARGET_ENV == "musl"`, write the 8-byte file
  `!<arch>\n` to `$OUT_DIR/libdl.a` and print
  `cargo:rustc-link-search=native=$OUT_DIR`. Comment it with the spike finding
  above.

- [ ] **Step 4: Run.** `cargo nextest run -p hatos-ui render::` passes. Then
  `cargo build -p hatos-ui --release --target aarch64-unknown-linux-musl`
  succeeds, and `file` says `statically linked`. Then `just check-no-c` passes,
  and `just check-licenses` passes.

- [ ] **Step 5: Commit.** `feat(ui): add Iced tiny-skia render surface with RGB565 damage output`

---

### Task 8: UI state, messages and `update`

**Files:**
- Create: `crates/hatos-ui/src/ui/mod.rs`, `crates/hatos-ui/src/ui/state.rs`
- Modify: `crates/hatos-ui/src/main.rs` (`mod ui;`, with the same `expect(dead_code)`)

**Interfaces:**
- Produces (`ui::state`, re-exported from `ui`):
  - `pub enum Mode { Launcher, Console, Monitor, Notes, Clock, Files, About }`
    with `pub fn from_role(role: &str) -> Mode`. The ids match `hatos_apps`, and
    an unknown role gives `Console`, as the Slint default `"console"` did.
  - `pub struct AppEntry { pub id: &'static str, pub name: &'static str, pub description: &'static str, pub pid: Option<String> }`
  - `pub struct Gauge { pub title: String, pub value: String, pub detail: String, pub fraction: f32, pub available: bool }`
  - `pub struct TerminalView { pub rows: Vec<String>, pub status: String, pub cursor: Option<(u16, u16)> }`
    (row, column; `None` means hidden)
  - `pub struct State { pub mode: Mode, pub app_title: String, pub session_pid: String, pub entries: Vec<AppEntry>, pub readings: Vec<Gauge>, pub terminal: TerminalView, pub note: iced_widget::text_editor::Content<crate::render::Renderer>, pub details: String, pub files_searching: bool, pub big_value: String, pub running_snapshot: String, pub launch_status: String, pub selected: usize, pub path: String, pub query: String }`.
    Also `State::new(mode: Mode) -> State`, with the defaults: `path = "/"`,
    `launch_status = "Choose an app. Scroll down for more."`.
  - `pub enum Direction { Up, Down, Left, Right }`
  - `pub enum Message { Launch(&'static str), Select(usize), Navigate(Direction), Activate, Home, NoteAction(iced_widget::text_editor::Action), PathEdited(String), QueryEdited(String), Browse }`
  - `pub enum Effect { None, Launch(&'static str), Home, NoteEdited(usize), Browse { path: String, query: String }, ScrollToRow(usize) }`
  - `pub fn update(state: &mut State, message: Message) -> Effect`

- [ ] **Step 1: Write the failing tests** in `state.rs`:
  - `navigate_moves_two_per_row_and_clamps`: start at `selected = 0`.
    `Down→2`, `Down→4`, `Down→5` (clamped to the last index), `Up→3`, `Left→2`,
    `Right→3`, `Right→4`, `Right→5`, `Right→5`. Each move returns
    `ScrollToRow(selected / 2)`. The clamp limit is `entries.len() - 1`, not the
    literal 5.
  - `activate_launches_selected_entry`: `selected = 3` and `Activate` gives
    `Effect::Launch(entries[3].id)`.
  - `launch_selects_clicked_tile`: `Launch("files")` sets `selected` to the index
    of `files` and returns `Effect::Launch("files")`.
  - `note_edit_reports_byte_length`: typing `"héllo"` gives
    `Effect::NoteEdited(6)`.
  - `browse_while_searching_is_ignored`: with `files_searching = true`, `Browse`
    gives `Effect::None` and changes nothing.
  - `browse_passes_untrimmed_inputs`: `path "/etc"`, `query " ab "` gives
    `Effect::Browse { path: "/etc", query: " ab " }`.
  - `from_role_maps_known_ids_and_defaults_to_console`.

- [ ] **Step 2: Run.** `cargo nextest run -p hatos-ui ui::state`. Expected: FAIL.

- [ ] **Step 3: Implement `update` and `State::new`.** `Navigate` does nothing
  outside `Mode::Launcher`. `Activate` does nothing when `entries` is empty.

- [ ] **Step 4: Run** the tests again. Expected: PASS.

- [ ] **Step 5: Commit.** `feat(ui): add Iced UI state and update logic`

---

### Task 9: Views

**Files:**
- Create: `crates/hatos-ui/src/ui/style.rs` (palette constants from Global
  Constraints, as `iced_core::Color`, plus container/button/text_input style
  functions)
- Create: `crates/hatos-ui/src/ui/view.rs`
- Create: `crates/hatos-ui/src/ui/icons.rs` (`pub fn icon(id: &str) -> iced_widget::svg::Handle`,
  built from `include_bytes!` of `assets/icons/*.svg`; an unknown id gives `about.svg`)

**Interfaces:**
- Consumes: `State`, `Message`, `Mode` (Task 8); `render::{Element, SANS, MONO}` (Task 7).
- Produces: `pub fn view(state: &State) -> render::Element<'_, Message>` and
  `pub const LAUNCHER_SCROLL: &str = "launcher-grid"` (the scrollable id, used by
  Task 11 for `ScrollToRow`). Also `pub const ROW_HEIGHT: f32 = 228.0`.

The layout matches `ui/main.slint`, element for element:

- Header: the title (`Applications` in launcher mode, otherwise `app_title`), in
  mint. It is 18 px in console mode and 32 px elsewhere. Outside the launcher, add
  a `< Apps` button (80×32 in console mode, 116×40 elsewhere) that sends `Home`.
- Padding and spacing: 16/8 in console mode, 32/16 elsewhere.
- Launcher: a status line, then a 2-column grid of 214 px tiles (row pitch 228,
  gutter 12). Each tile has a 52×52 icon, a 22 px name, a 14 px description, and
  a 12 px "Running / PID n" (mint) or "Launch app" line. The selected tile has a
  mint border. The grid sits in a scrollable with a 4 px mint scrollbar on a
  `#263947` track.
- Monitor: four gauges, 152 px tall, as in the Slint `Gauge` component.
- Console: a `#0d151d` panel with rows in MONO at 16.667 px on an 18 px pitch,
  starting at (12, 12). A 9×2 mint cursor sits at
  `(12 + col*10, 28 + row*18)`. The status line sits 24 px above the bottom.
- Notes: a `text_editor` that wraps, at 22 px.
- Clock: a 94 px centred value.
- Files: path and query `text_input`s. They are disabled while
  `files_searching`, and `on_submit(Browse)`. The details appear in MONO at
  18 px, clipped.
- About and monitor details: wrapped text at 20 px.
- Footer hints and the PID line, as in Slint.

- [ ] **Step 1: Write the failing tests** in `view.rs`. Each one renders the view
  through `render::Surface` (Task 7) and counts pixels in the RGB565 buffer:
  - `every_mode_renders_mint_and_text`: for each `Mode`, at least 100 pixels equal
    `rgb565(#76e4c0)`, and at least 500 pixels are not the background. These are
    the same thresholds `scripts/smoke-rust-gui.py` uses.
  - `selected_tile_has_mint_border`: with `selected = 3`, the pixel at the left
    edge of tile 3 (x = 32, y = 32+48+16+status height+228) is mint.
  - `cursor_hidden_when_none`: in console mode with `cursor: None`, no mint pixels
    appear inside the terminal panel when `status` is empty.
  - `long_details_stay_inside_files_panel`: 400 lines of details leave the footer
    hint's pixels the same as with 1 line.
  - `view_passes_layout_probes`: for each mode, build a `State` that matches a
    fixture `Snapshot`, render it, and require that
    `harness::probes::check(frame, &probes(mode, &snapshot))` is empty. These are
    the Slint-verified probes from Task 5, so layout drift shows up here, before
    the cut-over.

- [ ] **Step 2: Run.** `cargo nextest run -p hatos-ui ui::view`. Expected: FAIL.

- [ ] **Step 3: Implement `style.rs`, `icons.rs` and `view.rs`.**

- [ ] **Step 4: Run** the tests again. Expected: PASS.

- [ ] **Step 5: Commit.** `feat(ui): add Iced views matching the Slint layout`

---

### Task 10: Input translation

**Files:**
- Create: `crates/hatos-ui/src/input.rs`
- Modify: `crates/hatos-ui/src/display.rs` (keep `graphics_mode` and
  `Modifiers`; replace the Slint-specific `key_text` with the module below, and
  keep its US-layout tables and tests)

**Interfaces:**
- Produces:
  - `pub fn key_text(code: u16, shift: bool) -> Option<String>` (printable text
    only; no Slint private-use characters)
  - `pub fn keyboard_event(code: u16, down: bool, modifiers: &display::Modifiers) -> Option<iced_core::Event>`.
    Codes 14/28/15/1/103/108/105/106/102/107/111 map to
    `Named::{Backspace, Enter, Tab, Escape, ArrowUp, ArrowDown, ArrowLeft, ArrowRight, Home, End, Delete}`.
    Printable keys map to `Key::Character` with `text: Some(..)`, and the
    `modifiers` field is set from Shift and Ctrl.
  - `pub fn pointer_event(event: wl_pointer::Event, position: &mut iced_core::Point) -> Option<iced_core::Event>`
    (motion, left button press and release, and vertical axis as
    `ScrollDelta::Pixels { y: -value }`)
  - `pub fn keyboard_message(mode: ui::Mode, event: &iced_core::Event) -> Option<ui::Message>`.
    In launcher mode only, arrow keys give `Navigate`, and Enter or Space gives
    `Activate`.
  - `terminal::key_bytes` now calls `input::key_text`.

- [ ] **Step 1: Move the `display.rs` key tests to `input.rs`.** Replace the
  Slint-character expectations with `keyboard_event` assertions. Add:
  - `arrows_and_enter_map_to_named_keys`
  - `shift_produces_uppercase_text_and_modifier`
  - `pointer_motion_button_and_scroll`: `Axis{value: 10.0}` gives
    `WheelScrolled { delta: Pixels { x: 0.0, y: -10.0 } }`.
  - `keyboard_message_only_navigates_in_launcher`
  - `focused_text_input_captures_arrows`: build the Files view with the path
    field focused. Feed `ArrowDown` through `UserInterface::update`. Its status is
    `Captured`, so the shell's filter never calls `keyboard_message`.
  - `keyboard_leave_resets_modifiers` (move the existing Wayland test here and
    adapt it).

- [ ] **Step 2: Run.** `cargo nextest run -p hatos-ui input::`. Expected: FAIL.

- [ ] **Step 3: Implement.** Keep `key_text_never_panics_for_any_code` and
  `key_table_is_complete` unchanged.

- [ ] **Step 4: Run** the tests again. Expected: PASS, and
  `cargo nextest run -p hatos-ui terminal::` still passes.

- [ ] **Step 5: Commit.** `feat(ui): translate evdev and Wayland input to Iced events`

---

### Task 11: Cut over to Iced and remove Slint

**Files:**
- Create: `crates/hatos-ui/src/shell.rs`
- Modify: `crates/hatos-ui/src/main.rs` (the framebuffer loop now drives `Shell`;
  delete `FramebufferPlatform`, `slint::include_modules!` and the `expect(dead_code)`s)
- Modify: `crates/hatos-ui/src/wayland.rs` (keep the `Client`/`Dispatch` code,
  `activation`, `frame_ready`, `idle_timeout` and `damage_span`; replace the
  `Platform` impl and `MinimalSoftwareWindow` with `pub fn run(shell: Shell) -> io::Result<()>`)
- Modify: `crates/hatos-ui/src/apps.rs`, `files.rs`, `terminal.rs` (take
  `&mut State` instead of `&App`; return `ui::AppEntry`/`ui::Gauge` vectors instead
  of `ModelRc`)
- Delete: `crates/hatos-ui/ui/main.slint`, the Slint part of `build.rs`, the
  `slint`/`slint-build` dependencies, and `[profile.release.package.i-slint-renderer-software]`
- Modify: `deny.toml` (delete every `[[licenses.exceptions]]` entry)
- Modify (docs, same commit): `README.md` (lines 4, 20, 28, 183, 193, 244, 271,
  303 and credits line 379 → Iced, `https://iced.rs`, MIT),
  `docs/{architecture,gui-wayland,launcher,telemetry,testing,development,kernel-build,performance,services,commands,getting-started,creating-crates,README}.md`,
  `AGENTS.md:6` ("multi-app Iced GUI"),
  `assets/header.svg` and `assets/header-dark.svg` (alt and visible text),
  `kernel/crates/hatos-kernel/src/drivers/fb.rs` (comment),
  `scripts/smoke-{wayland,rust-gui,rust-video}.py` (messages only),
  `justfile:53,192,196` (comments),
  `sonar-project.properties:8` (drop `**/*.slint`),
  `crates/hatos-ui/Cargo.toml` description ("Iced launcher…"),
  `apps.rs` About text ("Custom Wayland compositor and Iced apps")

**Interfaces:**
- Consumes everything from Tasks 7-10.
- Produces:
  - `pub struct Shell { state: ui::State, surface: render::Surface, cache: iced_runtime::user_interface::Cache, cursor: iced_core::mouse::Cursor, pending: Vec<iced_core::Event>, sampler: hatos_telemetry::Sampler, next_tick: Instant, search: Option<std::sync::mpsc::Receiver<String>>, role: String, update_count: u32, activation: u64, launch_socket: PathBuf, serial: Box<dyn Write> }`
  - `impl Shell { pub fn new(role: &str) -> Shell` (production: `/run/hatos/launch`, serial = `/dev/ttyAMA0` or `io::sink()` if it won't open); `fn with_io(role: &str, launch_socket: PathBuf, serial: Box<dyn Write>) -> Shell` (test seam; `apps::request_to` becomes `pub(crate)`); `impl Shell { pub fn push(&mut self, event: iced_core::Event); pub fn evdev_key(&mut self, code: u16, down: bool, modifiers: &display::Modifiers); pub fn poll(&mut self, now: Instant, active: bool); pub fn frame(&mut self) -> Vec<hatos_graphics::Rect>; pub fn pixels(&self) -> &[u16]; pub fn next_deadline(&self, now: Instant) -> Option<Duration>; }`
  - `frame()` does one UI pass: it builds the `UserInterface` from the cache, runs
    `update` with the pending events, sends `keyboard_message` only for events
    whose status is `Ignored`, applies each `Message` through `ui::update`, runs
    each `Effect`, then draws and returns `surface.present(bg)`. Running effects
    covers `apps::request`, the `NOTES EDIT` serial line, starting a
    `files::start_search`, and `scroll_to(LAUNCHER_SCROLL, y = row * ROW_HEIGHT)`
    through `UserInterface::operate`. If any message changed the state, `frame()`
    rebuilds the UI once more before drawing.
  - `poll()` replaces `slint::Timer`. It calls `terminal::update(&mut state)`
    every time, and `files::poll(&mut state, &mut search)` every time. Once per
    second, and only when `active`, it calls `apps::update` and does the monitor
    sampling. That sampling resets the `Sampler` when
    `wayland::activation_epoch()` changes, and writes `TELEMETRY UPDATE` on ticks
    2 and 3, as `main.rs` does now.
  - `evdev_key()` first offers the key to `terminal::key`, and pushes
    `input::keyboard_event` only when the terminal doesn't take it.
  - `next_deadline()` returns the time to `next_tick`, or `Some(16 ms)` while a
    search is pending. `wayland::idle_timeout` uses it in place of
    `slint::platform::duration_until_next_timer_update`.

- [ ] **Step 0: Add `harness/iced.rs`.** `pub struct IcedHarness` implements
  `UiHarness` over `Shell::with_env(role, env)` and has a mock clock passed to
  `poll`. Add `parity_tests!(IcedHarness)`. Run
  `cargo nextest run -p hatos-ui harness::`. Every scenario must pass on **both**
  harnesses before Slint is removed. A scenario that fails only on Iced is a bug
  in the port; do not weaken the scenario. Then remove `SlintHarness` and
  `parity_tests!(SlintHarness)` in the same commit that deletes Slint.

- [ ] **Step 1: Write the failing tests** in `shell.rs`:
  - `launcher_enter_requests_selected_app`: bind a `UnixDatagram` in a
    `tempfile` directory and build `Shell::with_io("launcher", that_path, ..)`.
    Then `evdev_key(108, true, &Modifiers::default())` (Down), `frame()`, the same call with code 28 (Enter)
    and `frame()` together send exactly the bytes of `hatos_apps::APPS[2].id` to
    the socket.
  - `idle_shell_produces_no_damage_after_first_frame`.
  - `telemetry_marker_on_second_and_third_tick`: build `with_io("monitor", .., shared Vec<u8> writer)`. Then
    `poll` at t0+1 s, +2 s, +3 s and +4 s writes exactly the two lines that start `TELEMETRY UPDATE 2: ` and `TELEMETRY UPDATE 3: `.
  - `search_result_arrives_through_poll`: start a search on a temporary directory,
    then call `poll` until `files_searching` is false. `details` contains the
    expected path.

- [ ] **Step 2: Run.** `cargo nextest run -p hatos-ui shell::`. Expected: FAIL.

- [ ] **Step 3: Implement `shell.rs`, then port the code.** Port `apps`, `files`
  and `terminal`. `terminal::Console` drops its `slint::Weak<App>`, and
  `install`, `update` and `key` take `&mut State` or return a `TerminalView`.
  Rewrite the `main.rs` fb loop as: read evdev → `shell.evdev_key`, then
  `shell.poll`, then `shell.frame()`, then write the damaged spans of
  `shell.pixels()` to `/dev/fb0` at a stride of 2048, then sleep 16 ms. Rewrite
  the Wayland loop around the same calls, keeping `damage_span` and the
  `wl_surface.damage_buffer` path. Then remove Slint and the `deny.toml`
  exceptions, and make the documentation edits listed above.

- [ ] **Step 4: Verify.**
  - `cargo tree -p hatos-ui | grep -ci slint` prints `0`.
  - `grep -rIil slint --exclude-dir={target,build,linux} --exclude=Cargo.lock --exclude=worklog.md --exclude-dir=docs/superpowers .`
    prints nothing.
  - `just check` passes, including `check-licenses` with no exceptions.
  - `just check-no-c` passes.

- [ ] **Step 5: Commit.** `feat(ui)!: replace Slint with Iced tiny-skia renderer`.
  The commit body explains the licence motivation and the `libdl.a` stub.

---

### Task 12: QEMU, Pi 3 B and performance checks, worklog, PR

**Files:**
- Modify: `docs/performance.md` (new measurements), `worklog.md` (append only)

- [ ] **Step 0: Compare against the baseline.** Run `just ui-compare`, which
  runs `smoke-launcher.py --compare docs/baselines/qemu-ui-slint.json`. It
  passes. Run `cargo llvm-cov nextest -p hatos-ui --summary-only`. No surviving
  file (`apps.rs`, `files.rs`, `terminal.rs`, `display.rs`/`input.rs`,
  `wayland.rs`) has lower line coverage than in
  `docs/baselines/hatos-ui-coverage-slint.txt`. Run `just ui-snapshots` and
  review the Iced PPMs next to the Slint PPMs from Task 5.

- [ ] **Step 1: Run the QEMU checks.** `just smoke-gui` passes (Rust kernel:
  `/dev/fb0`, Wayland, launcher markers, at least 100 mint pixels). Then
  `HATOS_KERNEL=linux just smoke-wayland` prints its `PASS:` line, which covers
  the terminal round trip and four live gauges. Then `just smoke-rust-video`
  passes, which confirms the launcher comes back after the HDMI overlay closes.

- [ ] **Step 2: Run the hardware check.** `just smoke-pi3-gui` on the physical
  Pi 3 B, using the Flint capture card. It passes.

- [ ] **Step 3: Measure.** Use `just` launcher benchmark
  (`scripts/smoke-launcher.py --benchmark`) to compare against the last Slint
  numbers in `docs/performance.md`. Record the stripped `hatos-ui` binary size,
  launcher cold-start time, and idle CPU. If idle CPU is above Slint's, Review
  Focus item 2 is the first place to look.

- [ ] **Step 4: Update the docs and worklog.** Write the `performance.md`
  numbers. Append a dated `worklog.md` entry covering why Slint was replaced
  (licence), the softbuffer/`libdl.a` finding, the damage approach, and the
  measurements.

- [ ] **Step 5: Commit, push branch `Iced`, and open the PR.** The PR body
  summarises Tasks 7-12 and links the licence-gate PR. Merge once `check`,
  SonarCloud and CodeRabbit pass.

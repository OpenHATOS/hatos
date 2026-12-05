use super::UiHarness;
use super::{fixture_env, geometry::tile_rect, unix_listener};
use std::{fs, time::Duration};

fn press(h: &mut impl UiHarness, key: u16) {
    h.key(key, true);
    h.key(key, false);
}
fn receive(socket: &std::os::unix::net::UnixDatagram) -> String {
    let mut buf = [0; 128];
    let n = socket.recv(&mut buf).unwrap();
    String::from_utf8(buf[..n].to_vec()).unwrap()
}
fn click_tile(h: &mut impl UiHarness, index: usize) {
    let r = tile_rect(index);
    h.click(
        f32::from(u16::try_from(r.x + r.width / 2).unwrap()),
        f32::from(u16::try_from(r.y + r.height / 2).unwrap()),
    );
}
fn launcher_lists_catalog_in_order<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let h = H::start("launcher", env);
    assert_eq!(
        h.snapshot()
            .entries
            .into_iter()
            .map(|e| e.0)
            .collect::<Vec<_>>(),
        hatos_apps::APPS.iter().map(|a| a.id).collect::<Vec<_>>()
    );
}
fn launcher_arrows_move_in_two_column_grid<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let mut h = H::start("launcher", env);
    h.frame();
    for (key, selected) in [
        (108, 2),
        (108, 4),
        (108, 5),
        (103, 3),
        (105, 2),
        (106, 3),
        (106, 4),
        (106, 5),
    ] {
        press(&mut h, key);
        assert_eq!(h.snapshot().selected, selected);
    }
}
fn launcher_enter_sends_selected_id<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let socket = unix_listener(d.path());
    let mut h = H::start("launcher", env);
    h.frame();
    press(&mut h, 108);
    press(&mut h, 28);
    assert_eq!(receive(&socket), hatos_apps::APPS[2].id);
}
fn launcher_space_also_launches<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let socket = unix_listener(d.path());
    let mut h = H::start("launcher", env);
    h.frame();
    press(&mut h, 57);
    assert_eq!(receive(&socket), hatos_apps::APPS[0].id);
}
fn launcher_click_tile_launches_and_selects<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let socket = unix_listener(d.path());
    let mut h = H::start("launcher", env);
    h.frame();
    click_tile(&mut h, 3);
    assert_eq!(receive(&socket), hatos_apps::APPS[3].id);
    assert_eq!(h.snapshot().selected, 3);
}
fn launcher_status_counts_running_and_rejected<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let mut h = H::start("launcher", env.clone());
    fs::write(
        env.run_dir.join("running"),
        "launcher 1\nnotes 2\nclock 3\n",
    )
    .unwrap();
    fs::write(env.run_dir.join("rejected"), "files").unwrap();
    h.advance(Duration::from_secs(1));
    assert_eq!(
        h.snapshot().launch_status,
        "Could not open files. 2 running."
    );
}
fn launcher_entries_refresh_on_running_change<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let mut h = H::start("launcher", env.clone());
    fs::write(env.run_dir.join("running"), "notes 123\n").unwrap();
    h.advance(Duration::from_secs(1));
    assert_eq!(h.snapshot().entries[2].1.as_deref(), Some("123"));
}
fn launcher_wheel_scroll_reveals_last_row<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let socket = unix_listener(d.path());
    let mut h = H::start("launcher", env);
    h.frame();
    let tile = tile_rect(5);
    let x = f32::from(u16::try_from(tile.x + tile.width / 2).unwrap());
    let y = f32::from(u16::try_from(tile.y - 40).unwrap());
    h.scroll(x, y, -400.0);
    h.frame();
    h.click(x, y);
    assert_eq!(receive(&socket), hatos_apps::APPS[5].id);
}
fn launcher_keyboard_selection_scrolls_into_view<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let socket = unix_listener(d.path());
    let mut h = H::start("launcher", env);
    h.frame();
    for _ in 0..3 {
        press(&mut h, 108);
    }
    assert_eq!(h.snapshot().selected, 5);
    let frame = h.frame();
    assert!(highlight_matches_app(
        &frame,
        |x, y| {
            h.click(f32::from(x), f32::from(y));
            receive(&socket)
        },
        hatos_apps::APPS[5].id
    ));
}
fn highlight_matches_app(
    frame: &super::Frame,
    launch: impl FnOnce(u16, u16) -> String,
    expected: &str,
) -> bool {
    let tile = tile_rect(5);
    let rows: Vec<_> = (131..710)
        .filter(|&y| {
            (tile.x + 30..tile.x + tile.width - 30)
                .filter(|&x| is_mint(frame.pixels[y * 1024 + x]))
                .count()
                > 200
        })
        .collect();
    let Some(&top) = rows.first() else {
        return false;
    };
    if !rows
        .iter()
        .any(|&bottom| (210..=216).contains(&bottom.saturating_sub(top)))
    {
        return false;
    }
    let failures = super::probes::check(
        frame,
        &[super::probes::Probe {
            name: "scrolled selected tile",
            rect: hatos_graphics::Rect {
                x: 518,
                y: top,
                width: 467,
                height: 214,
            },
            expect: super::probes::Expect::Border(super::probes::mint()),
        }],
    );
    failures.is_empty()
        && launch(
            u16::try_from(tile.x + tile.width / 2).unwrap(),
            u16::try_from(top + 107).unwrap(),
        ) == expected
}

fn is_mint(pixel: u16) -> bool {
    let red = ((pixel >> 11) & 31) * 255 / 31;
    let green = ((pixel >> 5) & 63) * 255 / 63;
    let blue = (pixel & 31) * 255 / 31;
    green >= 140 && blue >= 90 && green > red + 40
}
fn app_title_comes_from_catalog<H: UiHarness>() {
    for app in &hatos_apps::APPS {
        let d = tempfile::tempdir().unwrap();
        let (env, _) = fixture_env(d.path());
        let h = H::start(app.id, env);
        assert_eq!(h.snapshot().title, app.name);
    }
}
fn home_button_requests_launcher<H: UiHarness>() {
    for role in ["console", "notes"] {
        let d = tempfile::tempdir().unwrap();
        let (env, _) = fixture_env(d.path());
        let socket = unix_listener(d.path());
        let mut h = H::start(role, env);
        h.frame();
        let r = super::geometry::home_button(role);
        h.click(
            f32::from(u16::try_from(r.x + r.width / 2).unwrap()),
            f32::from(u16::try_from(r.y + r.height / 2).unwrap()),
        );
        assert_eq!(receive(&socket), "launcher");
    }
}
fn monitor_starts_with_four_readings<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let h = H::start("monitor", env);
    assert_eq!(h.snapshot().readings.len(), 4);
}
fn monitor_logs_telemetry_on_ticks_2_and_3_only<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, serial) = fixture_env(d.path());
    let mut h = H::start("monitor", env);
    for _ in 0..5 {
        h.advance(Duration::from_secs(1));
    }
    let text = String::from_utf8(serial.borrow().clone()).unwrap();
    let lines = text.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("TELEMETRY UPDATE 2: "));
    assert!(lines[1].starts_with("TELEMETRY UPDATE 3: "));
}
fn monitor_pauses_while_inactive<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, serial) = fixture_env(d.path());
    let mut h = H::start("monitor", env);
    h.frame();
    let before = h.snapshot().readings;
    h.set_active(false);
    h.advance(Duration::from_secs(3));
    assert_eq!(h.snapshot().readings, before);
    assert!(serial.borrow().is_empty());
}
fn clock_formats_proc_uptime<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let h = H::start("clock", env);
    assert_eq!(h.snapshot().big_value, "01:01:01");
}
fn clock_shows_placeholder_when_uptime_unreadable<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    fs::remove_file(env.proc_dir.join("uptime")).unwrap();
    let h = H::start("clock", env);
    assert_eq!(h.snapshot().big_value, "--:--:--");
}
fn notes_typing_updates_note_and_logs_bytes<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, serial) = fixture_env(d.path());
    let mut h = H::start("notes", env);
    h.frame();
    h.type_text("héllo");
    assert_eq!(h.snapshot().note, "héllo");
    let text = String::from_utf8(serial.borrow().clone()).unwrap();
    assert_eq!(text.lines().last(), Some("NOTES EDIT: 6 bytes"));
}
fn notes_backspace_edits<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let mut h = H::start("notes", env);
    h.frame();
    h.type_text("hello");
    press(&mut h, 14);
    assert_eq!(h.snapshot().note, "hell");
}
fn files_starts_with_sorted_root_listing<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let h = H::start("files", env);
    assert_eq!(h.snapshot().details, "alpha.txt\nbeta\nzeta.md");
}
fn files_enter_in_path_lists_that_directory<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let root = env.files_root.to_string_lossy().into_owned();
    let mut h = H::start("files", env);
    h.frame();
    let r = super::geometry::path_input();
    h.click(
        f32::from(u16::try_from(r.x + r.width - 20).unwrap()),
        f32::from(u16::try_from(r.y + r.height / 2).unwrap()),
    );
    for _ in root.chars() {
        press(&mut h, 14);
    }
    h.type_text(&format!("{root}/beta"));
    press(&mut h, 28);
    assert_eq!(h.snapshot().details, "gamma.rs");
}
fn files_query_runs_search<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (mut env, _) = fixture_env(d.path());
    let control = super::controlled_search(&mut env);
    let mut h = H::start("files", env);
    h.frame();
    let r = super::geometry::query_input();
    h.click(
        f32::from(u16::try_from(r.x + 20).unwrap()),
        f32::from(u16::try_from(r.y + r.height / 2).unwrap()),
    );
    h.type_text("gam");
    press(&mut h, 28);
    assert!(h.snapshot().files_searching);
    control.borrow_mut().complete("beta/gamma.rs");
    assert!(super::run_until(&mut h, Duration::from_secs(3), |s| !s.files_searching));
    assert!(h.snapshot().details.contains("gamma.rs"));
}
fn files_inputs_ignore_typing_while_searching<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (mut env, _) = fixture_env(d.path());
    let control = super::controlled_search(&mut env);
    let mut h = H::start("files", env);
    h.frame();
    let path = super::geometry::path_input();
    let query = super::geometry::query_input();
    let click = |h: &mut H, r: hatos_graphics::Rect| {
        h.click(
            f32::from(u16::try_from(r.x + 20).unwrap()),
            f32::from(u16::try_from(r.y + r.height / 2).unwrap()),
        );
    };
    click(&mut h, query);
    h.type_text("gam");
    press(&mut h, 28);
    assert!(h.snapshot().files_searching);
    let before = h.snapshot();
    assert_eq!(before.files_query, "gam");
    assert_eq!(
        control.borrow().requests,
        [(before.files_path.clone(), "gam".to_owned())]
    );
    h.type_text("xxx");
    press(&mut h, 28);
    click(&mut h, path);
    h.type_text("xxx");
    press(&mut h, 28);
    let after = h.snapshot();
    assert_eq!(after.files_path, before.files_path);
    assert_eq!(after.files_query, before.files_query);
    assert_eq!(control.borrow().requests.len(), 1);
    control.borrow_mut().complete("first result");
    assert!(super::run_until(&mut h, Duration::from_secs(3), |s| !s
        .files_searching
        && s.details == "first result"));
    click(&mut h, query);
    press(&mut h, 28);
    assert!(h.snapshot().files_searching);
    assert_eq!(
        control.borrow().requests,
        [
            (before.files_path.clone(), "gam".to_owned()),
            (before.files_path.clone(), "gam".to_owned())
        ]
    );
    control.borrow_mut().complete("second result");
    assert!(super::run_until(&mut h, Duration::from_secs(3), |s| !s
        .files_searching
        && s.details == "second result"));
}
fn files_arrows_in_input_do_not_change_anything_else<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let root = env.files_root.to_string_lossy().into_owned();
    fs::create_dir_all(env.files_root.join("beta")).unwrap();
    let socket = unix_listener(d.path());
    socket.set_nonblocking(true).unwrap();
    let mut h = H::start("files", env);
    h.frame();
    let r = super::geometry::path_input();
    h.click(
        f32::from(u16::try_from(r.x + r.width - 20).unwrap()),
        f32::from(u16::try_from(r.y + r.height / 2).unwrap()),
    );
    h.type_text("/bta");
    for key in [103, 108, 105, 105] {
        let before = h.snapshot();
        press(&mut h, key);
        let after = h.snapshot();
        assert_eq!(after.selected, before.selected);
        assert_eq!(after.details, before.details);
        assert_eq!(after.files_path, before.files_path);
        assert_eq!(after.files_query, before.files_query);
        assert_eq!(
            socket.recv(&mut [0; 64]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    h.type_text("e");
    assert_eq!(h.snapshot().files_path, format!("{root}/beta"));
    let before = h.snapshot();
    press(&mut h, 106);
    let after = h.snapshot();
    assert_eq!(after.details, before.details);
    assert_eq!(after.selected, before.selected);
    assert_eq!(after.files_path, before.files_path);
    assert_eq!(after.files_query, before.files_query);
    assert_eq!(
        socket.recv(&mut [0; 64]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    h.type_text("X");
    assert_eq!(h.snapshot().files_path, format!("{root}/betXa"));
    press(&mut h, 14);
    assert_eq!(h.snapshot().files_path, format!("{root}/beta"));
    press(&mut h, 28);
    assert_eq!(h.snapshot().details, "gamma.rs");
}
fn about_shows_kernel_version<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let h = H::start("about", env);
    assert!(h.snapshot().details.contains("Linux version test"));
}
fn console_echo_round_trip<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let mut h = H::start("console", env);
    h.frame();
    h.type_text("echo hatos-$((40+2))");
    press(&mut h, 28);
    assert!(super::run_until(&mut h, Duration::from_secs(3), |s| s
        .terminal_rows
        .iter()
        .any(|r| r.contains("hatos-42"))));
}
fn console_cursor_tracks_input<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let mut h = H::start("console", env);
    h.frame();
    assert!(super::run_until(&mut h, Duration::from_secs(3), |s| s
        .cursor
        .is_some()));
    let before = h.snapshot().cursor.unwrap();
    h.type_text("abc");
    assert!(super::run_until(&mut h, Duration::from_secs(3), |s| s
        .cursor
        .is_some_and(|c| c.1 == before.1 + 3)));
}
fn console_exit_shows_restart_status<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let mut h = H::start("console", env);
    h.frame();
    h.type_text("exit");
    press(&mut h, 28);
    assert!(super::run_until(&mut h, Duration::from_secs(3), |s| s
        .terminal_status
        .contains("Press Enter to start a new shell")));
    assert_eq!(h.snapshot().cursor, None);
}
fn console_enter_restarts_after_exit<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let mut h = H::start("console", env);
    h.frame();
    super::wait_for_shell_prompt(&mut h);
    h.type_text("exit");
    press(&mut h, 28);
    assert!(super::run_until(&mut h, Duration::from_secs(3), |s| s
        .terminal_status
        .contains("Press Enter")));
    press(&mut h, 28);
    super::wait_for_shell_prompt(&mut h);
    h.type_text("echo restarted");
    press(&mut h, 28);
    assert!(super::run_until(&mut h, Duration::from_secs(3), |s| s
        .terminal_rows
        .iter()
        .any(|r| r.trim() == "restarted")));
}
fn console_ctrl_c_sends_etx<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let mut h = H::start("console", env);
    h.frame();
    assert!(
        super::run_until(&mut h, Duration::from_secs(3), |s| s
            .terminal_rows
            .iter()
            .any(|r| r.contains("hatos> "))),
        "{:?}",
        h.snapshot().terminal_rows
    );
    h.type_text("sh -c 'printf \"CAT-READY\\n\"; exec cat'");
    press(&mut h, 28);
    assert!(super::run_until(&mut h, Duration::from_secs(3), |s| s
        .terminal_rows
        .iter()
        .any(|r| r.trim() == "CAT-READY")));
    let prompt_count = h
        .snapshot()
        .terminal_rows
        .iter()
        .filter(|r| r.contains("hatos> "))
        .count();
    h.key(29, true);
    press(&mut h, 46);
    h.key(29, false);
    assert!(
        super::run_until(&mut h, Duration::from_secs(3), |s| s
            .terminal_rows
            .iter()
            .filter(|r| r.contains("hatos> "))
            .count()
            > prompt_count),
        "{:?}",
        h.snapshot().terminal_rows
    );
    h.type_text("echo after-interrupt");
    press(&mut h, 28);
    assert!(super::run_until(&mut h, Duration::from_secs(3), |s| s
        .terminal_rows
        .iter()
        .any(|r| r.trim() == "after-interrupt")));
}
fn every_mode_has_mint_and_light_text<H: UiHarness>() {
    for role in std::iter::once("launcher").chain(hatos_apps::APPS.iter().map(|a| a.id)) {
        let d = tempfile::tempdir().unwrap();
        let (env, _) = fixture_env(d.path());
        let mut h = H::start(role, env);
        if role == "console" {
            assert!(super::run_until(&mut h, Duration::from_secs(3), |s| s
                .cursor
                .is_some()));
        }
        let pixels = h.frame().pixels;
        let mint = pixels
            .iter()
            .filter(|&&p| {
                let red = ((p >> 11) & 31) * 255 / 31;
                let green = ((p >> 5) & 63) * 255 / 63;
                let blue = (p & 31) * 255 / 31;
                green >= 140 && blue >= 90 && green > red + 40
            })
            .count();
        let light = pixels
            .iter()
            .filter(|&&p| {
                ((p >> 11) & 31) * 255 / 31 > 160
                    && ((p >> 5) & 63) * 255 / 63 > 160
                    && (p & 31) * 255 / 31 > 160
            })
            .count();
        assert!(mint >= 100, "{role}: {mint}");
        assert!(
            light >= if role == "console" { 100 } else { 500 },
            "{role}: {light}"
        );
    }
}
fn idle_second_frame_is_not_damaged<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let mut h = H::start("notes", env);
    h.type_text("A non-empty note");
    assert_eq!(h.snapshot().note, "A non-empty note");
    assert!(h.frame().damaged);
    assert!(!h.frame().damaged);
}
fn state_change_damages_frame<H: UiHarness>() {
    let d = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(d.path());
    let mut h = H::start("notes", env);
    h.frame();
    h.type_text("a");
    assert!(h.frame().damaged);
}
fn deterministic_gauge_layouts<H: UiHarness>() {
    let dir = tempfile::tempdir().unwrap();
    let (env, _) = fixture_env(dir.path());
    let mut h = H::start("monitor", env);
    for (fractions, available) in [
        ([0.25, 0.5, 0.75, 0.4], [true; 4]),
        ([0.0; 4], [true; 4]),
        ([1.0; 4], [true; 4]),
        ([0.5; 4], [false; 4]),
    ] {
        h.set_gauges(fractions, available);
        let frame = h.frame();
        let failures =
            super::probes::check(&frame, &super::probes::probes("monitor", &h.snapshot()));
        assert!(
            failures.is_empty(),
            "{fractions:?} {available:?}: {failures:?}"
        );
    }
}
fn layout_probes_accept_translated_frames<H: UiHarness>() {
    for role in std::iter::once("launcher").chain(hatos_apps::APPS.iter().map(|a| a.id)) {
        let dir = tempfile::tempdir().unwrap();
        let (env, _) = fixture_env(dir.path());
        let mut h = H::start(role, env);
        if role == "console" {
            assert!(super::run_until(&mut h, Duration::from_secs(3), |s| s
                .cursor
                .is_some()));
        }
        let frame = h.frame();
        for delta in [-2isize, 2] {
            let mut shifted = super::Frame {
                pixels: vec![0; 1024 * 768],
                damaged: true,
            };
            for y in 0..768usize {
                for x in 0..1024usize {
                    if let (Some(xx), Some(yy)) =
                        (x.checked_add_signed(delta), y.checked_add_signed(delta))
                        && xx < 1024
                        && yy < 768
                    {
                        shifted.pixels[yy * 1024 + xx] = frame.pixels[y * 1024 + x];
                    }
                }
            }
            let failures =
                super::probes::check(&shifted, &super::probes::probes(role, &h.snapshot()));
            assert!(failures.is_empty(), "{role}, shift {delta}: {failures:?}");
        }
    }
}
fn layout_probes_hold_in_every_mode<H: UiHarness>() {
    for role in std::iter::once("launcher").chain(hatos_apps::APPS.iter().map(|a| a.id)) {
        let dir = tempfile::tempdir().unwrap();
        let (env, _) = fixture_env(dir.path());
        let mut h = H::start(role, env);
        if role == "console" {
            assert!(super::run_until(&mut h, Duration::from_secs(3), |s| s
                .cursor
                .is_some()));
        }
        let frame = h.frame();
        let failures = super::probes::check(&frame, &super::probes::probes(role, &h.snapshot()));
        assert!(failures.is_empty(), "{role}: {failures:?}");
    }
}
macro_rules! parity_cases { ($harness:ty; $($name:ident),+ $(,)?) => { $(#[test] fn $name() { super::$name::<$harness>(); })+ }; }
macro_rules! parity_tests {
    ($harness:ty) => {
        parity_cases!($harness; deterministic_gauge_layouts, layout_probes_hold_in_every_mode, every_mode_has_mint_and_light_text, idle_second_frame_is_not_damaged, state_change_damages_frame, monitor_starts_with_four_readings, monitor_logs_telemetry_on_ticks_2_and_3_only, monitor_pauses_while_inactive, clock_formats_proc_uptime, clock_shows_placeholder_when_uptime_unreadable, notes_typing_updates_note_and_logs_bytes, notes_backspace_edits, files_starts_with_sorted_root_listing, files_enter_in_path_lists_that_directory, files_query_runs_search, files_inputs_ignore_typing_while_searching, files_arrows_in_input_do_not_change_anything_else, about_shows_kernel_version, console_echo_round_trip, console_cursor_tracks_input, console_exit_shows_restart_status, console_enter_restarts_after_exit, console_ctrl_c_sends_etx, app_title_comes_from_catalog, home_button_requests_launcher, launcher_lists_catalog_in_order, launcher_arrows_move_in_two_column_grid, launcher_enter_sends_selected_id, launcher_space_also_launches, launcher_click_tile_launches_and_selects, launcher_status_counts_running_and_rejected, launcher_entries_refresh_on_running_change, launcher_wheel_scroll_reveals_last_row, launcher_keyboard_selection_scrolls_into_view);
    };
}
mod iced_tests {
    use crate::harness::IcedHarness;
    parity_tests!(IcedHarness);

    #[test]
    fn layout_probes_accept_translated_frames() {
        super::layout_probes_accept_translated_frames::<IcedHarness>();
    }
}

#[test]
fn wrong_highlighted_tile_is_rejected() {
    let mut frame = super::Frame {
        pixels: vec![0; 1024 * 768],
        damaged: true,
    };
    for x in 518..985 {
        frame.pixels[200 * 1024 + x] = super::probes::mint();
        frame.pixels[413 * 1024 + x] = super::probes::mint();
    }
    for y in 200..414 {
        frame.pixels[y * 1024 + 518] = super::probes::mint();
        frame.pixels[y * 1024 + 984] = super::probes::mint();
    }
    assert!(!highlight_matches_app(
        &frame,
        |_, _| "clock".into(),
        "about"
    ));
    assert!(highlight_matches_app(
        &frame,
        |_, _| "about".into(),
        "about"
    ));
}

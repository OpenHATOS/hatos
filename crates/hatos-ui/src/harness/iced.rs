use super::{Frame, Snapshot, UiHarness};
use crate::{display::Modifiers, env::Env, shell::Shell};
use iced_core::{Event, Point, keyboard, mouse};
use std::time::{Duration, Instant};

pub struct IcedHarness {
    shell: Shell,
    role: String,
    modifiers: Modifiers,
    now: Instant,
    active: bool,
    epoch: u64,
    damaged: bool,
    presented: bool,
}

impl IcedHarness {
    fn render(&mut self) {
        if self.active || !self.presented {
            self.damaged |= !self.shell.frame().is_empty();
            self.presented = true;
        }
    }

    fn event(&mut self, event: Event) {
        self.shell.push(event);
        if self.active {
            self.render();
        }
    }
}

impl UiHarness for IcedHarness {
    fn start(role: &str, env: Env) -> Self {
        let mut shell = Shell::with_env(role, env);
        let now = Instant::now();
        shell.poll(now, true, 0);
        Self {
            shell,
            role: role.into(),
            modifiers: Modifiers::default(),
            now,
            active: true,
            epoch: 0,
            damaged: false,
            presented: false,
        }
    }

    fn key(&mut self, evdev: u16, down: bool) {
        self.shell.evdev_key(evdev, down, &mut self.modifiers);
        if self.active {
            self.render();
        }
    }

    fn type_text(&mut self, text: &str) {
        if self.shell.type_terminal(text) {
            return;
        }
        for ch in text.chars() {
            let value: iced_core::SmolStr = ch.to_string().into();
            let key = keyboard::Key::Character(value.clone());
            self.event(Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                text: Some(value),
                physical_key: keyboard::key::Physical::Unidentified(
                    keyboard::key::NativeCode::Unidentified,
                ),
                location: keyboard::Location::Standard,
                modifiers: keyboard::Modifiers::empty(),
                repeat: false,
            }));
        }
    }

    fn click(&mut self, x: f32, y: f32) {
        self.shell.push(Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(x, y),
        }));
        self.shell.push(Event::Mouse(mouse::Event::ButtonPressed(
            mouse::Button::Left,
        )));
        self.event(Event::Mouse(mouse::Event::ButtonReleased(
            mouse::Button::Left,
        )));
    }

    fn scroll(&mut self, x: f32, y: f32, dy: f32) {
        self.shell.push(Event::Mouse(mouse::Event::CursorMoved {
            position: Point::new(x, y),
        }));
        self.event(Event::Mouse(mouse::Event::WheelScrolled {
            delta: mouse::ScrollDelta::Pixels { x: 0.0, y: dy },
        }));
    }

    fn set_active(&mut self, active: bool) {
        if active && !self.active {
            self.epoch = self.epoch.wrapping_add(1);
        }
        self.active = active;
    }

    fn set_gauges(&mut self, fractions: [f32; 4], available: [bool; 4]) {
        self.shell
            .set_gauges(std::array::from_fn(|index| hatos_telemetry::Reading {
                title: format!("Gauge {index}"),
                value: "42".into(),
                detail: "Test reading".into(),
                fraction: f64::from(fractions[index]),
                available: available[index],
            }));
    }

    fn advance(&mut self, by: Duration) {
        self.now += by;
        self.shell.poll(self.now, self.active, self.epoch);
    }

    fn wait_for_progress(&mut self, timeout: Duration) {
        self.shell.wait_for_progress(timeout);
    }

    fn frame(&mut self) -> Frame {
        self.shell.poll(self.now, self.active, self.epoch);
        self.render();
        Frame {
            pixels: self.shell.pixels().to_vec(),
            damaged: std::mem::take(&mut self.damaged),
        }
    }

    fn snapshot(&self) -> Snapshot {
        let state = &self.shell.state;
        Snapshot {
            mode: self.role.clone(),
            title: state.app_title.clone(),
            entries: state
                .entries
                .iter()
                .map(|entry| (entry.id.clone(), entry.pid.clone()))
                .collect(),
            selected: state.selected,
            launch_status: state.launch_status.clone(),
            details: state.details.clone(),
            note: state.note.text(),
            big_value: state.big_value.clone(),
            readings: state
                .readings
                .iter()
                .map(|reading| {
                    (
                        reading.title.clone(),
                        reading.value.clone(),
                        reading.available,
                    )
                })
                .collect(),
            reading_fractions: state
                .readings
                .iter()
                .map(|reading| reading.fraction)
                .collect(),
            terminal_rows: state.terminal.rows.clone(),
            terminal_status: state.terminal.status.clone(),
            cursor: state.terminal.cursor,
            files_searching: state.files_searching,
            files_path: state.path.clone(),
            files_query: state.query.clone(),
        }
    }
}

#[test]
fn search_result_waits_for_activation_before_drawing() {
    use super::{controlled_search, fixture_env, geometry};

    let dir = tempfile::tempdir().unwrap();
    let (mut env, _) = fixture_env(dir.path());
    let control = controlled_search(&mut env);
    let mut harness = IcedHarness::start("files", env);
    harness.frame();
    let field = geometry::query_input();
    harness.click(
        f32::from(u16::try_from(field.x + 30).unwrap()),
        f32::from(u16::try_from(field.y + 20).unwrap()),
    );
    harness.type_text("gamma");
    harness.key(28, true);
    let searching_frame = harness.frame();
    assert!(harness.snapshot().files_searching);

    harness.set_active(false);
    control.borrow_mut().complete("beta/gamma.rs");
    let hidden_frame = harness.frame();
    assert_eq!(harness.snapshot().details, "beta/gamma.rs");
    assert!(!hidden_frame.damaged);
    assert_eq!(hidden_frame.pixels, searching_frame.pixels);

    harness.set_active(true);
    assert!(harness.frame().damaged);
}

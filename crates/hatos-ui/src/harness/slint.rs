use super::{Frame, Snapshot, UiHarness};
use crate::{
    App, TelemetryState, apps, display, env::Env, files, gauge_model, telemetry_tick, terminal,
};
use slint::{
    ComponentHandle, Model,
    platform::{
        Platform, PointerEventButton, WindowAdapter, WindowEvent,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel},
    },
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

struct TestPlatform {
    window: Rc<RefCell<Rc<MinimalSoftwareWindow>>>,
    clock: Rc<Cell<Duration>>,
}
impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.borrow().clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.clock.get()
    }
}
pub struct SlintHarness {
    app: App,
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
    telemetry: Rc<RefCell<TelemetryState>>,
    _timer: slint::Timer,
    pixels: Vec<Rgb565Pixel>,
    modifiers: display::Modifiers,
    active: Rc<Cell<bool>>,
    epoch: Rc<Cell<u64>>,
    initial: bool,
    console: bool,
}
impl UiHarness for SlintHarness {
    fn start(role: &str, env: Env) -> Self {
        thread_local! {
            static PLATFORM: (Rc<RefCell<Rc<MinimalSoftwareWindow>>>, Rc<Cell<Duration>>) = {
                let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
                window.set_size(slint::PhysicalSize::new(1024, 768));
                let window = Rc::new(RefCell::new(window));
                let clock = Rc::new(Cell::new(Duration::ZERO));
                slint::platform::set_platform(Box::new(TestPlatform {
                    window: window.clone(), clock: clock.clone(),
                })).unwrap();
                (window, clock)
            };
        }
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.set_size(slint::PhysicalSize::new(1024, 768));
        let clock = PLATFORM.with(|(slot, clock)| {
            *slot.borrow_mut() = window.clone();
            clock.clone()
        });
        let app = App::new().unwrap();
        apps::install(&app, role, &env);
        apps::update(&app, role, &env);
        if role == "files" {
            files::install(&app, &env);
        }
        if role == "console" {
            terminal::install(&app, &env);
        }
        let telemetry = Rc::new(RefCell::new(TelemetryState::new(role)));
        if role == "monitor" {
            app.set_readings(gauge_model(telemetry.borrow_mut().sampler.sample()));
        }
        let active = Rc::new(Cell::new(true));
        let epoch = Rc::new(Cell::new(wayland_epoch()));
        let timer = slint::Timer::default();
        if matches!(role, "monitor" | "clock" | "launcher") {
            let weak = app.as_weak();
            let state = telemetry.clone();
            let env = env.clone();
            let epoch = epoch.clone();
            timer.start(
                slint::TimerMode::Repeated,
                Duration::from_secs(1),
                move || {
                    if let Some(app) = weak.upgrade() {
                        telemetry_tick(&app, &env, &mut state.borrow_mut(), epoch.get());
                    }
                },
            );
        }
        crate::install_notes_callback(&app, env);
        app.show().unwrap();
        Self {
            app,
            window,
            clock,
            telemetry,
            _timer: timer,
            pixels: vec![Rgb565Pixel::default(); 1024 * 768],
            modifiers: display::Modifiers::default(),
            active,
            epoch,
            initial: true,
            console: role == "console",
        }
    }
    fn key(&mut self, evdev: u16, down: bool) {
        if self.modifiers.update(evdev, down)
            || terminal::key(evdev, self.modifiers.shift, self.modifiers.control, down)
        {
            return;
        }
        if let Some(text) = display::key_text(evdev, self.modifiers.shift) {
            self.window.dispatch_event(if down {
                WindowEvent::KeyPressed { text: text.into() }
            } else {
                WindowEvent::KeyReleased { text: text.into() }
            });
        }
    }
    fn type_text(&mut self, text: &str) {
        if self.console {
            terminal::type_text(text);
            return;
        }
        for c in text.chars() {
            let text = c.to_string().into();
            self.window.dispatch_event(WindowEvent::KeyPressed { text });
        }
    }
    fn click(&mut self, x: f32, y: f32) {
        let position = slint::LogicalPosition::new(x, y);
        self.window
            .dispatch_event(WindowEvent::PointerMoved { position });
        for down in [true, false] {
            self.window.dispatch_event(if down {
                WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                }
            } else {
                WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                }
            });
        }
    }
    fn scroll(&mut self, x: f32, y: f32, dy: f32) {
        self.window.dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(x, y),
            delta_x: 0.0,
            delta_y: dy,
        });
    }
    fn set_gauges(&mut self, fractions: [f32; 4], available: [bool; 4]) {
        let readings = std::array::from_fn(|index| hatos_telemetry::Reading {
            title: format!("Gauge {index}"),
            value: "42".into(),
            detail: "Test reading".into(),
            fraction: f64::from(fractions[index]),
            available: available[index],
        });
        self.app.set_readings(gauge_model(readings));
    }
    fn set_active(&mut self, active: bool) {
        if active && !self.active.get() {
            self.epoch.set(self.epoch.get().wrapping_add(1));
        }
        self.active.set(active);
        self.telemetry.borrow_mut().active = active;
        self.window
            .dispatch_event(WindowEvent::WindowActiveChanged(active));
    }
    fn advance(&mut self, by: Duration) {
        self.clock.set(self.clock.get() + by);
        if self.active.get() || self.initial {
            slint::platform::update_timers_and_animations();
        }
        terminal::update();
    }
    fn wait_for_progress(&mut self, timeout: Duration) {
        if self.console {
            terminal::wait_for_output(timeout);
        } else {
            std::thread::yield_now();
        }
    }
    fn frame(&mut self) -> Frame {
        if self.active.get() || self.initial {
            slint::platform::update_timers_and_animations();
        }
        terminal::update();
        let mut damaged = false;
        self.window.draw_if_needed(|renderer| {
            let region = renderer.render(&mut self.pixels, 1024);
            damaged = region
                .iter()
                .any(|(_, size)| size.width > 0 && size.height > 0);
        });
        self.initial = false;
        Frame {
            pixels: self.pixels.iter().map(|p| p.0).collect(),
            damaged,
        }
    }
    fn snapshot(&self) -> Snapshot {
        let entries = self.app.get_entries();
        let readings = self.app.get_readings();
        let rows = self.app.get_terminal_rows();
        Snapshot {
            mode: self.app.get_mode().to_string(),
            title: self.app.get_app_title().to_string(),
            entries: entries
                .iter()
                .map(|e| (e.id.to_string(), e.running.then(|| e.pid.to_string())))
                .collect(),
            selected: usize::try_from(self.app.get_selected()).unwrap_or_default(),
            launch_status: self.app.get_launch_status().to_string(),
            details: self.app.get_details().to_string(),
            note: self.app.get_note().to_string(),
            big_value: self.app.get_big_value().to_string(),
            readings: readings
                .iter()
                .map(|r| (r.title.to_string(), r.value.to_string(), r.available))
                .collect(),
            reading_fractions: readings.iter().map(|r| r.fraction).collect(),
            terminal_rows: rows.iter().map(|r| r.to_string()).collect(),
            terminal_status: self.app.get_terminal_status().to_string(),
            cursor: self.app.get_cursor_visible().then(|| {
                (
                    u16::try_from(self.app.get_cursor_row()).unwrap_or_default(),
                    u16::try_from(self.app.get_cursor_column()).unwrap_or_default(),
                )
            }),
            files_searching: self.app.get_files_searching(),
            files_path: self.app.get_files_path().to_string(),
            files_query: self.app.get_files_query().to_string(),
        }
    }
}

fn wayland_epoch() -> u64 {
    crate::wayland::activation_epoch()
}
impl Drop for SlintHarness {
    fn drop(&mut self) {
        if self.console {
            terminal::reset();
        }
    }
}

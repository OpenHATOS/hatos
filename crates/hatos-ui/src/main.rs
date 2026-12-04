mod env;
#[cfg(test)]
mod harness;
#[cfg_attr(not(test), expect(dead_code, reason = "wired in by the Iced cut-over"))]
mod render;
#[cfg_attr(not(test), expect(dead_code, reason = "wired in by the Iced cut-over"))]
mod ui;
use slint::{
    ComponentHandle,
    platform::{
        Platform, WindowAdapter,
        software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel},
    },
};
use std::{
    cell::RefCell,
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    rc::Rc,
    time::{Duration, Instant},
};
slint::include_modules!();
mod apps;
mod display;
mod files;
#[cfg_attr(not(test), expect(dead_code, reason = "wired in by the Iced cut-over"))]
mod input;
mod terminal;
mod wayland;
struct FramebufferPlatform {
    window: Rc<MinimalSoftwareWindow>,
    start: Instant,
    framebuffer: RefCell<File>,
}
impl Platform for FramebufferPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
    fn run_event_loop(&self) -> Result<(), slint::PlatformError> {
        let mut pixels = vec![Rgb565Pixel::default(); 1024 * 768];
        let mut keys = Vec::new();
        let mut modifiers = display::Modifiers::default();
        loop {
            slint::platform::update_timers_and_animations();
            if keys.is_empty()
                && let Ok(entries) = std::fs::read_dir("/dev/input")
            {
                keys = entries
                    .flatten()
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with("event"))
                    .filter_map(|entry| {
                        OpenOptions::new()
                            .read(true)
                            .custom_flags(2048)
                            .open(entry.path())
                            .ok()
                    })
                    .collect();
            }
            for file in &mut keys {
                let mut event = [0u8; 24];
                while let Ok(24) = file.read(&mut event) {
                    let kind = u16::from_ne_bytes([event[16], event[17]]);
                    let code = u16::from_ne_bytes([event[18], event[19]]);
                    let value = i32::from_ne_bytes(event[20..24].try_into().unwrap_or_default());
                    if kind != 1 {
                        continue;
                    }
                    let down = value != 0;
                    if modifiers.update(code, down)
                        || terminal::key(code, modifiers.shift, modifiers.control, down)
                    {
                        continue;
                    }
                    if let Some(text) = display::key_text(code, modifiers.shift) {
                        self.window.dispatch_event(if value == 0 {
                            slint::platform::WindowEvent::KeyReleased { text: text.into() }
                        } else {
                            slint::platform::WindowEvent::KeyPressed { text: text.into() }
                        });
                    }
                }
            }
            terminal::update();
            self.window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, 1024);
                let bytes: Vec<u8> = pixels
                    .iter()
                    .flat_map(|pixel| pixel.0.to_le_bytes())
                    .collect();
                let mut fb = self.framebuffer.borrow_mut();
                if let Err(error) = fb
                    .seek(SeekFrom::Start(0))
                    .and_then(|_| fb.write_all(&bytes))
                {
                    eprintln!("framebuffer: {error}");
                }
            });
            std::thread::sleep(Duration::from_millis(16));
        }
    }
}
#[expect(
    clippy::cast_possible_truncation,
    reason = "Gauge fractions are finite and clamped to 0..1 before conversion to Slint float"
)]
fn gauge_model(readings: [hatos_telemetry::Reading; 4]) -> slint::ModelRc<GaugeReading> {
    let values: Vec<_> = readings
        .into_iter()
        .map(|reading| GaugeReading {
            title: reading.title.into(),
            value: reading.value.into(),
            detail: reading.detail.into(),
            fraction: reading.fraction as f32,
            available: reading.available,
        })
        .collect();
    Rc::new(slint::VecModel::from(values)).into()
}

pub struct TelemetryState {
    role: String,
    sampler: hatos_telemetry::Sampler,
    update_count: u32,
    activation: u64,
    active: bool,
}
impl TelemetryState {
    fn new(role: &str) -> Self {
        Self {
            role: role.into(),
            sampler: hatos_telemetry::Sampler::default(),
            update_count: 0,
            activation: wayland::activation_epoch(),
            active: true,
        }
    }
}
pub fn telemetry_tick(app: &App, env: &env::Env, state: &mut TelemetryState, current: u64) {
    if !state.active {
        return;
    }
    apps::update(app, &state.role, env);
    if state.role != "monitor" {
        return;
    }
    if current != state.activation {
        state.sampler = hatos_telemetry::Sampler::default();
        state.activation = current;
    }
    let readings = state.sampler.sample();
    state.update_count += 1;
    if state.update_count == 2 || state.update_count == 3 {
        let report = readings
            .iter()
            .map(|r| format!("{}={} ({})", r.title, r.value, r.available))
            .collect::<Vec<_>>()
            .join("; ");
        env.serial_line(&format!(
            "TELEMETRY UPDATE {}: {report}",
            state.update_count
        ));
    }
    app.set_readings(gauge_model(readings));
}

fn install_notes_callback(app: &App, env: env::Env) {
    app.on_note_edited(move |text| {
        env.serial_line(&format!("NOTES EDIT: {} bytes", text.len()));
    });
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var("HATOS_UI_BACKEND").as_deref() == Ok("wayland") {
        wayland::install()?;
    } else {
        display::graphics_mode()?;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.set_size(slint::PhysicalSize::new(1024, 768));
        slint::platform::set_platform(Box::new(FramebufferPlatform {
            window,
            start: Instant::now(),
            framebuffer: RefCell::new(OpenOptions::new().write(true).open("/dev/fb0")?),
        }))?;
    }
    let env = env::Env::guest();
    let app = App::new().map_err(|e| io::Error::other(e.to_string()))?;
    let role = std::env::var("HATOS_APP_ID").unwrap_or_else(|_| "console".into());
    apps::install(&app, &role, &env);
    apps::update(&app, &role, &env);
    if role == "files" {
        files::install(&app, &env);
    }
    if role == "console" {
        terminal::install(&app, &env);
    }
    let mut telemetry = TelemetryState::new(&role);
    if role == "monitor" {
        app.set_readings(gauge_model(telemetry.sampler.sample()));
    }
    let telemetry_window = app.as_weak();
    let telemetry_timer = slint::Timer::default();
    let telemetry_env = env.clone();
    if matches!(role.as_str(), "monitor" | "clock" | "launcher") {
        telemetry_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(1),
            move || {
                if let Some(window) = telemetry_window.upgrade() {
                    telemetry.active = wayland::is_active();
                    telemetry_tick(
                        &window,
                        &telemetry_env,
                        &mut telemetry,
                        wayland::activation_epoch(),
                    );
                }
            },
        );
    }
    install_notes_callback(&app, env);
    app.run().map_err(|e| io::Error::other(e.to_string()))?;
    Err(io::Error::other("GUI unexpectedly exited").into())
}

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
        let mut shift = false;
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
                    if code == 42 || code == 54 {
                        shift = value != 0;
                        continue;
                    }
                    if let Some(text) = display::key_text(code, shift) {
                        self.window.dispatch_event(if value == 0 {
                            slint::platform::WindowEvent::KeyReleased { text: text.into() }
                        } else {
                            slint::platform::WindowEvent::KeyPressed { text: text.into() }
                        });
                    }
                }
            }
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
    let app = App::new().map_err(|e| io::Error::other(e.to_string()))?;
    let role = std::env::var("HATOS_APP_ID").unwrap_or_else(|_| "console".into());
    apps::install(&app, &role);
    apps::update(&app, &role);
    let mut sampler = hatos_telemetry::Sampler::default();
    if role == "console" || role == "monitor" {
        app.set_readings(gauge_model(sampler.sample()));
    }
    let telemetry_window = app.as_weak();
    let telemetry_timer = slint::Timer::default();
    let mut update_count = 0;
    let mut activation = wayland::activation_epoch();
    if matches!(role.as_str(), "console" | "monitor" | "clock" | "launcher") {
        telemetry_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(1),
            move || {
                if let Some(window) = telemetry_window.upgrade() {
                    if !wayland::is_active() {
                        return;
                    }
                    apps::update(&window, &role);
                    if role != "console" && role != "monitor" {
                        return;
                    }
                    let current = wayland::activation_epoch();
                    if current != activation {
                        sampler = hatos_telemetry::Sampler::default();
                        activation = current;
                    }
                    let readings = sampler.sample();
                    update_count += 1;
                    if update_count == 2 || update_count == 3 {
                        let report = readings
                            .iter()
                            .map(|r| format!("{}={} ({})", r.title, r.value, r.available))
                            .collect::<Vec<_>>()
                            .join("; ");
                        if let Ok(mut serial) = OpenOptions::new().write(true).open("/dev/ttyAMA0")
                        {
                            let _ = writeln!(serial, "TELEMETRY UPDATE {update_count}: {report}");
                        }
                    }
                    window.set_readings(gauge_model(readings));
                }
            },
        );
    }
    app.on_note_edited(|text| {
        if let Ok(mut serial) = OpenOptions::new().write(true).open("/dev/ttyAMA0") {
            let _ = writeln!(serial, "NOTES EDIT: {} bytes", text.len());
        }
    });
    let weak = app.as_weak();
    app.on_submit(move |line| {
        if let Some(app) = weak.upgrade() {
            let output = std::process::Command::new("/bin/hatos-shell")
                .args(["--command", line.as_str()])
                .output();
            let response = match output {
                Ok(output) => format!(
                    "{}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ),
                Err(error) => format!("{error}\n"),
            };
            if let Ok(mut serial) = OpenOptions::new().write(true).open("/dev/ttyAMA0") {
                let _ = writeln!(serial, "HATOS COMMAND: {line} => {}", response.trim());
            }
            let text = format!("{}\n> {line}\n{response}", app.get_transcript());
            let lines: Vec<_> = text.lines().collect();
            app.set_transcript(lines[lines.len().saturating_sub(10)..].join("\n").into());
        }
    });
    app.run().map_err(|e| io::Error::other(e.to_string()))?;
    Err(io::Error::other("GUI unexpectedly exited").into())
}

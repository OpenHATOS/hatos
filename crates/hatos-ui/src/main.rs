mod a11y;
mod apps;
mod display;
mod env;
mod files;
#[cfg(test)]
mod harness;
mod input;
mod latency;
use hatos_ui::render;
mod shell;
mod terminal;
mod ui;
mod wayland;

use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{FileExt, OpenOptionsExt},
    time::{Duration, Instant},
};

fn input_devices() -> Vec<File> {
    std::fs::read_dir("/dev/input")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("event"))
        .filter_map(|entry| {
            OpenOptions::new()
                .read(true)
                .custom_flags(nix::libc::O_NONBLOCK)
                .open(entry.path())
                .ok()
        })
        .collect()
}

fn keyboard(bytes: [u8; 24]) -> Option<(u16, bool)> {
    let kind = u16::from_ne_bytes([bytes[16], bytes[17]]);
    let code = u16::from_ne_bytes([bytes[18], bytes[19]]);
    let value = i32::from_ne_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    (kind == 1).then_some((code, value != 0))
}

fn write_damage(writer: &File, pixels: &[u16], regions: &[hatos_graphics::Rect]) -> io::Result<()> {
    let width = render::WIDTH as usize;
    for rect in regions {
        for y in rect.y..rect.y + rect.height {
            let start = y * width + rect.x;
            writer.write_all_at(
                bytemuck::cast_slice(&pixels[start..start + rect.width]),
                (start * 2) as u64,
            )?;
        }
    }
    Ok(())
}

fn run_framebuffer(mut shell: shell::Shell) -> io::Result<()> {
    display::graphics_mode()?;
    let framebuffer = OpenOptions::new().write(true).open("/dev/fb0")?;
    let mut keys = Vec::new();
    let mut modifiers = display::Modifiers::default();
    loop {
        if keys.is_empty() {
            keys = input_devices();
        }
        for file in &mut keys {
            let mut event = [0; 24];
            while let Ok(24) = file.read(&mut event) {
                if let Some((code, down)) = keyboard(event) {
                    shell.evdev_key(code, down, &mut modifiers);
                }
            }
        }
        shell.poll(Instant::now(), true, 0);
        let damage = shell.frame();
        write_damage(&framebuffer, shell.pixels(), &damage)?;
        std::thread::sleep(Duration::from_millis(16));
    }
}

fn main() -> io::Result<()> {
    let role = std::env::var("HATOS_APP_ID").unwrap_or_else(|_| "console".into());
    let shell = shell::Shell::new(&role);
    if std::env::var("HATOS_UI_BACKEND").as_deref() == Ok("wayland") {
        wayland::run(shell, &role)
    } else {
        run_framebuffer(shell)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn evdev_key_records_keep_repeat_and_release() {
        let mut bytes = [0; 24];
        bytes[18..20].copy_from_slice(&30_u16.to_ne_bytes());
        assert_eq!(keyboard(bytes), None);
        bytes[16..18].copy_from_slice(&1_u16.to_ne_bytes());
        for (value, down) in [(0_i32, false), (1, true), (2, true)] {
            bytes[20..24].copy_from_slice(&value.to_ne_bytes());
            assert_eq!(keyboard(bytes), Some((30, down)));
        }
    }

    #[test]
    fn framebuffer_damage_writes_only_the_changed_columns() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[0; 4096]).unwrap();
        let mut pixels = vec![0; 2048];
        pixels[1034] = 0x7738;
        write_damage(
            &file,
            &pixels,
            &[hatos_graphics::Rect {
                x: 10,
                y: 1,
                width: 1,
                height: 1,
            }],
        )
        .unwrap();
        let mut bytes = [0; 6];
        file.read_exact_at(&mut bytes, 2066).unwrap();
        assert_eq!(bytes, [0, 0, 0x38, 0x77, 0, 0]);
    }
}

//! Keyboard-driven Iced screen for the live image. No compositor is required.
use crate::device::Disk;
use hatos_compositor::framebuffer::Framebuffer;
use hatos_ui::render::{Element, MONO, Surface};
use iced_core::{Color, Length, Size, Theme, mouse, renderer};
use iced_runtime::{UserInterface, user_interface::Cache};
use iced_widget::{column, container, row, text};
use nix::sys::termios::{self, SetArg};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

const BG: Color = Color::from_rgb8(0x10, 0x19, 0x22);
const LIGHT: Color = Color::from_rgb8(0xe7, 0xf1, 0xf7);
const MUTED: Color = Color::from_rgb8(0xab, 0xc0, 0xd0);
const ACCENT: Color = Color::from_rgb8(0x70, 0xe3, 0xe7);
const WARNING: Color = Color::from_rgb8(0xff, 0xb2, 0x85);

#[derive(Clone, Copy)]
pub enum Page<'a> {
    Confirm(&'a Disk, &'a str, &'a str),
    Progress(&'a str),
    Result(&'a str, &'a str, bool),
}

fn view(page: Page<'_>) -> Element<'_, ()> {
    let contents = match page {
        Page::Confirm(disk, challenge, answer) => {
            let info = |label, value: String| {
                row![
                    text(label).size(20).color(MUTED).width(155),
                    text(value).font(MONO).size(20).color(LIGHT)
                ]
            };
            let ready = answer == challenge;
            column![
                text("Install HATOS").size(40).color(LIGHT),
                text("This will erase all partitions and files on this disk.")
                    .size(23)
                    .color(WARNING),
                column![
                    info("Target", disk.path().display().to_string()),
                    info("Model", disk.model.clone()),
                    info("Serial", disk.serial.clone()),
                    info("Capacity", format!("{} MiB", disk.sectors / 2048))
                ]
                .spacing(9)
                .padding([14, 0]),
                text("New partitions").size(18).color(MUTED),
                row![
                    text("EFI   1 GiB").size(19).color(LIGHT),
                    text("System A   1 GiB").size(19).color(LIGHT),
                    text("System B   1 GiB").size(19).color(LIGHT),
                    text("Data   8 GiB").size(19).color(LIGHT)
                ]
                .spacing(32),
                text(format!("Type {challenge} and press Enter to confirm."))
                    .size(22)
                    .color(LIGHT),
                container(text(format!("{answer}_")).font(MONO).size(22).color(ACCENT))
                    .padding(14)
                    .width(Length::Fill)
                    .style(|_| container::Style::default()
                        .background(Color::from_rgb8(0x1d, 0x30, 0x40))),
                text(if ready {
                    "Enter   Erase disk and install                        Esc   Cancel"
                } else {
                    "Esc   Cancel without writing"
                })
                .size(19)
                .color(if ready { WARNING } else { MUTED }),
            ]
            .spacing(18)
        }
        Page::Progress(stage) => column![
            text("Installing HATOS").size(40).color(LIGHT),
            text(stage).size(24).color(ACCENT),
            text("Keep the computer powered on.").size(20).color(MUTED)
        ]
        .spacing(24),
        Page::Result(title, detail, failed) => column![
            text(title)
                .size(38)
                .color(if failed { WARNING } else { ACCENT }),
            text(detail).size(21).color(LIGHT),
            text("Enter   Power off").size(20).color(MUTED)
        ]
        .spacing(26),
    };
    container(contents.width(780)).center(Length::Fill).into()
}

pub struct Screen {
    fb: Framebuffer,
    surface: Surface,
    terminal: File,
}

impl Screen {
    pub fn open() -> io::Result<Self> {
        let terminal = File::options().read(true).write(true).open("/dev/tty1")?;
        crate::platform::graphics_mode(&terminal)?;
        let mut config = termios::tcgetattr(&terminal)?;
        termios::cfmakeraw(&mut config);
        termios::tcsetattr(&terminal, SetArg::TCSAFLUSH, &config)?;
        let fb = Framebuffer::open(Path::new("/dev/fb0"))?;
        Ok(Self {
            fb,
            surface: Surface::new(),
            terminal,
        })
    }
    pub fn key(&mut self) -> io::Result<u8> {
        let mut key = [0];
        self.terminal.read_exact(&mut key)?;
        Ok(key[0])
    }
    pub fn show(&mut self, page: Page<'_>) {
        render(&mut self.surface, page);
        self.fb
            .bytes
            .copy_from_slice(bytemuck::cast_slice(self.surface.rgb565_pixels()));
        #[cfg(target_arch = "x86_64")]
        self.fb.submit_fitted();
    }
}

fn render(surface: &mut Surface, page: Page<'_>) {
    let mut ui = UserInterface::build(
        view(page),
        Size::new(1024., 768.),
        Cache::default(),
        surface.renderer(),
    );
    ui.draw(
        surface.renderer(),
        &Theme::Dark,
        &renderer::Style::default(),
        mouse::Cursor::Unavailable,
    );
    surface.present(BG);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn confirmation_and_failure_have_distinct_visible_warning_states() {
        let mut surface = Surface::new();
        let disk = crate::device::tests::disk();
        let prompt = "erase nvme0n1";
        let warning = hatos_ui::render::rgb565([255, 178, 133, 255]);
        let count = |surface: &Surface| {
            surface
                .rgb565_pixels()
                .iter()
                .filter(|&&p| p == warning)
                .count()
        };
        render(&mut surface, Page::Confirm(&disk, prompt, ""));
        let initial = count(&surface);
        assert!(initial > 40);
        render(&mut surface, Page::Confirm(&disk, prompt, prompt));
        assert!(count(&surface) > initial);
        render(&mut surface, Page::Progress("Writing system A"));
        assert_eq!(count(&surface), 0);
        render(
            &mut surface,
            Page::Result("Installation stopped", "Media error", true),
        );
        assert!(count(&surface) > 40);
    }
}

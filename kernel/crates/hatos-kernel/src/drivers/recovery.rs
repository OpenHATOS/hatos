//! Mirror the shell on a graphical boot only while tty1 owns the display.
use crate::{
    drivers::{fb, hid},
    sync::SpinLock,
};
use kernel_core::text_console::Console;

struct Display {
    pitch: usize,
    active: bool,
    screen: Console,
}

static DISPLAY: SpinLock<Display> = SpinLock::new(Display {
    pitch: 0,
    active: false,
    screen: Console::new(),
});

pub fn init(cmdline: &str) {
    if cmdline
        .split_ascii_whitespace()
        .any(|arg| arg == "console=tty1")
        && let Some(info) = fb::info()
        && (info.width, info.height, info.bpp) == (1024, 768, 16)
        && info.pitch >= 2048
        && info.pitch as usize * 768 <= info.size
    {
        DISPLAY.lock().pitch = info.pitch as usize;
    }
}

pub fn set_mode(text: bool) {
    let mut display = DISPLAY.lock();
    display.active = text && display.pitch != 0;
    if display.active {
        display.screen = Console::new();
    }
}

impl Display {
    fn flush(&mut self) {
        self.screen.flush(|y, pixels| {
            fb::write_at(y * self.pitch, pixels);
        });
    }

    fn poll(&mut self) -> bool {
        if !self.active {
            return false;
        }
        while !self.screen.readable() {
            let Some(event) = hid::pop_keyboard() else {
                break;
            };
            self.screen.key(event);
        }
        self.flush();
        self.screen.readable()
    }
}

pub fn write(bytes: &[u8]) {
    let mut display = DISPLAY.lock();
    if display.active {
        display.screen.write(bytes);
        display.flush();
    }
}

pub fn readable() -> bool {
    DISPLAY.lock().poll()
}

pub fn read(dst: &mut [u8]) -> usize {
    let mut display = DISPLAY.lock();
    if display.poll() {
        display.screen.read(dst)
    } else {
        0
    }
}

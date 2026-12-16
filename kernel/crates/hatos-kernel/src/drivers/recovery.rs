//! Route console input to exactly one device. Only the embedded boot archive
//! may use the framebuffer, until the first successful root switch.
use crate::{
    drivers::{fb, hid, pl011},
    sync::SpinLock,
};
use kernel_core::text_console::Console;

struct Display {
    pitch: usize,
    screen: Console,
}

static DISPLAY: SpinLock<Display> = SpinLock::new(Display {
    pitch: 0,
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
        hid::discard_keyboard();
        DISPLAY.lock().pitch = info.pitch as usize;
    }
}

pub fn handoff() {
    let mut display = DISPLAY.lock();
    if display.pitch != 0 {
        hid::discard_keyboard();
        pl011::discard_rx();
        display.pitch = 0;
    }
}

impl Display {
    fn flush(&mut self) {
        self.screen.flush(|y, pixels| {
            fb::write_at(y * self.pitch, pixels);
        });
    }

    fn poll(&mut self) -> bool {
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
    if display.pitch != 0 {
        display.screen.write(bytes);
        display.flush();
    }
}

pub fn readable() -> bool {
    let mut display = DISPLAY.lock();
    if display.pitch == 0 {
        pl011::has_rx_data()
    } else {
        display.poll()
    }
}

pub fn read(dst: &mut [u8]) -> usize {
    let mut display = DISPLAY.lock();
    if display.pitch == 0 {
        pl011::read_rx(dst)
    } else if display.poll() {
        display.screen.read(dst)
    } else {
        0
    }
}

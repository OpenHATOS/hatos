//! Command execution, independent of the USB hardware.

use crate::keymap::{char_key, keycode};
use crate::protocol::Command;
use crate::report::{KeyboardState, MouseState, split_motion};

/// How long a key or button stays down for `KEY`, `TYPE`, and `CLICK`.
pub const TAP_MS: u32 = 10;

/// Why a command failed.
#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Msg(&'static str),
    /// `TYPE` text contains a character with no key; the value is its index.
    Unmappable(usize),
}

/// The hardware an [`Engine`] drives.
#[allow(async_fn_in_trait)]
pub trait Sink {
    /// Send one 8-byte keyboard report.
    async fn keyboard(&mut self, report: [u8; 8]) -> Result<(), &'static str>;
    /// Send one 3-byte mouse report.
    async fn mouse(&mut self, report: [u8; 3]) -> Result<(), &'static str>;
    async fn pause(&mut self, ms: u32);
    /// The `STATUS` reply line.
    fn status(&self) -> &'static str;
}

/// Holds keyboard and button state and turns commands into reports.
#[derive(Debug)]
pub struct Engine<S> {
    sink: S,
    keys: KeyboardState,
    buttons: MouseState,
}

impl<S: Sink> Engine<S> {
    pub fn new(sink: S) -> Self {
        Self {
            sink,
            keys: KeyboardState::new(),
            buttons: MouseState::new(),
        }
    }

    pub fn sink(&self) -> &S {
        &self.sink
    }

    async fn send_keys(&mut self) -> Result<(), Failure> {
        let report = self.keys.report();
        self.sink.keyboard(report).await.map_err(Failure::Msg)
    }

    async fn send_mouse(&mut self, dx: i8, dy: i8) -> Result<(), Failure> {
        let report = self.buttons.report(dx, dy);
        self.sink.mouse(report).await.map_err(Failure::Msg)
    }

    /// Hold a key; on a failed send the state is restored.
    async fn hold(&mut self, usage: u8, modifiers: u8) -> Result<(), Failure> {
        let before = self.keys;
        self.keys
            .press(usage, modifiers)
            .map_err(|_| Failure::Msg("too many keys held"))?;
        let sent = self.send_keys().await;
        if sent.is_err() {
            self.keys = before;
        }
        sent
    }

    /// Press and release, leaving anything that was already held held. A failed
    /// press sends no release, and a failed release is retried once.
    async fn tap(&mut self, usage: u8, modifiers: u8) -> Result<(), Failure> {
        let before = self.keys;
        self.hold(usage, modifiers).await?;
        self.sink.pause(TAP_MS).await;
        self.keys = before;
        if self.send_keys().await.is_err() {
            return self.send_keys().await;
        }
        Ok(())
    }

    /// Execute one command and return the reply text for success.
    ///
    /// # Errors
    ///
    /// Returns a [`Failure`] with the text for the `ERR` reply.
    pub async fn run(&mut self, cmd: Command<'_>) -> Result<&'static str, Failure> {
        match cmd {
            Command::Ping => return Ok("PONG"),
            Command::Status => return Ok(self.sink.status()),
            Command::Release => {
                self.keys.release_all();
                self.buttons.release_all();
                self.send_keys().await?;
                self.send_mouse(0, 0).await?;
            }
            Command::Key(name) => {
                let (usage, modifiers) = keycode(name).ok_or(Failure::Msg("unknown key"))?;
                self.tap(usage, modifiers).await?;
            }
            Command::Down(name) => {
                let (usage, modifiers) = keycode(name).ok_or(Failure::Msg("unknown key"))?;
                self.hold(usage, modifiers).await?;
            }
            Command::Up(name) => {
                let (usage, modifiers) = keycode(name).ok_or(Failure::Msg("unknown key"))?;
                let before = self.keys;
                self.keys.release(usage, modifiers);
                let sent = self.send_keys().await;
                if sent.is_err() {
                    self.keys = before;
                }
                sent?;
            }
            Command::Type(text) => {
                if let Some(i) = text.chars().position(|c| char_key(c).is_none()) {
                    return Err(Failure::Unmappable(i));
                }
                for c in text.chars() {
                    if let Some((usage, modifiers)) = char_key(c) {
                        self.tap(usage, modifiers).await?;
                    }
                }
            }
            Command::Mouse { dx, dy } => {
                for (sx, sy) in split_motion(dx, dy) {
                    self.send_mouse(sx, sy).await?;
                }
            }
            Command::Click(button) => {
                self.buttons.press(button);
                if let Err(e) = self.send_mouse(0, 0).await {
                    self.buttons.release_all();
                    return Err(e);
                }
                self.sink.pause(TAP_MS).await;
                self.buttons.release_all();
                if self.send_mouse(0, 0).await.is_err() {
                    self.send_mouse(0, 0).await?;
                }
            }
        }
        Ok("OK")
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use crate::protocol::{Button, Command};
    use std::vec::Vec;

    #[derive(Debug, PartialEq, Eq, Clone, Copy)]
    enum Event {
        Kbd([u8; 8]),
        Mouse([u8; 3]),
        Pause(u32),
    }

    /// Records every call. `fail_kbd` / `fail_mouse` hold 0-based call numbers that fail.
    #[derive(Default)]
    struct Mock {
        events: Vec<Event>,
        kbd_calls: usize,
        mouse_calls: usize,
        fail_kbd: Vec<usize>,
        fail_mouse: Vec<usize>,
    }

    impl Sink for Mock {
        async fn keyboard(&mut self, report: [u8; 8]) -> Result<(), &'static str> {
            let n = self.kbd_calls;
            self.kbd_calls += 1;
            self.events.push(Event::Kbd(report));
            if self.fail_kbd.contains(&n) {
                Err("usb not configured")
            } else {
                Ok(())
            }
        }
        async fn mouse(&mut self, report: [u8; 3]) -> Result<(), &'static str> {
            let n = self.mouse_calls;
            self.mouse_calls += 1;
            self.events.push(Event::Mouse(report));
            if self.fail_mouse.contains(&n) {
                Err("usb not configured")
            } else {
                Ok(())
            }
        }
        async fn pause(&mut self, ms: u32) {
            self.events.push(Event::Pause(ms));
        }
        fn status(&self) -> &'static str {
            "STATUS usb=test"
        }
    }

    fn block_on<F: core::future::Future>(f: F) -> F::Output {
        let mut f = core::pin::pin!(f);
        let mut cx = core::task::Context::from_waker(core::task::Waker::noop());
        match f.as_mut().poll(&mut cx) {
            core::task::Poll::Ready(v) => v,
            core::task::Poll::Pending => panic!("mock futures never pend"),
        }
    }

    fn run(e: &mut Engine<Mock>, cmd: Command<'_>) -> Result<&'static str, Failure> {
        block_on(e.run(cmd))
    }

    fn engine() -> Engine<Mock> {
        Engine::new(Mock::default())
    }

    const ZERO: [u8; 8] = [0; 8];

    #[test]
    fn key_presses_then_releases_after_a_pause() {
        let mut e = engine();
        assert_eq!(run(&mut e, Command::Key("a")), Ok("OK"));
        assert_eq!(
            e.sink().events,
            [
                Event::Kbd([0, 0, 0x04, 0, 0, 0, 0, 0]),
                Event::Pause(TAP_MS),
                Event::Kbd(ZERO)
            ]
        );
    }

    #[test]
    fn type_sends_shift_for_capitals() {
        let mut e = engine();
        assert_eq!(run(&mut e, Command::Type("Hi")), Ok("OK"));
        assert_eq!(
            e.sink().events[0],
            Event::Kbd([0x02, 0, 0x0B, 0, 0, 0, 0, 0])
        );
        assert_eq!(e.sink().kbd_calls, 4);
    }

    #[test]
    fn type_with_an_unmappable_character_sends_nothing() {
        let mut e = engine();
        assert_eq!(
            run(&mut e, Command::Type("ab\u{e9}")),
            Err(Failure::Unmappable(2))
        );
        assert!(e.sink().events.is_empty());
    }

    #[test]
    fn down_then_release_clears_keys_modifiers_and_buttons() {
        let mut e = engine();
        run(&mut e, Command::Down("a")).unwrap();
        run(&mut e, Command::Down("shift")).unwrap();
        run(&mut e, Command::Release).unwrap();
        let ev = &e.sink().events;
        assert_eq!(ev[ev.len() - 2], Event::Kbd(ZERO));
        assert_eq!(ev[ev.len() - 1], Event::Mouse([0, 0, 0]));
    }

    #[test]
    fn failed_down_does_not_leave_the_key_held() {
        let mut e = Engine::new(Mock {
            fail_kbd: std::vec![0],
            ..Mock::default()
        });
        assert!(run(&mut e, Command::Down("a")).is_err());
        run(&mut e, Command::Key("b")).unwrap();
        assert_eq!(e.sink().events[1], Event::Kbd([0, 0, 0x05, 0, 0, 0, 0, 0]));
    }

    #[test]
    fn failed_up_keeps_the_key_held() {
        let mut e = Engine::new(Mock {
            fail_kbd: std::vec![1],
            ..Mock::default()
        });
        run(&mut e, Command::Down("a")).unwrap();
        assert!(run(&mut e, Command::Up("a")).is_err());
        run(&mut e, Command::Key("b")).unwrap();
        assert_eq!(
            e.sink().events[2],
            Event::Kbd([0, 0, 0x04, 0x05, 0, 0, 0, 0])
        );
    }

    #[test]
    fn tap_leaves_a_held_modifier_held() {
        let mut e = engine();
        run(&mut e, Command::Down("shift")).unwrap();
        run(&mut e, Command::Key("A")).unwrap();
        assert_eq!(
            e.sink().events.last(),
            Some(&Event::Kbd([0x02, 0, 0, 0, 0, 0, 0, 0]))
        );
    }

    #[test]
    fn tap_leaves_a_held_key_held() {
        let mut e = engine();
        run(&mut e, Command::Down("a")).unwrap();
        run(&mut e, Command::Key("a")).unwrap();
        assert_eq!(
            e.sink().events.last(),
            Some(&Event::Kbd([0, 0, 0x04, 0, 0, 0, 0, 0]))
        );
    }

    #[test]
    fn up_releases_the_modifier_the_name_implies() {
        let mut e = engine();
        run(&mut e, Command::Down("A")).unwrap();
        run(&mut e, Command::Up("A")).unwrap();
        assert_eq!(e.sink().events.last(), Some(&Event::Kbd(ZERO)));

        let mut e = engine();
        run(&mut e, Command::Down("A")).unwrap();
        run(&mut e, Command::Up("a")).unwrap();
        assert_eq!(
            e.sink().events.last(),
            Some(&Event::Kbd([0x02, 0, 0, 0, 0, 0, 0, 0]))
        );
    }

    #[test]
    fn failed_tap_press_neither_waits_nor_sends_a_release() {
        let mut e = Engine::new(Mock {
            fail_kbd: std::vec![0],
            ..Mock::default()
        });
        assert!(run(&mut e, Command::Key("a")).is_err());
        assert_eq!(e.sink().events.len(), 1);
        assert!(!e.sink().events.contains(&Event::Pause(TAP_MS)));
    }

    #[test]
    fn failed_release_is_retried_once() {
        let mut e = Engine::new(Mock {
            fail_kbd: std::vec![1],
            ..Mock::default()
        });
        assert_eq!(run(&mut e, Command::Key("a")), Ok("OK"));
        assert_eq!(e.sink().kbd_calls, 3);

        let mut e = Engine::new(Mock {
            fail_kbd: std::vec![1, 2],
            ..Mock::default()
        });
        assert!(run(&mut e, Command::Key("a")).is_err());
        assert_eq!(e.sink().kbd_calls, 3);
    }

    #[test]
    fn seventh_key_is_refused_and_state_is_unchanged() {
        let mut e = engine();
        for k in ["a", "b", "c", "d", "e", "f"] {
            run(&mut e, Command::Down(k)).unwrap();
        }
        assert_eq!(
            run(&mut e, Command::Down("g")),
            Err(Failure::Msg("too many keys held"))
        );
        assert_eq!(e.sink().kbd_calls, 6);
    }

    #[test]
    fn mouse_motion_is_split_and_sums_exactly() {
        let mut e = engine();
        run(&mut e, Command::Mouse { dx: 300, dy: -5 }).unwrap();
        let (mut sx, mut sy) = (0i32, 0i32);
        for ev in &e.sink().events {
            if let Event::Mouse(r) = ev {
                sx += i32::from(i8::from_ne_bytes([r[1]]));
                sy += i32::from(i8::from_ne_bytes([r[2]]));
            }
        }
        assert_eq!((e.sink().mouse_calls, sx, sy), (3, 300, -5));
    }

    #[test]
    fn click_presses_pauses_and_releases() {
        let mut e = engine();
        run(&mut e, Command::Click(Button::Left)).unwrap();
        assert_eq!(
            e.sink().events,
            [
                Event::Mouse([1, 0, 0]),
                Event::Pause(TAP_MS),
                Event::Mouse([0, 0, 0])
            ]
        );
    }

    #[test]
    fn failed_click_press_does_not_wait() {
        let mut e = Engine::new(Mock {
            fail_mouse: std::vec![0],
            ..Mock::default()
        });
        assert!(run(&mut e, Command::Click(Button::Right)).is_err());
        assert_eq!(e.sink().events, [Event::Mouse([2, 0, 0])]);
    }

    #[test]
    fn ping_and_status() {
        let mut e = engine();
        assert_eq!(run(&mut e, Command::Ping), Ok("PONG"));
        assert_eq!(run(&mut e, Command::Status), Ok("STATUS usb=test"));
        assert!(e.sink().events.is_empty());
    }
}

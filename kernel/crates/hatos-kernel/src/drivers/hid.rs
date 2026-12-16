//! USB HID Boot Keyboard & Mouse driver feeding `/dev/input/event0` & `/dev/input/event1`
//! (`evdev`) plus periodic LAN9514 hub hotplug re-enumeration.

use crate::{
    drivers::{
        dwc2::{self, HidEndpointInfo, PID_DATA0, SplitInfo, UsbDeviceInfo},
        timer,
    },
    kprintln,
    sync::{IrqSpinLock, SpinLock},
};
use alloc::{collections::VecDeque, vec::Vec};
use core::sync::atomic::{AtomicBool, Ordering};
use kernel_core::{
    abi::errno,
    hid::{BootKeyboardState, BootMouseState, InputEvent},
    usb_class::HidReportLayout,
};

const MAX_EVENT_QUEUE: usize = 256;
const HID_POLL_INTERVAL_NS: u64 = 10_000_000; // 10 ms
const HOTPLUG_POLL_INTERVAL_NS: u64 = 250_000_000; // 250 ms

enum HidDecoder {
    Keyboard(BootKeyboardState),
    Mouse(BootMouseState),
    Generic(HidReportLayout),
}

struct ActiveHidEndpoint {
    dev_addr: u8,
    speed: u8,
    split: Option<SplitInfo>,
    info: HidEndpointInfo,
    toggle_pid: u8,
    consecutive_errors: u8,
    decoder: HidDecoder,
}

struct HidManager {
    endpoints: Vec<ActiveHidEndpoint>,
    last_hid_poll_ns: u64,
    last_hotplug_poll_ns: u64,
    dirty_ports: Vec<u8>,
}

impl HidManager {
    const fn new() -> Self {
        Self {
            endpoints: Vec::new(),
            last_hid_poll_ns: 0,
            last_hotplug_poll_ns: 0,
            dirty_ports: Vec::new(),
        }
    }

    fn attach_device(&mut self, dev: UsbDeviceInfo) {
        let (fb_w, fb_h) = crate::drivers::fb::info().map_or((1024, 768), |f| {
            (
                i32::try_from(f.width).unwrap_or(1024),
                i32::try_from(f.height).unwrap_or(768),
            )
        });
        for hid in dev.hid_interfaces.into_iter().flatten() {
            let decoder = match hid.protocol {
                1 => HidDecoder::Keyboard(BootKeyboardState::new()),
                2 => HidDecoder::Mouse(BootMouseState::new(fb_w, fb_h)),
                0 => HidDecoder::Generic(HidReportLayout::default_gamepad()),
                _ => continue,
            };
            let kind = match hid.protocol {
                1 => "keyboard",
                2 => "mouse",
                _ => "generic-hid",
            };
            let port = dev.split.map_or(0, |s| s.hub_port);
            kprintln!(
                "hid: attached {kind} addr={} port={} iface={} ep={} mps={} interval={}ms",
                dev.address,
                port,
                hid.iface_num,
                hid.ep_num,
                hid.mps,
                hid.interval_ms
            );
            self.endpoints.push(ActiveHidEndpoint {
                dev_addr: dev.address,
                speed: dev.speed,
                split: dev.split,
                info: hid,
                toggle_pid: PID_DATA0,
                consecutive_errors: 0,
                decoder,
            });
        }
    }

    fn detach_port(&mut self, port: u8, now_ns: u64) {
        let mut kbd_release = Vec::new();
        let mut mouse_release = Vec::new();
        self.endpoints.retain_mut(|ep| {
            let matches = ep.split.is_some_and(|s| s.hub_port == port);
            if matches {
                match &mut ep.decoder {
                    HidDecoder::Keyboard(k) => k.release_all(now_ns, |e| kbd_release.push(e)),
                    HidDecoder::Mouse(m) => m.release_buttons(now_ns, |e| mouse_release.push(e)),
                    HidDecoder::Generic(_) => {}
                }
            }
            !matches
        });
        push_events(0, &kbd_release);
        push_events(1, &mouse_release);
    }
}

static HID_ENABLED: AtomicBool = AtomicBool::new(false);
static KBD_QUEUE: IrqSpinLock<VecDeque<InputEvent>> = IrqSpinLock::new(VecDeque::new());
static MOUSE_QUEUE: IrqSpinLock<VecDeque<InputEvent>> = IrqSpinLock::new(VecDeque::new());
static HID_MANAGER: SpinLock<HidManager> = SpinLock::new(HidManager::new());

pub(super) fn has_keyboard() -> bool {
    HID_MANAGER
        .lock()
        .endpoints
        .iter()
        .any(|ep| matches!(ep.decoder, HidDecoder::Keyboard(_)))
}

pub(super) fn discard_keyboard() {
    // Polling holds this lock from report decoding through queue publication.
    // Wait for any in-flight batch before clearing the queue in the same order.
    let _manager = HID_MANAGER.lock();
    KBD_QUEUE.lock().clear();
}

pub(super) fn pop_keyboard() -> Option<InputEvent> {
    KBD_QUEUE.lock().pop_front()
}

fn queue_for(index: u8) -> Option<&'static IrqSpinLock<VecDeque<InputEvent>>> {
    match index {
        0 => Some(&KBD_QUEUE),
        1 => Some(&MOUSE_QUEUE),
        _ => None,
    }
}

fn push_events(index: u8, events: &[InputEvent]) {
    if events.is_empty() {
        return;
    }
    let Some(q) = queue_for(index) else {
        return;
    };
    let mut guard = q.lock();
    for &ev in events {
        if guard.len() >= MAX_EVENT_QUEUE {
            let _ = guard.pop_front();
        }
        guard.push_back(ev);
    }
}

/// Register any USB HID boot keyboards/mice discovered during `dwc2::init()`.
pub fn init() {
    if !dwc2::is_ready() {
        return;
    }
    let devices = dwc2::devices();
    let mut mgr = HID_MANAGER.lock();
    for dev in devices {
        mgr.attach_device(dev);
    }
    let now = timer::uptime_ns();
    mgr.last_hid_poll_ns = now;
    mgr.last_hotplug_poll_ns = now;
    drop(mgr);
    HID_ENABLED.store(true, Ordering::Release);
}

/// Return `true` when USB HID / `evdev` input queues are active.
#[must_use]
pub fn is_enabled() -> bool {
    HID_ENABLED.load(Ordering::Acquire)
}

/// Human-readable device name exposed at `/sys/class/input/event<N>/device/name`.
#[must_use]
pub const fn device_name(index: u8) -> Option<&'static str> {
    match index {
        0 => Some("HATOS USB Keyboard"),
        1 => Some("HATOS USB Pointer"),
        _ => None,
    }
}

/// Return `true` when `/dev/input/event<index>` has unread `InputEvent`s.
#[must_use]
pub fn has_events(index: u8) -> bool {
    queue_for(index).is_some_and(|q| !q.lock().is_empty())
}

/// Nonblocking read of whole 24-byte `InputEvent` structs from `/dev/input/event<index>`.
///
/// # Errors
/// Returns `-EINVAL` if `dst` is smaller than 24 bytes, `-EBADF` if `index` is invalid,
/// or `-EAGAIN` when no events are queued yet.
pub fn try_read(index: u8, dst: &mut [u8]) -> Result<usize, i64> {
    if dst.len() < 24 {
        return Err(-errno::EINVAL);
    }
    let q = queue_for(index).ok_or(-errno::EBADF)?;
    let mut guard = q.lock();
    let max_events = dst.len() / 24;
    let mut written = 0usize;
    for _ in 0..max_events {
        let Some(ev) = guard.pop_front() else {
            break;
        };
        dst[written..written + 24].copy_from_slice(&ev.to_bytes());
        written += 24;
    }
    if written == 0 {
        Err(-errno::EAGAIN)
    } else {
        Ok(written)
    }
}

/// Periodically poll active USB HID Interrupt IN endpoints (10 ms) and check LAN9514
/// hub ports for hotplug connect/disconnect events (250 ms). Called on CPU 0 idle with IRQs on.
pub fn poll_periodic() {
    if !HID_ENABLED.load(Ordering::Acquire) {
        return;
    }
    let Some(mut mgr) = HID_MANAGER.try_lock() else {
        return;
    };
    let now = timer::uptime_ns();

    if now.saturating_sub(mgr.last_hid_poll_ns) >= HID_POLL_INTERVAL_NS {
        mgr.last_hid_poll_ns = now;
        let mut kbd_events = Vec::new();
        let mut mouse_events = Vec::new();
        let mut report = [0u8; 64];

        for ep in &mut mgr.endpoints {
            let max_len = usize::from(ep.info.mps).clamp(1, 64);
            match dwc2::interrupt_in_poll(
                ep.dev_addr,
                ep.info.ep_num,
                ep.info.mps,
                ep.speed,
                ep.split,
                &mut ep.toggle_pid,
                &mut report[..max_len],
            ) {
                Ok(0) => {
                    ep.consecutive_errors = 0;
                }
                Ok(n) => {
                    ep.consecutive_errors = 0;
                    match &mut ep.decoder {
                        HidDecoder::Keyboard(kbd) if n >= 8 => {
                            let mut pkt = [0u8; 8];
                            pkt.copy_from_slice(&report[..8]);
                            kbd.process_report(pkt, now, |e| kbd_events.push(e));
                        }
                        HidDecoder::Mouse(mouse) if n >= 3 => {
                            mouse.process_report(&report[..n], now, |e| mouse_events.push(e));
                        }
                        HidDecoder::Generic(layout) => {
                            let mut evs = [InputEvent::default(); 16];
                            let cnt = layout.decode_report(&report[..n], now, &mut evs);
                            kbd_events.extend_from_slice(&evs[..cnt]);
                        }
                        _ => {}
                    }
                }
                Err(err) => {
                    ep.consecutive_errors = ep.consecutive_errors.saturating_add(1);
                    if ep.consecutive_errors <= 3 {
                        kprintln!(
                            "hid: poll err addr={} ep={} err={err:?}",
                            ep.dev_addr,
                            ep.info.ep_num
                        );
                    }
                }
            }
        }
        push_events(0, &kbd_events);
        push_events(1, &mouse_events);
    }

    if !mgr.dirty_ports.is_empty()
        || now.saturating_sub(mgr.last_hotplug_poll_ns) >= HOTPLUG_POLL_INTERVAL_NS
    {
        mgr.last_hotplug_poll_ns = now;
        let dirty = core::mem::take(&mut mgr.dirty_ports);
        let hp = dwc2::poll_hub_hotplug(&dirty);
        for port in hp.detached_ports {
            mgr.detach_port(port, now);
        }
        for dev in hp.attached {
            mgr.attach_device(dev);
        }
    }
}

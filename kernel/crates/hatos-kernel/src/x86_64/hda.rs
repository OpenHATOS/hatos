//! Intel HD Audio 1.0: immediate codec verbs and one polled output stream.
//! Supports direct converter-to-pin routes, including AMD HDMI stereo.
use super::{clock, pcicfg, serial, serial_hex, xhci};
use crate::sync::SpinLock;
use core::{
    hint::spin_loop,
    ptr::{copy_nonoverlapping, read_volatile, write_bytes, write_volatile},
    sync::atomic::{AtomicU64, Ordering, fence},
};
use kernel_core::abi::errno;

const FORMAT: u16 = 0x11; // 48 kHz, 16 bits, two channels
const TAG: u32 = 1;
const PERIOD: usize = 4096;
const PERIODS: usize = 64;
const CAPACITY: usize = PERIOD * PERIODS;
const PREFILL: usize = 4;
const RUN: u32 = 2;
const RESET: u32 = 1;
const STATUS_ERRORS: u32 = 0x18 << 24;
const IDLE: u64 = u64::MAX;
static QUIET_AT: AtomicU64 = AtomicU64::new(IDLE);
static DEVICE: SpinLock<Option<Stream>> = SpinLock::new(None);

#[derive(Clone, Copy)]
struct Registers(usize);

impl Registers {
    fn read(self, offset: usize) -> u32 {
        // SAFETY: All dword offsets are aligned inside the mapped HDA BAR.
        unsafe { read_volatile((self.0 + offset) as *const u32) }
    }

    fn write(self, offset: usize, value: u32) {
        // SAFETY: As in read. The probe or the stream lock owns the register.
        unsafe { write_volatile((self.0 + offset) as *mut u32, value) }
    }

    fn read_word(self, offset: usize) -> u16 {
        // SAFETY: GCAP, STATESTS and ICIS are distinct 16-bit registers.
        unsafe { read_volatile((self.0 + offset) as *const u16) }
    }

    fn word(self, offset: usize, value: u16) {
        // SAFETY: These registers are word aligned and require 16-bit writes.
        unsafe { write_volatile((self.0 + offset) as *mut u16, value) }
    }

    fn wait(self, mask: u32, expected: u32) -> Option<()> {
        wait_until(|| self.read(0) & mask == expected)
    }
}

fn wait_until(mut ready: impl FnMut() -> bool) -> Option<()> {
    let deadline = clock::time_ns(1).ok()? + 100_000_000;
    while !ready() {
        if clock::time_ns(1).ok()? >= deadline {
            return None;
        }
        spin_loop();
    }
    Some(())
}

fn delay_us(us: i128) -> Option<()> {
    let end = clock::time_ns(1).ok()? + us * 1000;
    while clock::time_ns(1).ok()? < end {
        spin_loop();
    }
    Some(())
}

#[derive(Clone, Copy)]
struct Codec {
    regs: Registers,
    address: u32,
}

impl Codec {
    fn verb(self, node: u32, command: u32) -> Option<u32> {
        let status = Registers(self.regs.0 + 0x68);
        wait_until(|| status.read_word(0) & 1 == 0)?;
        status.word(0, 2); // acknowledge the preceding response
        self.regs
            .write(0x60, self.address << 28 | node << 20 | command);
        status.word(0, 1);
        wait_until(|| status.read_word(0) & 3 == 2)?;
        Some(self.regs.read(0x64))
    }

    fn nodes(self, parent: u32) -> Option<core::ops::Range<u32>> {
        let count = self.verb(parent, 0xf0004)?;
        let first = count >> 16 & 0xff;
        let end = first + (count & 0xff);
        (first != 0 && end <= 128).then_some(first..end)
    }

    fn route(self, group: u32, pin: u32, amd: bool) -> Option<Route> {
        let caps = self.verb(pin, 0xf0009)?;
        if caps >> 20 & 15 != 4 || self.verb(pin, 0xf000c)? & 0x10 == 0 {
            return None;
        }
        let digital = caps & (1 << 9) != 0;
        if (digital && !amd) || (!digital && self.verb(pin, 0xf1c00)? >> 30 == 1) {
            return None;
        }
        let connections = self.verb(pin, 0xf000e)?;
        if connections == 0 || connections >= 128 {
            return None;
        }
        // A range entry includes the nodes following the previous entry
        // through its own low seven bits. Selectors count expanded inputs.
        let mut last = 0;
        let mut index = 0;
        for entry in 0..connections {
            let encoded = self.verb(pin, 0xf0200 | entry)? & 0xff;
            let end = encoded & 0x7f;
            let start = if encoded & 0x80 == 0 {
                end
            } else if last == 0 || last >= end {
                return None;
            } else {
                last + 1
            };
            for dac in start..=end {
                if dac == 0 || index > 255 {
                    return None;
                }
                if self.supports_stereo(group, dac, digital)? {
                    let present = !digital || self.verb(pin, 0xf0900)? & (1 << 31) != 0;
                    return Some(Route {
                        codec: self,
                        group,
                        pin,
                        dac,
                        index,
                        digital,
                        present,
                    });
                }
                index += 1;
            }
            last = end;
        }
        None
    }

    fn supports_stereo(self, group: u32, dac: u32, digital: bool) -> Option<bool> {
        let widget = self.verb(dac, 0xf0009)?;
        if widget >> 20 & 15 != 0 || widget & 1 == 0 {
            return Some(false);
        }
        let format_node = if widget & 0x10 != 0 { dac } else { group };
        // AMD HDMI converters can omit mandatory stereo PCM formats
        // from their capability response. Do not infer them on analog.
        Some(
            digital
                || (self.verb(format_node, 0xf000a)? & 0x20040 == 0x20040
                    && self.verb(format_node, 0xf000b)? & 1 != 0),
        )
    }

    fn find(self) -> Option<Route> {
        let id = self.verb(0, 0xf0000)?;
        serial("HATOS HDA codec=");
        serial_hex(u64::from(id));
        serial("\r\n");
        let mut fallback = None;
        for group in self.nodes(0)? {
            if self.verb(group, 0xf0005)? & 0xff != 1 {
                continue;
            }
            self.verb(group, 0x70500)?; // audio function group D0
            delay_us(1000)?;
            for pin in self.nodes(group)? {
                if let Some(route) = self.route(group, pin, id >> 16 == 0x1002) {
                    if route.present {
                        return Some(route);
                    }
                    fallback.get_or_insert(route);
                }
            }
        }
        fallback
    }
}

struct Route {
    codec: Codec,
    group: u32,
    pin: u32,
    dac: u32,
    index: u32,
    digital: bool,
    present: bool,
}

impl Route {
    fn configure(&self) -> Option<()> {
        let codec = self.codec;
        for node in [self.pin, self.dac] {
            let caps = codec.verb(node, 0xf0009)?;
            if caps & (1 << 10) != 0 {
                codec.verb(node, 0x70500)?;
            }
            if caps & 4 != 0 {
                let amp = if caps & 8 != 0 { node } else { self.group };
                let zero_db = codec.verb(amp, 0xf0012)? & 0x7f;
                codec.verb(node, 0x3b000 | zero_db)?;
            }
        }
        if codec.verb(self.pin, 0xf000e)? > 1 {
            codec.verb(self.pin, 0x70100 | self.index)?;
        }
        if self.digital {
            // AMD HDMI: stereo channel allocation, no downmix, pair 0/1.
            for verb in [
                0x77100, 0x77200, 0x78900, 0x77701, 0x77800, 0x77900, 0x77a00,
            ] {
                codec.verb(self.pin, verb)?;
            }
            codec.verb(self.dac, 0x770b4)?; // PCM ramp rate 180
            codec.verb(self.dac, 0x72d01)?;
            codec.verb(self.dac, 0x70d01)?;
        } else if codec.verb(self.pin, 0xf000c)? & (1 << 16) != 0 {
            // Power the external amplifier without changing BTL or L/R swap.
            let eapd = codec.verb(self.pin, 0xf0c00)? & 0xff;
            codec.verb(self.pin, 0x70c00 | eapd | 2)?;
        }
        codec.verb(self.pin, 0x70740)?;
        codec.verb(self.dac, 0x20000 | u32::from(FORMAT))?;
        codec.verb(self.dac, 0x70600 | TAG << 4)?;
        Some(())
    }
}

fn discover(base: usize) -> Option<(Registers, Route)> {
    let regs = Registers(base);
    let control = Registers(base + 8);
    control.write(0, 0);
    control.wait(RESET, 0)?;
    delay_us(100)?;
    control.write(0, RESET);
    control.wait(RESET, RESET)?;
    delay_us(1000)?;
    let caps = regs.read_word(0);
    if caps >> 12 & 15 == 0 {
        return None;
    }
    let output = Registers(base + 0x80 + ((caps as usize >> 8) & 15) * 32);
    let codecs = regs.read_word(0x0e);
    serial("HATOS HDA codec mask=");
    serial_hex(u64::from(codecs));
    serial("\r\n");
    let mut fallback = None;
    for address in 0..15 {
        if codecs & (1 << address) != 0
            && let Some(route) = (Codec { regs, address }).find()
        {
            if route.present {
                return Some((output, route));
            }
            fallback.get_or_insert((output, route));
        }
    }
    fallback
}

#[derive(Default)]
pub(super) struct Outputs(Option<(Registers, Route)>);

impl Outputs {
    pub(super) fn probe(&mut self, function: pcicfg::Function) {
        if function.class >> 8 != 0x0403 || self.0.as_ref().is_some_and(|(_, route)| route.present)
        {
            return;
        }
        let Some((regs, route)) = pcicfg::enable_bar0(function).and_then(discover) else {
            serial("HATOS HDA: no supported playback route\r\n");
            return;
        };
        // A disconnected GPU output must not hide a second controller.
        if route.present || self.0.is_none() {
            self.0 = Some((regs, route));
        }
    }

    pub(super) fn activate(self) {
        let Some((regs, route)) = self.0 else { return };
        let Some(stream) = Stream::new(regs, &route) else {
            serial("HATOS HDA: output setup failed\r\n");
            return;
        };
        serial(if !route.digital {
            "HATOS HDA: analog"
        } else if route.present {
            "HATOS HDA: HDMI present"
        } else {
            "HATOS HDA: HDMI no sink detected"
        });
        serial(" pin=");
        serial_hex(u64::from(route.pin));
        serial(" dac=");
        serial_hex(u64::from(route.dac));
        serial("\r\n");
        *DEVICE.lock() = Some(stream);
    }
}

pub(super) fn available() -> bool {
    DEVICE.lock().is_some()
}

struct Stream {
    regs: Registers,
    list: usize,
    data: usize,
    written: usize,
    running: bool,
    claimed: bool,
    failed: bool,
}

impl Stream {
    fn new(regs: Registers, route: &Route) -> Option<Self> {
        route.configure()?;
        let list = xhci::dma(PERIODS * 16, 128)?;
        let data = xhci::dma(CAPACITY, 128)?;
        for index in 0..PERIODS {
            let entry = (list + index * 16) as *mut u64;
            // SAFETY: Two aligned words per BDL entry. The low 32 bits of
            // the second word hold the byte count; interrupts stay disabled.
            unsafe {
                entry.write((data + index * PERIOD) as u64);
                entry.add(1).write(PERIOD as u64);
            }
        }
        Some(Self {
            regs,
            list,
            data,
            written: 0,
            running: false,
            claimed: false,
            failed: false,
        })
    }

    fn stop(&mut self) -> Option<()> {
        QUIET_AT.store(IDLE, Ordering::Relaxed);
        self.regs.write(0, TAG << 20);
        self.running = false;
        self.regs.wait(RUN, 0)
    }

    fn prepare(&mut self) -> Option<()> {
        self.stop()?;
        self.regs.write(0, RESET);
        self.regs.wait(RESET, RESET)?;
        self.regs.write(0, 0);
        self.regs.wait(RESET, 0)?;
        // SAFETY: SDnSTS is a separate byte with write-one-to-clear flags.
        unsafe { write_volatile((self.regs.0 + 3) as *mut u8, 0x1c) };
        self.regs.write(0, TAG << 20);
        self.regs.write(8, CAPACITY as u32);
        self.regs.word(12, (PERIODS - 1) as u16);
        self.regs.word(18, FORMAT);
        self.regs.write(24, self.list as u32);
        self.regs.write(28, 0);
        // SAFETY: Reset is acknowledged and this stream owns the whole ring.
        unsafe { write_bytes(self.data as *mut u8, 0, CAPACITY) };
        self.written = 0;
        Some(())
    }

    fn start(&mut self) {
        fence(Ordering::SeqCst);
        self.regs.write(0, TAG << 20 | RUN);
        self.running = true;
    }

    fn played(&self) -> Option<usize> {
        let status = self.regs.read(0);
        let position = self.regs.read(4) as usize;
        (status & (RUN | STATUS_ERRORS) == RUN && position <= CAPACITY)
            .then_some(position % CAPACITY)
    }

    fn enqueue(&mut self, input: &[u8]) -> Option<usize> {
        if input.is_empty() {
            return Some(0);
        }
        let mut offset = self.written % CAPACITY;
        if self.running {
            // Leave the DMA cursor and its prefetched period alone. A late
            // writer starts a fresh stream rather than modifying live data.
            let deadline = clock::time_ns(1).ok()? + 100_000_000;
            loop {
                let ahead = (offset + CAPACITY - self.played()?) % CAPACITY;
                if !(PERIOD..CAPACITY / 2).contains(&ahead) {
                    self.prepare()?;
                    offset = 0;
                    break;
                }
                if ahead < PREFILL * PERIOD {
                    break;
                }
                if clock::time_ns(1).ok()? >= deadline {
                    return None;
                }
                spin_loop();
            }
        }
        let count = input.len().min(PERIOD - offset % PERIOD);
        if offset.is_multiple_of(PERIOD) {
            // Reclaim each ring entry well before it comes around again.
            // The silent tail covers a stopped producer and partial close.
            let future = (offset + CAPACITY / 2) % CAPACITY;
            // SAFETY: This complete period is half a ring ahead of the writer.
            unsafe { write_bytes((self.data + future) as *mut u8, 0, PERIOD) };
        }
        // SAFETY: The write stays in a single unqueued period. DMA reads
        // the ring; it never writes to it.
        unsafe { copy_nonoverlapping(input.as_ptr(), (self.data + offset) as *mut u8, count) };
        self.written += count;
        if !self.running && self.written >= PREFILL * PERIOD {
            self.start();
        }
        if self.running {
            QUIET_AT.store(
                clock::time_ns(1).ok()? as u64 + 250_000_000,
                Ordering::Relaxed,
            );
        }
        Some(count)
    }

    fn drain(&mut self) -> Option<()> {
        if self.written == 0 {
            return Some(());
        }
        if !self.running {
            self.start();
        }
        let end = self.written % CAPACITY;
        let start = self.played()?;
        let remaining = (end + CAPACITY - start) % CAPACITY;
        if remaining < CAPACITY / 2 {
            let deadline = clock::time_ns(1).ok()? + 500_000_000;
            while (self.played()? + CAPACITY - start) % CAPACITY < remaining + 2 * PERIOD {
                if clock::time_ns(1).ok()? >= deadline {
                    return None;
                }
                spin_loop();
            }
        }
        Some(())
    }
}

// Stop a stalled producer before the silent tail wraps to old samples.
pub(super) fn poll() {
    let deadline = QUIET_AT.load(Ordering::Relaxed);
    if deadline != IDLE
        && clock::time_ns(1).is_ok_and(|now| now >= i128::from(deadline))
        && let Some(mut device) = DEVICE.try_lock()
        && QUIET_AT.load(Ordering::Relaxed) == deadline
        && let Some(stream) = device.as_mut()
        && stream.running
        && stream.prepare().is_none()
    {
        stream.failed = true;
    }
}

pub(super) struct Playback {
    // Keep an incomplete stereo frame out of the ring across idle resets.
    tail: [u8; 4],
    used: usize,
}

impl Playback {
    pub(super) fn open() -> Result<Self, i64> {
        let mut device = DEVICE.lock();
        let stream = device.as_mut().ok_or(-errno::ENODEV)?;
        if stream.claimed {
            return Err(-errno::EBUSY);
        }
        stream.prepare().ok_or(-errno::EIO)?;
        stream.failed = false;
        stream.claimed = true;
        Ok(Self {
            tail: [0; 4],
            used: 0,
        })
    }

    pub(super) fn write(&mut self, input: &[u8]) -> Result<usize, i64> {
        let mut device = DEVICE.lock();
        let stream = device.as_mut().ok_or(-errno::ENODEV)?;
        if stream.failed {
            return Err(-errno::EIO);
        }
        let written = if self.used == 0 && input.len() >= 4 {
            stream.enqueue(&input[..input.len() & !3])
        } else {
            let count = input.len().min(4 - self.used);
            self.tail[self.used..self.used + count].copy_from_slice(&input[..count]);
            self.used += count;
            if self.used < 4 {
                return Ok(count);
            }
            self.used = 0;
            stream.enqueue(&self.tail).map(|_| count)
        };
        stream.failed = written.is_none();
        written.ok_or(-errno::EIO)
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        if let Some(stream) = DEVICE.lock().as_mut() {
            if self.used != 0 && !stream.failed {
                self.tail[self.used..].fill(0);
                stream.failed = stream.enqueue(&self.tail).is_none();
            }
            let drained = !stream.failed && stream.drain().is_some();
            if stream.stop().is_none() || !drained {
                serial("HATOS HDA: stream failed\r\n");
            } else if stream.written != 0 {
                serial("HATOS HDA: drained bytes=");
                serial_hex(stream.written as u64);
                serial("\r\n");
            }
            stream.claimed = false;
        }
    }
}

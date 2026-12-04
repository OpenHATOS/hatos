//! BCM2835/BCM2837 3.5 mm analog PWM audio driver (`PWM0/PWM1` on GPIO40/41 + DMA ring)
//! exposed to userspace as `/dev/audio` (48 kHz, 16-bit signed little-endian stereo PCM).
#![expect(
    unsafe_code,
    reason = "BCM2835 Clock Manager, PWM peripheral, and DMA ring buffers require volatile MMIO and raw pointers"
)]

use crate::{
    arch,
    drivers::{
        dma::{self, DmaControlBlock},
        gpio::{self, GpioFunc, GpioPull},
    },
    kprintln, mm,
    sync::SpinLock,
};
use alloc::string::String;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, Ordering};
use kernel_core::abi::errno;

const CM_PA: u64 = 0x3f10_1000;
const CM_PWMCTL: usize = 0xa0;
const CM_PWMDIV: usize = 0xa4;
const CM_PASSWD: u32 = 0x5a00_0000;
const CM_SRC_PLLD: u32 = 6; // 500 MHz PLLD on BCM2837
const CM_ENAB: u32 = 1 << 4;
const CM_BUSY: u32 = 1 << 7;

const PWM_PA: u64 = 0x3f20_c000;
const PWM_CTL: usize = 0x00;
const PWM_STA: usize = 0x04;
const PWM_DMAC: usize = 0x08;
const PWM_RNG1: usize = 0x10;
const PWM_RNG2: usize = 0x20;
const PWM_FIF1_BUS: u32 = 0x7e20_c018;
const PWM_DMA_DREQ: u32 = 5;

const PWM_CTL_PWEN1: u32 = 1 << 0;
const PWM_CTL_USEF1: u32 = 1 << 5;
const PWM_CTL_CLRF1: u32 = 1 << 6;
const PWM_CTL_PWEN2: u32 = 1 << 8;
const PWM_CTL_USEF2: u32 = 1 << 13;

const PWM_DMAC_ENAB: u32 = 1 << 31;

/// 500 MHz PLLD / 5 = 100 MHz PWM clock; 100 MHz / 2083 = 48,007.7 Hz stereo PCM.
const PWM_CLK_DIVI: u32 = 5;
const PWM_RANGE: u32 = 2083;
const SILENCE_WORD: u32 = PWM_RANGE / 2;

const NUM_BUFS: usize = 16;
const FRAMES_PER_BUF: usize = 512;
const WORDS_PER_BUF: usize = FRAMES_PER_BUF * 2;
const BYTES_PER_BUF: usize = WORDS_PER_BUF * 4;

#[repr(C, align(64))]
struct AudioRing {
    cbs: [DmaControlBlock; NUM_BUFS],
    bufs: [[u32; WORDS_PER_BUF]; NUM_BUFS],
    cb_bus: [u32; NUM_BUFS],
    dma_ch: usize,
    hw_ready: bool,
    clean_idx: usize,
    write_idx: usize,
    write_word_pos: usize,
    filled_mask: u16,
    pending: [u8; 4],
    pending_len: usize,
}

impl AudioRing {
    #[expect(
        clippy::large_stack_arrays,
        reason = "Const initializer used exclusively to populate static AUDIO_RING in .data/.bss"
    )]
    const fn new() -> Self {
        Self {
            cbs: [DmaControlBlock {
                ti: 0,
                source_ad: 0,
                dest_ad: 0,
                txfr_len: 0,
                stride: 0,
                nextconbk: 0,
                reserved: [0; 2],
            }; NUM_BUFS],
            bufs: [[SILENCE_WORD; WORDS_PER_BUF]; NUM_BUFS],
            cb_bus: [0; NUM_BUFS],
            dma_ch: 5,
            hw_ready: false,
            clean_idx: 0,
            write_idx: 1,
            write_word_pos: 0,
            filled_mask: 0,
            pending: [0; 4],
            pending_len: 0,
        }
    }

    fn current_hw_idx(&self) -> usize {
        if !self.hw_ready {
            return 0;
        }
        let cur = dma::current_cb_bus(self.dma_ch);
        for (i, &bus) in self.cb_bus.iter().enumerate() {
            if bus == cur {
                return i;
            }
        }
        0
    }

    fn clear_buf_to_silence(&mut self, idx: usize) {
        self.bufs[idx].fill(SILENCE_WORD);
        let va = self.bufs[idx].as_ptr() as usize;
        arch::cache::clean_invalidate_dcache_poc(va, BYTES_PER_BUF);
        self.filled_mask &= !(1u16 << idx);
    }

    fn reclaim_played(&mut self) -> usize {
        let hw_idx = self.current_hw_idx();
        while self.clean_idx != hw_idx {
            let idx = self.clean_idx;
            if (self.filled_mask & (1u16 << idx)) != 0 {
                self.clear_buf_to_silence(idx);
            }
            self.clean_idx = (self.clean_idx + 1) % NUM_BUFS;
        }
        // If stream was completely idle and the DMA read head reached `write_idx`, stay 1 buffer ahead.
        if self.filled_mask == 0 && self.write_idx == hw_idx {
            self.write_idx = (hw_idx + 1) % NUM_BUFS;
            self.write_word_pos = 0;
        }
        hw_idx
    }
}

static AUDIO_READY: AtomicBool = AtomicBool::new(false);
static AUDIO_RING: SpinLock<AudioRing> = SpinLock::new(AudioRing::new());

fn cm_read(off: usize) -> u32 {
    let addr = mm::phys_to_virt(CM_PA) + off;
    // SAFETY: `CM_PA + off` is inside the mapped BCM2835 Clock Manager MMIO page.
    unsafe { (addr as *const u32).read_volatile() }
}

fn cm_write(off: usize, val: u32) {
    let addr = mm::phys_to_virt(CM_PA) + off;
    // SAFETY: `CM_PA + off` is inside the mapped BCM2835 Clock Manager MMIO page.
    unsafe { (addr as *mut u32).write_volatile(val) }
}

fn pwm_read(off: usize) -> u32 {
    let addr = mm::phys_to_virt(PWM_PA) + off;
    // SAFETY: `PWM_PA + off` is inside the mapped BCM2835 PWM MMIO page.
    unsafe { (addr as *const u32).read_volatile() }
}

fn pwm_write(off: usize, val: u32) {
    let addr = mm::phys_to_virt(PWM_PA) + off;
    // SAFETY: `PWM_PA + off` is inside the mapped BCM2835 PWM MMIO page.
    unsafe { (addr as *mut u32).write_volatile(val) }
}

fn delay_us(us: u64) {
    let freq = arch::cntfrq_el0().max(1);
    let ticks = (freq.saturating_mul(us) / 1_000_000).max(1);
    let start = arch::cntpct_el0();
    while arch::cntpct_el0().wrapping_sub(start) < ticks {
        core::hint::spin_loop();
    }
}

#[inline]
const fn pcm_i16_to_pwm(sample: i16) -> u32 {
    let unsigned = (sample as i32) + 32_768;
    #[expect(
        clippy::cast_sign_loss,
        reason = "unsigned is in 0..=65535 and PWM_RANGE is positive"
    )]
    let duty = ((unsigned * PWM_RANGE.cast_signed()) >> 16) as u32;
    if duty >= PWM_RANGE {
        PWM_RANGE - 1
    } else {
        duty
    }
}

/// Initialize GPIO40/41, BCM2835 PWM0/PWM1 (48 kHz via PLLD/5), and the circular DMA ring.
pub fn init() {
    // Configure Pi 3 B analog 3.5 mm jack pins: GPIO40 = PWM0 (Alt0), GPIO41 = PWM1 (Alt0).
    gpio::set_pull(40, GpioPull::None);
    gpio::set_pull(41, GpioPull::None);
    gpio::set_function(40, GpioFunc::Alt0);
    gpio::set_function(41, GpioFunc::Alt0);

    // Stop PWM before reconfiguring its clock.
    pwm_write(PWM_CTL, 0);
    arch::dsb_sy();
    delay_us(100);

    // Disable CM_PWM and wait for BUSY=0.
    let ctl = cm_read(CM_PWMCTL);
    cm_write(CM_PWMCTL, CM_PASSWD | (ctl & !CM_ENAB));
    arch::dsb_sy();
    for _ in 0..1000 {
        if (cm_read(CM_PWMCTL) & CM_BUSY) == 0 {
            break;
        }
        delay_us(10);
    }

    // Program 500 MHz PLLD / 5 = 100 MHz PWM clock and wait for BUSY=1.
    cm_write(CM_PWMDIV, CM_PASSWD | (PWM_CLK_DIVI << 12));
    arch::dsb_sy();
    cm_write(CM_PWMCTL, CM_PASSWD | CM_ENAB | CM_SRC_PLLD);
    arch::dsb_sy();
    let mut clock_running = false;
    for _ in 0..1000 {
        if (cm_read(CM_PWMCTL) & CM_BUSY) != 0 {
            clock_running = true;
            break;
        }
        delay_us(10);
    }

    if !clock_running {
        kprintln!("audio: /dev/audio PWM clock unavailable (QEMU stub sink mode)");
        AUDIO_READY.store(true, Ordering::Release);
        return;
    }

    let ch = dma::pick_audio_channel();
    {
        let mut ring = AUDIO_RING.lock();
        ring.dma_ch = ch;
        ring.hw_ready = true;
        ring.clean_idx = 0;
        ring.write_idx = 1;
        ring.write_word_pos = 0;
        ring.filled_mask = 0;

        for i in 0..NUM_BUFS {
            ring.bufs[i].fill(SILENCE_WORD);
            ring.cb_bus[i] = dma::virt_to_bus((&raw const ring.cbs[i]) as usize);
        }
        let ti = dma::ti::permap(PWM_DMA_DREQ)
            | dma::ti::SRC_INC
            | dma::ti::DEST_DREQ
            | dma::ti::WAIT_RESP;
        for i in 0..NUM_BUFS {
            let src_bus = dma::virt_to_bus(ring.bufs[i].as_ptr() as usize);
            let next_bus = ring.cb_bus[(i + 1) % NUM_BUFS];
            #[expect(
                clippy::cast_possible_truncation,
                reason = "BYTES_PER_BUF is 4096 bytes"
            )]
            let txfr_len = BYTES_PER_BUF as u32;
            ring.cbs[i] = DmaControlBlock {
                ti,
                source_ad: src_bus,
                dest_ad: PWM_FIF1_BUS,
                txfr_len,
                stride: 0,
                nextconbk: next_bus,
                reserved: [0; 2],
            };
        }
        let cbs_va = ring.cbs.as_ptr() as usize;
        let bufs_va = ring.bufs.as_ptr() as usize;
        arch::cache::clean_invalidate_dcache_poc(cbs_va, NUM_BUFS * 32);
        arch::cache::clean_invalidate_dcache_poc(bufs_va, NUM_BUFS * BYTES_PER_BUF);

        pwm_write(PWM_RNG1, PWM_RANGE);
        pwm_write(PWM_RNG2, PWM_RANGE);
        pwm_write(PWM_CTL, PWM_CTL_CLRF1);
        pwm_write(PWM_STA, 0x01ff);
        delay_us(100);
        pwm_write(PWM_DMAC, PWM_DMAC_ENAB | (7 << 8) | 7);
        arch::dsb_sy();

        dma::start_channel(ch, ring.cb_bus[0]);
        delay_us(100);
        pwm_write(
            PWM_CTL,
            PWM_CTL_PWEN1 | PWM_CTL_USEF1 | PWM_CTL_PWEN2 | PWM_CTL_USEF2,
        );
        arch::dsb_sy();
    }

    AUDIO_READY.store(true, Ordering::Release);
    kprintln!(
        "audio: /dev/audio 48kHz s16le stereo ready (PWM0/1 GPIO40/41 rng={PWM_RANGE} dma_ch={ch})"
    );
}

/// Format live `/proc/audio` hardware and ring diagnostics.
#[must_use]
pub fn status_text() -> String {
    let ring = AUDIO_RING.lock();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "ready={} hw_ready={} dma_ch={} hw_idx={} clean_idx={} write_idx={} filled_mask={:#04x}",
        AUDIO_READY.load(Ordering::Acquire),
        ring.hw_ready,
        ring.dma_ch,
        ring.current_hw_idx(),
        ring.clean_idx,
        ring.write_idx,
        ring.filled_mask,
    );
    let _ = writeln!(
        out,
        "gpio40={}({}) gpio41={}({}) gpio45={}({}) cm_ctl={:#010x} cm_div={:#010x}",
        gpio::get_function(40),
        u8::from(gpio::read_level(40)),
        gpio::get_function(41),
        u8::from(gpio::read_level(41)),
        gpio::get_function(45),
        u8::from(gpio::read_level(45)),
        cm_read(CM_PWMCTL),
        cm_read(CM_PWMDIV),
    );
    let hw_idx = ring.current_hw_idx();
    let _ = writeln!(
        out,
        "buf[hw]=[{}, {}, {}, {}]",
        ring.bufs[hw_idx][0], ring.bufs[hw_idx][1], ring.bufs[hw_idx][2], ring.bufs[hw_idx][3],
    );
    let _ = writeln!(
        out,
        "pwm_ctl={:#010x} pwm_sta={:#010x} pwm_dmac={:#010x} pwm_rng1={} pwm_rng2={}",
        pwm_read(PWM_CTL),
        pwm_read(PWM_STA),
        pwm_read(PWM_DMAC),
        pwm_read(PWM_RNG1),
        pwm_read(PWM_RNG2),
    );
    let snap = dma::channel_snapshot(ring.dma_ch);
    let _ = writeln!(
        out,
        "dma_en={:#010x} cs={:#010x} cb={:#010x} ti={:#010x} src={:#010x} dst={:#010x} len={:#x} next={:#010x} dbg={:#010x}",
        snap.enable,
        snap.cs,
        snap.conblk_ad,
        snap.ti,
        snap.source_ad,
        snap.dest_ad,
        snap.txfr_len,
        snap.nextconbk,
        snap.debug,
    );
    let _ = writeln!(
        out,
        "cb_bus0={:#010x} cb_bus1={:#010x}",
        ring.cb_bus[0], ring.cb_bus[1]
    );
    let _ = writeln!(out, "{}", super::hdmi_audio::status_text());
    let _ = writeln!(out, "{}", super::usb_audio::status_text());
    out
}

/// Return `true` when `/dev/audio` is available.
#[must_use]
pub fn is_ready() -> bool {
    AUDIO_READY.load(Ordering::Acquire)
}

/// Discard any partial 4-byte stereo sample left over from a prior truncated `/dev/audio` stream.
pub fn reset_stream() {
    if !AUDIO_READY.load(Ordering::Acquire) {
        return;
    }
    let mut ring = AUDIO_RING.lock();
    ring.pending_len = 0;
}

/// Clear completed DMA audio buffers back to center silence so finished streams never loop.
pub fn poll_periodic() {
    if !AUDIO_READY.load(Ordering::Acquire) {
        return;
    }
    let Some(mut ring) = AUDIO_RING.try_lock() else {
        return;
    };
    if ring.hw_ready {
        let _ = ring.reclaim_played();
    }
}

/// Stream 48 kHz 16-bit signed little-endian stereo PCM bytes into `/dev/audio`.
///
/// # Errors
/// Returns `-EAGAIN` when the DMA ring is full so blocking `write()` paces at real-time 48 kHz.
pub fn try_write_pcm(src: &[u8]) -> Result<usize, i64> {
    if src.is_empty() {
        return Ok(0);
    }
    let mut ring = AUDIO_RING.lock();
    if !ring.hw_ready {
        // QEMU software sink: consume bytes immediately without blocking.
        return Ok(src.len());
    }
    let hw_idx = ring.reclaim_played();
    if ring.write_idx == hw_idx {
        return Err(-errno::EAGAIN);
    }

    let mut consumed = 0usize;
    let mut flushed_any = false;
    while consumed < src.len() {
        if ring.write_idx == hw_idx {
            break;
        }
        // Complete any partial 4-byte stereo frame buffered from the previous write().
        while ring.pending_len < 4 && consumed < src.len() {
            let pos = ring.pending_len;
            ring.pending[pos] = src[consumed];
            ring.pending_len += 1;
            consumed += 1;
        }
        if ring.pending_len < 4 {
            break;
        }
        let left = i16::from_le_bytes([ring.pending[0], ring.pending[1]]);
        let right = i16::from_le_bytes([ring.pending[2], ring.pending[3]]);
        ring.pending_len = 0;

        let bidx = ring.write_idx;
        let wpos = ring.write_word_pos;
        ring.bufs[bidx][wpos] = pcm_i16_to_pwm(left);
        ring.bufs[bidx][wpos + 1] = pcm_i16_to_pwm(right);
        ring.write_word_pos = wpos + 2;
        ring.filled_mask |= 1u16 << bidx;
        flushed_any = true;

        if ring.write_word_pos >= WORDS_PER_BUF {
            let va = ring.bufs[bidx].as_ptr() as usize;
            arch::cache::clean_invalidate_dcache_poc(va, BYTES_PER_BUF);
            ring.write_idx = (bidx + 1) % NUM_BUFS;
            ring.write_word_pos = 0;
            flushed_any = false;
        }
    }
    if flushed_any {
        let bidx = ring.write_idx;
        let va = ring.bufs[bidx].as_ptr() as usize;
        arch::cache::clean_invalidate_dcache_poc(va, BYTES_PER_BUF);
    }

    if consumed == 0 {
        Err(-errno::EAGAIN)
    } else {
        Ok(consumed)
    }
}

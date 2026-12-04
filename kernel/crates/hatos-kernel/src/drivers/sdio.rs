//! BCM2835/BCM2837 Arasan SDHCI (`0x3f30_0000`) SDIO host driver for onboard CYW43438 Wi-Fi.
//!
//! Muxes GPIO34–39 to `Alt3` (`SD1_*`) and powers the CYW43438 radio via the `VideoCore`
//! Mailbox Virtual GPIO Expander (`EXPGPIO_WL_ON = 129`), leaving BCM2835 SDHOST
//! (`0x3f20_2000` on GPIO48–53) dedicated to the microSD card slot.
#![expect(
    unsafe_code,
    reason = "Arasan SDHCI MMIO registers require volatile reads and writes"
)]

use crate::{
    arch,
    drivers::{
        gpio::{self, GpioFunc, GpioPull},
        mailbox,
    },
    kprintln, mm,
};
use kernel_core::abi::errno;

const EMMC_PA: u64 = 0x3f30_0000;

const BLKSIZECNT: usize = 0x04;
const ARG1: usize = 0x08;
const CMDTM: usize = 0x0c;
const RESP0: usize = 0x10;
const DATA: usize = 0x20;
const STATUS: usize = 0x24;
const CONTROL0: usize = 0x28;
const CONTROL1: usize = 0x2c;
const INTERRUPT: usize = 0x30;
const IRPT_MASK: usize = 0x34;
const IRPT_EN: usize = 0x38;
const SLOTISR_VER: usize = 0xfc;

const STATUS_CMD_INHIBIT: u32 = 1 << 0;
const STATUS_DAT_INHIBIT: u32 = 1 << 1;

const CONTROL0_HCTL_DWIDTH: u32 = 1 << 1;

const CONTROL1_CLK_INTLEN: u32 = 1 << 0;
const CONTROL1_CLK_STABLE: u32 = 1 << 1;
const CONTROL1_CLK_EN: u32 = 1 << 2;
const CONTROL1_TOUNIT_MAX: u32 = 0xe << 16;
const CONTROL1_SRST_HC: u32 = 1 << 24;
const CONTROL1_SRST_CMD: u32 = 1 << 25;
const CONTROL1_SRST_DATA: u32 = 1 << 26;

const INT_CMD_DONE: u32 = 1 << 0;
const INT_DATA_DONE: u32 = 1 << 1;
const INT_WRITE_RDY: u32 = 1 << 4;
const INT_READ_RDY: u32 = 1 << 5;
const INT_ERR: u32 = 1 << 15;
const INT_ALL_MASK: u32 = 0xffff_ffff;

const CMD_ISDATA: u32 = 1 << 21;
const CMD_IXCHK_EN: u32 = 1 << 20;
const CMD_CRCCHK_EN: u32 = 1 << 19;
const CMD_RSPNS_48: u32 = 2 << 16;
const CMD_RSPNS_48B: u32 = 3 << 16;
const TM_MULTI_BLOCK: u32 = 1 << 5;
const TM_DAT_DIR_READ: u32 = 1 << 4;
const TM_BLKCNT_EN: u32 = 1 << 1;

const DEFAULT_EMMC_CLK_HZ: u32 = 200_000_000;

/// SDIO block size configured for both Function 1 (backplane) and Function 2 (Wi-Fi frames).
pub const SDIO_BLOCK_SIZE: usize = 64;

fn base() -> usize {
    mm::phys_to_virt(EMMC_PA)
}

fn read_reg(off: usize) -> u32 {
    // SAFETY: `EMMC_PA + off` is inside the mapped Arasan SDHCI MMIO page.
    unsafe { ((base() + off) as *const u32).read_volatile() }
}

fn write_reg(off: usize, val: u32) {
    // SAFETY: `EMMC_PA + off` is inside the mapped Arasan SDHCI MMIO page.
    unsafe { ((base() + off) as *mut u32).write_volatile(val) }
    arch::dsb_sy();
}

/// Busy-wait for at least `us` microseconds using the ARM Generic Timer.
pub fn delay_us(us: u64) {
    let freq = arch::cntfrq_el0().max(1);
    let ticks = (freq.saturating_mul(us) / 1_000_000).max(1);
    let start = arch::cntpct_el0();
    while arch::cntpct_el0().wrapping_sub(start) < ticks {
        core::hint::spin_loop();
    }
}

/// Active SDIO bus handle for the onboard CYW43438 chip.
pub struct SdioHost {
    base_clk_hz: u32,
    sdhci_ver: u32,
    rca: u32,
}

impl SdioHost {
    /// Power on CYW43438 (`EXPGPIO_WL_ON`), mux GPIO34–39 (`Alt3`), and enumerate SDIO.
    #[expect(
        clippy::too_many_lines,
        reason = "Linear SDIO power-on, CMD5/CMD3/CMD7 enumeration, and 4-bit 25 MHz setup"
    )]
    pub fn probe() -> Option<Self> {
        // Power-cycle the CYW43438 radio cleanly via Mailbox Virtual GPIO Expander.
        let wl_off = mailbox::set_gpio_expander(mailbox::EXPGPIO_WL_ON, false);
        delay_us(25_000);
        let wl_on = mailbox::set_gpio_expander(mailbox::EXPGPIO_WL_ON, true);
        if !wl_off || !wl_on {
            // QEMU raspi3b has no CYW43438 Wi-Fi chip or VirtGPIO expander.
            return None;
        }
        delay_us(120_000);

        // Route GPIO34..39 to Arasan SD1 (Alt3): CLK=34, CMD=35, DAT0..3=36..39.
        gpio::set_pull(34, GpioPull::None);
        gpio::set_function(34, GpioFunc::Alt3);
        for pin in 35..=39 {
            gpio::set_pull(pin, GpioPull::Up);
            gpio::set_function(pin, GpioFunc::Alt3);
        }

        let ver = (read_reg(SLOTISR_VER) >> 16) & 0xff;
        let base_clk_hz = mailbox::get_clock_rate(mailbox::CLOCK_EMMC)
            .filter(|&hz| hz >= 10_000_000)
            .unwrap_or(DEFAULT_EMMC_CLK_HZ);

        // Full Arasan SDHCI host controller reset.
        write_reg(CONTROL0, 0);
        write_reg(CONTROL1, CONTROL1_SRST_HC);
        for _ in 0..1000 {
            if (read_reg(CONTROL1) & CONTROL1_SRST_HC) == 0 {
                break;
            }
            delay_us(100);
        }

        write_reg(IRPT_EN, 0);
        write_reg(IRPT_MASK, INT_ALL_MASK);
        write_reg(INTERRUPT, INT_ALL_MASK);

        let mut host = Self {
            base_clk_hz,
            sdhci_ver: ver,
            rca: 0,
        };
        if !host.set_clock(400_000) {
            kprintln!("sdio: failed to stabilize 400 kHz SDIO clock");
            return None;
        }

        // CMD5 (IO_SEND_OP_COND, arg=0) to query SDIO OCR & function count.
        let mut ocr = 0u32;
        let mut got_ocr = false;
        for _ in 0..20 {
            if let Ok(r4) = host.send_cmd(5, 0, CMD_RSPNS_48)
                && ((r4 >> 28) & 0x7) >= 2
            {
                ocr = r4;
                got_ocr = true;
                break;
            }
            delay_us(10_000);
        }
        if !got_ocr {
            kprintln!("sdio: no SDIO device responded to CMD5");
            return None;
        }

        // Power up SDIO I/O voltage window (3.2..3.4V = 0x0030_0000) until R4 bit 31 = 1.
        let req_ocr = (ocr & 0x00ff_ffff) | 0x0030_0000;
        let mut ready = false;
        for _ in 0..100 {
            if let Ok(r4) = host.send_cmd(5, req_ocr, CMD_RSPNS_48)
                && (r4 & 0x8000_0000) != 0
            {
                ready = true;
                break;
            }
            delay_us(5_000);
        }
        if !ready {
            kprintln!("sdio: CYW43438 CMD5 power-up timed out");
            return None;
        }

        // CMD3: SEND_RELATIVE_ADDR
        let r6 = host
            .send_cmd(3, 0, CMD_RSPNS_48 | CMD_CRCCHK_EN | CMD_IXCHK_EN)
            .ok()?;
        host.rca = r6 & 0xffff_0000;

        // CMD7: SELECT_CARD
        host.send_cmd(7, host.rca, CMD_RSPNS_48B | CMD_CRCCHK_EN | CMD_IXCHK_EN)
            .ok()?;

        // Configure 4-bit bus width (CCCR 0x07 = 0x82: CD disable + 4-bit) & Arasan DWIDTH.
        if host.cmd52_write(0, 0x07, 0x82).is_ok() {
            let c0 = read_reg(CONTROL0);
            write_reg(CONTROL0, c0 | CONTROL0_HCTL_DWIDTH);
            delay_us(100);
        }

        // Program 64-byte SDIO block size for Function 1 (0x110) and Function 2 (0x210).
        let _ = host.cmd52_write(0, 0x110, 64);
        let _ = host.cmd52_write(0, 0x111, 0);
        let _ = host.cmd52_write(0, 0x210, 64);
        let _ = host.cmd52_write(0, 0x211, 0);

        // Enable Function 1 (backplane) and wait until CCCR IO_READY bit 1 is set.
        let _ = host.cmd52_write(0, 0x02, 0x02);
        let mut f1_ready = false;
        for _ in 0..200 {
            if let Ok(rdy) = host.cmd52_read(0, 0x03)
                && (rdy & 0x02) != 0
            {
                f1_ready = true;
                break;
            }
            delay_us(1_000);
        }
        if !f1_ready {
            kprintln!("sdio: Function 1 ready timed out");
            return None;
        }

        // Enable Master + Func1 + Func2 SDIO interrupts (CCCR 0x04 = 0x07).
        let _ = host.cmd52_write(0, 0x04, 0x07);

        // Raise Arasan SDIO bus clock to 25 MHz Default Speed.
        let _ = host.set_clock(25_000_000);
        kprintln!(
            "sdio: Arasan SDHCI v{} ready (base_clk={} MHz rca={:#x} 4-bit 25 MHz)",
            host.sdhci_ver,
            host.base_clk_hz / 1_000_000,
            host.rca >> 16
        );
        Some(host)
    }

    fn set_clock(&self, target_hz: u32) -> bool {
        // Wait for CMD/DAT inhibit clear before modifying clock.
        for _ in 0..10_000 {
            if (read_reg(STATUS) & (STATUS_CMD_INHIBIT | STATUS_DAT_INHIBIT)) == 0 {
                break;
            }
            delay_us(10);
        }

        let mut c1 = read_reg(CONTROL1);
        c1 &= !CONTROL1_CLK_EN;
        write_reg(CONTROL1, c1);
        delay_us(2_000);

        let div = if self.sdhci_ver >= 2 {
            // SDHCI v3.0 10-bit divided clock: f_sd = base_clk / (2 * div).
            let raw = self
                .base_clk_hz
                .div_ceil(target_hz.saturating_mul(2).max(1));
            raw.clamp(1, 0x3ff)
        } else {
            let mut d = 1u32;
            while d < 256 && (self.base_clk_hz / (2 * d)) > target_hz {
                d <<= 1;
            }
            d
        };

        let div_bits = ((div & 0xff) << 8) | (((div >> 8) & 0x3) << 6);
        let c1_next = CONTROL1_TOUNIT_MAX | CONTROL1_CLK_INTLEN | div_bits;
        write_reg(CONTROL1, c1_next);
        delay_us(2_000);

        let mut stable = false;
        for _ in 0..2000 {
            if (read_reg(CONTROL1) & CONTROL1_CLK_STABLE) != 0 {
                stable = true;
                break;
            }
            delay_us(100);
        }
        if !stable {
            return false;
        }
        write_reg(CONTROL1, c1_next | CONTROL1_CLK_EN);
        delay_us(2_000);
        true
    }

    fn reset_cmd_dat(&self) {
        let _ = self;
        let c1 = read_reg(CONTROL1);
        write_reg(CONTROL1, c1 | CONTROL1_SRST_CMD | CONTROL1_SRST_DATA);
        for _ in 0..1000 {
            if (read_reg(CONTROL1) & (CONTROL1_SRST_CMD | CONTROL1_SRST_DATA)) == 0 {
                break;
            }
            delay_us(10);
        }
        write_reg(INTERRUPT, INT_ALL_MASK);
    }

    fn wait_inhibit(&self, check_dat: bool) -> Result<(), i64> {
        let mask = if check_dat {
            STATUS_CMD_INHIBIT | STATUS_DAT_INHIBIT
        } else {
            STATUS_CMD_INHIBIT
        };
        for _ in 0..50_000 {
            if (read_reg(STATUS) & mask) == 0 {
                return Ok(());
            }
            delay_us(2);
        }
        self.reset_cmd_dat();
        Err(-errno::ETIMEDOUT)
    }

    fn send_cmd(&self, cmd: u32, arg: u32, flags: u32) -> Result<u32, i64> {
        self.wait_inhibit((flags & CMD_ISDATA) != 0)?;
        write_reg(INTERRUPT, INT_ALL_MASK);
        write_reg(ARG1, arg);
        write_reg(CMDTM, ((cmd & 0x3f) << 24) | flags);

        for _ in 0..100_000 {
            let irpt = read_reg(INTERRUPT);
            if (irpt & INT_ERR) != 0 {
                write_reg(INTERRUPT, irpt);
                self.reset_cmd_dat();
                return Err(-errno::EIO);
            }
            if (irpt & INT_CMD_DONE) != 0 {
                write_reg(INTERRUPT, INT_CMD_DONE);
                return Ok(read_reg(RESP0));
            }
            delay_us(2);
        }
        self.reset_cmd_dat();
        Err(-errno::ETIMEDOUT)
    }

    /// Execute SDIO `CMD52` single-byte read from `func` (`0..=2`) at `addr`.
    ///
    /// # Errors
    /// Returns `-EIO` or `-ETIMEDOUT` on bus error.
    pub fn cmd52_read(&self, func: u8, addr: u32) -> Result<u8, i64> {
        let arg = (u32::from(func & 0x7) << 28) | ((addr & 0x1_ffff) << 9);
        let resp = self.send_cmd(52, arg, CMD_RSPNS_48 | CMD_CRCCHK_EN | CMD_IXCHK_EN)?;
        Ok((resp & 0xff) as u8)
    }

    /// Execute SDIO `CMD52` single-byte write to `func` (`0..=2`) at `addr`.
    ///
    /// # Errors
    /// Returns `-EIO` or `-ETIMEDOUT` on bus error.
    pub fn cmd52_write(&self, func: u8, addr: u32, val: u8) -> Result<u8, i64> {
        let arg = (1u32 << 31)
            | (u32::from(func & 0x7) << 28)
            | ((addr & 0x1_ffff) << 9)
            | u32::from(val);
        let resp = self.send_cmd(52, arg, CMD_RSPNS_48 | CMD_CRCCHK_EN | CMD_IXCHK_EN)?;
        Ok((resp & 0xff) as u8)
    }

    /// Execute SDIO `CMD53` multi-byte/multi-block read into `dst`.
    ///
    /// # Errors
    /// Returns `-EINVAL`, `-EIO`, or `-ETIMEDOUT`.
    pub fn cmd53_read(&self, func: u8, addr: u32, incr: bool, dst: &mut [u8]) -> Result<(), i64> {
        if dst.is_empty() {
            return Ok(());
        }
        let use_blocks = dst.len() >= SDIO_BLOCK_SIZE && dst.len().is_multiple_of(SDIO_BLOCK_SIZE);
        let (blk_size, blk_cnt, arg_cnt, extra_tm) = if use_blocks {
            let blocks = dst.len() / SDIO_BLOCK_SIZE;
            if blocks > 511 {
                return Err(-errno::EINVAL);
            }
            let tm = if blocks > 1 {
                TM_MULTI_BLOCK | TM_BLKCNT_EN
            } else {
                0
            };
            (
                SDIO_BLOCK_SIZE,
                blocks,
                u32::try_from(blocks).unwrap_or(1),
                tm,
            )
        } else {
            if dst.len() > 512 {
                return Err(-errno::EINVAL);
            }
            let cnt = if dst.len() == 512 {
                0u32
            } else {
                u32::try_from(dst.len()).unwrap_or(0)
            };
            (dst.len(), 1, cnt, 0)
        };

        self.wait_inhibit(true)?;
        write_reg(INTERRUPT, INT_ALL_MASK);
        let blk_size_u32 = u32::try_from(blk_size).unwrap_or(0);
        let blk_cnt_u32 = u32::try_from(blk_cnt).unwrap_or(1);
        write_reg(BLKSIZECNT, (blk_cnt_u32 << 16) | blk_size_u32);

        let arg = (u32::from(func & 0x7) << 28)
            | (u32::from(use_blocks) << 27)
            | (u32::from(incr) << 26)
            | ((addr & 0x1_ffff) << 9)
            | (arg_cnt & 0x1ff);
        let flags =
            CMD_ISDATA | CMD_RSPNS_48 | CMD_CRCCHK_EN | CMD_IXCHK_EN | TM_DAT_DIR_READ | extra_tm;

        write_reg(ARG1, arg);
        write_reg(CMDTM, (53u32 << 24) | flags);
        self.wait_cmd_done_only()?;

        let mut pos = 0usize;
        for _ in 0..blk_cnt {
            self.wait_data_ready(INT_READ_RDY)?;
            let words = blk_size.div_ceil(4);
            for _ in 0..words {
                let w = read_reg(DATA).to_le_bytes();
                let take = (dst.len() - pos).min(4);
                dst[pos..pos + take].copy_from_slice(&w[..take]);
                pos += take;
            }
        }
        self.wait_data_done()
    }

    /// Execute SDIO `CMD53` multi-byte/multi-block write from `src`.
    ///
    /// # Errors
    /// Returns `-EINVAL`, `-EIO`, or `-ETIMEDOUT`.
    pub fn cmd53_write(&self, func: u8, addr: u32, incr: bool, src: &[u8]) -> Result<(), i64> {
        if src.is_empty() {
            return Ok(());
        }
        let use_blocks = src.len() >= SDIO_BLOCK_SIZE && src.len().is_multiple_of(SDIO_BLOCK_SIZE);
        let (blk_size, blk_cnt, arg_cnt, extra_tm) = if use_blocks {
            let blocks = src.len() / SDIO_BLOCK_SIZE;
            if blocks > 511 {
                return Err(-errno::EINVAL);
            }
            let tm = if blocks > 1 {
                TM_MULTI_BLOCK | TM_BLKCNT_EN
            } else {
                0
            };
            (
                SDIO_BLOCK_SIZE,
                blocks,
                u32::try_from(blocks).unwrap_or(1),
                tm,
            )
        } else {
            if src.len() > 512 {
                return Err(-errno::EINVAL);
            }
            let cnt = if src.len() == 512 {
                0u32
            } else {
                u32::try_from(src.len()).unwrap_or(0)
            };
            (src.len(), 1, cnt, 0)
        };

        self.wait_inhibit(true)?;
        write_reg(INTERRUPT, INT_ALL_MASK);
        let blk_size_u32 = u32::try_from(blk_size).unwrap_or(0);
        let blk_cnt_u32 = u32::try_from(blk_cnt).unwrap_or(1);
        write_reg(BLKSIZECNT, (blk_cnt_u32 << 16) | blk_size_u32);

        let arg = (1u32 << 31)
            | (u32::from(func & 0x7) << 28)
            | (u32::from(use_blocks) << 27)
            | (u32::from(incr) << 26)
            | ((addr & 0x1_ffff) << 9)
            | (arg_cnt & 0x1ff);
        let flags = CMD_ISDATA | CMD_RSPNS_48 | CMD_CRCCHK_EN | CMD_IXCHK_EN | extra_tm;

        write_reg(ARG1, arg);
        write_reg(CMDTM, (53u32 << 24) | flags);
        self.wait_cmd_done_only()?;

        let mut pos = 0usize;
        for _ in 0..blk_cnt {
            self.wait_data_ready(INT_WRITE_RDY)?;
            let words = blk_size.div_ceil(4);
            for _ in 0..words {
                let mut w = [0u8; 4];
                let take = (src.len() - pos).min(4);
                w[..take].copy_from_slice(&src[pos..pos + take]);
                pos += take;
                write_reg(DATA, u32::from_le_bytes(w));
            }
        }
        self.wait_data_done()
    }

    fn wait_cmd_done_only(&self) -> Result<(), i64> {
        for _ in 0..100_000 {
            let irpt = read_reg(INTERRUPT);
            if (irpt & INT_ERR) != 0 {
                write_reg(INTERRUPT, irpt);
                self.reset_cmd_dat();
                return Err(-errno::EIO);
            }
            if (irpt & INT_CMD_DONE) != 0 {
                write_reg(INTERRUPT, INT_CMD_DONE);
                return Ok(());
            }
            delay_us(1);
        }
        self.reset_cmd_dat();
        Err(-errno::ETIMEDOUT)
    }

    fn wait_data_ready(&self, bit: u32) -> Result<(), i64> {
        for _ in 0..200_000 {
            let irpt = read_reg(INTERRUPT);
            if (irpt & INT_ERR) != 0 {
                write_reg(INTERRUPT, irpt);
                self.reset_cmd_dat();
                return Err(-errno::EIO);
            }
            if (irpt & bit) != 0 {
                write_reg(INTERRUPT, bit);
                return Ok(());
            }
            delay_us(1);
        }
        self.reset_cmd_dat();
        Err(-errno::ETIMEDOUT)
    }

    fn wait_data_done(&self) -> Result<(), i64> {
        for _ in 0..200_000 {
            let irpt = read_reg(INTERRUPT);
            if (irpt & INT_ERR) != 0 {
                write_reg(INTERRUPT, irpt);
                self.reset_cmd_dat();
                return Err(-errno::EIO);
            }
            if (irpt & INT_DATA_DONE) != 0 {
                write_reg(INTERRUPT, INT_DATA_DONE);
                return Ok(());
            }
            delay_us(1);
        }
        self.reset_cmd_dat();
        Err(-errno::ETIMEDOUT)
    }
}

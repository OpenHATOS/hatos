//! Polled BCM2835/BCM2837 SDHOST (`0x3f20_2000`) block driver for `hatos-boot`.
//!
//! Muxes GPIO48..53 to `Alt0` (`SD0_*`) so Arasan EMMC (`0x3f30_0000`) remains
//! untouched, and implements [`kernel_core::block::BlockDevice`] for MBR,
//! redundant MMC environment, FAT32, and ext4 access.
#![expect(
    unsafe_code,
    reason = "BCM2835 SDHOST and GPIO muxing use volatile MMIO register reads and writes"
)]

use core::arch::asm;

use kernel_core::{
    abi::errno,
    block::{
        BlockDevice, R1_READ_ERRORS, R1_WRITE_ERRORS, SECTOR_SIZE, SdDeadline, check_sd_status,
        sd_transfer_ready,
    },
};

const GPIO_BASE: usize = 0x3f20_0000;
const GPFSEL4: usize = 0x10;
const GPFSEL5: usize = 0x14;
const GPPUD: usize = 0x94;
const GPPUDCLK1: usize = 0x9c;

const SDHOST_BASE: usize = 0x3f20_2000;
const SDCMD: usize = 0x00;
const SDARG: usize = 0x04;
const SDTOUT: usize = 0x08;
const SDCDIV: usize = 0x0c;
const SDRSP0: usize = 0x10;
const SDRSP1: usize = 0x14;
const SDRSP2: usize = 0x18;
const SDRSP3: usize = 0x1c;
const SDHSTS: usize = 0x20;
const SDVDD: usize = 0x30;
const SDEDM: usize = 0x34;
const SDHCFG: usize = 0x38;
const SDHBCT: usize = 0x3c;
const SDDATA: usize = 0x40;
const SDHBLC: usize = 0x50;

const SDCMD_NEW_FLAG: u32 = 0x8000;
const SDCMD_FAIL_FLAG: u32 = 0x4000;
const SDCMD_BUSYWAIT: u32 = 0x0800;
const SDCMD_NO_RESPONSE: u32 = 0x0400;
const SDCMD_LONG_RESPONSE: u32 = 0x0200;
const SDCMD_WRITE_CMD: u32 = 0x0080;
const SDCMD_READ_CMD: u32 = 0x0040;
const SDCMD_CMD_MASK: u32 = 0x003f;

const SDHSTS_DATA_FLAG: u32 = 0x0001;
const SDHSTS_FIFO_ERROR: u32 = 0x0008;
const SDHSTS_CRC7_ERROR: u32 = 0x0010;
const SDHSTS_CRC16_ERROR: u32 = 0x0020;
const SDHSTS_CMD_TIME_OUT: u32 = 0x0040;
const SDHSTS_REW_TIME_OUT: u32 = 0x0080;
const SDHSTS_CLEAR_ALL: u32 = 0x07f8;
const SDHSTS_ERR_MASK: u32 = SDHSTS_FIFO_ERROR
    | SDHSTS_CRC7_ERROR
    | SDHSTS_CRC16_ERROR
    | SDHSTS_CMD_TIME_OUT
    | SDHSTS_REW_TIME_OUT;

const SDVDD_POWER_OFF: u32 = 0x0;
const SDVDD_POWER_ON: u32 = 0x1;
const SDHCFG_WIDE_INT_BUS: u32 = 1 << 1;
const SDHCFG_WIDE_EXT_BUS: u32 = 1 << 2;
const SDHCFG_SLOW_CARD: u32 = 1 << 3;

const SDEDM_FIFO_COUNT_SHIFT: u32 = 4;
const SDEDM_FIFO_COUNT_MASK: u32 = 0x1f;
const SDEDM_WRITE_THRESHOLD_SHIFT: u32 = 9;
const SDEDM_READ_THRESHOLD_SHIFT: u32 = 14;
const SDEDM_THRESHOLD_MASK: u32 = 0x1f;
const SDEDM_FIFO_THRESHOLD: u32 = 4;
const DEFAULT_CORE_CLK_HZ: u32 = 250_000_000;

fn dsb_sy() {
    // SAFETY: Data Synchronization Barrier is always valid in EL1.
    unsafe { asm!("dsb sy", options(nostack)) };
}

fn cntfrq() -> u64 {
    let v: u64;
    // SAFETY: Reading `CNTFRQ_EL0` is always valid in EL1.
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) v, options(nomem, nostack)) };
    v.max(1)
}

fn cntpct() -> u64 {
    let v: u64;
    // SAFETY: Reading `CNTPCT_EL0` is always valid in EL1.
    unsafe { asm!("mrs {}, cntpct_el0", out(reg) v, options(nomem, nostack)) };
    v
}

fn delay_us(us: u64) {
    let ticks = (cntfrq().saturating_mul(us) / 1_000_000).max(1);
    let start = cntpct();
    while cntpct().wrapping_sub(start) < ticks {
        core::hint::spin_loop();
    }
}

fn read_mmio(base: usize, off: usize) -> u32 {
    // SAFETY: Caller passes an identity-mapped BCM2837 Device-nGnRnE MMIO base+offset.
    unsafe { core::ptr::read_volatile((base + off) as *const u32) }
}

fn write_mmio(base: usize, off: usize, val: u32) {
    // SAFETY: Caller passes an identity-mapped BCM2837 Device-nGnRnE MMIO base+offset.
    unsafe { core::ptr::write_volatile((base + off) as *mut u32, val) }
}

fn mux_gpio_sdhost() {
    // GPIO48..49 live in GPFSEL4 bits 24..29; GPIO50..53 live in GPFSEL5 bits 0..11.
    // Alt0 = 0b100.
    let mut fsel4 = read_mmio(GPIO_BASE, GPFSEL4);
    fsel4 &= !((0b111 << 24) | (0b111 << 27));
    fsel4 |= (0b100 << 24) | (0b100 << 27);
    write_mmio(GPIO_BASE, GPFSEL4, fsel4);

    let mut fsel5 = read_mmio(GPIO_BASE, GPFSEL5);
    fsel5 &= !0x0fff;
    fsel5 |= (0b100) | (0b100 << 3) | (0b100 << 6) | (0b100 << 9);
    write_mmio(GPIO_BASE, GPFSEL5, fsel5);

    // Pull-up on GPIO49..53 (bits 17..21 of GPPUDCLK1), no pull on GPIO48 (bit 16).
    write_mmio(GPIO_BASE, GPPUD, 0);
    delay_us(10);
    write_mmio(GPIO_BASE, GPPUDCLK1, 1 << 16);
    delay_us(10);
    write_mmio(GPIO_BASE, GPPUDCLK1, 0);

    write_mmio(GPIO_BASE, GPPUD, 2); // pull-up
    delay_us(10);
    write_mmio(GPIO_BASE, GPPUDCLK1, 0b11111 << 17);
    delay_us(10);
    write_mmio(GPIO_BASE, GPPUD, 0);
    write_mmio(GPIO_BASE, GPPUDCLK1, 0);
    dsb_sy();
}

/// Polled BCM2835 SDHOST card handle.
pub struct SdHostDevice {
    rca: u32,
    sdhc: bool,
    sectors: u64,
    bus_width: u8,
    clock_hz: u32,
}

impl SdHostDevice {
    /// Whether the detected card uses SDHC/SDXC block addressing.
    #[must_use]
    pub const fn is_sdhc(&self) -> bool {
        self.sdhc
    }

    /// Negotiated SD bus width in bits (1 or 4).
    #[must_use]
    pub const fn bus_width(&self) -> u8 {
        self.bus_width
    }

    /// Active SD clock frequency in Hz.
    #[must_use]
    pub const fn clock_hz(&self) -> u32 {
        self.clock_hz
    }

    fn read_reg(off: usize) -> u32 {
        read_mmio(SDHOST_BASE, off)
    }

    fn write_reg(off: usize, val: u32) {
        write_mmio(SDHOST_BASE, off, val);
    }

    fn set_clock(core_clk: u32, target_hz: u32) -> u32 {
        let mut div = core_clk.div_ceil(target_hz).saturating_sub(2);
        if div > 0x7ff {
            div = 0x7ff;
        }
        Self::write_reg(SDCDIV, div);
        dsb_sy();
        delay_us(1_000);
        core_clk / (div + 2)
    }

    fn drain_fifo() {
        for _ in 0..32 {
            let count = (Self::read_reg(SDEDM) >> SDEDM_FIFO_COUNT_SHIFT) & SDEDM_FIFO_COUNT_MASK;
            if count == 0 {
                break;
            }
            let _ = Self::read_reg(SDDATA);
        }
    }

    fn deadline(timeout_us: u64) -> SdDeadline {
        SdDeadline::new(
            cntpct(),
            (cntfrq().saturating_mul(timeout_us) / 1_000_000).max(1),
        )
    }

    fn wait_cmd_until(deadline: SdDeadline) -> Result<(), i64> {
        while deadline.remaining(cntpct()) != 0 {
            let cmd = Self::read_reg(SDCMD);
            if (cmd & SDCMD_NEW_FLAG) == 0 {
                let hsts = Self::read_reg(SDHSTS);
                if (cmd & SDCMD_FAIL_FLAG) != 0 || (hsts & SDHSTS_ERR_MASK) != 0 {
                    Self::write_reg(SDCMD, 0);
                    Self::write_reg(SDHSTS, SDHSTS_CLEAR_ALL);
                    return Err(-errno::EIO);
                }
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(-errno::ETIMEDOUT)
    }

    fn issue_cmd(cmd_idx: u32, arg: u32, flags: u32) {
        Self::write_reg(SDHSTS, SDHSTS_CLEAR_ALL);
        Self::write_reg(SDARG, arg);
        dsb_sy();
        Self::write_reg(SDCMD, (cmd_idx & SDCMD_CMD_MASK) | flags | SDCMD_NEW_FLAG);
        dsb_sy();
    }

    fn send_cmd(cmd_idx: u32, arg: u32, flags: u32) -> Result<u32, i64> {
        let _ = Self::wait_cmd_until(Self::deadline(50_000));
        Self::issue_cmd(cmd_idx, arg, flags);
        Self::wait_cmd_until(Self::deadline(500_000))?;
        Ok(Self::read_reg(SDRSP0))
    }

    fn send_app_cmd(rca: u32, acmd: u32, arg: u32, flags: u32) -> Result<u32, i64> {
        Self::send_cmd(55, rca, 0)?;
        Self::send_cmd(acmd, arg, flags)
    }

    fn wait_card_ready(&self, deadline: SdDeadline, errors: u32) -> Result<(), i64> {
        let mut last_error = -errno::ETIMEDOUT;
        while deadline.remaining(cntpct()) != 0 {
            Self::issue_cmd(13, self.rca, 0);
            match Self::wait_cmd_until(deadline) {
                Ok(()) => {
                    let status = Self::read_reg(SDRSP0);
                    check_sd_status(status, errors)?;
                    if sd_transfer_ready(status) {
                        return Ok(());
                    }
                }
                Err(error) => last_error = error,
            }
            let pause = Self::deadline(500);
            while pause.remaining(cntpct()) != 0 && deadline.remaining(cntpct()) != 0 {
                core::hint::spin_loop();
            }
        }
        Err(last_error)
    }

    fn begin_transfer(&self, lba: u32, write: bool, deadline: SdDeadline) -> Result<(), i64> {
        if u64::from(lba) >= self.sectors {
            return Err(-errno::EIO);
        }
        let arg = if self.sdhc {
            lba
        } else {
            lba.checked_mul(512).ok_or(-errno::EIO)?
        };
        Self::wait_cmd_until(deadline)?;
        Self::drain_fifo();
        Self::write_reg(SDHBCT, 512);
        Self::write_reg(SDHBLC, 1);
        let (command, flags, errors) = if write {
            (24, SDCMD_WRITE_CMD, R1_WRITE_ERRORS)
        } else {
            (17, SDCMD_READ_CMD, R1_READ_ERRORS)
        };
        Self::issue_cmd(command, arg, flags);
        Self::wait_cmd_until(deadline)?;
        check_sd_status(Self::read_reg(SDRSP0), errors)
    }

    fn wait_fifo(deadline: SdDeadline) -> Result<(), i64> {
        while deadline.remaining(cntpct()) != 0 {
            let status = Self::read_reg(SDHSTS);
            if status & SDHSTS_ERR_MASK != 0 {
                Self::write_reg(SDHSTS, SDHSTS_CLEAR_ALL);
                return Err(-errno::EIO);
            }
            if status & SDHSTS_DATA_FLAG != 0 {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(-errno::ETIMEDOUT)
    }

    /// Initialize BCM2835 SDHOST and enumerate an inserted microSD card.
    pub fn probe() -> Option<Self> {
        mux_gpio_sdhost();

        Self::write_reg(SDVDD, SDVDD_POWER_OFF);
        Self::write_reg(SDCMD, 0);
        Self::write_reg(SDARG, 0);
        Self::write_reg(SDTOUT, 0x00f0_0000);
        Self::write_reg(SDCDIV, 0);
        Self::write_reg(SDHSTS, SDHSTS_CLEAR_ALL);
        Self::write_reg(SDHCFG, 0);
        Self::write_reg(SDHBCT, 0);
        Self::write_reg(SDHBLC, 0);

        let mut edm = Self::read_reg(SDEDM);
        edm &= !((SDEDM_THRESHOLD_MASK << SDEDM_READ_THRESHOLD_SHIFT)
            | (SDEDM_THRESHOLD_MASK << SDEDM_WRITE_THRESHOLD_SHIFT));
        edm |= (SDEDM_FIFO_THRESHOLD << SDEDM_READ_THRESHOLD_SHIFT)
            | (SDEDM_FIFO_THRESHOLD << SDEDM_WRITE_THRESHOLD_SHIFT);
        Self::write_reg(SDEDM, edm);
        dsb_sy();

        delay_us(20_000);
        Self::write_reg(SDVDD, SDVDD_POWER_ON);
        dsb_sy();
        delay_us(20_000);

        Self::write_reg(SDHCFG, SDHCFG_WIDE_INT_BUS | SDHCFG_SLOW_CARD);
        let _ = Self::set_clock(DEFAULT_CORE_CLK_HZ, 400_000);

        Self::send_cmd(0, 0, SDCMD_NO_RESPONSE).ok()?;
        delay_us(2_000);

        let sd_v2 = Self::send_cmd(8, 0x0000_01aa, 0).is_ok_and(|rsp| (rsp & 0xfff) == 0x1aa);
        let ocr_arg = if sd_v2 { 0x40ff_8000 } else { 0x00ff_8000 };
        let mut ocr = 0u32;
        let mut ready = false;
        for _ in 0..200 {
            if let Ok(rsp) = Self::send_app_cmd(0, 41, ocr_arg, 0)
                && (rsp & 0x8000_0000) != 0
            {
                ocr = rsp;
                ready = true;
                break;
            }
            delay_us(5_000);
        }
        if !ready {
            return None;
        }
        let sdhc = (ocr & 0x4000_0000) != 0;

        Self::send_cmd(2, 0, SDCMD_LONG_RESPONSE).ok()?;
        let rca = Self::send_cmd(3, 0, 0).ok()? & 0xffff_0000;

        let sectors = if Self::send_cmd(9, rca, SDCMD_LONG_RESPONSE).is_ok() {
            decode_csd_sectors(
                Self::read_reg(SDRSP3),
                Self::read_reg(SDRSP2),
                Self::read_reg(SDRSP1),
            )
        } else {
            0
        };

        Self::send_cmd(7, rca, SDCMD_BUSYWAIT).ok()?;
        let _ = Self::send_cmd(16, 512, 0);

        let bus_width = if Self::send_app_cmd(rca, 6, 2, 0).is_ok() {
            Self::write_reg(
                SDHCFG,
                SDHCFG_WIDE_INT_BUS | SDHCFG_WIDE_EXT_BUS | SDHCFG_SLOW_CARD,
            );
            dsb_sy();
            4
        } else {
            1
        };

        let clock_hz = Self::set_clock(DEFAULT_CORE_CLK_HZ, 25_000_000);
        Some(Self {
            rca,
            sdhc,
            sectors,
            bus_width,
            clock_hz,
        })
    }
}

fn decode_csd_sectors(r3: u32, r2: u32, r1: u32) -> u64 {
    let csd_structure = (r3 >> 30) & 0x3;
    if csd_structure == 1 {
        let c_size = u64::from(((r2 & 0x3f) << 16) | ((r1 >> 16) & 0xffff));
        (c_size + 1) * 1024
    } else if csd_structure == 0 {
        let read_bl_len = (r2 >> 16) & 0xf;
        let c_size = u64::from(((r2 & 0x3ff) << 2) | ((r1 >> 30) & 0x3));
        let c_size_mult = (r1 >> 15) & 0x7;
        let mult = 1u64 << (c_size_mult + 2);
        let block_len = 1u64 << read_bl_len;
        ((c_size + 1) * mult * block_len) / 512
    } else {
        0
    }
}

impl BlockDevice for SdHostDevice {
    fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
        let deadline = Self::deadline(500_000);
        self.begin_transfer(lba, false, deadline)?;
        for chunk in buf.as_chunks_mut::<4>().0 {
            Self::wait_fifo(deadline)?;
            *chunk = Self::read_reg(SDDATA).to_le_bytes();
        }
        Self::wait_cmd_until(deadline)?;
        self.wait_card_ready(deadline, R1_READ_ERRORS)?;
        Ok(())
    }

    fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
        let deadline = Self::deadline(500_000);
        self.begin_transfer(lba, true, deadline)?;
        for chunk in buf.as_chunks::<4>().0 {
            Self::wait_fifo(deadline)?;
            Self::write_reg(SDDATA, u32::from_le_bytes(*chunk));
        }
        Self::wait_cmd_until(deadline)?;
        self.wait_card_ready(deadline, R1_WRITE_ERRORS)?;
        Ok(())
    }

    fn flush(&mut self) -> Result<(), i64> {
        let deadline = Self::deadline(500_000);
        Self::wait_cmd_until(deadline)?;
        self.wait_card_ready(deadline, R1_WRITE_ERRORS)
    }

    fn sector_count(&self) -> u64 {
        self.sectors
    }
}

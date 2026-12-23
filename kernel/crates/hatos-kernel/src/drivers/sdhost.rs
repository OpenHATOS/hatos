//! BCM2835/BCM2837 SDHOST (`0x3f20_2000`) microSD block driver and `/data` FAT32 mount.
//!
//! Explicitly muxes GPIO48–53 to `Alt0` (`SD0_*`) so the Arasan SDHCI/EMMC controller
//! (`0x3f30_0000`) remains completely free for onboard CYW43438 Wi-Fi SDIO.
#![expect(
    unsafe_code,
    reason = "BCM2835 SDHOST controller uses volatile MMIO register reads and writes"
)]

use crate::{
    arch,
    drivers::{
        gpio::{self, GpioFunc, GpioPull},
        mailbox,
    },
    kprintln, mm,
    sync::SpinLock,
};
use alloc::{string::String, vec::Vec};
use core::{
    fmt::Write as _,
    sync::atomic::{AtomicU64, Ordering},
};
use kernel_core::{
    abi::{Stat, StatFs, errno},
    block::{
        BlockDevice, CardLayout, MbrPartition, PartitionDevice, R1_READ_ERRORS, R1_WRITE_ERRORS,
        ReadCache, SECTOR_SIZE, SdDeadline, check_sd_status, classify, hatos_root_label, parse_mbr,
        read_bytes, sd_transfer_ready, validate_partitions, write_bytes,
    },
    ext2::{Ext2Fs, LegacyProbe, probe_legacy_partition},
    fat32::{Fat32Fs, Fat32MountInfo, FatDirEntry},
};

const SDHOST_PA: u64 = 0x3f20_2000;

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

static SECTORS_READ: AtomicU64 = AtomicU64::new(0);
static SECTORS_WRITTEN: AtomicU64 = AtomicU64::new(0);

enum DataFs {
    Fat32 {
        fs: Fat32Fs<Disk>,
        info: Fat32MountInfo,
    },
    Ext2 {
        fs: Ext2Fs<PartitionDevice<Disk>>,
        part_index: u8,
        part_lba: u32,
        total_sectors: u64,
    },
}

struct MountedStorage {
    fs: DataFs,
    sdhc: bool,
    bus_width: u8,
    clock_hz: u32,
}

static STORAGE: SpinLock<Option<MountedStorage>> = SpinLock::new(None);

const READ_CACHE_SECTORS: usize = 8192;
static DISK: SpinLock<Option<ReadCache<SdHostDevice>>> = SpinLock::new(None);
static CARD: SpinLock<Option<Card>> = SpinLock::new(None);

struct Card {
    disk: Disk,
    parts: Vec<MbrPartition>,
    layout: CardLayout,
}

/// A view of the entire card. Every view goes through the same controller lock.
#[derive(Clone, Copy)]
struct Disk {
    sectors: u64,
}

impl BlockDevice for Disk {
    fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
        DISK.lock()
            .as_mut()
            .ok_or(-errno::ENODEV)?
            .read_sector(lba, buf)
    }

    fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
        DISK.lock()
            .as_mut()
            .ok_or(-errno::ENODEV)?
            .write_sector(lba, buf)
    }

    fn flush(&mut self) -> Result<(), i64> {
        DISK.lock().as_mut().ok_or(-errno::ENODEV)?.flush()
    }

    fn sector_count(&self) -> u64 {
        self.sectors
    }
}

/// SD block-device geometry, indexed by Linux MMC minor (zero denotes the disk).
pub fn geometry(minor: u8) -> Option<u64> {
    let card = CARD.lock();
    let card = card.as_ref()?;
    if minor == 0 {
        return Some(card.disk.sectors);
    }
    card.parts
        .iter()
        .find(|part| part.index == minor)
        .map(|part| part.sector_count.into())
}

/// Disk and partition sizes for one procfs/sysfs snapshot.
pub fn geometries() -> [Option<u64>; 5] {
    let mut sectors = [None; 5];
    if let Some(card) = CARD.lock().as_ref() {
        sectors[0] = Some(card.disk.sectors);
        for part in &card.parts {
            sectors[usize::from(part.index)] = Some(u64::from(part.sector_count));
        }
    }
    sectors
}

/// Read within the device or partition specified by the MMC minor.
pub fn read_at(minor: u8, offset: usize, dst: &mut [u8]) -> Result<usize, i64> {
    let (mut disk, part) = {
        let card = CARD.lock();
        let card = card.as_ref().ok_or(-errno::ENODEV)?;
        (
            card.disk,
            card.parts.iter().find(|part| part.index == minor).copied(),
        )
    };
    if minor == 0 {
        return read_bytes(&mut disk, offset as u64, dst);
    }
    let part = part.ok_or(-errno::ENODEV)?;
    let mut view = PartitionDevice::new(disk, part.start_lba, part.sector_count)?;
    read_bytes(&mut view, offset as u64, dst)
}

/// Whether both raw boot-environment copies lie below the first partition.
#[must_use]
pub fn bootenv_available() -> bool {
    CARD.lock().as_ref().is_some_and(|card| {
        card.parts
            .iter()
            .map(|part| part.start_lba)
            .min()
            .is_some_and(kernel_core::update::bootenv_below_partition)
    })
}

/// Read one env-copy piece at an absolute disk offset (see `kernel_core::update`).
pub fn bootenv_read(disk_offset: u64, dst: &mut [u8]) -> Result<usize, i64> {
    let mut disk = CARD.lock().as_ref().ok_or(-errno::ENODEV)?.disk;
    read_bytes(&mut disk, disk_offset, dst)
}

/// Write one env-copy piece at an absolute disk offset (see `kernel_core::update`).
pub fn bootenv_write(disk_offset: u64, src: &[u8]) -> Result<(), i64> {
    let mut disk = CARD.lock().as_ref().ok_or(-errno::ENODEV)?.disk;
    write_bytes(&mut disk, disk_offset, src)
}

// Only one filesystem or swap area may own a physical partition. Every ClaimedPartition holds
// this claim through probe, attached mounts, and retained detached mounts.
static PARTITION_CLAIMS: SpinLock<u8> = SpinLock::new(0);

pub struct ClaimedPartition {
    view: PartitionDevice<Disk>,
    bit: u8,
}

impl Drop for ClaimedPartition {
    fn drop(&mut self) {
        *PARTITION_CLAIMS.lock() &= !self.bit;
    }
}

impl BlockDevice for ClaimedPartition {
    fn read_sector(&mut self, lba: u32, buf: &mut [u8; SECTOR_SIZE]) -> Result<(), i64> {
        self.view.read_sector(lba, buf)
    }

    fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
        self.view.write_sector(lba, buf)
    }

    fn flush(&mut self) -> Result<(), i64> {
        self.view.flush()
    }

    fn sector_count(&self) -> u64 {
        self.view.sector_count()
    }
}

/// Claim a bounded SD partition for exclusive filesystem or swap use.
pub fn claim_partition(minor: u8) -> Result<ClaimedPartition, i64> {
    let (disk, part) = {
        let card = CARD.lock();
        let card = card.as_ref().ok_or(-errno::ENODEV)?;
        let part = card
            .parts
            .iter()
            .find(|part| part.index == minor)
            .ok_or(-errno::ENODEV)?;
        (card.disk, *part)
    };
    // Legacy storage is only installed at boot, before userspace can mount.
    if let Some(storage) = STORAGE.lock().as_ref() {
        let owned = match &storage.fs {
            DataFs::Fat32 { info, .. } => info.partition_index,
            DataFs::Ext2 { part_index, .. } => *part_index,
        };
        if owned == 0 || owned == minor {
            return Err(-errno::EBUSY);
        }
    }
    let view = PartitionDevice::new(disk, part.start_lba, part.sector_count)?;
    let bit = 1u8 << minor;
    let mut claims = PARTITION_CLAIMS.lock();
    if *claims & bit != 0 {
        return Err(-errno::EBUSY);
    }
    *claims |= bit;
    Ok(ClaimedPartition { view, bit })
}

fn base() -> usize {
    mm::phys_to_virt(SDHOST_PA)
}

fn read_reg(off: usize) -> u32 {
    // SAFETY: `SDHOST_PA + off` is inside the mapped BCM2835 SDHOST MMIO page.
    unsafe { ((base() + off) as *const u32).read_volatile() }
}

fn write_reg(off: usize, val: u32) {
    // SAFETY: `SDHOST_PA + off` is inside the mapped BCM2835 SDHOST MMIO page.
    unsafe { ((base() + off) as *mut u32).write_volatile(val) }
}

fn delay_us(us: u64) {
    let freq = arch::cntfrq_el0().max(1);
    let ticks = (freq.saturating_mul(us) / 1_000_000).max(1);
    let start = arch::cntpct_el0();
    while arch::cntpct_el0().wrapping_sub(start) < ticks {
        core::hint::spin_loop();
    }
}

/// Low-level BCM2835 SDHOST block device implementing [`BlockDevice`].
pub struct SdHostDevice {
    rca: u32,
    sdhc: bool,
    sectors: u64,
    bus_width: u8,
    clock_hz: u32,
}

impl SdHostDevice {
    fn set_clock(core_clk: u32, target_hz: u32) -> u32 {
        let mut div = core_clk.div_ceil(target_hz).saturating_sub(2);
        if div > 0x7ff {
            div = 0x7ff;
        }
        write_reg(SDCDIV, div);
        arch::dsb_sy();
        delay_us(1000);
        core_clk / (div + 2)
    }

    fn drain_fifo() {
        for _ in 0..32 {
            let count = (read_reg(SDEDM) >> SDEDM_FIFO_COUNT_SHIFT) & SDEDM_FIFO_COUNT_MASK;
            if count == 0 {
                break;
            }
            let _ = read_reg(SDDATA);
        }
    }

    fn deadline(timeout_us: u64) -> SdDeadline {
        let freq = arch::cntfrq_el0().max(1);
        SdDeadline::new(
            arch::cntpct_el0(),
            (freq.saturating_mul(timeout_us) / 1_000_000).max(1),
        )
    }

    fn wait_cmd_done(timeout_us: u64) -> Result<(), i64> {
        Self::wait_cmd_until(Self::deadline(timeout_us))
    }

    fn wait_cmd_until(deadline: SdDeadline) -> Result<(), i64> {
        while deadline.remaining(arch::cntpct_el0()) != 0 {
            let cmd = read_reg(SDCMD);
            if (cmd & SDCMD_NEW_FLAG) == 0 {
                let hsts = read_reg(SDHSTS);
                if (cmd & SDCMD_FAIL_FLAG) != 0 || (hsts & SDHSTS_ERR_MASK) != 0 {
                    write_reg(SDCMD, 0);
                    write_reg(SDHSTS, SDHSTS_CLEAR_ALL);
                    return Err(-errno::EIO);
                }
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(-errno::ETIMEDOUT)
    }

    fn issue_cmd(cmd_idx: u32, arg: u32, flags: u32) {
        write_reg(SDHSTS, SDHSTS_CLEAR_ALL);
        write_reg(SDARG, arg);
        arch::dsb_sy();
        write_reg(SDCMD, (cmd_idx & SDCMD_CMD_MASK) | flags | SDCMD_NEW_FLAG);
        arch::dsb_sy();
    }

    fn send_cmd(cmd_idx: u32, arg: u32, flags: u32) -> Result<u32, i64> {
        // Ensure prior command finished before issuing a new one.
        let _ = Self::wait_cmd_done(50_000);
        Self::issue_cmd(cmd_idx, arg, flags);
        Self::wait_cmd_done(500_000)?;
        Ok(read_reg(SDRSP0))
    }

    fn send_app_cmd(rca: u32, acmd: u32, arg: u32, flags: u32) -> Result<u32, i64> {
        Self::send_cmd(55, rca, 0)?;
        Self::send_cmd(acmd, arg, flags)
    }

    fn wait_card_ready(&self, deadline: SdDeadline, errors: u32) -> Result<(), i64> {
        let mut last_error = -errno::ETIMEDOUT;
        while deadline.remaining(arch::cntpct_el0()) != 0 {
            Self::issue_cmd(13, self.rca, 0);
            match Self::wait_cmd_until(deadline) {
                Ok(()) => {
                    let status = read_reg(SDRSP0);
                    check_sd_status(status, errors)?;
                    if sd_transfer_ready(status) {
                        return Ok(());
                    }
                }
                Err(error) => last_error = error,
            }
            let pause = Self::deadline(500);
            while pause.remaining(arch::cntpct_el0()) != 0
                && deadline.remaining(arch::cntpct_el0()) != 0
            {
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
        write_reg(SDHBCT, 512);
        write_reg(SDHBLC, 1);
        let (command, flags, errors) = if write {
            (24, SDCMD_WRITE_CMD, R1_WRITE_ERRORS)
        } else {
            (17, SDCMD_READ_CMD, R1_READ_ERRORS)
        };
        Self::issue_cmd(command, arg, flags);
        Self::wait_cmd_until(deadline)?;
        check_sd_status(read_reg(SDRSP0), errors)
    }

    fn wait_fifo(deadline: SdDeadline) -> Result<(), i64> {
        while deadline.remaining(arch::cntpct_el0()) != 0 {
            let status = read_reg(SDHSTS);
            if status & SDHSTS_ERR_MASK != 0 {
                write_reg(SDHSTS, SDHSTS_CLEAR_ALL);
                return Err(-errno::EIO);
            }
            if status & SDHSTS_DATA_FLAG != 0 {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(-errno::ETIMEDOUT)
    }

    fn probe() -> Option<Self> {
        // Mux GPIO48..53 to SDHOST (Alt0) so Arasan EMMC (0x3f30_0000) stays free for Wi-Fi.
        gpio::set_pull(48, GpioPull::None);
        gpio::set_function(48, GpioFunc::Alt0);
        for pin in 49..=53 {
            gpio::set_pull(pin, GpioPull::Up);
            gpio::set_function(pin, GpioFunc::Alt0);
        }

        // Power-cycle and reset BCM2835 SDHOST controller state machine & FIFO.
        write_reg(SDVDD, SDVDD_POWER_OFF);
        write_reg(SDCMD, 0);
        write_reg(SDARG, 0);
        write_reg(SDTOUT, 0x00f0_0000);
        write_reg(SDCDIV, 0);
        write_reg(SDHSTS, SDHSTS_CLEAR_ALL);
        write_reg(SDHCFG, 0);
        write_reg(SDHBCT, 0);
        write_reg(SDHBLC, 0);

        let mut edm = read_reg(SDEDM);
        edm &= !((SDEDM_THRESHOLD_MASK << SDEDM_READ_THRESHOLD_SHIFT)
            | (SDEDM_THRESHOLD_MASK << SDEDM_WRITE_THRESHOLD_SHIFT));
        edm |= (SDEDM_FIFO_THRESHOLD << SDEDM_READ_THRESHOLD_SHIFT)
            | (SDEDM_FIFO_THRESHOLD << SDEDM_WRITE_THRESHOLD_SHIFT);
        write_reg(SDEDM, edm);
        arch::dsb_sy();

        delay_us(20_000);
        write_reg(SDVDD, SDVDD_POWER_ON);
        arch::dsb_sy();
        delay_us(20_000);

        write_reg(SDHCFG, SDHCFG_WIDE_INT_BUS | SDHCFG_SLOW_CARD);
        let core_clk = mailbox::get_clock_rate(mailbox::CLOCK_CORE)
            .filter(|&hz| hz >= 10_000_000)
            .unwrap_or(DEFAULT_CORE_CLK_HZ);
        let _ = Self::set_clock(core_clk, 400_000);

        // CMD0: GO_IDLE_STATE
        Self::send_cmd(0, 0, SDCMD_NO_RESPONSE).ok()?;
        delay_us(2000);

        // CMD8: SEND_IF_COND (SD v2.0 voltage check)
        let sd_v2 = Self::send_cmd(8, 0x0000_01aa, 0).is_ok_and(|rsp| (rsp & 0xfff) == 0x1aa);

        // ACMD41: SD_SEND_OP_COND until card power-up completes (OCR bit 31 = 1).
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
            delay_us(5000);
        }
        if !ready {
            return None;
        }
        let sdhc = (ocr & 0x4000_0000) != 0;

        // CMD2: ALL_SEND_CID
        Self::send_cmd(2, 0, SDCMD_LONG_RESPONSE).ok()?;
        // CMD3: SEND_RELATIVE_ADDR
        let rca = Self::send_cmd(3, 0, 0).ok()? & 0xffff_0000;

        // CMD9: SEND_CSD -> decode card block count.
        let sectors = if Self::send_cmd(9, rca, SDCMD_LONG_RESPONSE).is_ok() {
            let r3 = read_reg(SDRSP3);
            let r2 = read_reg(SDRSP2);
            let r1 = read_reg(SDRSP1);
            decode_csd_sectors(r3, r2, r1)
        } else {
            0
        };

        // CMD7: SELECT_CARD
        Self::send_cmd(7, rca, SDCMD_BUSYWAIT).ok()?;
        // CMD16: SET_BLOCKLEN = 512
        let _ = Self::send_cmd(16, 512, 0);

        // Switch to 4-bit wide bus when accepted by the card.
        let bus_width = if Self::send_app_cmd(rca, 6, 2, 0).is_ok() {
            write_reg(
                SDHCFG,
                SDHCFG_WIDE_INT_BUS | SDHCFG_WIDE_EXT_BUS | SDHCFG_SLOW_CARD,
            );
            arch::dsb_sy();
            4
        } else {
            1
        };

        // Raise clock to 25 MHz Standard Speed.
        let clock_hz = Self::set_clock(core_clk, 25_000_000);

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
        // CSD Version 2.0 (SDHC/SDXC): C_SIZE is bits [69:48].
        let c_size = u64::from(((r2 & 0x3f) << 16) | ((r1 >> 16) & 0xffff));
        (c_size + 1) * 1024
    } else if csd_structure == 0 {
        // CSD Version 1.0 (SDSC): READ_BL_LEN [83:80], C_SIZE [73:62], C_SIZE_MULT [49:47].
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
            *chunk = read_reg(SDDATA).to_le_bytes();
        }
        Self::wait_cmd_until(deadline)?;
        self.wait_card_ready(deadline, R1_READ_ERRORS)?;
        SECTORS_READ.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn write_sector(&mut self, lba: u32, buf: &[u8; SECTOR_SIZE]) -> Result<(), i64> {
        let deadline = Self::deadline(500_000);
        self.begin_transfer(lba, true, deadline)?;
        for chunk in buf.as_chunks::<4>().0 {
            Self::wait_fifo(deadline)?;
            write_reg(SDDATA, u32::from_le_bytes(*chunk));
        }
        Self::wait_cmd_until(deadline)?;
        self.wait_card_ready(deadline, R1_WRITE_ERRORS)?;
        SECTORS_WRITTEN.fetch_add(1, Ordering::Relaxed);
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

fn with_fs<T>(f: impl FnOnce(&mut DataFs) -> Result<T, i64>) -> Result<T, i64> {
    let mut guard = STORAGE.lock();
    let mounted = guard.as_mut().ok_or(-errno::ENODEV)?;
    let _ = mailbox::set_gpio_expander(mailbox::EXPGPIO_ACT_LED, false);
    let res = f(&mut mounted.fs);
    let _ = mailbox::set_gpio_expander(mailbox::EXPGPIO_ACT_LED, true);
    res
}

fn register(dev: SdHostDevice) -> (Disk, CardLayout) {
    let disk = Disk {
        sectors: dev.sectors,
    };
    *DISK.lock() = Some(ReadCache::new(dev, READ_CACHE_SECTORS));
    let mut dev = disk;
    let mut sector = [0; SECTOR_SIZE];
    let (parts, layout) = match dev.read_sector(0, &mut sector) {
        Ok(()) => {
            let parts = parse_mbr(&sector);
            if validate_partitions(disk.sectors, &parts).is_ok() {
                let layout = classify(&parts, |root| hatos_root_label(&mut dev, root));
                (parts, layout)
            } else {
                (Vec::new(), CardLayout::Invalid)
            }
        }
        Err(_) => (Vec::new(), CardLayout::Invalid),
    };
    *CARD.lock() = Some(Card {
        disk: dev,
        parts,
        layout,
    });
    (disk, layout)
}

/// Register SD partitions and optionally mount a legacy volume at `/data`.
pub fn init(explicit_root: bool) {
    let Some(dev) = SdHostDevice::probe() else {
        kprintln!("sdhost: no microSD card detected (skipping /data mount)");
        return;
    };
    let sdhc = dev.sdhc;
    let bus_width = dev.bus_width;
    let clock_hz = dev.clock_hz;
    let total_sectors = dev.sectors;
    let total_mib = (total_sectors * 512) / (1024 * 1024);

    let (mut dev, layout) = register(dev);
    if layout == CardLayout::Hatos {
        kprintln!(
            "sdhost: HATOS card (MBR 0C/83/82/83, p2 label hatos-root); /data auto-mount skipped"
        );
        return;
    }

    if layout == CardLayout::Invalid {
        kprintln!("sdhost: unreadable or invalid partition table; /data auto-mount skipped");
        return;
    }

    if explicit_root {
        kprintln!("sdhost: explicit system root; /data auto-mount skipped");
        return;
    }

    match probe_legacy_partition(&mut dev) {
        LegacyProbe::Candidate(part) => {
            let part_lba = part.start_lba;
            let fs = PartitionDevice::new(dev, part_lba, part.sector_count)
                .and_then(|view| Ext2Fs::mount(view, 0));
            match fs {
                Ok(fs) => {
                    kprintln!(
                        "sdhost: mounted /data (ext2 part{} lba={} {} MiB {} {}-bit {} MHz)",
                        part.index,
                        part_lba,
                        total_mib,
                        if sdhc { "SDHC" } else { "SDSC" },
                        bus_width,
                        clock_hz / 1_000_000,
                    );
                    *STORAGE.lock() = Some(MountedStorage {
                        fs: DataFs::Ext2 {
                            fs,
                            part_index: part.index,
                            part_lba,
                            total_sectors,
                        },
                        sdhc,
                        bus_width,
                        clock_hz,
                    });
                }
                Err(err) => {
                    kprintln!("sdhost: ext2 probe failed: {err}");
                }
            }
            return;
        }
        LegacyProbe::Refused(part, reason) => {
            kprintln!(
                "sdhost: part{} is not a legacy ext2 volume ({reason}); trying FAT32",
                part.index
            );
        }
        LegacyProbe::None => {}
    }

    match Fat32Fs::mount(dev) {
        Ok(fs) => {
            let info = fs.mount_info();
            let scope = if info.scoped_to_data_subdir {
                "part1:/DATA (boot-safe)"
            } else if info.partition_index == 0 {
                "raw-fat32:/"
            } else {
                "part2:/"
            };
            kprintln!(
                "sdhost: mounted /data ({scope} lba={} {} MiB {} {}-bit {} MHz cluster={}B)",
                info.partition_lba,
                total_mib,
                if sdhc { "SDHC" } else { "SDSC" },
                bus_width,
                clock_hz / 1_000_000,
                info.cluster_bytes,
            );
            *STORAGE.lock() = Some(MountedStorage {
                fs: DataFs::Fat32 { fs, info },
                sdhc,
                bus_width,
                clock_hz,
            });
        }
        Err(err) => {
            kprintln!(
                "sdhost: card detected ({total_mib} MiB {}-bit) but mount failed: {err}",
                bus_width
            );
        }
    }
}

/// Filesystem detected by the legacy storage probe.
pub fn mounted_fstype() -> Option<&'static str> {
    Some(match &STORAGE.lock().as_ref()?.fs {
        DataFs::Fat32 { .. } => "vfat",
        DataFs::Ext2 { .. } => "ext2",
    })
}

/// Read path metadata during VFS traversal without toggling the activity LED.
pub fn lookup_stat(rel_path: &str) -> Result<Stat, i64> {
    let mut storage = STORAGE.lock();
    let mounted = storage.as_mut().ok_or(-errno::ENODEV)?;
    match &mut mounted.fs {
        DataFs::Fat32 { fs, .. } => fs.stat(rel_path),
        DataFs::Ext2 { fs, .. } => fs.stat(rel_path),
    }
}

pub fn readlink(rel_path: &str) -> Result<String, i64> {
    let mut storage = STORAGE.lock();
    match &mut storage.as_mut().ok_or(-errno::ENODEV)?.fs {
        DataFs::Fat32 { .. } => Err(-errno::EINVAL),
        DataFs::Ext2 { fs, .. } => fs.readlink(rel_path),
    }
}

/// Format `/proc/storage` diagnostic text.
#[must_use]
pub fn status_text() -> String {
    let mut out = String::new();
    let guard = STORAGE.lock();
    if let Some(m) = guard.as_ref() {
        match &m.fs {
            DataFs::Fat32 { fs, info } => {
                let total_mib = (fs.device().sector_count() * 512) / (1024 * 1024);
                let _ = writeln!(
                    out,
                    "mounted=true driver=bcm2835-sdhost mount=/data fs=fat32 part={} lba={} boot_safe_subdir={}",
                    info.partition_index, info.partition_lba, info.scoped_to_data_subdir,
                );
                let _ = writeln!(
                    out,
                    "card={} bus_width={} clock_hz={} size_mib={} clusters={} cluster_bytes={}",
                    if m.sdhc { "SDHC" } else { "SDSC" },
                    m.bus_width,
                    m.clock_hz,
                    total_mib,
                    info.total_clusters,
                    info.cluster_bytes,
                );
            }
            DataFs::Ext2 {
                part_index,
                part_lba,
                total_sectors,
                ..
            } => {
                let total_mib = (total_sectors * 512) / (1024 * 1024);
                let _ = writeln!(
                    out,
                    "mounted=true driver=bcm2835-sdhost mount=/data fs=ext2 part={part_index} lba={part_lba}",
                );
                let _ = writeln!(
                    out,
                    "card={} bus_width={} clock_hz={} size_mib={}",
                    if m.sdhc { "SDHC" } else { "SDSC" },
                    m.bus_width,
                    m.clock_hz,
                    total_mib,
                );
            }
        }
        let _ = writeln!(
            out,
            "sectors_read={} sectors_written={}",
            SECTORS_READ.load(Ordering::Relaxed),
            SECTORS_WRITTEN.load(Ordering::Relaxed),
        );
    } else {
        let _ = writeln!(out, "mounted=false driver=bcm2835-sdhost");
    }
    if let Some(card) = CARD.lock().as_ref() {
        let layout = match card.layout {
            CardLayout::Hatos => "hatos",
            CardLayout::Legacy => "legacy",
            CardLayout::Invalid => "invalid",
        };
        let _ = writeln!(out, "partitions={} layout={layout}", card.parts.len());
    }
    out
}

/// List directory entries at `rel_path` inside `/data`.
///
/// # Errors
/// Returns `-ENOENT`, `-ENOTDIR`, or `-EIO`.
pub fn list_dir(rel_path: &str) -> Result<Vec<FatDirEntry>, i64> {
    with_fs(|data| match data {
        DataFs::Fat32 { fs, .. } => fs.list_dir(rel_path),
        DataFs::Ext2 { fs, .. } => fs.list_dir(rel_path),
    })
}

/// Stat `rel_path` inside `/data`.
///
/// # Errors
/// Returns `-ENOENT`, `-ENOTDIR`, or `-EIO`.
pub fn stat(rel_path: &str) -> Result<Stat, i64> {
    with_fs(|data| match data {
        DataFs::Fat32 { fs, .. } => fs.stat(rel_path),
        DataFs::Ext2 { fs, .. } => fs.stat(rel_path),
    })
}

/// Create a regular file at `rel_path` inside `/data`.
///
/// # Errors
/// Returns `-EEXIST`, `-EISDIR`, `-ENOENT`, `-ENOSPC`, or `-EIO`.
pub fn create_file(rel_path: &str, exclusive: bool) -> Result<(), i64> {
    let cred = crate::sched::current_cred();
    with_fs(|data| match data {
        DataFs::Fat32 { fs, .. } => fs.create_file(rel_path, exclusive),
        DataFs::Ext2 { fs, .. } => {
            fs.create_file_with_cred(rel_path, 0o644, cred.euid, cred.egid, exclusive)
        }
    })
}

/// Stable opened-file identity on legacy `/data` (`FAT32` or `ext2`), immune to later path
/// renames or replacements (#47).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyFileId {
    Fat(kernel_core::fat32::FatFileHandle),
    Ext2(u32),
}

/// Resolve `rel_path` inside `/data` to a stable [`LegacyFileId`] (#47).
///
/// # Errors
/// Returns `-ENOENT`, `-EISDIR`, or `-EIO`.
pub fn open_file_id(rel_path: &str) -> Result<LegacyFileId, i64> {
    with_fs(|data| match data {
        DataFs::Fat32 { fs, .. } => fs.open_handle(rel_path).map(LegacyFileId::Fat),
        DataFs::Ext2 { fs, .. } => fs.open_inode(rel_path).map(LegacyFileId::Ext2),
    })
}

/// Return the current byte size of an opened [`LegacyFileId`] (#47).
///
/// # Errors
/// Returns `-EISDIR`, `-EINVAL`, or `-EIO`.
pub fn file_id_size(id: LegacyFileId) -> Result<u64, i64> {
    with_fs(|data| match (data, id) {
        (DataFs::Fat32 { .. }, LegacyFileId::Fat(handle)) => Ok(u64::from(handle.size)),
        (DataFs::Ext2 { fs, .. }, LegacyFileId::Ext2(ino)) => fs.inode_size(ino),
        _ => Err(-errno::EIO),
    })
}

/// Read bytes starting at `offset` from a stable [`LegacyFileId`] without re-resolving paths (#47).
///
/// # Errors
/// Returns `-EISDIR`, `-ENOMEM`, or `-EIO`.
pub fn read_file_id(id: LegacyFileId, offset: usize, dst: &mut [u8]) -> Result<usize, i64> {
    with_fs(|data| match (data, id) {
        (DataFs::Fat32 { fs, .. }, LegacyFileId::Fat(handle)) => {
            fs.read_handle(handle, offset, dst)
        }
        (DataFs::Ext2 { fs, .. }, LegacyFileId::Ext2(ino)) => fs.read_inode_data(ino, offset, dst),
        _ => Err(-errno::EIO),
    })
}

/// Stream up to `len` bytes from a stable [`LegacyFileId`] into `sink(copied_so_far, chunk)` using
/// a single bounded traversal on FAT32 (#47).
///
/// # Errors
/// Returns `-EISDIR`, `-ENOMEM`, `-EIO`, or any error returned by `sink`.
pub fn read_file_id_into(
    id: LegacyFileId,
    offset: usize,
    len: usize,
    mut sink: impl FnMut(usize, &[u8]) -> Result<(), i64>,
) -> Result<usize, i64> {
    with_fs(|data| match (data, id) {
        (DataFs::Fat32 { fs, .. }, LegacyFileId::Fat(handle)) => {
            fs.read_handle_into(handle, offset, len, |pos, chunk| sink(pos, chunk))
        }
        (DataFs::Ext2 { fs, .. }, LegacyFileId::Ext2(ino)) => {
            let mut buf = [0u8; 4096];
            let mut done = 0usize;
            while done < len {
                let want = buf.len().min(len - done);
                let n = fs.read_inode_data(ino, offset.saturating_add(done), &mut buf[..want])?;
                if n == 0 {
                    break;
                }
                sink(done, &buf[..n])?;
                done += n;
            }
            Ok(done)
        }
        _ => Err(-errno::EIO),
    })
}

/// Read bytes from `rel_path` inside `/data`.
///
/// # Errors
/// Returns `-ENOENT`, `-EISDIR`, or `-EIO`.
pub fn read_file(rel_path: &str, offset: usize, dst: &mut [u8]) -> Result<usize, i64> {
    with_fs(|data| match data {
        DataFs::Fat32 { fs, .. } => fs.read_file(rel_path, offset, dst),
        DataFs::Ext2 { fs, .. } => fs.read_file(rel_path, offset, dst),
    })
}

/// Write bytes into `rel_path` inside `/data`.
///
/// # Errors
/// Returns `-ENOENT`, `-EISDIR`, `-ENOSPC`, or `-EIO`.
pub fn write_file(rel_path: &str, offset: usize, src: &[u8]) -> Result<usize, i64> {
    with_fs(|data| match data {
        DataFs::Fat32 { fs, .. } => fs.write_file(rel_path, offset, src),
        DataFs::Ext2 { fs, .. } => fs.write_file(rel_path, offset, src),
    })
}

/// Truncate `rel_path` inside `/data`.
///
/// # Errors
/// Returns `-ENOENT`, `-EISDIR`, `-ENOSPC`, or `-EIO`.
pub fn truncate_file(rel_path: &str, new_len: usize) -> Result<(), i64> {
    with_fs(|data| match data {
        DataFs::Fat32 { fs, .. } => fs.truncate_file(rel_path, new_len),
        DataFs::Ext2 { fs, .. } => fs.truncate_file(rel_path, new_len),
    })
}

/// Create a directory at `rel_path` inside `/data`.
///
/// # Errors
/// Returns `-EEXIST`, `-ENOENT`, `-ENOSPC`, or `-EIO`.
pub fn mkdir(rel_path: &str) -> Result<(), i64> {
    with_fs(|data| match data {
        DataFs::Fat32 { fs, .. } => fs.mkdir(rel_path),
        DataFs::Ext2 { fs, .. } => fs.mkdir(rel_path),
    })
}

/// Unlink a file or remove an empty directory inside `/data`.
///
/// # Errors
/// Returns `-ENOENT`, `-EISDIR`, `-ENOTDIR`, `-ENOTEMPTY`, or `-EIO`.
pub fn unlink(rel_path: &str, rmdir: bool) -> Result<(), i64> {
    with_fs(|data| match data {
        DataFs::Fat32 { fs, .. } => fs.unlink(rel_path, rmdir),
        DataFs::Ext2 { fs, .. } => fs.unlink(rel_path, rmdir),
    })
}

/// Rename/move an entry inside `/data`.
///
/// # Errors
/// Returns `-ENOENT`, `-EISDIR`, `-ENOTDIR`, `-ENOSPC`, or `-EIO`.
pub fn rename(old_path: &str, new_path: &str, flags: u64) -> Result<(), i64> {
    kernel_core::vfs::validate_rename_flags(flags)?;
    with_fs(|data| match data {
        DataFs::Fat32 { fs, .. } => {
            if flags == 1 {
                fs.stat(old_path)?;
                match fs.stat(new_path) {
                    Ok(_) => return Err(-errno::EEXIST),
                    Err(e) if e == -errno::ENOENT => {}
                    Err(e) => return Err(e),
                }
            }
            fs.rename(old_path, new_path)
        }
        DataFs::Ext2 { fs, .. } => {
            if flags == 1 {
                fs.stat(old_path)?;
                match fs.stat(new_path) {
                    Ok(_) => return Err(-errno::EEXIST),
                    Err(e) if e == -errno::ENOENT => {}
                    Err(e) => return Err(e),
                }
            }
            fs.rename(old_path, new_path)
        }
    })
}

/// Return `StatFs` capacity and free blocks for `/data`.
#[must_use]
pub fn statfs() -> StatFs {
    with_fs(|data| match data {
        DataFs::Fat32 { fs, .. } => Ok(fs.statfs()),
        DataFs::Ext2 { fs, .. } => Ok(fs.statfs()),
    })
    .unwrap_or_default()
}

/// Create a hard link inside `/data` (`EPERM` on FAT32).
///
/// # Errors
/// Returns `-EPERM` on FAT32 or an ext2 error.
pub fn link(old_path: &str, new_path: &str) -> Result<(), i64> {
    with_fs(|data| match data {
        DataFs::Fat32 { .. } => Err(-errno::EPERM),
        DataFs::Ext2 { fs, .. } => fs.link(old_path, new_path),
    })
}

/// Create a named pipe (FIFO) inside `/data` (`EPERM` on FAT32).
///
/// # Errors
/// Returns `-EPERM` on FAT32 or an ext2 error.
pub fn mkfifo(rel_path: &str, perm: u32) -> Result<(), i64> {
    with_fs(|data| match data {
        DataFs::Fat32 { .. } => Err(-errno::EPERM),
        DataFs::Ext2 { fs, .. } => fs.create_fifo(rel_path, perm),
    })
}

/// Serialize pending storage operations and confirm the microSD card is idle.
pub fn sync() -> Result<(), i64> {
    let _storage = STORAGE.lock();
    let mut disk = DISK.lock();
    if let Some(disk) = disk.as_mut() {
        disk.flush()?;
    }
    Ok(())
}

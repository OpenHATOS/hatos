//! CYW43438 Bluetooth HCI driver over BCM2837 AUX Mini-UART1 (`0x3f21_5000`).
//!
//! Uses GPIO 30–33 (`Alt5`: `CTS1`/`RTS1`/`TXD1`/`RXD1`), leaving the PL011 UART0 serial console
//! on GPIO 14–15 untouched. Degrades cleanly (`ready=false`) on QEMU where AUX Mini-UART1 /
//! CYW43438 Bluetooth silicon is absent.
#![expect(
    unsafe_code,
    reason = "BCM2837 AUX Mini-UART1 uses volatile MMIO register reads and writes"
)]

use crate::{
    arch,
    drivers::{
        gpio::{self, GpioFunc},
        mailbox, timer,
    },
    kprintln, mm,
    sync::IrqSpinLock,
};
use alloc::{collections::VecDeque, format, string::String};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use kernel_core::{
    abi::errno,
    bt_hci::{
        HCI_EVT, HCI_READ_BD_ADDR, HCI_RESET, HciEvent, encode_hci_cmd, mini_uart_baudreg,
        parse_hci_event,
    },
};

const AUX_BASE_PA: u64 = 0x3f21_5000;
const AUX_ENABLES: usize = 0x04;
const AUX_MU_IO: usize = 0x40;
const AUX_MU_IER: usize = 0x44;
const AUX_MU_IIR: usize = 0x48;
const AUX_MU_LCR: usize = 0x4c;
const AUX_MU_MCR: usize = 0x50;
const AUX_MU_LSR: usize = 0x54;
const AUX_MU_CNTL: usize = 0x60;
const AUX_MU_BAUD: usize = 0x68;

const LSR_DATA_READY: u32 = 1 << 0;
const LSR_TX_EMPTY: u32 = 1 << 5;
const HCI_BAUD: u32 = 115_200;

static READY: AtomicBool = AtomicBool::new(false);
static TX_BYTES: AtomicU64 = AtomicU64::new(0);
static RX_BYTES: AtomicU64 = AtomicU64::new(0);
static BD_ADDR: IrqSpinLock<[u8; 6]> = IrqSpinLock::new([0; 6]);
static RX_QUEUE: IrqSpinLock<VecDeque<u8>> = IrqSpinLock::new(VecDeque::new());

fn base() -> usize {
    mm::phys_to_virt(AUX_BASE_PA)
}

fn read_u32(offset: usize) -> u32 {
    // SAFETY: `AUX_BASE_PA + offset` lies inside the mapped BCM2837 AUX MMIO page.
    unsafe { ((base() + offset) as *const u32).read_volatile() }
}

fn write_u32(offset: usize, val: u32) {
    // SAFETY: `AUX_BASE_PA + offset` lies inside the mapped BCM2837 AUX MMIO page.
    unsafe { ((base() + offset) as *mut u32).write_volatile(val) }
}

fn write_byte_timeout(byte: u8) -> bool {
    let deadline = timer::uptime_ns().saturating_add(5_000_000);
    while (read_u32(AUX_MU_LSR) & LSR_TX_EMPTY) == 0 {
        if timer::uptime_ns() >= deadline {
            return false;
        }
        core::hint::spin_loop();
    }
    write_u32(AUX_MU_IO, u32::from(byte));
    TX_BYTES.fetch_add(1, Ordering::Relaxed);
    true
}

fn try_read_byte() -> Option<u8> {
    if (read_u32(AUX_MU_LSR) & LSR_DATA_READY) == 0 {
        return None;
    }
    let b = (read_u32(AUX_MU_IO) & 0xff) as u8;
    RX_BYTES.fetch_add(1, Ordering::Relaxed);
    Some(b)
}

fn read_event_timeout(buf: &mut [u8], timeout_ns: u64) -> usize {
    let deadline = timer::uptime_ns().saturating_add(timeout_ns);
    let mut len = 0usize;
    let mut expected = 3usize;
    while timer::uptime_ns() < deadline && len < buf.len() {
        if let Some(b) = try_read_byte() {
            if len == 0 && b != HCI_EVT {
                continue;
            }
            buf[len] = b;
            len += 1;
            if len == 3 {
                expected = 3 + usize::from(buf[2]);
            }
            if len >= expected {
                break;
            }
        } else {
            core::hint::spin_loop();
        }
    }
    len
}

/// Probe CYW43438 Bluetooth HCI over BCM2837 AUX Mini-UART1 (`GPIO 30..=33`).
pub fn init() {
    for pin in 30..=33 {
        gpio::set_function(pin, GpioFunc::Alt5);
    }
    let clk = mailbox::get_clock_rate(mailbox::CLOCK_CORE).unwrap_or(250_000_000);
    let baud = mini_uart_baudreg(clk, HCI_BAUD);

    let enables = read_u32(AUX_ENABLES);
    write_u32(AUX_ENABLES, enables | 1);
    write_u32(AUX_MU_IER, 0);
    write_u32(AUX_MU_CNTL, 0);
    write_u32(AUX_MU_LCR, 3); // 8N1
    write_u32(AUX_MU_MCR, 0);
    write_u32(AUX_MU_IIR, 0xc6); // clear TX/RX FIFOs
    write_u32(AUX_MU_BAUD, u32::from(baud));
    write_u32(AUX_MU_CNTL, 3); // enable TX + RX
    arch::dsb_sy();

    let mut cmd = [0u8; 8];
    let Some(n) = encode_hci_cmd(HCI_RESET, &[], &mut cmd) else {
        return;
    };
    if !cmd[..n].iter().all(|&b| write_byte_timeout(b)) {
        return;
    }

    let mut reply = [0u8; 32];
    let rlen = read_event_timeout(&mut reply, 50_000_000);
    if !matches!(
        parse_hci_event(&reply[..rlen]),
        Some(HciEvent::CommandComplete {
            opcode: HCI_RESET,
            status: 0,
            ..
        })
    ) {
        return;
    }

    if let Some(n) = encode_hci_cmd(HCI_READ_BD_ADDR, &[], &mut cmd)
        && cmd[..n].iter().all(|&b| write_byte_timeout(b))
    {
        let alen = read_event_timeout(&mut reply, 50_000_000);
        if matches!(
            parse_hci_event(&reply[..alen]),
            Some(HciEvent::CommandComplete {
                opcode: HCI_READ_BD_ADDR,
                status: 0,
                payload_len: 6,
            })
        ) && alen >= 13
        {
            let mut addr = [0u8; 6];
            addr.copy_from_slice(&reply[7..13]);
            *BD_ADDR.lock() = addr;
        }
    }

    READY.store(true, Ordering::Release);
    let addr = *BD_ADDR.lock();
    kprintln!(
        "bt: CYW43438 HCI ready on /dev/hci0 (bd_addr={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x})",
        addr[5],
        addr[4],
        addr[3],
        addr[2],
        addr[1],
        addr[0]
    );
}

/// Return `true` when CYW43438 Bluetooth HCI is active (`/dev/hci0`).
#[must_use]
pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

/// Transmit raw H4 HCI bytes over Mini-UART1.
///
/// # Errors
/// Returns `-ENODEV` if Bluetooth is unavailable or `-EIO` on TX stall.
pub fn write_hci(src: &[u8]) -> Result<usize, i64> {
    if !is_ready() {
        return Err(-errno::ENODEV);
    }
    for (idx, &b) in src.iter().enumerate() {
        if !write_byte_timeout(b) {
            return if idx > 0 { Ok(idx) } else { Err(-errno::EIO) };
        }
    }
    Ok(src.len())
}

/// Nonblocking read of buffered H4 HCI bytes from Mini-UART1.
///
/// # Errors
/// Returns `-ENODEV` if unavailable or `-EAGAIN` when no RX bytes are waiting.
pub fn read_hci(dst: &mut [u8]) -> Result<usize, i64> {
    if !is_ready() {
        return Err(-errno::ENODEV);
    }
    if dst.is_empty() {
        return Ok(0);
    }
    let mut q = RX_QUEUE.lock();
    while q.len() < 1024 {
        let Some(b) = try_read_byte() else {
            break;
        };
        q.push_back(b);
    }
    let mut written = 0usize;
    while written < dst.len() {
        let Some(b) = q.pop_front() else {
            break;
        };
        dst[written] = b;
        written += 1;
    }
    if written == 0 {
        Err(-errno::EAGAIN)
    } else {
        Ok(written)
    }
}

/// Format `/proc/bluetooth` diagnostic status.
#[must_use]
pub fn status_text() -> String {
    let addr = *BD_ADDR.lock();
    format!(
        "ready={} uart=aux_mu1 baud={} bd_addr={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} tx={} rx={}\n",
        is_ready(),
        HCI_BAUD,
        addr[5],
        addr[4],
        addr[3],
        addr[2],
        addr[1],
        addr[0],
        TX_BYTES.load(Ordering::Relaxed),
        RX_BYTES.load(Ordering::Relaxed),
    )
}

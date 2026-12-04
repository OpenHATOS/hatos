//! Onboard Raspberry Pi 3 B CYW43438 (BCM43430 `0xA9A6`) `FullMAC` SDIO Wi-Fi driver.
//!
//! Handles backplane windowing, ARM Cortex-M3 / SOCSRAM reset, firmware + NVRAM + CLM
//! download, SDPCM/CDC control & iovars, active 2.4 GHz `escan`, `FullMAC` WPA2-PSK
//! association, and BDC v2 Ethernet TX/RX framing for `wlan0`.

use crate::{
    drivers::sdio::{SDIO_BLOCK_SIZE, SdioHost, delay_us},
    kprintln,
    sync::SpinLock,
    vfs,
};
use alloc::{
    collections::VecDeque,
    format,
    string::{String, ToString},
    vec,
    vec::Vec,
};
use core::{
    fmt::Write as _,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};
use kernel_core::abi::errno;

// SDIO Function 0 (CCCR) registers
const CCCR_IO_ENABLE: u32 = 0x02;
const CCCR_IO_READY: u32 = 0x03;
const CCCR_INT_PENDING: u32 = 0x05;

// SDIO Function 1 (Backplane) registers
const SBSDIO_FUNC1_SBADDRLOW: u32 = 0x1000a;
const SBSDIO_FUNC1_SBADDRMID: u32 = 0x1000b;
const SBSDIO_FUNC1_SBADDRHIGH: u32 = 0x1000c;
const SBSDIO_FUNC1_CHIPCLKCSR: u32 = 0x1000e;
const SBSDIO_FUNC1_SDIOPULLUP: u32 = 0x1000f;

const SBSDIO_SB_OFT_ADDR_MASK: u32 = 0x07fff;
const SBSDIO_SB_ACCESS_2_4B_FLAG: u32 = 0x08000;

const SBSDIO_FORCE_HT: u8 = 0x02;
const SBSDIO_ALP_AVAIL_REQ: u8 = 0x08;
const SBSDIO_HT_AVAIL_REQ: u8 = 0x10;
const SBSDIO_ALP_AVAIL: u8 = 0x40;
const SBSDIO_HT_AVAIL: u8 = 0x80;

// BCM43430 AXI Backplane core addresses
const CHIPCOMMON_BASE: u32 = 0x1800_0000;
const SDIO_CORE_BASE: u32 = 0x1800_2000;
const SDIO_INTSTATUS: u32 = SDIO_CORE_BASE + 0x20;
const SDIO_INTMASK: u32 = SDIO_CORE_BASE + 0x24;
const ARM_CM3_WRAP: u32 = 0x1810_3000;
const SOCSRAM_BASE: u32 = 0x1800_4000;
const SOCSRAM_WRAP: u32 = 0x1810_4000;
const SOCSRAM_BANKX_IDX: u32 = SOCSRAM_BASE + 0x10;
const SOCSRAM_BANKX_PDA: u32 = SOCSRAM_BASE + 0x44;
const SOCSRAM_SIZE: u32 = 512 * 1024;

const AI_IOCTRL_OFFSET: u32 = 0x408;
const AI_RESETCTRL_OFFSET: u32 = 0x800;
const SICF_CLOCK_EN: u32 = 0x0001;
const SICF_FGC: u32 = 0x0002;
const AIRC_RESET: u32 = 0x0001;

// SDPCM / CDC / BDC protocol constants
const SDPCM_CHAN_CTRL: u8 = 0;
const SDPCM_CHAN_EVENT: u8 = 1;
const SDPCM_CHAN_DATA: u8 = 2;

const CDC_SET: u32 = 0x0000_0002;
const BDC_VERSION_2: u8 = 0x20;

// Broadcom WLC IOCTL numbers
const WLC_UP: u32 = 2;
const WLC_SET_INFRA: u32 = 20;
const WLC_SET_AUTH: u32 = 22;
const WLC_SET_SSID: u32 = 26;
const WLC_SET_PM: u32 = 86;
const WLC_SET_WSEC: u32 = 134;
const WLC_SET_WPA_AUTH: u32 = 165;
const WLC_GET_VAR: u32 = 262;
const WLC_SET_VAR: u32 = 263;
const WLC_SET_WSEC_PMK: u32 = 268;

// Broadcom async event IDs
const WLC_E_SET_SSID: u32 = 0;
const WLC_E_JOIN: u32 = 1;
const WLC_E_DEAUTH_IND: u32 = 6;
const WLC_E_DISASSOC_IND: u32 = 12;
const WLC_E_LINK: u32 = 16;
const WLC_E_PSK_SUP: u32 = 46;
const WLC_E_ESCAN_RESULT: u32 = 69;

const DLFLAG_DLOAD_TYPE_CLM: u16 = 2;
const DLFLAG_HANDLER_VER: u16 = 0x1000;
const DLFLAG_BEGIN: u16 = 0x0002;
const DLFLAG_END: u16 = 0x0004;

const MAX_RX_QUEUE: usize = 64;
const MAX_SCAN_RESULTS: usize = 32;

/// One discovered 2.4 GHz Wi-Fi access point from `escan`.
#[derive(Debug, Clone)]
pub struct ScanEntry {
    pub ssid: String,
    pub bssid: [u8; 6],
    pub channel: u8,
    pub rssi: i16,
    pub secure: bool,
}

static WIFI_READY: AtomicBool = AtomicBool::new(false);
static WIFI_LINK_UP: AtomicBool = AtomicBool::new(false);
static TX_PACKETS: AtomicU64 = AtomicU64::new(0);
static RX_PACKETS: AtomicU64 = AtomicU64::new(0);

struct Cyw43State {
    sdio: SdioHost,
    window: u32,
    chip_id: u16,
    mac: [u8; 6],
    fw_version: String,
    tx_seq: u8,
    ioctl_id: u16,
    associated: bool,
    psk_keyed: bool,
    connected_ssid: String,
    last_event: String,
    scan_results: Vec<ScanEntry>,
    rx_frames: VecDeque<Vec<u8>>,
}

static WIFI: SpinLock<Option<Cyw43State>> = SpinLock::new(None);

impl Cyw43State {
    fn set_backplane_window(&mut self, addr: u32) -> Result<(), i64> {
        let win = addr & !SBSDIO_SB_OFT_ADDR_MASK;
        if win == self.window {
            return Ok(());
        }
        self.sdio
            .cmd52_write(1, SBSDIO_FUNC1_SBADDRLOW, ((win >> 8) & 0xff) as u8)?;
        self.sdio
            .cmd52_write(1, SBSDIO_FUNC1_SBADDRMID, ((win >> 16) & 0xff) as u8)?;
        self.sdio
            .cmd52_write(1, SBSDIO_FUNC1_SBADDRHIGH, ((win >> 24) & 0xff) as u8)?;
        self.window = win;
        Ok(())
    }

    fn bp_read32(&mut self, addr: u32) -> Result<u32, i64> {
        self.set_backplane_window(addr)?;
        let off = (addr & SBSDIO_SB_OFT_ADDR_MASK) | SBSDIO_SB_ACCESS_2_4B_FLAG;
        let mut buf = [0u8; 4];
        self.sdio.cmd53_read(1, off, true, &mut buf)?;
        Ok(u32::from_le_bytes(buf))
    }

    fn bp_write32(&mut self, addr: u32, val: u32) -> Result<(), i64> {
        self.set_backplane_window(addr)?;
        let off = (addr & SBSDIO_SB_OFT_ADDR_MASK) | SBSDIO_SB_ACCESS_2_4B_FLAG;
        self.sdio.cmd53_write(1, off, true, &val.to_le_bytes())
    }

    fn bp_write_bytes(&mut self, mut addr: u32, data: &[u8]) -> Result<(), i64> {
        let mut offset = 0usize;
        while offset < data.len() {
            self.set_backplane_window(addr)?;
            let win_off = (addr & SBSDIO_SB_OFT_ADDR_MASK) as usize;
            let win_rem = 0x8000 - win_off;
            let remaining = data.len() - offset;
            // Write in up to 2048-byte chunks (32 x 64-byte SDIO blocks) within one 32 KiB window.
            let chunk_len = remaining.min(win_rem).min(2048);
            let sdio_addr = addr & SBSDIO_SB_OFT_ADDR_MASK;
            if chunk_len >= SDIO_BLOCK_SIZE {
                let aligned = chunk_len & !(SDIO_BLOCK_SIZE - 1);
                self.sdio
                    .cmd53_write(1, sdio_addr, true, &data[offset..offset + aligned])?;
                addr += u32::try_from(aligned).unwrap_or(0);
                offset += aligned;
            } else {
                let padded_len = chunk_len.next_multiple_of(4);
                let mut tmp = [0u8; SDIO_BLOCK_SIZE];
                tmp[..chunk_len].copy_from_slice(&data[offset..offset + chunk_len]);
                self.sdio
                    .cmd53_write(1, sdio_addr, true, &tmp[..padded_len])?;
                addr += u32::try_from(chunk_len).unwrap_or(0);
                offset += chunk_len;
            }
        }
        Ok(())
    }

    fn disable_core(&mut self, wrap: u32) -> Result<(), i64> {
        let _ = self.bp_read32(wrap + AI_RESETCTRL_OFFSET)?;
        self.bp_write32(wrap + AI_IOCTRL_OFFSET, 0)?;
        self.bp_write32(wrap + AI_RESETCTRL_OFFSET, AIRC_RESET)?;
        delay_us(100);
        let _ = self.bp_read32(wrap + AI_RESETCTRL_OFFSET)?;
        Ok(())
    }

    fn reset_core(&mut self, wrap: u32, bits: u32) -> Result<(), i64> {
        self.disable_core(wrap)?;
        self.bp_write32(wrap + AI_IOCTRL_OFFSET, bits | SICF_FGC | SICF_CLOCK_EN)?;
        let _ = self.bp_read32(wrap + AI_IOCTRL_OFFSET)?;
        self.bp_write32(wrap + AI_RESETCTRL_OFFSET, 0)?;
        delay_us(100);
        let _ = self.bp_read32(wrap + AI_RESETCTRL_OFFSET)?;
        self.bp_write32(wrap + AI_IOCTRL_OFFSET, bits | SICF_CLOCK_EN)?;
        let _ = self.bp_read32(wrap + AI_IOCTRL_OFFSET)?;
        delay_us(100);
        Ok(())
    }

    fn download_firmware(&mut self, fw: &[u8], nvram_txt: &[u8]) -> Result<(), i64> {
        // Request ALP clock before touching backplane cores.
        self.sdio
            .cmd52_write(1, SBSDIO_FUNC1_CHIPCLKCSR, SBSDIO_ALP_AVAIL_REQ)?;
        let mut alp_ok = false;
        for _ in 0..500 {
            if (self.sdio.cmd52_read(1, SBSDIO_FUNC1_CHIPCLKCSR)? & SBSDIO_ALP_AVAIL) != 0 {
                alp_ok = true;
                break;
            }
            delay_us(1_000);
        }
        if !alp_ok {
            return Err(-errno::ETIMEDOUT);
        }
        let _ = self.sdio.cmd52_write(1, SBSDIO_FUNC1_SDIOPULLUP, 0);

        let cid = self.bp_read32(CHIPCOMMON_BASE)?;
        self.chip_id = (cid & 0xffff) as u16;
        kprintln!(
            "cyw43: detected chip_id={:#06x} rev={}",
            self.chip_id,
            (cid >> 16) & 0xf
        );

        // Hold ARM Cortex-M3 in reset and wake all 512 KiB SOCSRAM banks (including bank 3).
        self.disable_core(ARM_CM3_WRAP)?;
        self.reset_core(SOCSRAM_WRAP, 0)?;
        self.bp_write32(SOCSRAM_BANKX_IDX, 3)?;
        self.bp_write32(SOCSRAM_BANKX_PDA, 0)?;

        // Upload firmware binary to SOCSRAM 0x0000_0000.
        self.bp_write_bytes(0, fw)?;

        // Format NVRAM text into NUL-separated + 4-byte footer blob at top of 512 KiB SOCSRAM.
        let nvram = format_nvram_blob(nvram_txt);
        let nvram_len_u32 = u32::try_from(nvram.len()).map_err(|_| -errno::EINVAL)?;
        let nvram_addr = SOCSRAM_SIZE
            .checked_sub(nvram_len_u32)
            .ok_or(-errno::EINVAL)?;
        self.bp_write_bytes(nvram_addr, &nvram)?;

        // Clear any pending SDIO interrupts, then release ARM Cortex-M3 from reset!
        let _ = self.bp_write32(SDIO_INTSTATUS, 0xffff_ffff);
        self.reset_core(ARM_CM3_WRAP, 0)?;

        // Request HT clock and wait for HT_AVAIL.
        self.sdio
            .cmd52_write(1, SBSDIO_FUNC1_CHIPCLKCSR, SBSDIO_HT_AVAIL_REQ)?;
        let mut ht_ok = false;
        for _ in 0..1000 {
            if (self.sdio.cmd52_read(1, SBSDIO_FUNC1_CHIPCLKCSR)? & SBSDIO_HT_AVAIL) != 0 {
                ht_ok = true;
                break;
            }
            delay_us(1_000);
        }
        if !ht_ok {
            return Err(-errno::ETIMEDOUT);
        }
        // Keep HT clock active to avoid deep-sleep race windows during PIO polling.
        self.sdio.cmd52_write(
            1,
            SBSDIO_FUNC1_CHIPCLKCSR,
            SBSDIO_HT_AVAIL_REQ | SBSDIO_FORCE_HT,
        )?;

        // Enable Function 2 (SDPCM/Wi-Fi data) and wait until firmware brings F2 ready.
        self.sdio.cmd52_write(0, CCCR_IO_ENABLE, 0x06)?;
        let mut f2_ready = false;
        for _ in 0..1500 {
            if (self.sdio.cmd52_read(0, CCCR_IO_READY)? & 0x04) != 0 {
                f2_ready = true;
                break;
            }
            delay_us(1_000);
        }
        if !f2_ready {
            return Err(-errno::ETIMEDOUT);
        }

        // Enable host mailbox & frame-indication interrupts on the SDIO core.
        self.bp_write32(SDIO_INTSTATUS, 0xffff_ffff)?;
        self.bp_write32(SDIO_INTMASK, 0x0000_00f0)?;
        Ok(())
    }

    fn send_sdpcm(&mut self, chan: u8, payload: &[u8]) -> Result<(), i64> {
        let total = 12 + payload.len();
        let total_u16 = u16::try_from(total).map_err(|_| -errno::EINVAL)?;
        let tx_len = if total >= SDIO_BLOCK_SIZE {
            total.next_multiple_of(SDIO_BLOCK_SIZE)
        } else {
            total.next_multiple_of(4)
        };
        let mut buf = vec![0u8; tx_len];
        buf[0..2].copy_from_slice(&total_u16.to_le_bytes());
        buf[2..4].copy_from_slice(&(!total_u16).to_le_bytes());
        buf[4] = self.tx_seq;
        self.tx_seq = self.tx_seq.wrapping_add(1);
        buf[5] = chan & 0x0f;
        buf[6] = 0; // next_len
        buf[7] = 12; // hdr_len
        buf[12..12 + payload.len()].copy_from_slice(payload);
        self.sdio.cmd53_write(2, 0, false, &buf)
    }

    fn read_one_sdpcm(&mut self) -> Result<Option<(u8, Vec<u8>)>, i64> {
        // Fast check: peek 4-byte SDPCM frame length from Function 2 FIFO.
        let mut hdr4 = [0u8; 4];
        self.sdio.cmd53_read(2, 0, false, &mut hdr4)?;
        let len = u16::from_le_bytes([hdr4[0], hdr4[1]]);
        let inv = u16::from_le_bytes([hdr4[2], hdr4[3]]);
        if len == 0 || (len ^ inv) != 0xffff || !(12..=2048).contains(&len) {
            return Ok(None);
        }
        let rem = usize::from(len) - 4;
        let read_len = if rem >= SDIO_BLOCK_SIZE {
            rem.next_multiple_of(SDIO_BLOCK_SIZE)
        } else {
            rem.next_multiple_of(4)
        };
        let mut rest = vec![0u8; read_len];
        self.sdio.cmd53_read(2, 0, false, &mut rest)?;
        let chan = rest[1] & 0x0f;
        let hdr_len = usize::from(rest[3]);
        if hdr_len < 12 || hdr_len > usize::from(len) {
            return Ok(None);
        }
        let data_start = hdr_len - 4;
        let data_end = usize::from(len) - 4;
        if data_start > data_end || data_end > rest.len() {
            return Ok(None);
        }
        Ok(Some((chan, rest[data_start..data_end].to_vec())))
    }

    fn handle_non_ctrl_frame(&mut self, chan: u8, payload: &[u8]) {
        if payload.len() < 4 {
            return;
        }
        let data_off = 4 + usize::from(payload[3]) * 4;
        if data_off >= payload.len() {
            return;
        }
        let eth = &payload[data_off..];
        match chan {
            SDPCM_CHAN_EVENT => self.parse_brcm_event(eth),
            SDPCM_CHAN_DATA if eth.len() >= 14 => {
                RX_PACKETS.fetch_add(1, Ordering::Relaxed);
                if self.rx_frames.len() >= MAX_RX_QUEUE {
                    self.rx_frames.pop_front();
                }
                self.rx_frames.push_back(eth.to_vec());
            }
            _ => {}
        }
    }

    fn parse_brcm_event(&mut self, eth: &[u8]) {
        // Ethernet header (14B) + BCMILCP header (10B) + wl_event_msg_t (48B) = 72B min.
        if eth.len() < 72 || eth[12] != 0x88 || eth[13] != 0x6c {
            return;
        }
        // Broadcom OUI 00:10:18 at eth[19..22], usr_subtype = 0x8001 at eth[22..24].
        if &eth[19..22] != b"\x00\x10\x18" {
            return;
        }
        let msg = &eth[24..];
        if msg.len() < 48 {
            return;
        }
        // wl_event_msg_t fields are big-endian.
        let flags = u16::from_be_bytes([msg[2], msg[3]]);
        let event_type = u32::from_be_bytes([msg[4], msg[5], msg[6], msg[7]]);
        let status = u32::from_be_bytes([msg[8], msg[9], msg[10], msg[11]]);
        let reason = u32::from_be_bytes([msg[12], msg[13], msg[14], msg[15]]);
        let datalen = u32::from_be_bytes([msg[20], msg[21], msg[22], msg[23]]) as usize;
        let ev_data = &msg[48..msg.len().min(48 + datalen)];

        match event_type {
            WLC_E_ESCAN_RESULT => self.parse_escan_result(ev_data),
            WLC_E_SET_SSID => {
                self.associated = status == 0;
                self.last_event = format!("SET_SSID status={status} reason={reason}");
                kprintln!("cyw43: event {}", self.last_event);
            }
            WLC_E_JOIN => {
                self.last_event = format!("JOIN status={status}");
                kprintln!("cyw43: event {}", self.last_event);
            }
            WLC_E_LINK => {
                let up = (flags & 1) != 0;
                WIFI_LINK_UP.store(up, Ordering::Release);
                if !up {
                    self.associated = false;
                    self.psk_keyed = false;
                }
                self.last_event = format!("LINK up={up} flags={flags:#x} reason={reason}");
                kprintln!("cyw43: event {}", self.last_event);
            }
            WLC_E_PSK_SUP => {
                // WLC_SUP_KEYED == 6 indicates successful WPA2-PSK 4-way handshake!
                self.psk_keyed = status == 6;
                self.last_event = format!("PSK_SUP status={status} reason={reason}");
                kprintln!("cyw43: event {}", self.last_event);
            }
            WLC_E_DISASSOC_IND | WLC_E_DEAUTH_IND => {
                WIFI_LINK_UP.store(false, Ordering::Release);
                self.associated = false;
                self.psk_keyed = false;
                self.last_event = format!("DISCONNECT ev={event_type} reason={reason}");
                kprintln!("cyw43: event {}", self.last_event);
            }
            _ => {}
        }
    }

    fn parse_escan_result(&mut self, data: &[u8]) {
        // wl_escan_result_t header (12B) + wl_bss_info_t (>= 84B).
        if data.len() < 12 + 84 {
            return;
        }
        let bss = &data[12..];
        let mut bssid = [0u8; 6];
        bssid.copy_from_slice(&bss[8..14]);
        let capability = u16::from_le_bytes([bss[16], bss[17]]);
        let ssid_len = usize::from(bss[18]).min(32);
        if 19 + ssid_len > bss.len() {
            return;
        }
        let ssid = String::from_utf8_lossy(&bss[19..19 + ssid_len]).into_owned();
        if ssid.is_empty() {
            return;
        }
        let chanspec = u16::from_le_bytes([bss[72], bss[73]]);
        let channel = (chanspec & 0xff) as u8;
        let rssi = i16::from_le_bytes([bss[78], bss[79]]);
        let secure = (capability & 0x0010) != 0;

        if let Some(existing) = self.scan_results.iter_mut().find(|e| e.bssid == bssid) {
            existing.rssi = rssi;
            existing.channel = channel;
            if !ssid.is_empty() {
                existing.ssid = ssid;
            }
        } else if self.scan_results.len() < MAX_SCAN_RESULTS {
            self.scan_results.push(ScanEntry {
                ssid,
                bssid,
                channel,
                rssi,
                secure,
            });
        }
    }

    fn ioctl(
        &mut self,
        cmd: u32,
        is_set: bool,
        data: &[u8],
        rx_cap: usize,
    ) -> Result<Vec<u8>, i64> {
        self.ioctl_id = self.ioctl_id.wrapping_add(1);
        let req_id = self.ioctl_id;
        let payload_len = data.len().max(rx_cap);
        let mut cdc = vec![0u8; 16 + payload_len];
        let payload_len_u32 = u32::try_from(payload_len).map_err(|_| -errno::EINVAL)?;
        let flags = (u32::from(req_id) << 16) | if is_set { CDC_SET } else { 0 };
        cdc[0..4].copy_from_slice(&cmd.to_le_bytes());
        cdc[4..8].copy_from_slice(&payload_len_u32.to_le_bytes());
        cdc[8..12].copy_from_slice(&flags.to_le_bytes());
        cdc[12..16].copy_from_slice(&0u32.to_le_bytes());
        cdc[16..16 + data.len()].copy_from_slice(data);

        self.send_sdpcm(SDPCM_CHAN_CTRL, &cdc)?;

        for _ in 0..2000 {
            if let Some((chan, pkt)) = self.read_one_sdpcm()? {
                if chan == SDPCM_CHAN_CTRL && pkt.len() >= 16 {
                    let resp_flags = u32::from_le_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);
                    let resp_id = (resp_flags >> 16) as u16;
                    let status = i32::from_le_bytes([pkt[12], pkt[13], pkt[14], pkt[15]]);
                    if resp_id == req_id {
                        if status != 0 {
                            kprintln!("cyw43: ioctl cmd={cmd} failed status={status}");
                            return Err(-errno::EIO);
                        }
                        return Ok(pkt[16..].to_vec());
                    }
                } else {
                    self.handle_non_ctrl_frame(chan, &pkt);
                }
            } else {
                delay_us(500);
            }
        }
        Err(-errno::ETIMEDOUT)
    }

    fn iovar_set(&mut self, name: &str, val: &[u8]) -> Result<(), i64> {
        let mut buf = Vec::with_capacity(name.len() + 1 + val.len());
        buf.extend_from_slice(name.as_bytes());
        buf.push(0);
        buf.extend_from_slice(val);
        let _ = self.ioctl(WLC_SET_VAR, true, &buf, buf.len())?;
        Ok(())
    }

    fn iovar_get(&mut self, name: &str, rx_len: usize) -> Result<Vec<u8>, i64> {
        let mut buf = Vec::with_capacity(name.len() + 1);
        buf.extend_from_slice(name.as_bytes());
        buf.push(0);
        self.ioctl(WLC_GET_VAR, false, &buf, rx_len.max(buf.len()))
    }

    fn iovar_set_u32(&mut self, name: &str, val: u32) -> Result<(), i64> {
        self.iovar_set(name, &val.to_le_bytes())
    }

    fn iovar_set_bsscfg_u32(&mut self, name: &str, bsscfg_idx: u32, val: u32) -> Result<(), i64> {
        let mut full_name = String::from("bsscfg:");
        full_name.push_str(name);
        let mut payload = [0u8; 8];
        payload[0..4].copy_from_slice(&bsscfg_idx.to_le_bytes());
        payload[4..8].copy_from_slice(&val.to_le_bytes());
        self.iovar_set(&full_name, &payload)
    }

    fn upload_clm_blob(&mut self, clm: &[u8]) -> Result<(), i64> {
        const CHUNK: usize = 1024;
        let mut off = 0usize;
        while off < clm.len() {
            let end = (off + CHUNK).min(clm.len());
            let mut flags = DLFLAG_HANDLER_VER;
            if off == 0 {
                flags |= DLFLAG_BEGIN;
            }
            if end == clm.len() {
                flags |= DLFLAG_END;
            }
            let len_u32 = u32::try_from(end - off).map_err(|_| -errno::EINVAL)?;
            let mut hdr = Vec::with_capacity(12 + (end - off));
            hdr.extend_from_slice(&flags.to_le_bytes());
            hdr.extend_from_slice(&DLFLAG_DLOAD_TYPE_CLM.to_le_bytes());
            hdr.extend_from_slice(&len_u32.to_le_bytes());
            hdr.extend_from_slice(&0u32.to_le_bytes()); // crc = 0
            hdr.extend_from_slice(&clm[off..end]);
            self.iovar_set("clmload", &hdr)?;
            off = end;
        }
        Ok(())
    }

    fn configure_firmware(&mut self, clm: Option<&[u8]>) {
        if let Some(blob) = clm
            && let Err(e) = self.upload_clm_blob(blob)
        {
            kprintln!("cyw43: clmload warning (continuing): {e}");
        }

        // Read factory MAC address and firmware version string.
        if let Ok(mac_bytes) = self.iovar_get("cur_etheraddr", 6)
            && mac_bytes.len() >= 6
        {
            self.mac.copy_from_slice(&mac_bytes[..6]);
        }
        if let Ok(ver_bytes) = self.iovar_get("ver", 256) {
            let end = ver_bytes
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(ver_bytes.len());
            let raw = String::from_utf8_lossy(&ver_bytes[..end]);
            self.fw_version = raw.lines().next().unwrap_or("").trim().to_string();
        }
        if let Ok(cap_bytes) = self.iovar_get("cap", 256) {
            let end = cap_bytes
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(cap_bytes.len());
            let caps = String::from_utf8_lossy(&cap_bytes[..end]);
            kprintln!("cyw43: caps=\"{}\"", caps.trim());
        }

        // Standard STA mode, disable TX glomming & power save for crisp latency.
        let _ = self.iovar_set_u32("bus:txglom", 0);
        let _ = self.iovar_set_u32("apsta", 0);

        // Set country code "US" rev 0 (12-byte wl_country_t: ccode[4], rev: i32, country_abbrev[4]).
        let mut country = [0u8; 12];
        country[0..2].copy_from_slice(b"US");
        country[8..10].copy_from_slice(b"US");
        let _ = self.iovar_set("country", &country);

        // Enable key async event masks (SET_SSID, JOIN, DEAUTH_IND, DISASSOC_IND, LINK, PSK_SUP, ESCAN_RESULT).
        let mut ev_mask = [0u8; 24];
        for ev in [
            WLC_E_SET_SSID,
            WLC_E_JOIN,
            WLC_E_DEAUTH_IND,
            WLC_E_DISASSOC_IND,
            WLC_E_LINK,
            WLC_E_PSK_SUP,
            WLC_E_ESCAN_RESULT,
        ] {
            let idx = (ev / 8) as usize;
            let bit = (ev % 8) as u8;
            if idx < ev_mask.len() {
                ev_mask[idx] |= 1u8 << bit;
            }
        }
        let _ = self.iovar_set("event_msgs", &ev_mask);

        let _ = self.ioctl(WLC_SET_PM, true, &0u32.to_le_bytes(), 4);
        let _ = self.ioctl(WLC_UP, true, &[], 0);
    }

    fn start_escan(&mut self) -> Result<(), i64> {
        self.scan_results.clear();
        // wl_escan_params_t (12B prefix + 64B wl_scan_params_t = 76B).
        let mut params = [0u8; 76];
        params[0..4].copy_from_slice(&1u32.to_le_bytes()); // version = 1
        params[4..6].copy_from_slice(&1u16.to_le_bytes()); // action = WL_SCAN_ACTION_START
        params[6..8].copy_from_slice(&0x1234u16.to_le_bytes()); // sync_id
        // wl_scan_params_t starts at offset 8:
        // ssid_len=0 (wildcard) at 8..12, ssid[32] at 12..44, bssid=ff:ff:ff:ff:ff:ff at 44..50
        params[44..50].fill(0xff);
        params[50] = 2; // bss_type = DOT11_BSSTYPE_ANY
        params[51] = 0; // scan_type = active
        params[52..56].copy_from_slice(&(-1i32).to_le_bytes()); // nprobes = default
        params[56..60].copy_from_slice(&(-1i32).to_le_bytes()); // active_time = default
        params[60..64].copy_from_slice(&(-1i32).to_le_bytes()); // passive_time = default
        params[64..68].copy_from_slice(&(-1i32).to_le_bytes()); // home_time = default
        params[68..72].copy_from_slice(&0i32.to_le_bytes()); // channel_num = 0 (all 2.4 GHz channels)
        self.iovar_set("escan", &params)
    }

    fn join_wpa2(&mut self, ssid: &str, passphrase: &str) -> Result<(), i64> {
        if ssid.is_empty() || ssid.len() > 32 || passphrase.len() > 64 {
            return Err(-errno::EINVAL);
        }
        WIFI_LINK_UP.store(false, Ordering::Release);
        self.associated = false;
        self.psk_keyed = false;
        self.connected_ssid = ssid.to_string();

        // Infrastructure STA mode
        self.ioctl(WLC_SET_INFRA, true, &1u32.to_le_bytes(), 4)?;
        // Open System 802.11 auth (WPA2 uses Open auth + RSNA 4-way handshake)
        self.ioctl(WLC_SET_AUTH, true, &0u32.to_le_bytes(), 4)?;

        if passphrase.is_empty() {
            self.ioctl(WLC_SET_WSEC, true, &0u32.to_le_bytes(), 4)?;
            let _ = self.iovar_set_bsscfg_u32("sup_wpa", 0, 0);
            self.ioctl(WLC_SET_WPA_AUTH, true, &0u32.to_le_bytes(), 4)?;
        } else {
            // Enable AES (4) | TKIP (2) = 6 for broad WPA2 compatibility, internal firmware supplicant!
            self.ioctl(WLC_SET_WSEC, true, &6u32.to_le_bytes(), 4)?;
            let sup_res = self.iovar_set_bsscfg_u32("sup_wpa", 0, 1);
            let eap_res = self.iovar_set_bsscfg_u32("sup_wpa2_eapver", 0, 0xffff_ffff);
            let tmo_res = self.iovar_set_bsscfg_u32("sup_wpa_tmo", 0, 2500);
            kprintln!("cyw43: sup_wpa={sup_res:?} eapver={eap_res:?} tmo={tmo_res:?}");
            // WPA2_AUTH_PSK = 0x80
            self.ioctl(WLC_SET_WPA_AUTH, true, &0x80u32.to_le_bytes(), 4)?;

            // WLC_SET_WSEC_PMK: key_len: u16, flags: u16 (WSEC_PASSPHRASE=1), key[64]
            let mut pmk = [0u8; 68];
            let plen = u16::try_from(passphrase.len()).map_err(|_| -errno::EINVAL)?;
            pmk[0..2].copy_from_slice(&plen.to_le_bytes());
            pmk[2..4].copy_from_slice(&1u16.to_le_bytes());
            pmk[4..4 + passphrase.len()].copy_from_slice(passphrase.as_bytes());
            self.ioctl(WLC_SET_WSEC_PMK, true, &pmk, 68)?;
        }

        // WLC_SET_SSID: ssid_len: u32, ssid[32]
        let mut wlc_ssid = [0u8; 36];
        let slen = u32::try_from(ssid.len()).map_err(|_| -errno::EINVAL)?;
        wlc_ssid[0..4].copy_from_slice(&slen.to_le_bytes());
        wlc_ssid[4..4 + ssid.len()].copy_from_slice(ssid.as_bytes());
        self.ioctl(WLC_SET_SSID, true, &wlc_ssid, 36)?;
        kprintln!(
            "cyw43: join initiated for SSID={ssid:?} (wpa2={})",
            !passphrase.is_empty()
        );
        Ok(())
    }

    fn poll_rx(&mut self) {
        let pending = self.sdio.cmd52_read(0, CCCR_INT_PENDING).unwrap_or(0);
        if (pending & 0x06) == 0 {
            return;
        }
        let mut has_frame = (pending & 0x04) != 0;
        if (pending & 0x02) != 0
            && let Ok(st) = self.bp_read32(SDIO_INTSTATUS)
        {
            if st != 0 {
                let _ = self.bp_write32(SDIO_INTSTATUS, st);
            }
            // Bit 6 (I_HMB_FRAME_IND) indicates one or more Function 2 SDPCM frames are ready.
            if (st & (1 << 6)) != 0 {
                has_frame = true;
            }
        }
        if !has_frame {
            return;
        }
        for _ in 0..16 {
            match self.read_one_sdpcm() {
                Ok(Some((chan, pkt))) => self.handle_non_ctrl_frame(chan, &pkt),
                _ => break,
            }
        }
    }

    fn transmit_eth(&mut self, frame: &[u8]) -> Result<(), i64> {
        if frame.len() < 14 || frame.len() > 1600 {
            return Err(-errno::EINVAL);
        }
        // Prepend 4-byte BDC v2 header (flags=0x20, priority=0, flags2=0, data_offset=0).
        let mut payload = Vec::with_capacity(4 + frame.len());
        payload.extend_from_slice(&[BDC_VERSION_2, 0, 0, 0]);
        payload.extend_from_slice(frame);
        self.send_sdpcm(SDPCM_CHAN_DATA, &payload)?;
        TX_PACKETS.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

fn format_nvram_blob(txt: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(txt.len() + 16);
    if let Ok(s) = core::str::from_utf8(txt) {
        for raw_line in s.lines() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() || !line.contains('=') {
                continue;
            }
            out.extend_from_slice(line.as_bytes());
            out.push(0);
        }
    }
    out.push(0);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    let words = u32::try_from(out.len() / 4).unwrap_or(0);
    let token = ((!words & 0xffff) << 16) | (words & 0xffff);
    out.extend_from_slice(&token.to_le_bytes());
    out
}

/// Probe the CYW43438 SDIO Wi-Fi chip and load firmware from `/lib/firmware/brcm/` (or `/data/firmware/brcm/`).
pub fn init() {
    let Some(sdio) = SdioHost::probe() else {
        return;
    };

    let fw = vfs::read_file_bytes("/lib/firmware/brcm/brcmfmac43430-sdio.bin")
        .or_else(|_| read_data_bytes("/firmware/brcm/brcmfmac43430-sdio.bin"));
    let nvram = vfs::read_file_bytes("/lib/firmware/brcm/brcmfmac43430-sdio.txt")
        .or_else(|_| read_data_bytes("/firmware/brcm/brcmfmac43430-sdio.txt"));
    let clm = vfs::read_file_bytes("/lib/firmware/brcm/brcmfmac43430-sdio.clm_blob")
        .or_else(|_| read_data_bytes("/firmware/brcm/brcmfmac43430-sdio.clm_blob"))
        .ok();

    let (Ok(fw_bytes), Ok(nvram_bytes)) = (fw, nvram) else {
        kprintln!("cyw43: SDIO chip present, but firmware blobs missing from /lib/firmware/brcm/");
        return;
    };

    let mut state = Cyw43State {
        sdio,
        window: u32::MAX,
        chip_id: 0,
        mac: [0x02, 0x43, 0x43, 0x30, 0x00, 0x01],
        fw_version: String::new(),
        tx_seq: 0,
        ioctl_id: 0,
        associated: false,
        psk_keyed: false,
        connected_ssid: String::new(),
        last_event: String::from("init"),
        scan_results: Vec::new(),
        rx_frames: VecDeque::with_capacity(MAX_RX_QUEUE),
    };

    if let Err(err) = state.download_firmware(&fw_bytes, &nvram_bytes) {
        kprintln!("cyw43: firmware download failed: {err}");
        return;
    }
    state.configure_firmware(clm.as_deref());

    let m = state.mac;
    kprintln!(
        "cyw43: wlan0 ready chip={:#06x} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} fw=\"{}\"",
        state.chip_id,
        m[0],
        m[1],
        m[2],
        m[3],
        m[4],
        m[5],
        state.fw_version
    );

    // Kick off an initial background 2.4 GHz scan right away so /proc/wifi populates immediately.
    let _ = state.start_escan();

    *WIFI.lock() = Some(state);
    WIFI_READY.store(true, Ordering::Release);
}

fn read_data_bytes(rel_path: &str) -> Result<Vec<u8>, i64> {
    let st = crate::drivers::sdhost::stat(rel_path)?;
    let len = usize::try_from(st.st_size.max(0)).map_err(|_| -errno::EINVAL)?;
    let mut out = vec![0u8; len];
    let n = crate::drivers::sdhost::read_file(rel_path, 0, &mut out)?;
    out.truncate(n);
    Ok(out)
}

/// Return `true` when the onboard CYW43438 Wi-Fi interface (`wlan0`) is ready.
#[must_use]
pub fn is_ready() -> bool {
    WIFI_READY.load(Ordering::Acquire)
}

/// Return `true` when `wlan0` has an active L2 association link.
#[must_use]
pub fn is_link_up() -> bool {
    WIFI_LINK_UP.load(Ordering::Acquire)
}

/// Return the factory Wi-Fi MAC address of `wlan0`.
#[must_use]
pub fn mac_address() -> Option<[u8; 6]> {
    WIFI.lock().as_ref().map(|w| w.mac)
}

/// Poll Function 2 SDIO RX frames & async Wi-Fi events without blocking.
pub fn poll_rx() {
    if !is_ready() {
        return;
    }
    if let Some(mut guard) = WIFI.try_lock()
        && let Some(wifi) = guard.as_mut()
    {
        wifi.poll_rx();
    }
}

/// Pop one received Ethernet frame from `wlan0` for `smoltcp`.
#[must_use]
pub fn pop_rx_frame() -> Option<Vec<u8>> {
    if !is_ready() {
        return None;
    }
    let mut guard = WIFI.lock();
    let wifi = guard.as_mut()?;
    wifi.poll_rx();
    wifi.rx_frames.pop_front()
}

/// Transmit one raw Ethernet frame over `wlan0`.
///
/// # Errors
/// Returns `-ENODEV` or `-EIO`.
pub fn transmit_frame(frame: &[u8]) -> Result<(), i64> {
    let mut guard = WIFI.lock();
    let wifi = guard.as_mut().ok_or(-errno::ENODEV)?;
    wifi.transmit_eth(frame)
}

/// Handle a userspace control command written to `/dev/wifi`:
/// - `scan` — trigger a fresh 2.4 GHz active scan
/// - `join <SSID>\t<PASSPHRASE>` (or `join <SSID>` for open) — associate via WPA2-PSK
///
/// Passphrases are never echoed or logged anywhere.
///
/// # Errors
/// Returns `-ENODEV`, `-EINVAL`, or `-EIO`.
pub fn write_control(src: &[u8]) -> Result<usize, i64> {
    let text = core::str::from_utf8(src).map_err(|_| -errno::EINVAL)?;
    let line = text
        .lines()
        .next()
        .unwrap_or("")
        .trim_end_matches(['\r', '\n']);
    let mut guard = WIFI.lock();
    let wifi = guard.as_mut().ok_or(-errno::ENODEV)?;
    if line.trim() == "scan" {
        wifi.start_escan()?;
        return Ok(src.len());
    }
    if let Some(rest) = line.strip_prefix("join ") {
        let (ssid, pass) = rest.split_once('\t').unwrap_or((rest, ""));
        wifi.join_wpa2(ssid, pass)?;
        return Ok(src.len());
    }
    Err(-errno::EINVAL)
}

/// Format `/proc/wifi` status and discovered SSIDs (never includes any passphrase).
#[must_use]
pub fn status_text() -> String {
    let mut out = String::new();
    let mut guard = WIFI.lock();
    if let Some(w) = guard.as_mut() {
        w.poll_rx();
        let m = w.mac;
        let _ = writeln!(
            out,
            "ready=true chip={:#06x} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
            w.chip_id, m[0], m[1], m[2], m[3], m[4], m[5],
        );
        let _ = writeln!(
            out,
            "link={} associated={} psk_keyed={} ssid={}",
            is_link_up(),
            w.associated,
            w.psk_keyed,
            if w.connected_ssid.is_empty() {
                "none"
            } else {
                w.connected_ssid.as_str()
            },
        );
        let _ = writeln!(
            out,
            "fw={} tx_packets={} rx_packets={} last_event={}",
            w.fw_version,
            TX_PACKETS.load(Ordering::Relaxed),
            RX_PACKETS.load(Ordering::Relaxed),
            w.last_event,
        );
        let _ = writeln!(out, "scan_count={}", w.scan_results.len());
        for ap in &w.scan_results {
            let b = ap.bssid;
            let _ = writeln!(
                out,
                "ap ch={:<2} rssi={:<4} sec={} bssid={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} ssid={}",
                ap.channel,
                ap.rssi,
                if ap.secure { "wpa2" } else { "open" },
                b[0],
                b[1],
                b[2],
                b[3],
                b[4],
                b[5],
                ap.ssid,
            );
        }
    } else {
        let _ = writeln!(out, "ready=false");
    }
    out
}

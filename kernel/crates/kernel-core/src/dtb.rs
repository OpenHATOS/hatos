//! Zero-allocation, `FDT_NOP`-safe Flattened Device Tree (DTB) parser for
//! BCM2837 / Raspberry Pi 3 B and QEMU `raspi3b`.
//!
//! Both QEMU and Raspberry Pi firmware (`start.elf`) edit DTBs in place using
//! `FDT_NOP` tokens (for `-append`, `/memory` updates, and `dtoverlay=` patching).
//! This parser skips `FDT_NOP` tokens at every point in the structure block and
//! never panics on malformed input.

/// Maximum number of physical memory regions recorded from `/memory`.
pub const MAX_MEMORY_REGIONS: usize = 8;
/// Maximum number of reserved physical memory ranges recorded from FDT reservations.
pub const MAX_RESERVED_REGIONS: usize = 16;
/// Maximum supported CPUs (Raspberry Pi 3 B has 4 Cortex-A53 cores).
pub const MAX_CPUS: usize = 4;

/// Default BCM2837 peripheral physical addresses used only as fallbacks if absent from DTB.
pub const DEFAULT_PL011_BASE: u64 = 0x3f20_1000;
pub const DEFAULT_LOCAL_INTC_BASE: u64 = 0x4000_0000;
pub const DEFAULT_ARMCTRL_INTC_BASE: u64 = 0x3f00_b200;
pub const DEFAULT_RNG_BASE: u64 = 0x3f10_4000;
pub const DEFAULT_PM_BASE: u64 = 0x3f10_0000;
pub const DEFAULT_MAILBOX_BASE: u64 = 0x3f00_b880;
pub const DEFAULT_DWC2_BASE: u64 = 0x3f98_0000;
pub const DEFAULT_CPU_RELEASE_ADDRS: [u64; MAX_CPUS] = [0xd8, 0xe0, 0xe8, 0xf0];

const FDT_MAGIC: u32 = 0xd00d_feed;
const FDT_BEGIN_NODE: u32 = 1;
const FDT_END_NODE: u32 = 2;
const FDT_PROP: u32 = 3;
const FDT_NOP: u32 = 4;
const FDT_END: u32 = 9;
const MAX_DEPTH: usize = 16;

/// A physical `[base, base + size)` memory range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PhysRange {
    pub base: u64,
    pub size: u64,
}

/// Fixed-capacity UTF-8 string buffer for pre-allocator boot metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixedStr<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> Default for FixedStr<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> FixedStr<N> {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }

    pub fn set(&mut self, text: &str) {
        let bytes = text.as_bytes();
        let mut valid_len = bytes.len().min(N);
        while valid_len > 0 && core::str::from_utf8(&bytes[..valid_len]).is_err() {
            valid_len -= 1;
        }
        self.buf[..valid_len].copy_from_slice(&bytes[..valid_len]);
        self.len = valid_len;
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

/// Hardware topology discovered from the Flattened Device Tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoardInfo {
    pub model: FixedStr<64>,
    pub bootargs: FixedStr<512>,
    pub memory_regions: [PhysRange; MAX_MEMORY_REGIONS],
    pub memory_region_count: usize,
    pub reserved_regions: [PhysRange; MAX_RESERVED_REGIONS],
    pub reserved_region_count: usize,
    pub cpu_count: usize,
    pub cpu_release_addrs: [u64; MAX_CPUS],
    pub pl011_base: u64,
    pub local_intc_base: u64,
    pub armctrl_intc_base: u64,
    pub rng_base: u64,
    pub pm_base: u64,
    pub mailbox_base: u64,
    pub dwc2_base: u64,
    pub initrd: PhysRange,
}

impl Default for BoardInfo {
    fn default() -> Self {
        Self {
            model: FixedStr::new(),
            bootargs: FixedStr::new(),
            memory_regions: [PhysRange::default(); MAX_MEMORY_REGIONS],
            memory_region_count: 0,
            reserved_regions: [PhysRange::default(); MAX_RESERVED_REGIONS],
            reserved_region_count: 0,
            cpu_count: 1,
            cpu_release_addrs: DEFAULT_CPU_RELEASE_ADDRS,
            pl011_base: DEFAULT_PL011_BASE,
            local_intc_base: DEFAULT_LOCAL_INTC_BASE,
            armctrl_intc_base: DEFAULT_ARMCTRL_INTC_BASE,
            rng_base: DEFAULT_RNG_BASE,
            pm_base: DEFAULT_PM_BASE,
            mailbox_base: DEFAULT_MAILBOX_BASE,
            dwc2_base: DEFAULT_DWC2_BASE,
            initrd: PhysRange::default(),
        }
    }
}

impl BoardInfo {
    #[must_use]
    pub fn memory(&self) -> &[PhysRange] {
        &self.memory_regions[..self.memory_region_count]
    }

    #[must_use]
    pub fn reserved(&self) -> &[PhysRange] {
        &self.reserved_regions[..self.reserved_region_count]
    }

    fn push_memory(&mut self, range: PhysRange) {
        if range.size > 0 && self.memory_region_count < MAX_MEMORY_REGIONS {
            self.memory_regions[self.memory_region_count] = range;
            self.memory_region_count += 1;
        }
    }

    fn push_reserved(&mut self, range: PhysRange) {
        if range.size > 0 && self.reserved_region_count < MAX_RESERVED_REGIONS {
            self.reserved_regions[self.reserved_region_count] = range;
            self.reserved_region_count += 1;
        }
    }
}

/// Errors returned while parsing a Device Tree Blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DtbError {
    BadMagic,
    Truncated,
    MalformedStruct,
}

#[derive(Clone, Copy)]
struct BusRange {
    child_base: u64,
    parent_base: u64,
    size: u64,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum DeviceKind {
    #[default]
    Other,
    Memory,
    Cpu,
    Pl011,
    LocalIntc,
    ArmCtrlIntc,
    Rng,
    PmWatchdog,
    Mailbox,
    Dwc2,
}

#[derive(Clone, Copy, Default)]
struct NodeState<'a> {
    name: &'a str,
    address_cells: usize,
    size_cells: usize,
    kind: DeviceKind,
    reg_raw: Option<&'a [u8]>,
    cpu_release_addr: Option<u64>,
    initrd_start: Option<u64>,
    initrd_end: Option<u64>,
}

const fn align4(value: usize) -> usize {
    (value + 3) & !3
}

fn read_be_u32(bytes: &[u8], offset: usize) -> Result<u32, DtbError> {
    let slice = bytes.get(offset..offset + 4).ok_or(DtbError::Truncated)?;
    Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_be_u64(bytes: &[u8], offset: usize) -> Result<u64, DtbError> {
    let slice = bytes.get(offset..offset + 8).ok_or(DtbError::Truncated)?;
    Ok(u64::from_be_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn read_cstr(bytes: &[u8], start: usize) -> Result<(&str, usize), DtbError> {
    let tail = bytes.get(start..).ok_or(DtbError::Truncated)?;
    let nul = tail
        .iter()
        .position(|&b| b == 0)
        .ok_or(DtbError::Truncated)?;
    let text = core::str::from_utf8(&tail[..nul]).map_err(|_| DtbError::MalformedStruct)?;
    Ok((text, nul + 1))
}

fn parse_be_cells(bytes: &[u8], offset: usize, cells: usize) -> Option<u64> {
    match cells {
        1 => read_be_u32(bytes, offset).ok().map(u64::from),
        2 => read_be_u64(bytes, offset).ok(),
        _ => None,
    }
}

fn compat_contains(value: &[u8], target: &str) -> bool {
    value
        .split(|&b| b == 0)
        .any(|item| item == target.as_bytes())
}

fn parse_cstr_prop(value: &[u8]) -> Option<&str> {
    let end = value.iter().position(|&b| b == 0).unwrap_or(value.len());
    core::str::from_utf8(&value[..end]).ok()
}

fn translate_bus(raw: u64, soc_range: Option<BusRange>) -> u64 {
    if let Some(range) = soc_range
        && raw >= range.child_base
        && raw < range.child_base.saturating_add(range.size)
    {
        return range.parent_base + (raw - range.child_base);
    }
    raw
}

fn apply_property<'a>(
    prop_name: &str,
    value: &'a [u8],
    depth: usize,
    parent_cells: usize,
    node: &mut NodeState<'a>,
    soc_range: &mut Option<BusRange>,
    info: &mut BoardInfo,
) {
    match prop_name {
        "#address-cells" => {
            if let Ok(cells) = read_be_u32(value, 0) {
                node.address_cells = cells as usize;
            }
        }
        "#size-cells" => {
            if let Ok(cells) = read_be_u32(value, 0) {
                node.size_cells = cells as usize;
            }
        }
        "model" if depth == 1 => {
            if let Some(model) = parse_cstr_prop(value) {
                info.model.set(model);
            }
        }
        "bootargs" if depth == 2 && node.name == "chosen" => {
            if let Some(args) = parse_cstr_prop(value) {
                info.bootargs.set(args);
            }
        }
        "linux,initrd-start" if depth == 2 && node.name == "chosen" => {
            node.initrd_start = match value.len() {
                4 => read_be_u32(value, 0).ok().map(u64::from),
                8 => read_be_u64(value, 0).ok(),
                _ => None,
            };
        }
        "linux,initrd-end" if depth == 2 && node.name == "chosen" => {
            node.initrd_end = match value.len() {
                4 => read_be_u32(value, 0).ok().map(u64::from),
                8 => read_be_u64(value, 0).ok(),
                _ => None,
            };
        }
        "device_type" => match parse_cstr_prop(value) {
            Some("cpu") => node.kind = DeviceKind::Cpu,
            Some("memory") => node.kind = DeviceKind::Memory,
            _ => {}
        },
        "compatible" => {
            if compat_contains(value, "arm,pl011") {
                node.kind = DeviceKind::Pl011;
            } else if compat_contains(value, "brcm,bcm2836-l1-intc") {
                node.kind = DeviceKind::LocalIntc;
            } else if compat_contains(value, "brcm,bcm2836-armctrl-ic") {
                node.kind = DeviceKind::ArmCtrlIntc;
            } else if compat_contains(value, "brcm,bcm2835-rng") {
                node.kind = DeviceKind::Rng;
            } else if compat_contains(value, "brcm,bcm2835-pm-wdt")
                || compat_contains(value, "brcm,bcm2835-pm")
            {
                node.kind = DeviceKind::PmWatchdog;
            } else if compat_contains(value, "brcm,bcm2835-mbox") {
                node.kind = DeviceKind::Mailbox;
            } else if compat_contains(value, "brcm,bcm2708-usb")
                || compat_contains(value, "brcm,bcm2835-usb")
                || compat_contains(value, "snps,dwc2")
            {
                node.kind = DeviceKind::Dwc2;
            }
        }
        "reg" => node.reg_raw = Some(value),
        "cpu-release-addr" => {
            node.cpu_release_addr = match value.len() {
                4 => read_be_u32(value, 0).ok().map(u64::from),
                8 => read_be_u64(value, 0).ok(),
                _ => None,
            };
        }
        "ranges" if node.name == "soc" && value.len() >= 12 => {
            let child_cells = node.address_cells.max(1);
            let size_cells = node.size_cells.max(1);
            if let (Some(child_base), Some(parent_base), Some(size)) = (
                parse_be_cells(value, 0, child_cells),
                parse_be_cells(value, child_cells * 4, parent_cells),
                parse_be_cells(value, (child_cells + parent_cells) * 4, size_cells),
            ) {
                *soc_range = Some(BusRange {
                    child_base,
                    parent_base,
                    size,
                });
            }
        }
        _ => {}
    }
}

fn push_reg_ranges(
    reg: &[u8],
    addr_cells: usize,
    size_cells: usize,
    mut push: impl FnMut(PhysRange),
) {
    let entry_bytes = (addr_cells + size_cells) * 4;
    if entry_bytes == 0 {
        return;
    }
    let mut off = 0;
    while off + entry_bytes <= reg.len() {
        if let (Some(base), Some(size)) = (
            parse_be_cells(reg, off, addr_cells),
            parse_be_cells(reg, off + addr_cells * 4, size_cells),
        ) {
            push(PhysRange { base, size });
        }
        off += entry_bytes;
    }
}

fn finish_node(
    stack: &[NodeState<'_>],
    depth: usize,
    soc_range: Option<BusRange>,
    info: &mut BoardInfo,
) {
    let node = stack[depth - 1];
    let parent = if depth >= 2 {
        Some(stack[depth - 2])
    } else {
        None
    };
    let parent_addr_cells = parent.map_or(2, |p| p.address_cells);
    let parent_size_cells = parent.map_or(1, |p| p.size_cells);
    let in_soc = stack[..depth - 1].iter().any(|n| n.name == "soc");
    let in_reserved = parent.is_some_and(|p| p.name == "reserved-memory");
    let in_cpus = parent.is_some_and(|p| p.name == "cpus");

    if depth == 2 && node.name == "chosen" {
        if let (Some(start), Some(end)) = (node.initrd_start, node.initrd_end)
            && end > start
        {
            info.initrd = PhysRange {
                base: start,
                size: end - start,
            };
        }
        return;
    }

    let Some(reg) = node.reg_raw else {
        return;
    };

    if in_reserved {
        push_reg_ranges(reg, parent_addr_cells, parent_size_cells, |r| {
            info.push_reserved(r);
        });
        return;
    }
    if depth == 2 && (node.kind == DeviceKind::Memory || node.name.starts_with("memory")) {
        push_reg_ranges(reg, parent_addr_cells, parent_size_cells, |r| {
            info.push_memory(r);
        });
        return;
    }
    if in_cpus
        && (node.kind == DeviceKind::Cpu || node.name.starts_with("cpu@") || node.name == "cpu")
        && let Some(id_u64) = parse_be_cells(reg, 0, parent_addr_cells)
        && let Ok(id) = usize::try_from(id_u64)
        && id < MAX_CPUS
    {
        if let Some(release) = node.cpu_release_addr {
            info.cpu_release_addrs[id] = release;
        }
        info.cpu_count = info.cpu_count.max(id + 1);
        return;
    }

    if let Some(raw_base) = parse_be_cells(reg, 0, parent_addr_cells) {
        let phys = if in_soc {
            translate_bus(raw_base, soc_range)
        } else {
            raw_base
        };
        match node.kind {
            DeviceKind::Pl011 => info.pl011_base = phys,
            DeviceKind::LocalIntc => info.local_intc_base = phys,
            DeviceKind::ArmCtrlIntc => info.armctrl_intc_base = phys,
            DeviceKind::Rng => info.rng_base = phys,
            DeviceKind::PmWatchdog => info.pm_base = phys,
            DeviceKind::Mailbox => info.mailbox_base = phys,
            DeviceKind::Dwc2 => info.dwc2_base = phys,
            DeviceKind::Other | DeviceKind::Memory | DeviceKind::Cpu => {}
        }
    }
}

/// Parse a Flattened Device Tree Blob into [`BoardInfo`].
///
/// # Errors
/// Returns [`DtbError`] if the header magic, bounds, or token structure are invalid.
pub fn parse_dtb(bytes: &[u8]) -> Result<BoardInfo, DtbError> {
    if bytes.len() < 40 {
        return Err(DtbError::Truncated);
    }
    if read_be_u32(bytes, 0)? != FDT_MAGIC {
        return Err(DtbError::BadMagic);
    }
    let totalsize = read_be_u32(bytes, 4)? as usize;
    let off_dt_struct = read_be_u32(bytes, 8)? as usize;
    let off_dt_strings = read_be_u32(bytes, 12)? as usize;
    let off_mem_rsvmap = read_be_u32(bytes, 16)? as usize;
    let size_dt_strings = read_be_u32(bytes, 32)? as usize;
    let size_dt_struct = read_be_u32(bytes, 36)? as usize;

    if totalsize > bytes.len() {
        return Err(DtbError::Truncated);
    }
    let structs_end = off_dt_struct
        .checked_add(size_dt_struct)
        .ok_or(DtbError::Truncated)?;
    let strings_end = off_dt_strings
        .checked_add(size_dt_strings)
        .ok_or(DtbError::Truncated)?;
    let structs = bytes
        .get(off_dt_struct..structs_end)
        .ok_or(DtbError::Truncated)?;
    let strings = bytes
        .get(off_dt_strings..strings_end)
        .ok_or(DtbError::Truncated)?;

    let mut info = BoardInfo::default();
    let mut rsv_off = off_mem_rsvmap;
    while rsv_off + 16 <= totalsize {
        let base = read_be_u64(bytes, rsv_off)?;
        let size = read_be_u64(bytes, rsv_off + 8)?;
        if base == 0 && size == 0 {
            break;
        }
        info.push_reserved(PhysRange { base, size });
        rsv_off += 16;
    }

    let mut stack = [NodeState::default(); MAX_DEPTH];
    let mut depth = 0usize;
    let mut soc_range: Option<BusRange> = None;
    let mut off = 0usize;

    while off + 4 <= structs.len() {
        let token = read_be_u32(structs, off)?;
        off += 4;
        match token {
            FDT_NOP => {}
            FDT_BEGIN_NODE => {
                let (name, raw_len) = read_cstr(structs, off)?;
                off = align4(off + raw_len);
                if depth >= MAX_DEPTH {
                    return Err(DtbError::MalformedStruct);
                }
                stack[depth] = NodeState {
                    name,
                    address_cells: 2,
                    size_cells: 1,
                    ..NodeState::default()
                };
                depth += 1;
            }
            FDT_END_NODE => {
                if depth == 0 {
                    return Err(DtbError::MalformedStruct);
                }
                finish_node(&stack, depth, soc_range, &mut info);
                depth -= 1;
            }
            FDT_PROP => {
                let len = read_be_u32(structs, off)? as usize;
                let nameoff = read_be_u32(structs, off + 4)? as usize;
                off += 8;
                let value_end = off.checked_add(len).ok_or(DtbError::Truncated)?;
                let value = structs.get(off..value_end).ok_or(DtbError::Truncated)?;
                off = align4(value_end);
                if depth == 0 {
                    return Err(DtbError::MalformedStruct);
                }
                let (prop_name, _) = read_cstr(strings, nameoff)?;
                let parent_cells = if depth >= 2 {
                    stack[depth - 2].address_cells
                } else {
                    1
                };
                apply_property(
                    prop_name,
                    value,
                    depth,
                    parent_cells,
                    &mut stack[depth - 1],
                    &mut soc_range,
                    &mut info,
                );
            }
            FDT_END => break,
            _ => return Err(DtbError::MalformedStruct),
        }
    }

    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{path::Path, process::Command};

    fn compile_dts() -> Vec<u8> {
        let dts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dts/qemu-raspi3b.dts");
        let output = Command::new("dtc")
            .args(["-I", "dts", "-O", "dtb", "-o", "-"])
            .arg(&dts)
            .output()
            .expect("dtc must be installed on host");
        assert!(
            output.status.success(),
            "dtc failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    #[test]
    fn parses_compiled_qemu_raspi3b_dts() {
        let dtb = compile_dts();
        let info = parse_dtb(&dtb).expect("valid compiled dtb");
        assert_eq!(info.model.as_str(), "Raspberry Pi 3 Model B");
        assert_eq!(
            info.memory(),
            &[PhysRange {
                base: 0,
                size: 0x3c00_0000
            }]
        );
        assert_eq!(info.cpu_count, 4);
        assert_eq!(info.cpu_release_addrs, [0xd8, 0xe0, 0xe8, 0xf0]);
        assert_eq!(info.pl011_base, 0x3f20_1000);
        assert_eq!(info.local_intc_base, 0x4000_0000);
        assert_eq!(info.armctrl_intc_base, 0x3f00_b200);
        assert_eq!(info.rng_base, 0x3f10_4000);
    }

    #[test]
    fn skips_fdt_nop_tokens_inserted_by_qemu_or_firmware() {
        let orig = compile_dts();
        let off_struct = read_be_u32(&orig, 8).unwrap() as usize;
        let off_strings = read_be_u32(&orig, 12).unwrap() as usize;
        let size_struct = read_be_u32(&orig, 36).unwrap() as usize;

        let nop_bytes = 16usize;
        let mut patched = Vec::with_capacity(orig.len() + nop_bytes);
        patched.extend_from_slice(&orig[..off_struct]);
        for _ in 0..4 {
            patched.extend_from_slice(&FDT_NOP.to_be_bytes());
        }
        patched.extend_from_slice(&orig[off_struct..]);

        let new_total = u32::try_from(patched.len()).unwrap();
        let new_strings = u32::try_from(off_strings + nop_bytes).unwrap();
        let new_size_struct = u32::try_from(size_struct + nop_bytes).unwrap();
        patched[4..8].copy_from_slice(&new_total.to_be_bytes());
        patched[12..16].copy_from_slice(&new_strings.to_be_bytes());
        patched[36..40].copy_from_slice(&new_size_struct.to_be_bytes());

        let info = parse_dtb(&patched).expect("valid dtb with FDT_NOP tokens");
        assert_eq!(info.cpu_count, 4);
        assert_eq!(info.pl011_base, 0x3f20_1000);
    }

    #[test]
    fn parses_chosen_initrd_range() {
        use std::io::Write;
        use std::process::Stdio;

        let dts = r#"
            /dts-v1/;
            / {
                #address-cells = <1>;
                #size-cells = <1>;
                chosen {
                    bootargs = "console=ttyAMA0,115200";
                    linux,initrd-start = <0x08000000>;
                    linux,initrd-end = <0x087a0000>;
                };
            };
        "#;
        let mut child = Command::new("dtc")
            .args(["-I", "dts", "-O", "dtb", "-o", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("dtc must be installed on host");
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(dts.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());

        let info = parse_dtb(&output.stdout).expect("valid synthetic dtb");
        assert_eq!(
            info.initrd,
            PhysRange {
                base: 0x0800_0000,
                size: 0x007a_0000,
            }
        );
    }
    #[test]
    fn memory_typed_reserved_node_remains_reserved_for_allocator() {
        use std::io::Write;
        use std::process::Stdio;
        let dts = r#"/dts-v1/; / { #address-cells = <1>; #size-cells = <1>;
            memory@0 { device_type = "memory"; reg = <0 0x10000>; };
            reserved-memory { #address-cells = <1>; #size-cells = <1>; ranges;
                carveout@2000 { device_type = "memory"; reg = <0x2000 0x2000>; };
            };
        };"#;
        let mut child = Command::new("dtc")
            .args(["-I", "dts", "-O", "dtb", "-o", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(dts.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let info = parse_dtb(&output.stdout).unwrap();
        assert_eq!(
            info.memory(),
            &[PhysRange {
                base: 0,
                size: 0x10000
            }]
        );
        assert_eq!(
            info.reserved(),
            &[PhysRange {
                base: 0x2000,
                size: 0x2000
            }]
        );
        let mut allocator = crate::frame::FrameAllocator::new();
        allocator.init(info.memory(), info.reserved());
        assert_eq!(allocator.alloc_frame(), Some(0x1000));
        assert_eq!(allocator.alloc_frame(), Some(0x4000));
    }
}

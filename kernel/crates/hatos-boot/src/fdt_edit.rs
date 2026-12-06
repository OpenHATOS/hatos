//! Pure-Rust `#![no_std]`, `FDT_NOP`-safe Flattened Device Tree (DTB) editor.
//!
//! Mirrors U-Boot's `fdt_open_into()` / `fdt_setprop()` / `fdt_chosen()` so
//! `hatos-boot` can patch `/chosen/bootargs`, `linux,initrd-start`, and
//! `linux,initrd-end` before `booti` handoff, and inspect/edit properties via `fdt`.

extern crate alloc;

use alloc::vec::Vec;

const FDT_MAGIC: u32 = 0xd00d_feed;
const FDT_HEADER_SIZE: usize = 40;
const FDT_BEGIN_NODE: u32 = 1;
const FDT_END_NODE: u32 = 2;
const FDT_PROP: u32 = 3;
const FDT_NOP: u32 = 4;
const FDT_END: u32 = 9;

/// Errors returned while parsing or editing a Flattened Device Tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FdtError {
    /// Input blob is shorter than the 40-byte FDT header.
    TooShort,
    /// Header magic is not `0xd00d_feed`.
    BadMagic,
    /// Header offsets/sizes are misaligned or out of bounds.
    MalformedHeader,
    /// Structure block is truncated or contains an unknown token.
    MalformedStruct,
    /// Requested node path does not exist (and is not `/chosen`).
    NodeNotFound,
}

/// Editable in-memory representation of a v17 Flattened Device Tree.
#[derive(Debug, Clone)]
pub struct FdtEditor {
    boot_cpuid_phys: u32,
    mem_rsvmap: Vec<u8>,
    struct_block: Vec<u8>,
    strings_block: Vec<u8>,
}

impl FdtEditor {
    /// Parse an existing DTB binary into an editable [`FdtEditor`].
    ///
    /// # Errors
    ///
    /// Returns [`FdtError`] if the header magic, offsets, or sizes are invalid.
    pub fn from_blob(blob: &[u8]) -> Result<Self, FdtError> {
        if blob.len() < FDT_HEADER_SIZE {
            return Err(FdtError::TooShort);
        }
        let magic = read_be32(blob, 0);
        if magic != FDT_MAGIC {
            return Err(FdtError::BadMagic);
        }
        let totalsize = read_be32(blob, 4) as usize;
        let off_dt_struct = read_be32(blob, 8) as usize;
        let off_dt_strings = read_be32(blob, 12) as usize;
        let off_mem_rsvmap = read_be32(blob, 16) as usize;
        let boot_cpuid_phys = read_be32(blob, 28);
        let size_dt_strings = read_be32(blob, 32) as usize;
        let size_dt_struct = read_be32(blob, 36) as usize;

        if totalsize > blob.len()
            || off_dt_struct < FDT_HEADER_SIZE
            || off_mem_rsvmap < FDT_HEADER_SIZE
            || !off_dt_struct.is_multiple_of(4)
            || !off_mem_rsvmap.is_multiple_of(8)
            || !size_dt_struct.is_multiple_of(4)
        {
            return Err(FdtError::MalformedHeader);
        }

        let struct_end = off_dt_struct
            .checked_add(size_dt_struct)
            .ok_or(FdtError::MalformedHeader)?;
        let strings_end = off_dt_strings
            .checked_add(size_dt_strings)
            .ok_or(FdtError::MalformedHeader)?;
        if struct_end > totalsize || strings_end > totalsize || off_mem_rsvmap > totalsize {
            return Err(FdtError::MalformedHeader);
        }

        // Copy mem_rsvmap up to and including its (0, 0) 16-byte terminator.
        let mut rsv_pos = off_mem_rsvmap;
        while rsv_pos + 16 <= totalsize {
            let addr = u64::from_be_bytes([
                blob[rsv_pos],
                blob[rsv_pos + 1],
                blob[rsv_pos + 2],
                blob[rsv_pos + 3],
                blob[rsv_pos + 4],
                blob[rsv_pos + 5],
                blob[rsv_pos + 6],
                blob[rsv_pos + 7],
            ]);
            let size = u64::from_be_bytes([
                blob[rsv_pos + 8],
                blob[rsv_pos + 9],
                blob[rsv_pos + 10],
                blob[rsv_pos + 11],
                blob[rsv_pos + 12],
                blob[rsv_pos + 13],
                blob[rsv_pos + 14],
                blob[rsv_pos + 15],
            ]);
            rsv_pos += 16;
            if addr == 0 && size == 0 {
                break;
            }
        }

        Ok(Self {
            boot_cpuid_phys,
            mem_rsvmap: blob[off_mem_rsvmap..rsv_pos].to_vec(),
            struct_block: blob[off_dt_struct..struct_end].to_vec(),
            strings_block: blob[off_dt_strings..strings_end].to_vec(),
        })
    }

    /// Look up a property value inside `node_path` (for example `"/chosen"`, `"bootargs"`).
    #[must_use]
    pub fn get_prop(&self, node_path: &str, prop_name: &str) -> Option<&[u8]> {
        let span = self.find_node_span(node_path).ok()?;
        let mut pos = span.props_start;
        while pos + 4 <= self.struct_block.len() {
            let token = read_be32(&self.struct_block, pos);
            match token {
                FDT_NOP => pos += 4,
                FDT_PROP => {
                    if pos + 12 > self.struct_block.len() {
                        return None;
                    }
                    let val_len = read_be32(&self.struct_block, pos + 4) as usize;
                    let nameoff = read_be32(&self.struct_block, pos + 8) as usize;
                    let val_start = pos + 12;
                    let val_end = val_start.checked_add(val_len)?;
                    if val_end > self.struct_block.len() {
                        return None;
                    }
                    if self.string_at(nameoff) == Some(prop_name) {
                        return Some(&self.struct_block[val_start..val_end]);
                    }
                    pos = align4(val_end);
                }
                _ => break,
            }
        }
        None
    }

    /// Set or insert a property on `node_path` (creating `/chosen` if absent).
    ///
    /// # Errors
    ///
    /// Returns [`FdtError::NodeNotFound`] or [`FdtError::MalformedStruct`].
    pub fn set_prop(
        &mut self,
        node_path: &str,
        prop_name: &str,
        value: &[u8],
    ) -> Result<(), FdtError> {
        let span = match self.find_node_span(node_path) {
            Ok(s) => s,
            Err(FdtError::NodeNotFound) if node_path == "/chosen" => {
                self.insert_chosen_node()?;
                self.find_node_span("/chosen")?
            }
            Err(err) => return Err(err),
        };

        let nameoff = self.intern_string(prop_name);
        let mut new_prop = Vec::with_capacity(12 + align4(value.len()));
        new_prop.extend_from_slice(&FDT_PROP.to_be_bytes());
        let val_len_u32 = u32::try_from(value.len()).map_err(|_| FdtError::MalformedStruct)?;
        new_prop.extend_from_slice(&val_len_u32.to_be_bytes());
        new_prop.extend_from_slice(&nameoff.to_be_bytes());
        new_prop.extend_from_slice(value);
        while new_prop.len() % 4 != 0 {
            new_prop.push(0);
        }

        // Check if property already exists in this node.
        let mut pos = span.props_start;
        while pos + 4 <= self.struct_block.len() {
            let token = read_be32(&self.struct_block, pos);
            match token {
                FDT_NOP => pos += 4,
                FDT_PROP => {
                    if pos + 12 > self.struct_block.len() {
                        return Err(FdtError::MalformedStruct);
                    }
                    let val_len = read_be32(&self.struct_block, pos + 4) as usize;
                    let existing_nameoff = read_be32(&self.struct_block, pos + 8) as usize;
                    let entry_end = align4(pos + 12 + val_len);
                    if entry_end > self.struct_block.len() {
                        return Err(FdtError::MalformedStruct);
                    }
                    if self.string_at(existing_nameoff) == Some(prop_name) {
                        self.struct_block.splice(pos..entry_end, new_prop);
                        return Ok(());
                    }
                    pos = entry_end;
                }
                _ => break,
            }
        }

        // Insert new property at the beginning of the node's property list.
        self.struct_block
            .splice(span.props_start..span.props_start, new_prop);
        Ok(())
    }

    /// Set `/chosen/bootargs` to a NUL-terminated UTF-8 kernel command line.
    ///
    /// # Errors
    ///
    /// Returns [`FdtError`] if the DTB structure is malformed.
    pub fn set_bootargs(&mut self, bootargs: &str) -> Result<(), FdtError> {
        let mut bytes = Vec::with_capacity(bootargs.len() + 1);
        bytes.extend_from_slice(bootargs.as_bytes());
        bytes.push(0);
        self.set_prop("/chosen", "bootargs", &bytes)
    }

    /// Set `/chosen/linux,initrd-start` and `/chosen/linux,initrd-end` as big-endian `u64`.
    ///
    /// # Errors
    ///
    /// Returns [`FdtError`] if the DTB structure is malformed.
    pub fn set_initrd(&mut self, start: u64, end: u64) -> Result<(), FdtError> {
        self.set_prop("/chosen", "linux,initrd-start", &start.to_be_bytes())?;
        self.set_prop("/chosen", "linux,initrd-end", &end.to_be_bytes())
    }

    /// Serialize the edited FDT back into an 8-byte-aligned v17 DTB binary.
    #[must_use]
    pub fn to_dtb(&self) -> Vec<u8> {
        let off_mem_rsvmap = align8(FDT_HEADER_SIZE);
        let off_dt_struct = align4(off_mem_rsvmap + self.mem_rsvmap.len());
        let off_dt_strings = off_dt_struct + self.struct_block.len();
        let totalsize = align8(off_dt_strings + self.strings_block.len());

        let mut out = Vec::with_capacity(totalsize);
        out.extend_from_slice(&FDT_MAGIC.to_be_bytes());
        out.extend_from_slice(&(u32::try_from(totalsize).unwrap_or(0)).to_be_bytes());
        out.extend_from_slice(&(u32::try_from(off_dt_struct).unwrap_or(0)).to_be_bytes());
        out.extend_from_slice(&(u32::try_from(off_dt_strings).unwrap_or(0)).to_be_bytes());
        out.extend_from_slice(&(u32::try_from(off_mem_rsvmap).unwrap_or(0)).to_be_bytes());
        out.extend_from_slice(&17u32.to_be_bytes()); // version
        out.extend_from_slice(&16u32.to_be_bytes()); // last_comp_version
        out.extend_from_slice(&self.boot_cpuid_phys.to_be_bytes());
        out.extend_from_slice(
            &(u32::try_from(self.strings_block.len()).unwrap_or(0)).to_be_bytes(),
        );
        out.extend_from_slice(&(u32::try_from(self.struct_block.len()).unwrap_or(0)).to_be_bytes());

        out.resize(off_mem_rsvmap, 0);
        out.extend_from_slice(&self.mem_rsvmap);
        out.resize(off_dt_struct, 0);
        out.extend_from_slice(&self.struct_block);
        out.extend_from_slice(&self.strings_block);
        out.resize(totalsize, 0);
        out
    }

    fn string_at(&self, offset: usize) -> Option<&str> {
        if offset >= self.strings_block.len() {
            return None;
        }
        let tail = &self.strings_block[offset..];
        let nul = tail.iter().position(|&b| b == 0)?;
        core::str::from_utf8(&tail[..nul]).ok()
    }

    fn intern_string(&mut self, name: &str) -> u32 {
        let needle = name.as_bytes();
        let mut pos = 0;
        while pos < self.strings_block.len() {
            let tail = &self.strings_block[pos..];
            let Some(nul) = tail.iter().position(|&b| b == 0) else {
                break;
            };
            if &tail[..nul] == needle {
                return u32::try_from(pos).unwrap_or(0);
            }
            pos += nul + 1;
        }
        let off = u32::try_from(self.strings_block.len()).unwrap_or(0);
        self.strings_block.extend_from_slice(needle);
        self.strings_block.push(0);
        off
    }

    fn insert_chosen_node(&mut self) -> Result<(), FdtError> {
        let root_end = self.find_root_end_node()?;
        let mut chosen = Vec::with_capacity(16);
        chosen.extend_from_slice(&FDT_BEGIN_NODE.to_be_bytes());
        chosen.extend_from_slice(b"chosen\0\0");
        chosen.extend_from_slice(&FDT_END_NODE.to_be_bytes());
        self.struct_block.splice(root_end..root_end, chosen);
        Ok(())
    }

    fn find_root_end_node(&self) -> Result<usize, FdtError> {
        let mut pos = 0;
        let mut depth: usize = 0;
        while pos + 4 <= self.struct_block.len() {
            let token = read_be32(&self.struct_block, pos);
            pos += 4;
            match token {
                FDT_NOP => {}
                FDT_BEGIN_NODE => {
                    let nul = self.struct_block[pos..]
                        .iter()
                        .position(|&b| b == 0)
                        .ok_or(FdtError::MalformedStruct)?;
                    pos = align4(pos + nul + 1);
                    depth += 1;
                }
                FDT_END_NODE => {
                    if depth == 1 {
                        return Ok(pos - 4);
                    }
                    depth = depth.checked_sub(1).ok_or(FdtError::MalformedStruct)?;
                }
                FDT_PROP => {
                    if pos + 8 > self.struct_block.len() {
                        return Err(FdtError::MalformedStruct);
                    }
                    let val_len = read_be32(&self.struct_block, pos) as usize;
                    pos = align4(pos + 8 + val_len);
                }
                FDT_END => break,
                _ => return Err(FdtError::MalformedStruct),
            }
        }
        Err(FdtError::MalformedStruct)
    }

    fn find_node_span(&self, target_path: &str) -> Result<NodeSpan, FdtError> {
        let components: Vec<&str> = target_path.split('/').filter(|s| !s.is_empty()).collect();
        let mut stack: Vec<&str> = Vec::new();
        let mut pos = 0;

        while pos + 4 <= self.struct_block.len() {
            let token = read_be32(&self.struct_block, pos);
            pos += 4;
            match token {
                FDT_NOP => {}
                FDT_BEGIN_NODE => {
                    let nul = self.struct_block[pos..]
                        .iter()
                        .position(|&b| b == 0)
                        .ok_or(FdtError::MalformedStruct)?;
                    let name = core::str::from_utf8(&self.struct_block[pos..pos + nul])
                        .map_err(|_| FdtError::MalformedStruct)?;
                    pos = align4(pos + nul + 1);
                    if !name.is_empty() {
                        stack.push(name);
                    }
                    if stack == components {
                        return Ok(NodeSpan { props_start: pos });
                    }
                }
                FDT_END_NODE => {
                    let _ = stack.pop();
                }
                FDT_PROP => {
                    if pos + 8 > self.struct_block.len() {
                        return Err(FdtError::MalformedStruct);
                    }
                    let val_len = read_be32(&self.struct_block, pos) as usize;
                    pos = align4(pos + 8 + val_len);
                }
                FDT_END => break,
                _ => return Err(FdtError::MalformedStruct),
            }
        }
        Err(FdtError::NodeNotFound)
    }
}

struct NodeSpan {
    props_start: usize,
}

fn read_be32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

const fn align4(v: usize) -> usize {
    (v + 3) & !3
}

const fn align8(v: usize) -> usize {
    (v + 7) & !7
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn unique_tmp_dtb(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("hatos-boot-{tag}-{}-{id}.dtb", std::process::id()))
    }

    fn compile_qemu_dtb() -> Vec<u8> {
        let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let dts = manifest_dir.join("../../dts/qemu-raspi3b.dts");
        let out = unique_tmp_dtb("fdt-test");
        let status = Command::new("dtc")
            .args(["-q", "-I", "dts", "-O", "dtb", "-o"])
            .arg(&out)
            .arg(&dts)
            .status()
            .expect("run dtc");
        assert!(status.success(), "dtc failed");
        let bytes = std::fs::read(&out).expect("read dtb");
        let _ = std::fs::remove_file(&out);
        bytes
    }

    #[test]
    fn patches_bootargs_and_initrd_and_round_trips_through_kernel_core_and_dtc() {
        let original = compile_qemu_dtb();
        let mut editor = FdtEditor::from_blob(&original).expect("parse qemu dtb");

        let new_args = "console=ttyAMA0,115200 rdinit=/init hatos.root=LABEL=hatos-root-a";
        editor.set_bootargs(new_args).expect("set bootargs");
        editor
            .set_initrd(0x0800_0000, 0x0820_0000)
            .expect("set initrd");

        assert_eq!(
            editor.get_prop("/chosen", "bootargs"),
            Some(b"console=ttyAMA0,115200 rdinit=/init hatos.root=LABEL=hatos-root-a\0".as_slice())
        );

        let patched = editor.to_dtb();
        assert_eq!(patched.len() % 8, 0);

        // Parse with kernel-core's FDT_NOP-safe DTB parser.
        let info = kernel_core::dtb::parse_dtb(&patched).expect("kernel-core parse");
        assert_eq!(info.bootargs.as_str(), new_args);
        assert_eq!(info.initrd.base, 0x0800_0000);
        assert_eq!(info.initrd.size, 0x0020_0000);
        assert_eq!(info.model.as_str(), "Raspberry Pi 3 Model B");
        assert_eq!(info.cpu_count, 4);

        // Validate binary integrity with dtc -I dtb -O dts.
        let out = unique_tmp_dtb("patched");
        std::fs::write(&out, &patched).expect("write patched dtb");
        let verify = Command::new("dtc")
            .args(["-q", "-I", "dtb", "-O", "dts"])
            .arg(&out)
            .output()
            .expect("verify with dtc");
        let _ = std::fs::remove_file(&out);
        assert!(
            verify.status.success(),
            "dtc rejected patched DTB: {}",
            String::from_utf8_lossy(&verify.stderr)
        );
        let dts_text = String::from_utf8_lossy(&verify.stdout);
        assert!(dts_text.contains(new_args));
    }

    #[test]
    fn updates_existing_property_in_place_both_growing_and_shrinking() {
        let original = compile_qemu_dtb();
        let mut editor = FdtEditor::from_blob(&original).expect("parse");

        editor.set_bootargs("short").expect("set short");
        let d1 = editor.to_dtb();
        assert_eq!(
            kernel_core::dtb::parse_dtb(&d1)
                .expect("parse 1")
                .bootargs
                .as_str(),
            "short"
        );

        let long_args =
            "console=ttyAMA0,115200 hatos.target=graphical.target hatos.root=LABEL=hatos-root-b";
        editor.set_bootargs(long_args).expect("set long");
        let d2 = editor.to_dtb();
        assert_eq!(
            kernel_core::dtb::parse_dtb(&d2)
                .expect("parse 2")
                .bootargs
                .as_str(),
            long_args
        );
    }

    #[test]
    fn rejects_invalid_dtb_headers() {
        assert_eq!(
            FdtEditor::from_blob(&[0u8; 16]).unwrap_err(),
            FdtError::TooShort
        );
        let mut bad = [0u8; 64];
        bad[0..4].copy_from_slice(&0x1234_5678u32.to_be_bytes());
        assert_eq!(FdtEditor::from_blob(&bad).unwrap_err(), FdtError::BadMagic);
    }
}

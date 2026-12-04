//! Hardware-independent `VideoCore` IV 3D / QPU (`V3D` at `0x3fc0_0000`) register and control-list helpers.

/// BCM2835/BCM2837 `V3D` MMIO physical base address.
pub const V3D_BASE_PA: u64 = 0x3fc0_0000;
/// `V3D_IDENT0` expected magic value (`'V' '3' 'D' 0x02`).
pub const V3D_IDENT0_MAGIC: u32 = 0x0244_3356;

/// `V3D` register offsets.
pub const V3D_IDENT0: usize = 0x000;
pub const V3D_IDENT1: usize = 0x004;
pub const V3D_IDENT2: usize = 0x008;
pub const V3D_L2CACTL: usize = 0x020;
pub const V3D_SLCACTL: usize = 0x024;
pub const V3D_SRQPC: usize = 0x430;
pub const V3D_SRQUA: usize = 0x434;
pub const V3D_SRQUL: usize = 0x438;
pub const V3D_SRQCS: usize = 0x43c;

/// `V3D` Control List packet opcode: Halt.
pub const CL_HALT: u8 = 0;
/// `V3D` Control List packet opcode: Flush.
pub const CL_FLUSH: u8 = 4;
/// `V3D` Control List packet opcode: Clear Colors.
pub const CL_CLEAR_COLORS: u8 = 114;
/// `V3D` Control List packet opcode: Tile Binning Mode Configuration.
pub const CL_TILE_BINNING_CONFIG: u8 = 112;

/// Decoded `V3D_IDENT0..IDENT2` hardware capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct V3dIdent {
    pub tver: u8,
    pub num_slices: u8,
    pub num_qpus_per_slice: u8,
    pub num_tmus_per_slice: u8,
    pub vpm_kb: u8,
}

impl V3dIdent {
    /// Decode `V3D` hardware capability registers, returning `None` if `ident0 != V3D_IDENT0_MAGIC`.
    #[must_use]
    pub const fn from_regs(ident0: u32, ident1: u32, ident2: u32) -> Option<Self> {
        if ident0 != V3D_IDENT0_MAGIC {
            return None;
        }
        let _ = ident2;
        Some(Self {
            tver: ((ident0 >> 24) & 0xff) as u8,
            num_slices: ((ident1 >> 4) & 0x0f) as u8,
            num_qpus_per_slice: ((ident1 >> 8) & 0x0f) as u8,
            num_tmus_per_slice: ((ident1 >> 12) & 0x0f) as u8,
            vpm_kb: ((ident1 >> 28) & 0x0f) as u8,
        })
    }

    /// Total number of QPU shader cores across all slices (`12` on BCM2837).
    #[must_use]
    pub const fn total_qpus(self) -> u16 {
        (self.num_slices as u16) * (self.num_qpus_per_slice as u16)
    }
}

/// Decoded `V3D_SRQCS` QPU scheduler queue status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QpuStatus {
    pub qpus_idle: bool,
    pub queue_len: u8,
    pub completed: u8,
    pub error: bool,
}

impl QpuStatus {
    /// Decode `V3D_SRQCS` register bits.
    #[must_use]
    pub const fn from_srqcs(srqcs: u32) -> Self {
        let queue_len = (srqcs & 0x3f) as u8;
        let completed = ((srqcs >> 16) & 0xff) as u8;
        Self {
            qpus_idle: queue_len == 0,
            queue_len,
            completed,
            error: (srqcs & (1 << 7)) != 0,
        }
    }
}

/// Build a 14-byte `V3D` Control List `Clear Colors` packet (`CL_CLEAR_COLORS`).
#[must_use]
pub fn cl_clear_colors(rgba: u64, zs: u32, stencil: u8) -> [u8; 14] {
    let mut pkt = [0u8; 14];
    pkt[0] = CL_CLEAR_COLORS;
    pkt[1..9].copy_from_slice(&rgba.to_le_bytes());
    let z_bytes = zs.to_le_bytes();
    pkt[9] = z_bytes[0];
    pkt[10] = z_bytes[1];
    pkt[11] = z_bytes[2];
    pkt[12] = stencil;
    pkt[13] = 0;
    pkt
}

/// Build a 16-byte `V3D` Control List `Tile Binning Mode Configuration` packet.
#[must_use]
pub fn cl_tile_binning_config(
    mem_addr: u32,
    mem_size: u32,
    state_addr: u32,
    width_tiles: u8,
    height_tiles: u8,
    flags: u8,
) -> [u8; 16] {
    let mut pkt = [0u8; 16];
    pkt[0] = CL_TILE_BINNING_CONFIG;
    pkt[1..5].copy_from_slice(&mem_addr.to_le_bytes());
    pkt[5..9].copy_from_slice(&mem_size.to_le_bytes());
    pkt[9..13].copy_from_slice(&state_addr.to_le_bytes());
    pkt[13] = width_tiles;
    pkt[14] = height_tiles;
    pkt[15] = flags;
    pkt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_bcm2837_v3d_ident_and_qpu_status() {
        assert_eq!(V3dIdent::from_regs(0, 0, 0), None);
        // BCM2837 typical IDENT1: 1 slice, 4 QPUs/slice * 3? -> test encoded bitfields
        let ident1 = (4 << 28) | (2 << 12) | (4 << 8) | (3 << 4);
        let id = V3dIdent::from_regs(V3D_IDENT0_MAGIC, ident1, 0).expect("valid magic");
        assert_eq!(id.tver, 2);
        assert_eq!(id.num_slices, 3);
        assert_eq!(id.num_qpus_per_slice, 4);
        assert_eq!(id.total_qpus(), 12);

        let st = QpuStatus::from_srqcs(0x0003_0000);
        assert!(st.qpus_idle);
        assert_eq!(st.completed, 3);
        assert!(!st.error);
    }

    #[test]
    fn builds_v3d_control_list_packets() {
        let clr = cl_clear_colors(0x1122_3344_5566_7788, 0x00ff_ffff, 7);
        assert_eq!(clr[0], CL_CLEAR_COLORS);
        assert_eq!(clr[12], 7);

        let bin = cl_tile_binning_config(0xc100_0000, 0x1_0000, 0xc101_0000, 30, 17, 1);
        assert_eq!(bin[0], CL_TILE_BINNING_CONFIG);
        assert_eq!(bin[13], 30);
        assert_eq!(bin[14], 17);
    }
}

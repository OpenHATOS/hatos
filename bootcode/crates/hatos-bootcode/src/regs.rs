//! `VideoCore` IV / BCM2837 register map.
//!
//! Addresses are VPU bus addresses recovered from the closed `bootcode.bin`
//! (behaviour only) and named from the Broadcom `VideoCore` headers vendored by
//! rpi-open-firmware. The VPU sees the ARM peripherals at `0x7e00_0000` and the
//! SDRAM/cache block at `0x7ee0_0000`.

use core::fmt::Write as _;

/// A named register in the `VideoCore` IV address space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Register {
    /// C-style identifier, for example `CM_PLLC`.
    pub name: &'static str,
    /// VPU bus address.
    pub address: u32,
    /// Short description of the block or role.
    pub note: &'static str,
}

/// Registers touched by the closed firmware's bring-up path.
pub const REGISTERS: &[Register] = &[
    // System timer.
    Register {
        name: "ST_BASE",
        address: 0x7e00_3000,
        note: "System timer",
    },
    Register {
        name: "ST_CLO",
        address: 0x7e00_3004,
        note: "System timer free-running counter (1 MHz)",
    },
    // Power manager.
    Register {
        name: "PM_BASE",
        address: 0x7e10_0000,
        note: "Power manager",
    },
    Register {
        name: "PM_RSTS",
        address: 0x7e10_0020,
        note: "Power manager reset state",
    },
    Register {
        name: "PM_SMPS",
        address: 0x7e10_006c,
        note: "Power manager SMPS control",
    },
    // Clock manager.
    Register {
        name: "CM_BASE",
        address: 0x7e10_1000,
        note: "Clock manager",
    },
    Register {
        name: "CM_VPUCTL",
        address: 0x7e10_1008,
        note: "VPU clock control",
    },
    Register {
        name: "CM_VPUDIV",
        address: 0x7e10_100c,
        note: "VPU clock divider",
    },
    Register {
        name: "CM_GP0CTL",
        address: 0x7e10_1070,
        note: "General-purpose clock 0 control",
    },
    Register {
        name: "CM_GP0DIV",
        address: 0x7e10_1074,
        note: "General-purpose clock 0 divider",
    },
    Register {
        name: "CM_GP1CTL",
        address: 0x7e10_1078,
        note: "General-purpose clock 1 control",
    },
    Register {
        name: "CM_GP1DIV",
        address: 0x7e10_107c,
        note: "General-purpose clock 1 divider",
    },
    Register {
        name: "CM_GP2CTL",
        address: 0x7e10_1080,
        note: "General-purpose clock 2 control",
    },
    Register {
        name: "CM_GP2DIV",
        address: 0x7e10_1084,
        note: "General-purpose clock 2 divider",
    },
    Register {
        name: "CM_TCNTCTL",
        address: 0x7e10_10c0,
        note: "Timer-counter clock control",
    },
    Register {
        name: "CM_TIMERCTL",
        address: 0x7e10_10e8,
        note: "System timer clock control",
    },
    Register {
        name: "CM_TIMERDIV",
        address: 0x7e10_10ec,
        note: "System timer clock divider (1 MHz)",
    },
    Register {
        name: "CM_UARTCTL",
        address: 0x7e10_10f0,
        note: "UART clock control",
    },
    Register {
        name: "CM_UARTDIV",
        address: 0x7e10_10f4,
        note: "UART clock divider",
    },
    Register {
        name: "CM_PLLA",
        address: 0x7e10_1104,
        note: "PLL A control",
    },
    Register {
        name: "CM_PLLC",
        address: 0x7e10_1108,
        note: "PLL C control",
    },
    Register {
        name: "CM_PLLD",
        address: 0x7e10_110c,
        note: "PLL D control",
    },
    Register {
        name: "CM_PLLB",
        address: 0x7e10_1170,
        note: "PLL B control",
    },
    Register {
        name: "CM_SDCCTL",
        address: 0x7e10_11a8,
        note: "SDRAM clock control",
    },
    Register {
        name: "CM_SDCDIV",
        address: 0x7e10_11ac,
        note: "SDRAM clock divider",
    },
    // APB2W tap: PLL analog/digital and SMPS/HDMI control.
    Register {
        name: "A2W_SMPS_CTLC0",
        address: 0x7e10_20c0,
        note: "APB2W SMPS control",
    },
    Register {
        name: "A2W_SMPS_LDO0",
        address: 0x7e10_20d0,
        note: "APB2W SMPS LDO 0 (SDRAM)",
    },
    Register {
        name: "A2W_SMPS_LDO1",
        address: 0x7e10_20d4,
        note: "APB2W SMPS LDO 1 (SDRAM)",
    },
    Register {
        name: "A2W_PLLC_DIG0",
        address: 0x7e10_2020,
        note: "PLL C digital 0",
    },
    Register {
        name: "A2W_PLLC_DIG1",
        address: 0x7e10_2024,
        note: "PLL C digital 1",
    },
    Register {
        name: "A2W_PLLC_DIG2",
        address: 0x7e10_2028,
        note: "PLL C digital 2",
    },
    Register {
        name: "A2W_PLLC_DIG3",
        address: 0x7e10_202c,
        note: "PLL C digital 3",
    },
    Register {
        name: "A2W_PLLC_ANA0",
        address: 0x7e10_2030,
        note: "PLL C analog 0",
    },
    Register {
        name: "A2W_PLLC_ANA1",
        address: 0x7e10_2034,
        note: "PLL C analog 1",
    },
    Register {
        name: "A2W_PLLC_ANA2",
        address: 0x7e10_2038,
        note: "PLL C analog 2",
    },
    Register {
        name: "A2W_PLLC_ANA3",
        address: 0x7e10_203c,
        note: "PLL C analog 3",
    },
    Register {
        name: "A2W_PLLC_CTRL",
        address: 0x7e10_2120,
        note: "PLL C control (NDIV, PDIV, PWRDN, PRSTN)",
    },
    Register {
        name: "A2W_PLLC_FRAC",
        address: 0x7e10_2220,
        note: "PLL C fractional divider",
    },
    Register {
        name: "A2W_PLLC_CORE0",
        address: 0x7e10_2620,
        note: "PLL C core 0 output divider",
    },
    Register {
        name: "A2W_PLLD_CTRL",
        address: 0x7e10_2140,
        note: "PLL D control",
    },
    Register {
        name: "A2W_PLLD_FRAC",
        address: 0x7e10_2240,
        note: "PLL D fractional divider",
    },
    Register {
        name: "A2W_XOSC_CTRL",
        address: 0x7e10_2190,
        note: "Crystal oscillator control",
    },
    Register {
        name: "A2W_HDMI_CTL_RCAL",
        address: 0x7e10_2180,
        note: "HDMI RCAL control",
    },
    // GPIO.
    Register {
        name: "GPIO_BASE",
        address: 0x7e20_0000,
        note: "GPIO",
    },
    Register {
        name: "GPFSEL1",
        address: 0x7e20_0004,
        note: "GPIO function select 1 (pins 10-19)",
    },
    Register {
        name: "GPSET0",
        address: 0x7e20_001c,
        note: "GPIO set 0",
    },
    Register {
        name: "GPCLR0",
        address: 0x7e20_0028,
        note: "GPIO clear 0",
    },
    Register {
        name: "GPPUD",
        address: 0x7e20_0094,
        note: "GPIO pull-up/down enable",
    },
    Register {
        name: "GPPUDCLK0",
        address: 0x7e20_0098,
        note: "GPIO pull-up/down clock 0",
    },
    // UARTs and card host.
    Register {
        name: "UART0_BASE",
        address: 0x7e20_1000,
        note: "PL011 UART0",
    },
    Register {
        name: "UART0_DR",
        address: 0x7e20_1000,
        note: "PL011 data register",
    },
    Register {
        name: "UART0_FR",
        address: 0x7e20_1018,
        note: "PL011 flag register",
    },
    Register {
        name: "UART0_IBRD",
        address: 0x7e20_1024,
        note: "PL011 integer baud divisor",
    },
    Register {
        name: "UART0_FBRD",
        address: 0x7e20_1028,
        note: "PL011 fractional baud divisor",
    },
    Register {
        name: "UART0_LCRH",
        address: 0x7e20_102c,
        note: "PL011 line control",
    },
    Register {
        name: "UART0_CR",
        address: 0x7e20_1030,
        note: "PL011 control",
    },
    Register {
        name: "UART0_ICR",
        address: 0x7e20_1044,
        note: "PL011 interrupt clear",
    },
    Register {
        name: "AUX_BASE",
        address: 0x7e21_5000,
        note: "AUX block (mini UART, SPI1, SPI2)",
    },
    Register {
        name: "SDHOST_BASE",
        address: 0x7e20_2000,
        note: "SD host controller",
    },
    Register {
        name: "SH_CMD",
        address: 0x7e20_2000,
        note: "SD host command/status",
    },
    Register {
        name: "SH_ARG",
        address: 0x7e20_2004,
        note: "SD host command argument",
    },
    Register {
        name: "SH_TOUT",
        address: 0x7e20_2008,
        note: "SD host data/command timeout",
    },
    Register {
        name: "SH_CDIV",
        address: 0x7e20_200c,
        note: "SD host clock divider",
    },
    Register {
        name: "SH_HSTS",
        address: 0x7e20_2020,
        note: "SD host interrupt/error status",
    },
    Register {
        name: "SH_VDD",
        address: 0x7e20_2030,
        note: "SD host power control",
    },
    Register {
        name: "SH_EDM",
        address: 0x7e20_2034,
        note: "SD host external data mode / FIFO count",
    },
    Register {
        name: "SH_HCFG",
        address: 0x7e20_2038,
        note: "SD host config (bus width, slow card)",
    },
    Register {
        name: "SH_HBCT",
        address: 0x7e20_203c,
        note: "SD host block count",
    },
    Register {
        name: "SH_DATA",
        address: 0x7e20_2040,
        note: "SD host data FIFO",
    },
    Register {
        name: "SH_HBLC",
        address: 0x7e20_2050,
        note: "SD host block size/count",
    },
    Register {
        name: "OTP_BASE",
        address: 0x7e20_f000,
        note: "OTP (boot mode, serial, board revision)",
    },
    // USB.
    Register {
        name: "USB_BASE",
        address: 0x7e98_0000,
        note: "USB host (dwc2), used for USB/network boot",
    },
    // SDRAM and caches.
    Register {
        name: "SD_BASE",
        address: 0x7ee0_0000,
        note: "SDRAM controller",
    },
    Register {
        name: "SD_CS",
        address: 0x7ee0_0000,
        note: "SDRAM controller status/control",
    },
    Register {
        name: "SD_SA",
        address: 0x7ee0_0004,
        note: "SDRAM controller refresh/addressing",
    },
    Register {
        name: "SD_SB",
        address: 0x7ee0_0008,
        note: "SDRAM controller bank/row/column bits",
    },
    Register {
        name: "SD_SC",
        address: 0x7ee0_000c,
        note: "SDRAM controller timing (RFC/RRD/WR/WTR)",
    },
    Register {
        name: "SD_PT2",
        address: 0x7ee0_0010,
        note: "SDRAM controller power-up time 2",
    },
    Register {
        name: "SD_PT1",
        address: 0x7ee0_0014,
        note: "SDRAM controller power-up time 1",
    },
    Register {
        name: "SD_PHYC",
        address: 0x7ee0_0060,
        note: "SDRAM controller PHY control",
    },
    Register {
        name: "SD_MRT",
        address: 0x7ee0_0064,
        note: "SDRAM controller mode-register timing",
    },
    Register {
        name: "SD_MR",
        address: 0x7ee0_0090,
        note: "SDRAM controller mode-register access",
    },
    Register {
        name: "SD_SD",
        address: 0x7ee0_0094,
        note: "SDRAM controller timing (RP/RC/XP/RAS)",
    },
    Register {
        name: "SD_SE",
        address: 0x7ee0_0098,
        note: "SDRAM controller timing (FAW/RTP/XSR)",
    },
    Register {
        name: "L2_BASE",
        address: 0x7ee0_1000,
        note: "L2 cache control",
    },
    Register {
        name: "L2_CONT_OFF",
        address: 0x7ee0_1000,
        note: "L2 cache control",
    },
    Register {
        name: "L1_BASE",
        address: 0x7ee0_2000,
        note: "VPU L1 cache control",
    },
    Register {
        name: "L1_IC0_CONTROL",
        address: 0x7ee0_2000,
        note: "VPU L1 instruction cache control",
    },
    Register {
        name: "L1_D_CONTROL",
        address: 0x7ee0_2100,
        note: "VPU L1 data cache control",
    },
    Register {
        name: "APHY_CSR_BASE",
        address: 0x7ee0_6000,
        note: "SDRAM address/command PHY",
    },
    Register {
        name: "DPHY_CSR_BASE",
        address: 0x7ee0_7000,
        note: "SDRAM data PHY",
    },
];

/// Render the register map as a C header for the VPU stage-1 code.
///
/// # Errors
///
/// Returns any I/O error from writing to `out`.
pub fn write_c_header(out: &mut impl std::io::Write) -> std::io::Result<()> {
    writeln!(
        out,
        "/* Generated by `hatos-bootcode regs --c-header`. Do not edit. */"
    )?;
    writeln!(out, "#ifndef HATOS_VC4_REGS_H")?;
    writeln!(out, "#define HATOS_VC4_REGS_H")?;
    writeln!(out)?;
    writeln!(out, "#include <stdint.h>")?;
    writeln!(out)?;
    writeln!(
        out,
        "#define VC4_MMIO(addr) (*(volatile uint32_t *)(uintptr_t)(addr))"
    )?;
    writeln!(out)?;
    for reg in REGISTERS {
        writeln!(
            out,
            "#define {:<18} 0x{:08x}u /* {} */",
            reg.name, reg.address, reg.note
        )?;
    }
    writeln!(out)?;
    writeln!(
        out,
        "/* Crystal and derived clock dividers (see the Rust `clock` module). */"
    )?;
    writeln!(out, "#define HATOS_XOSC_HZ      {}u", crate::clock::XOSC_HZ)?;
    writeln!(
        out,
        "#define HATOS_CM_TIMERDIV  0x{:05x}u /* XOSC / 1 MHz */",
        crate::clock::timer_divider().value()
    )?;
    writeln!(
        out,
        "#define HATOS_CM_UARTDIV   0x{:05x}u /* XOSC / 3 MHz */",
        crate::clock::uart_divider().value()
    )?;
    writeln!(out)?;
    writeln!(out, "#endif /* HATOS_VC4_REGS_H */")?;
    Ok(())
}

/// Render the register map as an aligned plain-text table (for `regs`).
#[must_use]
pub fn render_table() -> String {
    let mut out = String::new();
    for reg in REGISTERS {
        let _ = writeln!(out, "0x{:08x}  {:<18} {}", reg.address, reg.name, reg.note);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_addresses_are_unique_per_name() {
        for (i, a) in REGISTERS.iter().enumerate() {
            for b in &REGISTERS[i + 1..] {
                assert_ne!(a.name, b.name, "duplicate register name {}", a.name);
            }
        }
    }

    #[test]
    fn c_header_contains_known_registers() {
        let mut buf = Vec::new();
        write_c_header(&mut buf).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert!(text.contains("#define CM_PLLC"));
        assert!(text.contains("0x7e101108"));
        assert!(text.contains("#endif"));
    }
}

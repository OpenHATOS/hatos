//! Hardware-independent GPIO/I2C/SPI peripheral math and Linux character-device ABI structs.

/// Linux `GPIO_GET_CHIPINFO_IOCTL` (`_IOR(0xb4, 0x01, struct gpiochip_info)` = 68 bytes).
pub const GPIO_GET_CHIPINFO_IOCTL: u64 = 0x8044_b401;
/// Linux `GPIO_GET_LINEINFO_IOCTL` (`_IOWR(0xb4, 0x02, struct gpioline_info)` = 72 bytes).
pub const GPIO_GET_LINEINFO_IOCTL: u64 = 0xc048_b402;
/// Linux `GPIOLINE_FLAG_IS_OUT`.
pub const GPIOLINE_FLAG_IS_OUT: u32 = 1 << 1;

/// Linux `I2C_SLAVE` ioctl.
pub const I2C_SLAVE: u64 = 0x0703;
/// Linux `I2C_SLAVE_FORCE` ioctl.
pub const I2C_SLAVE_FORCE: u64 = 0x0706;

/// Linux `SPI_IOC_MESSAGE(1)` (`_IOW('k', 0, struct spi_ioc_transfer)` = 32 bytes).
pub const SPI_IOC_MESSAGE_1: u64 = 0x4020_6b00;
/// Linux `SPI_IOC_RD_MODE`.
pub const SPI_IOC_RD_MODE: u64 = 0x8001_6b01;
/// Linux `SPI_IOC_WR_MODE`.
pub const SPI_IOC_WR_MODE: u64 = 0x4001_6b01;
/// Linux `SPI_IOC_RD_BITS_PER_WORD`.
pub const SPI_IOC_RD_BITS_PER_WORD: u64 = 0x8001_6b03;
/// Linux `SPI_IOC_WR_BITS_PER_WORD`.
pub const SPI_IOC_WR_BITS_PER_WORD: u64 = 0x4001_6b03;
/// Linux `SPI_IOC_RD_MAX_SPEED_HZ`.
pub const SPI_IOC_RD_MAX_SPEED_HZ: u64 = 0x8004_6b04;
/// Linux `SPI_IOC_WR_MAX_SPEED_HZ`.
pub const SPI_IOC_WR_MAX_SPEED_HZ: u64 = 0x4004_6b04;

/// Linux `struct gpiochip_info` (68 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GpioChipInfo {
    pub name: [u8; 32],
    pub label: [u8; 32],
    pub lines: u32,
}

/// Linux `struct gpioline_info` (72 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GpioLineInfo {
    pub line_offset: u32,
    pub flags: u32,
    pub name: [u8; 32],
    pub consumer: [u8; 32],
}

/// Linux `struct spi_ioc_transfer` (32 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SpiIocTransfer {
    pub tx_buf: u64,
    pub rx_buf: u64,
    pub len: u32,
    pub speed_hz: u32,
    pub delay_usecs: u16,
    pub bits_per_word: u8,
    pub cs_change: u8,
    pub tx_nbits: u8,
    pub rx_nbits: u8,
    pub word_delay_usecs: u8,
    pub pad: u8,
}

/// Return `true` when `pin` is a user-accessible 40-pin header GPIO (`2..=27`, excluding PL011 UART `14..=15`).
#[must_use]
pub const fn is_header_gpio_allowed(pin: u32) -> bool {
    pin >= 2 && pin <= 27 && pin != 14 && pin != 15
}

/// Compute BCM2835 BSC I2C `CDIV` register value (`[2, 0xfffe]`, rounded even).
#[must_use]
pub const fn bsc_divider(core_clk_hz: u32, bus_hz: u32) -> u16 {
    let clk = if core_clk_hz == 0 {
        250_000_000
    } else {
        core_clk_hz
    };
    let hz = if bus_hz == 0 { 100_000 } else { bus_hz };
    let raw = clk / hz;
    let clamped = if raw < 2 {
        2
    } else if raw > 0xfffe {
        0xfffe
    } else {
        raw
    };
    let even = clamped & !1;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "even is clamped to <= 0xfffe"
    )]
    if even < 2 { 2 } else { even as u16 }
}

/// Compute BCM2835 SPI0 `CLK` (`CDIV`) register value (`[2, 0xfffe]`, rounded even).
#[must_use]
pub const fn spi_divider(core_clk_hz: u32, speed_hz: u32) -> u16 {
    let clk = if core_clk_hz == 0 {
        250_000_000
    } else {
        core_clk_hz
    };
    let hz = if speed_hz == 0 { 1_000_000 } else { speed_hz };
    let raw = clk.div_ceil(hz);
    let clamped = if raw < 2 {
        2
    } else if raw > 0xfffe {
        0xfffe
    } else {
        raw
    };
    let even = (clamped + 1) & !1;
    let bounded = if even > 0xfffe { 0xfffe } else { even };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "bounded is clamped to <= 0xfffe"
    )]
    let cdiv = bounded as u16;
    cdiv
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peripheral_abi_struct_sizes_match_linux() {
        assert_eq!(core::mem::size_of::<GpioChipInfo>(), 68);
        assert_eq!(core::mem::size_of::<GpioLineInfo>(), 72);
        assert_eq!(core::mem::size_of::<SpiIocTransfer>(), 32);
    }

    #[test]
    fn header_gpio_guard_protects_uart_and_soc_pins() {
        assert!(!is_header_gpio_allowed(0));
        assert!(!is_header_gpio_allowed(1));
        assert!(is_header_gpio_allowed(2));
        assert!(is_header_gpio_allowed(13));
        assert!(!is_header_gpio_allowed(14));
        assert!(!is_header_gpio_allowed(15));
        assert!(is_header_gpio_allowed(16));
        assert!(is_header_gpio_allowed(27));
        assert!(!is_header_gpio_allowed(28));
        assert!(!is_header_gpio_allowed(40));
    }

    #[test]
    fn dividers_clamp_and_round_even() {
        assert_eq!(bsc_divider(250_000_000, 100_000), 2500);
        assert_eq!(bsc_divider(250_000_000, 400_000), 624);
        assert_eq!(bsc_divider(250_000_000, 1), 0xfffe);
        assert_eq!(spi_divider(250_000_000, 1_000_000), 250);
        assert_eq!(spi_divider(250_000_000, 500_000_000), 2);
        assert_eq!(spi_divider(250_000_000, 1), 0xfffe);
    }
}

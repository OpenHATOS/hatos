//! Full-duplex USB CDC-ACM to 3.3V UART0 bridge for the Seeed Studio XIAO RP2040.
//!
//! Pinout (3.3V logic):
//! - `D6` (`GPIO0`) = `UART0_TX` -> connect to Raspberry Pi 3 B Pin 10 (`GPIO15 / RXD0`)
//! - `D7` (`GPIO1`) = `UART0_RX` -> connect to Raspberry Pi 3 B Pin 8  (`GPIO14 / TXD0`)
//! - `GND`          = Ground     -> connect to Raspberry Pi 3 B Pin 6  (`GND`)
//! - `GPIO16`       = Active-low green status LED (solid when USB host terminal is connected)
#![no_std]
#![no_main]

use embassy_executor::Spawner;
use embassy_futures::join::join3;
use embassy_rp::{
    bind_interrupts,
    gpio::{Level, Output},
    peripherals::{UART0, USB},
    uart::{BufferedInterruptHandler, BufferedUart, Config as UartConfig},
    usb::{Driver, InterruptHandler as UsbInterruptHandler},
};
use embassy_usb::{
    Builder, Config as UsbConfig,
    class::cdc_acm::{CdcAcmClass, State},
};
use embedded_io_async::{Read, Write};
use panic_halt as _;
use static_cell::StaticCell;

bind_interrupts!(struct Irqs {
    USBCTRL_IRQ => UsbInterruptHandler<USB>;
    UART0_IRQ => BufferedInterruptHandler<UART0>;
});

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let _ = spawner;
    let p = embassy_rp::init(embassy_rp::config::Config::default());

    // Seeed XIAO RP2040 onboard active-low RGB LEDs: GPIO17 (red), GPIO16 (green), GPIO25 (blue).
    let _led_red = Output::new(p.PIN_17, Level::High);
    let mut led_green = Output::new(p.PIN_16, Level::High);
    let _led_blue = Output::new(p.PIN_25, Level::High);

    // Buffered UART0 at 115200 8N1 on XIAO pins D6 (GPIO0 TX) and D7 (GPIO1 RX).
    static UART_TX_BUF: StaticCell<[u8; 1024]> = StaticCell::new();
    static UART_RX_BUF: StaticCell<[u8; 1024]> = StaticCell::new();
    let mut uart_cfg = UartConfig::default();
    uart_cfg.baudrate = 115_200;
    let uart = BufferedUart::new(
        p.UART0,
        p.PIN_0,
        p.PIN_1,
        Irqs,
        UART_TX_BUF.init([0; 1024]),
        UART_RX_BUF.init([0; 1024]),
        uart_cfg,
    );
    let (mut uart_tx, mut uart_rx) = uart.split();

    // USB CDC-ACM device enumerating as /dev/ttyACM* on Linux.
    let usb_driver = Driver::new(p.USB, Irqs);
    let mut usb_cfg = UsbConfig::new(0x2e8a, 0x000a);
    usb_cfg.manufacturer = Some("HATOS");
    usb_cfg.product = Some("XIAO RP2040 UART Bridge");
    usb_cfg.serial_number = Some("HATOS-UART0");
    usb_cfg.max_power = 100;
    usb_cfg.max_packet_size_0 = 64;

    static CONFIG_DESC: StaticCell<[u8; 256]> = StaticCell::new();
    static BOS_DESC: StaticCell<[u8; 256]> = StaticCell::new();
    static CONTROL_BUF: StaticCell<[u8; 64]> = StaticCell::new();
    static CDC_STATE: StaticCell<State<'static>> = StaticCell::new();

    let mut builder = Builder::new(
        usb_driver,
        usb_cfg,
        CONFIG_DESC.init([0; 256]),
        BOS_DESC.init([0; 256]),
        &mut [],
        CONTROL_BUF.init([0; 64]),
    );
    let cdc = CdcAcmClass::new(&mut builder, CDC_STATE.init(State::new()), 64);
    let mut usb = builder.build();

    let (mut usb_tx, mut usb_rx) = cdc.split();

    // Forward host USB -> UART0 TX (keystrokes to Raspberry Pi).
    let usb_to_uart = async {
        let mut buf = [0u8; 64];
        loop {
            usb_rx.wait_connection().await;
            while let Ok(n) = usb_rx.read_packet(&mut buf).await {
                if n > 0 {
                    let _ = uart_tx.write_all(&buf[..n]).await;
                }
            }
        }
    };

    // Forward UART0 RX -> host USB (boot logs and shell output from Raspberry Pi).
    let uart_to_usb = async {
        let mut buf = [0u8; 64];
        loop {
            led_green.set_high();
            usb_tx.wait_connection().await;
            led_green.set_low();
            while let Ok(n) = uart_rx.read(&mut buf).await {
                if n == 0 {
                    continue;
                }
                // USB CDC-ACM bulk IN transfers require a trailing ZLP if len == max_packet_size (64),
                // so cap writes to 63 bytes or split cleanly to keep latency instant.
                let mut offset = 0;
                let mut disconnected = false;
                while offset < n {
                    let chunk_len = (n - offset).min(63);
                    if usb_tx
                        .write_packet(&buf[offset..offset + chunk_len])
                        .await
                        .is_err()
                    {
                        disconnected = true;
                        break;
                    }
                    offset += chunk_len;
                }
                if disconnected {
                    break;
                }
            }
        }
    };

    join3(usb.run(), usb_to_uart, uart_to_usb).await;
}

//! Full-duplex USB CDC-ACM to 3.3V UART0 bridge for the Seeed Studio XIAO RP2040
//! with onboard WS2812B `NeoPixel` live link/traffic status indicators.
//!
//! Pinout (3.3V logic):
//! - `D6` (`GPIO0`)  = `UART0_TX`        -> Raspberry Pi 3 B Pin 10 (`GPIO15 / RXD0`)
//! - `D7` (`GPIO1`)  = `UART0_RX`        -> Raspberry Pi 3 B Pin 8  (`GPIO14 / TXD0`)
//! - `GND`           = Ground            -> Raspberry Pi 3 B Pin 6  (`GND`)
//! - `GPIO11`        = `NeoPixel` power  (pulled HIGH to power the onboard WS2812B)
//! - `GPIO12`        = `NeoPixel` data   (PIO0 SM0 WS2812B GRB stream)
//! - `GPIO16`        = Active-low green LED (mirrors USB host terminal connection)
#![no_std]
#![no_main]

use embassy_executor::Spawner;
use embassy_futures::join::join4;
use embassy_rp::{
    bind_interrupts,
    gpio::{Level, Output},
    peripherals::{PIO0, UART0, USB},
    pio::{InterruptHandler as PioInterruptHandler, Pio},
    pio_programs::ws2812::{PioWs2812, PioWs2812Program},
    uart::{BufferedInterruptHandler, BufferedUart, Config as UartConfig},
    usb::{Driver, InterruptHandler as UsbInterruptHandler},
};
use embassy_time::{Duration, Instant, Timer};
use embassy_usb::{
    Builder, Config as UsbConfig,
    class::cdc_acm::{CdcAcmClass, State},
};
use embedded_io_async::{Read, Write};
use panic_halt as _;
use portable_atomic::{AtomicBool, AtomicU64, Ordering};
use smart_leds::RGB8;
use static_cell::StaticCell;

bind_interrupts!(struct Irqs {
    USBCTRL_IRQ => UsbInterruptHandler<USB>;
    UART0_IRQ => BufferedInterruptHandler<UART0>;
    PIO0_IRQ_0 => PioInterruptHandler<PIO0>;
});

const COLOR_BOOT: RGB8 = RGB8::new(24, 24, 24);
const COLOR_IDLE_NO_HOST: RGB8 = RGB8::new(24, 14, 0);
const COLOR_HOST_WAITING_PI: RGB8 = RGB8::new(0, 10, 32);
const COLOR_PI_LINK_ACTIVE: RGB8 = RGB8::new(0, 28, 4);
const COLOR_RX_FROM_PI: RGB8 = RGB8::new(0, 52, 52);
const COLOR_TX_TO_PI: RGB8 = RGB8::new(48, 0, 48);
const COLOR_ERROR: RGB8 = RGB8::new(48, 0, 0);

const FLASH_ACTIVITY_MS: u64 = 75;
const FLASH_ERROR_MS: u64 = 250;
const PI_LINK_HOLD_MS: u64 = 5_000;

static USB_CONNECTED: AtomicBool = AtomicBool::new(false);
static LAST_RX_MS: AtomicU64 = AtomicU64::new(0);
static LAST_TX_MS: AtomicU64 = AtomicU64::new(0);
static LAST_ERR_MS: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    Instant::now().as_millis().max(1)
}

fn recently(stamp_ms: u64, now: u64, window_ms: u64) -> bool {
    stamp_ms != 0 && now.saturating_sub(stamp_ms) <= window_ms
}

fn select_status_color(now: u64, usb_up: bool, rx_ms: u64, tx_ms: u64, err_ms: u64) -> RGB8 {
    if recently(err_ms, now, FLASH_ERROR_MS) {
        return COLOR_ERROR;
    }
    if recently(rx_ms, now, FLASH_ACTIVITY_MS) {
        return COLOR_RX_FROM_PI;
    }
    if recently(tx_ms, now, FLASH_ACTIVITY_MS) {
        return COLOR_TX_TO_PI;
    }
    if !usb_up {
        // Blink cyan over amber if the Pi is actively sending while no host terminal is open.
        if recently(rx_ms, now, PI_LINK_HOLD_MS) && (now / 250).is_multiple_of(2) {
            return COLOR_RX_FROM_PI;
        }
        return COLOR_IDLE_NO_HOST;
    }
    if recently(rx_ms, now, PI_LINK_HOLD_MS) {
        COLOR_PI_LINK_ACTIVE
    } else {
        COLOR_HOST_WAITING_PI
    }
}

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let _ = spawner;
    let p = embassy_rp::init(embassy_rp::config::Config::default());

    // Seeed XIAO RP2040 active-low RGB LEDs: GPIO17 (red), GPIO16 (green), GPIO25 (blue).
    let _led_red = Output::new(p.PIN_17, Level::High);
    let mut led_green = Output::new(p.PIN_16, Level::High);
    let _led_blue = Output::new(p.PIN_25, Level::High);

    // Power on the onboard WS2812B NeoPixel (GPIO11 HIGH) and drive data via PIO0 on GPIO12.
    let _neopix_power = Output::new(p.PIN_11, Level::High);
    let Pio {
        mut common, sm0, ..
    } = Pio::new(p.PIO0, Irqs);
    let ws2812_prog = PioWs2812Program::new(&mut common);
    let mut neopixel = PioWs2812::new(&mut common, sm0, p.DMA_CH0, p.PIN_12, &ws2812_prog);

    // Brief white startup pulse confirming firmware boot.
    neopixel.write(&[COLOR_BOOT]).await;
    Timer::after(Duration::from_millis(120)).await;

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
            USB_CONNECTED.store(false, Ordering::Release);
            usb_rx.wait_connection().await;
            USB_CONNECTED.store(true, Ordering::Release);
            while let Ok(n) = usb_rx.read_packet(&mut buf).await {
                if n > 0 {
                    LAST_TX_MS.store(now_ms(), Ordering::Relaxed);
                    if uart_tx.write_all(&buf[..n]).await.is_err() {
                        LAST_ERR_MS.store(now_ms(), Ordering::Relaxed);
                    }
                }
            }
        }
    };

    // Always drain UART0 RX so Pi traffic is detected even before a host terminal opens.
    let uart_to_usb = async {
        let mut buf = [0u8; 64];
        loop {
            match uart_rx.read(&mut buf).await {
                Ok(0) => {}
                Ok(n) => {
                    LAST_RX_MS.store(now_ms(), Ordering::Relaxed);
                    if !USB_CONNECTED.load(Ordering::Acquire) {
                        continue;
                    }
                    let mut offset = 0;
                    while offset < n {
                        let chunk_len = (n - offset).min(63);
                        if usb_tx
                            .write_packet(&buf[offset..offset + chunk_len])
                            .await
                            .is_err()
                        {
                            USB_CONNECTED.store(false, Ordering::Release);
                            break;
                        }
                        offset += chunk_len;
                    }
                }
                Err(_) => {
                    LAST_ERR_MS.store(now_ms(), Ordering::Relaxed);
                }
            }
        }
    };

    // Update the onboard NeoPixel and green USB indicator at ~30 Hz.
    let led_task = async {
        let mut last_color = COLOR_BOOT;
        loop {
            let now = now_ms();
            let usb_up = USB_CONNECTED.load(Ordering::Acquire);
            if usb_up {
                led_green.set_low();
            } else {
                led_green.set_high();
            }
            let color = select_status_color(
                now,
                usb_up,
                LAST_RX_MS.load(Ordering::Relaxed),
                LAST_TX_MS.load(Ordering::Relaxed),
                LAST_ERR_MS.load(Ordering::Relaxed),
            );
            if color != last_color {
                neopixel.write(&[color]).await;
                last_color = color;
            }
            Timer::after(Duration::from_millis(33)).await;
        }
    };

    join4(usb.run(), usb_to_uart, uart_to_usb, led_task).await;
}

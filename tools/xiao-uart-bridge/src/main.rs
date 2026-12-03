//! Full-duplex USB CDC-ACM to 3.3V UART0 bridge for the Seeed Studio XIAO RP2040
//! with onboard WS2812B `NeoPixel` live link/traffic status indicators and
//! software-triggered USB BOOTSEL reset (`picotool` Reset Interface + 1200-baud touch).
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
use embassy_futures::{
    join::join3,
    select::{Either, Either3, select, select3},
};
use embassy_rp::{
    bind_interrupts,
    gpio::{Level, Output},
    peripherals::{PIO0, UART0, USB},
    pio::{InterruptHandler as PioInterruptHandler, Pio},
    pio_programs::ws2812::{PioWs2812, PioWs2812Program},
    rom_data,
    uart::{BufferedInterruptHandler, BufferedUart, Config as UartConfig},
    usb::{Driver, InterruptHandler as UsbInterruptHandler},
};
use embassy_time::{Duration, Instant, Timer};
use embassy_usb::{
    Builder, Config as UsbConfig, Handler,
    class::cdc_acm::{CdcAcmClass, State},
    control::{OutResponse, Recipient, Request, RequestType},
    types::{InterfaceNumber, StringIndex},
};
use embedded_io_async::{Read, Write};
use panic_halt as _;
use portable_atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use smart_leds::RGB8;
use static_cell::StaticCell;

bind_interrupts!(struct Irqs {
    USBCTRL_IRQ => UsbInterruptHandler<USB>;
    UART0_IRQ => BufferedInterruptHandler<UART0>;
    PIO0_IRQ_0 => PioInterruptHandler<PIO0>;
});

// Raspberry Pi Pico SDK / picotool USB Reset Interface constants.
const RESET_INTERFACE_CLASS: u8 = 0xff;
const RESET_INTERFACE_SUBCLASS: u8 = 0x00;
const RESET_INTERFACE_PROTOCOL: u8 = 0x01;
const RESET_REQUEST_BOOTSEL: u8 = 0x01;
const RESET_REQUEST_FLASH: u8 = 0x02;
const BOOTSEL_MAGIC_BAUD: u32 = 1_200;
const DEFAULT_UART_BAUD: u32 = 115_200;
const MIN_DYNAMIC_BAUD: u32 = 19_200;
const MAX_DYNAMIC_BAUD: u32 = 3_000_000;

const RESET_ACTION_NONE: u8 = 0;
const RESET_ACTION_BOOTSEL: u8 = 1;
const RESET_ACTION_FLASH: u8 = 2;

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

static USB_ENUMERATED: AtomicBool = AtomicBool::new(false);
static HOST_DTR: AtomicBool = AtomicBool::new(false);
static LAST_RX_MS: AtomicU64 = AtomicU64::new(0);
static LAST_TX_MS: AtomicU64 = AtomicU64::new(0);
static LAST_ERR_MS: AtomicU64 = AtomicU64::new(0);

static RESET_ACTION: AtomicU8 = AtomicU8::new(RESET_ACTION_NONE);
static BOOTSEL_GPIO_MASK: AtomicU32 = AtomicU32::new(0);
static BOOTSEL_DISABLE_MASK: AtomicU32 = AtomicU32::new(0);

fn request_bootsel(gpio_mask: u32, disable_mask: u32) {
    BOOTSEL_GPIO_MASK.store(gpio_mask, Ordering::Relaxed);
    BOOTSEL_DISABLE_MASK.store(disable_mask, Ordering::Relaxed);
    RESET_ACTION.store(RESET_ACTION_BOOTSEL, Ordering::Release);
}

struct ResetHandler {
    iface: InterfaceNumber,
    str_idx: StringIndex,
}

impl Handler for ResetHandler {
    fn control_out(&mut self, req: Request, _data: &[u8]) -> Option<OutResponse> {
        if (req.request_type, req.recipient, req.index)
            != (
                RequestType::Class,
                Recipient::Interface,
                u16::from(u8::from(self.iface)),
            )
        {
            return None;
        }
        match req.request {
            RESET_REQUEST_BOOTSEL => {
                let gpio_mask = if (req.value & 0x0100) != 0 {
                    let pin = u32::from(req.value >> 9);
                    if pin < 30 { 1u32 << pin } else { 0 }
                } else {
                    0
                };
                let disable_mask = u32::from(req.value & 0x007f);
                request_bootsel(gpio_mask, disable_mask);
                Some(OutResponse::Accepted)
            }
            RESET_REQUEST_FLASH => {
                RESET_ACTION.store(RESET_ACTION_FLASH, Ordering::Release);
                Some(OutResponse::Accepted)
            }
            _ => Some(OutResponse::Rejected),
        }
    }

    fn get_string(&mut self, index: StringIndex, _lang_id: u16) -> Option<&str> {
        (index == self.str_idx).then_some("Reset")
    }
}

fn now_ms() -> u64 {
    Instant::now().as_millis().max(1)
}

fn recently(stamp_ms: u64, now: u64, window_ms: u64) -> bool {
    stamp_ms != 0 && now.saturating_sub(stamp_ms) <= window_ms
}

fn select_status_color(now: u64, host_open: bool, rx_ms: u64, tx_ms: u64, err_ms: u64) -> RGB8 {
    if recently(err_ms, now, FLASH_ERROR_MS) {
        return COLOR_ERROR;
    }
    if recently(rx_ms, now, FLASH_ACTIVITY_MS) {
        return COLOR_RX_FROM_PI;
    }
    if recently(tx_ms, now, FLASH_ACTIVITY_MS) {
        return COLOR_TX_TO_PI;
    }
    if !host_open {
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

    // Buffered UART0 (default 115200 8N1; dynamically follows host CDC baud 19200..=3000000).
    static UART_TX_BUF: StaticCell<[u8; 4096]> = StaticCell::new();
    static UART_RX_BUF: StaticCell<[u8; 4096]> = StaticCell::new();
    let mut uart_cfg = UartConfig::default();
    uart_cfg.baudrate = DEFAULT_UART_BAUD;
    let mut uart = BufferedUart::new(
        p.UART0,
        p.PIN_0,
        p.PIN_1,
        Irqs,
        UART_TX_BUF.init([0; 4096]),
        UART_RX_BUF.init([0; 4096]),
        uart_cfg,
    );

    // USB composite device: CDC-ACM (/dev/ttyACM*) + Raspberry Pi Reset Interface (picotool -f).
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
    static RESET_HANDLER: StaticCell<ResetHandler> = StaticCell::new();

    let mut builder = Builder::new(
        usb_driver,
        usb_cfg,
        CONFIG_DESC.init([0; 256]),
        BOS_DESC.init([0; 256]),
        &mut [],
        CONTROL_BUF.init([0; 64]),
    );
    let cdc = CdcAcmClass::new(&mut builder, CDC_STATE.init(State::new()), 64);

    // Expose standard RP2040 Reset Interface so `picotool load -f` / `picotool reboot -f -u`
    // can drop the board into BOOTSEL mode over USB with no button presses.
    let mut reset_func = builder.function(
        RESET_INTERFACE_CLASS,
        RESET_INTERFACE_SUBCLASS,
        RESET_INTERFACE_PROTOCOL,
    );
    let mut reset_iface = reset_func.interface();
    let reset_if_num = reset_iface.interface_number();
    let reset_str_idx = reset_iface.string();
    reset_iface.alt_setting(
        RESET_INTERFACE_CLASS,
        RESET_INTERFACE_SUBCLASS,
        RESET_INTERFACE_PROTOCOL,
        Some(reset_str_idx),
    );
    drop(reset_func);
    builder.handler(RESET_HANDLER.init(ResetHandler {
        iface: reset_if_num,
        str_idx: reset_str_idx,
    }));

    let mut usb = builder.build();
    let (mut usb_tx, mut usb_rx, cdc_control) = cdc.split_with_control();

    // Full-duplex USB <-> UART0 bridge with dynamic baud rate updates and 1200-baud BOOTSEL touch.
    let bridge_task = async {
        let mut usb_buf = [0u8; 64];
        let mut uart_buf = [0u8; 64];
        let mut active_baud = DEFAULT_UART_BAUD;

        loop {
            USB_ENUMERATED.store(false, Ordering::Release);
            HOST_DTR.store(false, Ordering::Release);
            if active_baud != DEFAULT_UART_BAUD {
                while uart.busy() {
                    Timer::after(Duration::from_millis(1)).await;
                }
                uart.set_baudrate(DEFAULT_UART_BAUD);
                active_baud = DEFAULT_UART_BAUD;
            }

            // Drain UART RX while waiting for USB enumeration so Pi traffic still blinks the LED.
            loop {
                let (_, uart_rx) = uart.split_ref();
                match select(usb_rx.wait_connection(), uart_rx.read(&mut uart_buf)).await {
                    Either::First(()) => break,
                    Either::Second(Ok(n)) if n > 0 => {
                        LAST_RX_MS.store(now_ms(), Ordering::Relaxed);
                    }
                    Either::Second(Ok(_)) => {}
                    Either::Second(Err(_)) => {
                        LAST_ERR_MS.store(now_ms(), Ordering::Relaxed);
                    }
                }
            }

            USB_ENUMERATED.store(true, Ordering::Release);
            HOST_DTR.store(usb_rx.dtr(), Ordering::Release);

            let mut disconnected = false;
            while !disconnected {
                let mut pending_baud: Option<u32> = None;
                {
                    let (uart_tx, uart_rx) = uart.split_ref();
                    loop {
                        match select3(
                            usb_rx.read_packet(&mut usb_buf),
                            uart_rx.read(&mut uart_buf),
                            cdc_control.control_changed(),
                        )
                        .await
                        {
                            Either3::First(Ok(n)) => {
                                if n > 0 {
                                    LAST_TX_MS.store(now_ms(), Ordering::Relaxed);
                                    if uart_tx.write_all(&usb_buf[..n]).await.is_err() {
                                        LAST_ERR_MS.store(now_ms(), Ordering::Relaxed);
                                    }
                                }
                            }
                            Either3::First(Err(_)) => {
                                disconnected = true;
                                break;
                            }
                            Either3::Second(Ok(0)) => {}
                            Either3::Second(Ok(n)) => {
                                LAST_RX_MS.store(now_ms(), Ordering::Relaxed);
                                if !HOST_DTR.load(Ordering::Acquire) {
                                    continue;
                                }
                                let mut offset = 0;
                                while offset < n {
                                    let chunk_len = (n - offset).min(63);
                                    if usb_tx
                                        .write_packet(&uart_buf[offset..offset + chunk_len])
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
                            Either3::Second(Err(_)) => {
                                LAST_ERR_MS.store(now_ms(), Ordering::Relaxed);
                            }
                            Either3::Third(()) => {
                                let dtr = usb_rx.dtr();
                                HOST_DTR.store(dtr, Ordering::Release);
                                let req_baud = usb_rx.line_coding().data_rate();
                                if req_baud == BOOTSEL_MAGIC_BAUD {
                                    request_bootsel(0, 0);
                                } else if !dtr && active_baud != DEFAULT_UART_BAUD {
                                    pending_baud = Some(DEFAULT_UART_BAUD);
                                    break;
                                } else if (MIN_DYNAMIC_BAUD..=MAX_DYNAMIC_BAUD).contains(&req_baud)
                                    && req_baud != active_baud
                                {
                                    pending_baud = Some(req_baud);
                                    break;
                                }
                            }
                        }
                    }
                }
                if let Some(new_baud) = pending_baud {
                    while uart.busy() {
                        Timer::after(Duration::from_millis(1)).await;
                    }
                    uart.set_baudrate(new_baud);
                    active_baud = new_baud;
                }
            }
        }
    };

    // Update the onboard NeoPixel + green USB LED at ~30 Hz and execute pending USB resets.
    let led_task = async {
        let mut last_color = COLOR_BOOT;
        loop {
            match RESET_ACTION.load(Ordering::Acquire) {
                RESET_ACTION_BOOTSEL => {
                    neopixel.write(&[COLOR_BOOT]).await;
                    Timer::after(Duration::from_millis(25)).await;
                    rom_data::reset_to_usb_boot(
                        BOOTSEL_GPIO_MASK.load(Ordering::Acquire),
                        BOOTSEL_DISABLE_MASK.load(Ordering::Acquire),
                    );
                }
                RESET_ACTION_FLASH => {
                    neopixel.write(&[COLOR_BOOT]).await;
                    Timer::after(Duration::from_millis(25)).await;
                    cortex_m::peripheral::SCB::sys_reset();
                }
                _ => {}
            }

            let now = now_ms();
            let host_open =
                USB_ENUMERATED.load(Ordering::Acquire) && HOST_DTR.load(Ordering::Acquire);
            if host_open {
                led_green.set_low();
            } else {
                led_green.set_high();
            }
            let color = select_status_color(
                now,
                host_open,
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

    join3(usb.run(), bridge_task, led_task).await;
}

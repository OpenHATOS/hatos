//! ESP32-S3 USB HID injector firmware.
//!
//! UART0 (CH340 on the dev board) takes line commands; the native USB port
//! (GPIO19/GPIO20) enumerates on the target as a boot keyboard plus boot mouse.
#![no_std]
#![no_main]

use core::fmt::Write as _;

use embassy_executor::Spawner;
use embassy_time::{Duration, Timer, with_timeout};
use embassy_usb::class::hid::{
    Config as HidConfig, HidBootProtocol, HidProtocolMode, HidSubclass, HidWriter, ReportId,
    RequestHandler, State,
};
use embassy_usb::control::OutResponse;
use embassy_usb::{Builder, Config as UsbConfig, Handler, UsbDevice};
use esp_hal::timer::timg::TimerGroup;
use esp_hal::uart::{Config as UartConfig, Uart};
use esp_hal::usb::otg::Usb;
use esp_hal::usb::otg::embassy_usb_device::{Config as OtgConfig, Driver};
use esp32s3_hid_injector::descriptors::{KEYBOARD_REPORT_DESCRIPTOR, MOUSE_REPORT_DESCRIPTOR};
use esp32s3_hid_injector::keymap::{char_key, keycode};
use esp32s3_hid_injector::line::{Line, LineBuffer};
use esp32s3_hid_injector::protocol::{Command, ParseError, parse};
use esp32s3_hid_injector::report::{KeyboardState, MouseState, split_motion};
use esp32s3_hid_injector::usbstate::UsbState;
use static_cell::StaticCell;

esp_bootloader_esp_idf::esp_app_desc!();

/// A panic resets the chip so the injector recovers by itself. Panic text is not
/// printed because UART0 carries the command protocol.
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    esp_hal::system::software_reset()
}

type OtgDriver = Driver<'static>;
type KbdWriter = HidWriter<'static, OtgDriver, 8>;
type MouseWriter = HidWriter<'static, OtgDriver, 3>;

const TAP_MS: u64 = 10;
const WRITE_TIMEOUT_MS: u64 = 200;

static USB_STATE: UsbState = UsbState::new();

fn usb_ready() -> bool {
    USB_STATE.ready()
}

/// Mirrors the USB device state into `USB_STATE` so `STATUS` can report it.
struct StateHandler;

impl Handler for StateHandler {
    fn reset(&mut self) {
        USB_STATE.on_reset();
    }
    fn configured(&mut self, configured: bool) {
        USB_STATE.on_configured(configured);
    }
    fn suspended(&mut self, suspended: bool) {
        USB_STATE.on_suspended(suspended);
    }
}

/// Accepts the class requests a host sends to a boot-protocol device. Boot and
/// report protocol use the same report layouts here, so switching is a no-op;
/// the keyboard LED output report is accepted and ignored.
struct HidRequests {
    protocol: HidProtocolMode,
}

impl RequestHandler for HidRequests {
    fn set_report(&mut self, _id: ReportId, _data: &[u8]) -> OutResponse {
        OutResponse::Accepted
    }
    fn get_protocol(&self) -> HidProtocolMode {
        self.protocol
    }
    fn set_protocol(&mut self, protocol: HidProtocolMode) -> OutResponse {
        self.protocol = protocol;
        OutResponse::Accepted
    }
}

/// Why a command failed.
enum Failure {
    Msg(&'static str),
    Unmappable(usize),
}

struct Ctx {
    kbd: KbdWriter,
    mouse: MouseWriter,
    keys: KeyboardState,
    buttons: MouseState,
}

impl Ctx {
    async fn send<const N: usize>(
        writer: &mut HidWriter<'static, OtgDriver, N>,
        report: &[u8],
    ) -> Result<(), Failure> {
        if !usb_ready() {
            return Err(Failure::Msg("usb not configured"));
        }
        match with_timeout(
            Duration::from_millis(WRITE_TIMEOUT_MS),
            writer.write(report),
        )
        .await
        {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(Failure::Msg("usb write failed")),
            Err(_) => Err(Failure::Msg("usb write timeout")),
        }
    }

    async fn send_keys(&mut self) -> Result<(), Failure> {
        let report = self.keys.report();
        Self::send(&mut self.kbd, &report).await
    }

    async fn send_mouse(&mut self, dx: i8, dy: i8) -> Result<(), Failure> {
        let report = self.buttons.report(dx, dy);
        Self::send(&mut self.mouse, &report).await
    }

    async fn tap(&mut self, usage: u8, modifiers: u8) -> Result<(), Failure> {
        self.keys
            .press(usage, modifiers)
            .map_err(|_| Failure::Msg("too many keys held"))?;
        let down = self.send_keys().await;
        Timer::after_millis(TAP_MS).await;
        self.keys.release(usage, modifiers);
        down?;
        self.send_keys().await
    }

    async fn run(&mut self, cmd: Command<'_>) -> Result<&'static str, Failure> {
        match cmd {
            Command::Ping => return Ok("PONG"),
            Command::Status => return Ok(USB_STATE.status()),
            Command::Release => {
                self.keys.release_all();
                self.buttons.release_all();
                self.send_keys().await?;
                self.send_mouse(0, 0).await?;
            }
            Command::Key(name) => {
                let (usage, modifiers) = keycode(name).ok_or(Failure::Msg("unknown key"))?;
                self.tap(usage, modifiers).await?;
            }
            Command::Down(name) => {
                let (usage, modifiers) = keycode(name).ok_or(Failure::Msg("unknown key"))?;
                self.keys
                    .press(usage, modifiers)
                    .map_err(|_| Failure::Msg("too many keys held"))?;
                self.send_keys().await?;
            }
            Command::Up(name) => {
                let (usage, modifiers) = keycode(name).ok_or(Failure::Msg("unknown key"))?;
                self.keys.release(usage, modifiers);
                self.send_keys().await?;
            }
            Command::Type(text) => {
                if let Some(i) = text.chars().position(|c| char_key(c).is_none()) {
                    return Err(Failure::Unmappable(i));
                }
                for c in text.chars() {
                    if let Some((usage, modifiers)) = char_key(c) {
                        self.tap(usage, modifiers).await?;
                    }
                }
            }
            Command::Mouse { dx, dy } => {
                for (sx, sy) in split_motion(dx, dy) {
                    self.send_mouse(sx, sy).await?;
                }
            }
            Command::Click(button) => {
                self.buttons.press(button);
                let down = self.send_mouse(0, 0).await;
                Timer::after_millis(TAP_MS).await;
                self.buttons.release_all();
                down?;
                self.send_mouse(0, 0).await?;
            }
        }
        Ok("OK")
    }
}

/// Fixed-size buffer for building `ERR` replies without an allocator.
struct Reply {
    buf: [u8; 64],
    len: usize,
}

impl core::fmt::Write for Reply {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let bytes = s.as_bytes();
        let end = self.len + bytes.len();
        self.buf
            .get_mut(self.len..end)
            .ok_or(core::fmt::Error)?
            .copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }
}

static EP_OUT: StaticCell<[u8; 256]> = StaticCell::new();
static CONFIG_DESC: StaticCell<[u8; 256]> = StaticCell::new();
static BOS_DESC: StaticCell<[u8; 64]> = StaticCell::new();
static MSOS_DESC: StaticCell<[u8; 64]> = StaticCell::new();
static CONTROL: StaticCell<[u8; 64]> = StaticCell::new();
static KBD_STATE: StaticCell<State<'static>> = StaticCell::new();
static MOUSE_STATE: StaticCell<State<'static>> = StaticCell::new();
static HANDLER: StaticCell<StateHandler> = StaticCell::new();
static KBD_REQUESTS: StaticCell<HidRequests> = StaticCell::new();
static MOUSE_REQUESTS: StaticCell<HidRequests> = StaticCell::new();

#[embassy_executor::task]
async fn usb_task(mut usb: UsbDevice<'static, OtgDriver>) -> ! {
    usb.run().await
}

async fn write_all(uart: &mut Uart<'static, esp_hal::Async>, mut data: &[u8]) {
    while !data.is_empty() {
        match uart.write_async(data).await {
            Ok(n) => data = &data[n..],
            Err(_) => return,
        }
    }
}

#[esp_rtos::main]
async fn main(spawner: Spawner) {
    let peripherals = esp_hal::init(esp_hal::Config::default());
    let timg0 = TimerGroup::new(peripherals.TIMG0);
    esp_rtos::start(timg0.timer0, peripherals.FROM_CPU_INTR0);

    // USB: boot keyboard (interface 0) and boot mouse (interface 1).

    let usb = Usb::new_fs(peripherals.USB_FS, peripherals.GPIO20, peripherals.GPIO19);
    let driver = Driver::new(usb, EP_OUT.init([0; 256]), OtgConfig::default());

    let mut config = UsbConfig::new(0x1209, 0x0001); // pid.codes test VID/PID
    config.manufacturer = Some("HATOS");
    config.product = Some("HID Injector");
    config.serial_number = Some("0001");
    config.max_power = 100;
    config.max_packet_size_0 = 64;

    let mut builder = Builder::new(
        driver,
        config,
        CONFIG_DESC.init([0; 256]),
        BOS_DESC.init([0; 64]),
        MSOS_DESC.init([0; 64]),
        CONTROL.init([0; 64]),
    );
    builder.handler(HANDLER.init(StateHandler));

    let kbd = HidWriter::new(
        &mut builder,
        KBD_STATE.init(State::new()),
        HidConfig {
            report_descriptor: KEYBOARD_REPORT_DESCRIPTOR,
            request_handler: Some(KBD_REQUESTS.init(HidRequests {
                protocol: HidProtocolMode::Report,
            })),
            poll_ms: 10,
            max_packet_size: 8,
            hid_subclass: HidSubclass::Boot,
            hid_boot_protocol: HidBootProtocol::Keyboard,
        },
    );
    let mouse = HidWriter::new(
        &mut builder,
        MOUSE_STATE.init(State::new()),
        HidConfig {
            report_descriptor: MOUSE_REPORT_DESCRIPTOR,
            request_handler: Some(MOUSE_REQUESTS.init(HidRequests {
                protocol: HidProtocolMode::Report,
            })),
            poll_ms: 10,
            max_packet_size: 8,
            hid_subclass: HidSubclass::Boot,
            hid_boot_protocol: HidBootProtocol::Mouse,
        },
    );
    spawner.spawn(usb_task(builder.build()).unwrap());

    // UART0 (CH340): GPIO44 RX, GPIO43 TX, 115200 8N1.
    let mut uart = Uart::new(
        peripherals.UART0,
        UartConfig::default().with_baudrate(115_200),
    )
    .unwrap()
    .with_rx(peripherals.GPIO44)
    .with_tx(peripherals.GPIO43)
    .into_async();

    let mut ctx = Ctx {
        kbd,
        mouse,
        keys: KeyboardState::new(),
        buttons: MouseState::new(),
    };
    let mut lines = LineBuffer::new();

    loop {
        let mut byte = [0u8; 1];
        if !matches!(uart.read_async(&mut byte).await, Ok(1)) {
            continue;
        }
        let mut out = Reply {
            buf: [0; 64],
            len: 0,
        };
        match lines.push(byte[0]) {
            None => continue,
            Some(Line::TooLong) => {
                let _ = out.write_str("ERR line too long");
            }
            Some(Line::NotUtf8) => {
                let _ = out.write_str("ERR not utf-8");
            }
            Some(Line::Text(text)) => match parse(text) {
                Err(ParseError::Empty) => continue,
                Err(e) => {
                    let _ = write!(out, "ERR {}", e.reason());
                }
                Ok(cmd) => match ctx.run(cmd).await {
                    Ok(reply) => {
                        let _ = out.write_str(reply);
                    }
                    Err(Failure::Msg(m)) => {
                        let _ = write!(out, "ERR {m}");
                    }
                    Err(Failure::Unmappable(i)) => {
                        let _ = write!(out, "ERR unmappable {i}");
                    }
                },
            },
        }
        let _ = out.write_str("\r\n");
        write_all(&mut uart, &out.buf[..out.len]).await;
    }
}

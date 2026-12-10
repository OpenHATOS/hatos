use std::{
    fs,
    io::{self, Read, Write},
    os::unix::{net::UnixStream, process::CommandExt},
    path::Path,
    process::Command,
    thread,
    time::Duration,
};

const EXPECTED: &[u8] = b"Saved with COSMIC Text Editor on HATOS.\n";

const PROOF: &str = "/home/cosmic/hatos-cosmic-proof.txt";
const DISPLAY: &str = "wayland-1";

fn wayland_round_trip(path: &Path) -> io::Result<bool> {
    let mut socket = UnixStream::connect(path)?;
    socket.set_nonblocking(true)?;
    // wl_display.sync creates wl_callback object 2. Its done event is 12 bytes.
    let request = [1_u32, 12 << 16, 2].map(u32::to_ne_bytes).concat();
    socket.write_all(&request)?;
    let mut event = [0; 12];
    let mut received = 0;
    for _ in 0..10 {
        match socket.read(&mut event[received..]) {
            Ok(0) => return Ok(false),
            Ok(length) => {
                received += length;
                if received == event.len() {
                    return Ok(event[..8] == [2_u32, 12 << 16].map(u32::to_ne_bytes).concat());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
        thread::sleep(Duration::from_millis(200));
    }
    Ok(false)
}

fn open_editor() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("missing XDG_RUNTIME_DIR")?;
    let path = Path::new(&runtime).join(DISPLAY);
    for _ in 0..60 {
        if wayland_round_trip(&path).is_ok_and(|ready| ready) {
            println!("HATOS COSMIC editor test opening an empty file");
            return Err(Command::new("/usr/bin/cosmic-edit")
                .arg(PROOF)
                .env("WAYLAND_DISPLAY", DISPLAY)
                .exec()
                .into());
        }
        thread::sleep(Duration::from_secs(1));
    }
    Err("COSMIC compositor did not answer a Wayland sync request".into())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--open")
    {
        return open_editor();
    }
    let path = Path::new(PROOF);
    for _ in 0..600 {
        if fs::read(path).is_ok_and(|bytes| bytes == EXPECTED) {
            println!(
                "HATOS COSMIC editor file matches expected bytes ({})",
                EXPECTED.len()
            );
            return Ok(());
        }
        thread::sleep(Duration::from_secs(1));
    }
    Err("COSMIC editor file verification timed out".into())
}

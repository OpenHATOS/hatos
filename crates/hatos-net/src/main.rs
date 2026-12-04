//! Configure QEMU user-mode networking without an external ip or DHCP program.
use std::{
    fs, io,
    net::Ipv4Addr,
    path::Path,
    time::{Duration, Instant},
};
mod interface;

fn write_resolv(path: &Path, contents: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, contents)
}

fn configure() -> io::Result<String> {
    interface::address("lo", Ipv4Addr::LOCALHOST, Ipv4Addr::new(255, 0, 0, 0))?;
    interface::up("lo")?;
    let name = fs::read_dir("/sys/class/net")?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .find(|name| name != "lo")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "waiting for USB Ethernet"))?;
    interface::address(
        &name,
        Ipv4Addr::new(10, 0, 2, 15),
        Ipv4Addr::new(255, 255, 255, 0),
    )?;
    interface::up(&name)?;
    interface::gateway(&name, Ipv4Addr::new(10, 0, 2, 2))?;
    write_resolv(Path::new("/run/hatos/resolv.conf"), "nameserver 10.0.2.3\n")?;
    fs::write(
        "/run/network.ready",
        format!("interface={name}\naddress=10.0.2.15/24\ngateway=10.0.2.2\ndns=10.0.2.3\n"),
    )?;
    Ok(name)
}
fn main() -> io::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--probe") {
        use std::io::{Read, Write};
        let destination = std::env::args()
            .nth(2)
            .ok_or_else(|| io::Error::other("usage: hatos-net --probe HOST:PORT"))?;
        let mut stream = std::net::TcpStream::connect(destination)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.write_all(b"HATOS network probe\n")?;
        let mut response = String::new();
        stream.take(65_536).read_to_string(&mut response)?;
        print!("{response}");
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("--udp-probe") {
        let destination = std::env::args()
            .nth(2)
            .ok_or_else(|| io::Error::other("usage: hatos-net --udp-probe HOST:PORT"))?;
        let socket = std::net::UdpSocket::bind("0.0.0.0:0")?;
        socket.connect(destination)?;
        socket.set_read_timeout(Some(Duration::from_secs(5)))?;
        socket.send(b"HATOS UDP probe")?;
        let mut bytes = [0; 1024];
        let count = socket.recv(&mut bytes)?;
        println!("{}", String::from_utf8_lossy(&bytes[..count]));
        return Ok(());
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match configure() {
            Ok(name) => {
                eprintln!("NETWORK READY: {name} 10.0.2.15/24 gateway=10.0.2.2 dns=10.0.2.3");
                return Ok(());
            }
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

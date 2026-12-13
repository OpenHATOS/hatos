//! Publish network readiness and resolver configuration for HATOS.
use std::{
    fs, io,
    net::Ipv4Addr,
    path::Path,
    time::{Duration, Instant},
};
mod interface;
mod wifi;

fn write_resolv(path: &Path, contents: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, contents)
}

fn configure() -> io::Result<String> {
    match fs::read_to_string("/proc/net/ip") {
        Ok(status) => return configure_dhcp(&status),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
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
    lease_files().publish(
        &name,
        "10.0.2.15/24",
        "10.0.2.2",
        Some(Ipv4Addr::new(10, 0, 2, 3)),
    )
}

fn ethernet_lease(status: &str) -> Option<(&str, &str, Option<Ipv4Addr>)> {
    let mut fields = status
        .lines()
        .find_map(|line| line.strip_prefix("eth0 "))?
        .split_whitespace();
    let address = fields.find_map(|field| field.strip_prefix("ip="))?;
    let (ipv4, _) = address.split_once('/')?;
    let ipv4: Ipv4Addr = ipv4.parse().ok()?;
    if ipv4.is_loopback() || ipv4.is_unspecified() {
        return None;
    }
    let gateway = fields.find_map(|field| field.strip_prefix("gw="))?;
    let dns = fields
        .find_map(|field| field.strip_prefix("dns="))?
        .parse()
        .ok();
    Some((address, gateway, dns))
}

fn configure_dhcp(status: &str) -> io::Result<String> {
    let (address, gateway, dns) = ethernet_lease(status)
        .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "waiting for eth0 DHCP lease"))?;
    lease_files().publish("eth0", address, gateway, dns)
}

struct LeaseFiles<'a> {
    resolver: &'a Path,
    ready: &'a Path,
}

fn lease_files() -> LeaseFiles<'static> {
    LeaseFiles {
        resolver: Path::new("/run/hatos/resolv.conf"),
        ready: Path::new("/run/network.ready"),
    }
}

impl LeaseFiles<'_> {
    fn publish(
        &self,
        device: &str,
        address: &str,
        gateway: &str,
        dns: Option<Ipv4Addr>,
    ) -> io::Result<String> {
        let resolver = dns.map_or_else(String::new, |server| format!("nameserver {server}\n"));
        write_resolv(self.resolver, &resolver)?;
        let dns = dns.map_or_else(|| "none".to_owned(), |server| server.to_string());
        let ready =
            format!("interface={device}\naddress={address}\ngateway={gateway}\ndns={dns}\n");
        fs::write(self.ready, &ready)?;
        Ok(ready)
    }

    fn clear(&self) -> io::Result<()> {
        if let Err(error) = fs::remove_file(self.ready)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }
        write_resolv(self.resolver, "")
    }
}

fn main() -> io::Result<()> {
    let action = std::env::args().nth(1);
    if let Some(event @ ("bound" | "renew" | "deconfig" | "nak" | "leasefail")) = action.as_deref()
    {
        return wifi::event(event, &lease_files());
    }
    if action.as_deref() == Some("--probe") {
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
    if action.as_deref() == Some("--udp-probe") {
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
            Ok(ready) => {
                eprintln!(
                    "NETWORK READY: {}",
                    ready.split_whitespace().collect::<Vec<_>>().join(" ")
                );
                return Ok(());
            }
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renewal_replaces_stale_dns_and_lease_loss_clears_readiness() {
        let run = tempfile::tempdir().unwrap();
        let files = LeaseFiles {
            resolver: &run.path().join("hatos/resolv.conf"),
            ready: &run.path().join("network.ready"),
        };
        files.clear().unwrap();
        files
            .publish(
                "wlan0",
                "192.0.2.23/24",
                "192.0.2.1",
                Some(Ipv4Addr::new(192, 0, 2, 53)),
            )
            .unwrap();
        assert_eq!(
            fs::read_to_string(files.resolver).unwrap(),
            "nameserver 192.0.2.53\n"
        );
        files
            .publish("wlan0", "192.0.2.23/24", "192.0.2.2", None)
            .unwrap();
        assert_eq!(fs::read_to_string(files.resolver).unwrap(), "");
        assert_eq!(
            fs::read_to_string(files.ready).unwrap(),
            "interface=wlan0\naddress=192.0.2.23/24\ngateway=192.0.2.2\ndns=none\n"
        );
        files.clear().unwrap();
        assert!(!files.ready.exists());
    }

    #[test]
    fn failed_resolver_write_does_not_announce_a_lease() {
        let run = tempfile::tempdir().unwrap();
        let files = LeaseFiles {
            resolver: run.path(),
            ready: &run.path().join("network.ready"),
        };
        assert!(
            files
                .publish("eth0", "192.0.2.42/24", "192.0.2.1", None)
                .is_err()
        );
        assert!(!files.ready.exists());
    }

    #[test]
    fn deconfiguration_reports_a_stale_marker_it_cannot_remove() {
        let run = tempfile::tempdir().unwrap();
        let files = LeaseFiles {
            resolver: &run.path().join("resolv.conf"),
            ready: run.path(),
        };
        assert!(files.clear().is_err());
        assert!(!files.resolver.exists());
    }

    #[test]
    fn rust_kernel_uses_the_ethernet_dhcp_resolver() {
        let status = "eth0 ip=192.168.1.42/24 gw=192.168.1.1 dns=192.168.1.2 mac=01:02:03:04:05:06 link=up\n";
        assert_eq!(
            ethernet_lease(status),
            Some((
                "192.168.1.42/24",
                "192.168.1.1",
                Some(Ipv4Addr::new(192, 168, 1, 2))
            ))
        );
        assert_eq!(ethernet_lease("eth0 ip=unassigned gw=none dns=none"), None);
        assert_eq!(ethernet_lease("eth0 ip=127.0.0.1/8 gw=none dns=none"), None);
        assert_eq!(
            ethernet_lease("eth0 ip=10.0.0.2/24 gw=none dns=none"),
            Some(("10.0.0.2/24", "none", None))
        );
    }
}

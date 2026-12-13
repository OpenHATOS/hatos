//! `BusyBox udhcpc` hooks for the Linux COSMIC RAM image only.
use super::{LeaseFiles, interface};
use std::{env, io, net::Ipv4Addr, process::Command};

const DEVICE: &str = "wlan0";

fn ipv4(value: &str) -> io::Result<Ipv4Addr> {
    value
        .split_ascii_whitespace()
        .next()
        .unwrap_or_default()
        .parse()
        .map_err(|_| io::Error::other("missing or invalid IPv4 DHCP option"))
}

fn prefix(mask: Ipv4Addr) -> io::Result<u32> {
    let bits = u32::from(mask);
    let ones = bits.leading_ones();
    if ones == 0 || ones != bits.count_ones() {
        return Err(io::Error::other("invalid DHCP subnet mask"));
    }
    Ok(ones)
}

fn ip(args: &[&str]) -> io::Result<()> {
    if Command::new("/bin/busybox")
        .arg("ip")
        .args(args)
        .status()?
        .success()
    {
        Ok(())
    } else {
        Err(io::Error::other("cannot apply wlan0 configuration"))
    }
}

pub(super) fn event(action: &str, lease: &LeaseFiles<'_>) -> io::Result<()> {
    if env::var("interface").as_deref() != Ok(DEVICE) {
        return Err(io::Error::other("expected a wlan0 DHCP event"));
    }
    match action {
        "deconfig" | "nak" => {
            lease.clear()?;
            return ip(&["-4", "addr", "flush", "dev", DEVICE]);
        }
        "bound" | "renew" => (),
        _ => return Ok(()),
    }
    let option = |name| ipv4(&env::var(name).unwrap_or_default());
    let address = option("ip")?;
    let mask = option("subnet")?;
    let bits = prefix(mask)?;
    let gateway = option("router")?;
    if [address, gateway]
        .iter()
        .any(|ip| ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() || ip.is_broadcast())
    {
        return Err(io::Error::other(
            "expected unicast DHCP address and gateway",
        ));
    }
    let router = gateway.to_string();
    let dns = env::var("dns").ok().map(|s| ipv4(&s)).transpose()?;
    interface::address(DEVICE, address, mask)?;
    ip(&["route", "replace", "default", "via", &router, "dev", DEVICE])?;
    lease.publish(DEVICE, &format!("{address}/{bits}"), &router, dns)?;
    eprintln!("NETWORK READY: {DEVICE} {address}/{bits}");
    // PID 1 stops reading the notification socket once the unit is active.
    if action == "bound" {
        hatos_service::ready()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dhcp_lists_use_the_first_server_and_reject_invalid_networks() {
        assert_eq!(
            ipv4("192.0.2.1 192.0.2.2").unwrap(),
            Ipv4Addr::new(192, 0, 2, 1)
        );
        assert!(ipv4("").is_err());
        assert!(ipv4("not-an-ip 192.0.2.1").is_err());
        assert_eq!(prefix(Ipv4Addr::new(255, 255, 252, 0)).unwrap(), 22);
        assert!(prefix(Ipv4Addr::new(255, 0, 255, 0)).is_err());
        assert!(prefix(Ipv4Addr::UNSPECIFIED).is_err());
    }
}

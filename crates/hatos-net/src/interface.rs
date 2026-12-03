//! Small Linux ioctl boundary; all configuration policy stays in Rust.
#![expect(
    unsafe_code,
    reason = "Linux network interface ioctls expose C unions and socket addresses"
)]
use std::{
    ffi::CString,
    io,
    net::{Ipv4Addr, UdpSocket},
    os::fd::AsRawFd,
};
fn request(name: &str) -> io::Result<libc::ifreq> {
    if name.is_empty() || name.len() >= libc::IFNAMSIZ || name.as_bytes().contains(&0) {
        return Err(io::Error::other("invalid interface name"));
    }
    // SAFETY: ifreq consists of C integers, pointers, and byte arrays, all accepting zero.
    let mut req: libc::ifreq = unsafe { std::mem::zeroed() };
    let name = CString::new(name)?;
    // SAFETY: The checked name fits in ifr_name; both buffers contain c_char on this target.
    unsafe {
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            req.ifr_name.as_mut_ptr(),
            name.as_bytes().len(),
        );
    }
    Ok(req)
}
fn sockaddr(address: Ipv4Addr) -> libc::sockaddr {
    // SAFETY: sockaddr_in and sockaddr are the same size on Linux; all fields start initialized.
    unsafe {
        let mut addr: libc::sockaddr_in = std::mem::zeroed();
        addr.sin_family = libc::AF_INET.try_into().unwrap_or_default();
        addr.sin_addr.s_addr = u32::from_ne_bytes(address.octets());
        std::mem::transmute::<libc::sockaddr_in, libc::sockaddr>(addr)
    }
}
fn number<T>(value: libc::c_ulong) -> io::Result<T>
where
    T: TryFrom<libc::c_ulong>,
    T::Error: std::error::Error + Send + Sync + 'static,
{
    T::try_from(value).map_err(io::Error::other)
}
fn apply(operation: libc::c_ulong, req: &mut libc::ifreq) -> io::Result<()> {
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    let operation = number::<libc::Ioctl>(operation)?;
    // SAFETY: req is an initialized writable ifreq; operation is a fixed interface ioctl below.
    if unsafe { libc::ioctl(socket.as_raw_fd(), operation, req) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
pub fn up(name: &str) -> io::Result<()> {
    let mut req = request(name)?;
    apply(libc::SIOCGIFFLAGS, &mut req)?;
    // SAFETY: SIOCGIFFLAGS initialized the flags union member.
    unsafe {
        req.ifr_ifru.ifru_flags |= i16::try_from(libc::IFF_UP).unwrap_or_default();
    }
    apply(libc::SIOCSIFFLAGS, &mut req)
}
pub fn address(name: &str, address: Ipv4Addr, netmask: Ipv4Addr) -> io::Result<()> {
    let mut req = request(name)?;
    req.ifr_ifru.ifru_addr = sockaddr(address);
    apply(libc::SIOCSIFADDR, &mut req)?;
    req.ifr_ifru.ifru_netmask = sockaddr(netmask);
    apply(libc::SIOCSIFNETMASK, &mut req)
}
pub fn gateway(name: &str, gateway: Ipv4Addr) -> io::Result<()> {
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    let name = CString::new(name)?;
    // SAFETY: rtentry is a C aggregate whose fields accept zero initialization.
    let mut route: libc::rtentry = unsafe { std::mem::zeroed() };
    route.rt_dst = sockaddr(Ipv4Addr::UNSPECIFIED);
    route.rt_genmask = sockaddr(Ipv4Addr::UNSPECIFIED);
    route.rt_gateway = sockaddr(gateway);
    route.rt_flags = libc::RTF_UP | libc::RTF_GATEWAY;
    route.rt_dev = name.as_ptr().cast_mut();
    let operation = number::<libc::Ioctl>(libc::SIOCADDRT)?;
    // SAFETY: route and the referenced interface string remain valid through this ioctl.
    if unsafe { libc::ioctl(socket.as_raw_fd(), operation, &route) } < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EEXIST) {
            return Err(error);
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::{address, apply, number, request, sockaddr, up};
    use std::net::Ipv4Addr;

    mod positive {
        use super::*;

        #[test]
        fn interface_name_boundaries() {
            assert!(request("abcdefghijklmno").is_ok());
        }

        #[test]
        fn sockaddr_encodes_family_and_network_order_bytes() {
            let addr = sockaddr(Ipv4Addr::new(10, 0, 2, 15));
            assert_eq!(i32::from(addr.sa_family), libc::AF_INET);
            assert_eq!(addr.sa_data[2..6], [10, 0, 2, 15]);
        }
    }

    mod negative {
        use super::*;

        #[test]
        fn interface_name_at_sixteen_bytes_is_rejected() {
            assert!(request("abcdefghijklmnop").is_err());
        }

        #[test]
        fn empty_interface_name_is_rejected() {
            assert!(request("").is_err());
        }

        #[test]
        fn nul_interface_name_is_rejected() {
            assert!(request("eth0\0oops").is_err());
        }

        fn assert_interface_absent() {
            let mut req = request("hatos-none0").unwrap();
            assert_eq!(
                apply(libc::SIOCGIFFLAGS, &mut req)
                    .unwrap_err()
                    .raw_os_error(),
                Some(libc::ENODEV)
            );
        }

        #[test]
        fn up_on_a_missing_interface_fails_without_creating_it() {
            assert_interface_absent();
            assert_eq!(
                up("hatos-none0").unwrap_err().raw_os_error(),
                Some(libc::ENODEV)
            );
            assert_interface_absent();
        }

        #[test]
        fn address_on_a_missing_interface_fails_without_creating_it() {
            assert_interface_absent();
            let error = address(
                "hatos-none0",
                Ipv4Addr::new(10, 0, 2, 15),
                Ipv4Addr::new(255, 255, 255, 0),
            )
            .unwrap_err();
            // Linux may check capability before looking up the interface.
            assert!(matches!(
                error.raw_os_error(),
                Some(libc::EPERM | libc::ENODEV)
            ));
            assert_interface_absent();
        }
    }

    mod robustness {
        use super::*;

        #[test]
        fn number_conversion_overflow_is_an_error_not_a_wrap() {
            assert!(number::<u8>(256).is_err());
        }
    }
}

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
    #[test]
    fn interface_names_cannot_overrun_the_abi_buffer() {
        assert!(super::request("").is_err());
        assert!(super::request("abcdefghijklmnop").is_err());
        assert!(super::request("eth0\0oops").is_err());
        assert!(super::request("eth0").is_ok());
    }
}

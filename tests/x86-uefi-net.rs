//! Userspace half of the QEMU Ethernet test. The same binary runs with either NIC.
use super::{__errno_location, close, open, read, syscall, write};

fn report(message: &[u8]) {
    // SAFETY: The buffer is readable for the entire call.
    unsafe { write(1, message.as_ptr(), message.len()) };
}

fn endpoint(ip: [u8; 4], port: u16) -> [u8; 16] {
    let mut addr = [0; 16];
    addr[0] = 2;
    addr[2..4].copy_from_slice(&port.to_be_bytes());
    addr[4..8].copy_from_slice(&ip);
    addr
}

fn ready(fd: i32, events: i16) -> bool {
    let mut pollfd = [fd, i32::from(events)];
    // SAFETY: This is one Linux pollfd, with revents in the high half of word 1.
    unsafe {
        syscall(7, pollfd.as_mut_ptr(), 1_u64, 4000_i32) == 1
            && (pollfd[1] >> 16) & i32::from(events) != 0
    }
}

type Ip = [u8; 4];

fn lease() -> Option<(Ip, Ip, Ip)> {
    use core::net::Ipv4Addr;
    let mut status = [0; 160];
    // SAFETY: Static C path, bounded read, and no poll array when nfds is zero.
    unsafe {
        for _ in 0..600 {
            let fd = open(c"/proc/net/ip".as_ptr(), 0);
            if fd < 0 {
                return None;
            }
            let n = read(fd, status.as_mut_ptr(), status.len());
            close(fd);
            let bytes = status.get(..usize::try_from(n).ok()?)?;
            let line = core::str::from_utf8(bytes).ok()?;
            let field = |prefix: &str| {
                line.split_ascii_whitespace()
                    .find_map(|word| word.strip_prefix(prefix))?
                    .split('/')
                    .next()?
                    .parse::<Ipv4Addr>()
                    .ok()
            };
            if let (Some(ip), Some(gw), Some(dns)) = (field("ip="), field("gw="), field("dns=")) {
                if ip.octets() == [10, 0, 2, 15]
                    && (gw.octets() != [10, 0, 2, 2] || dns.octets() != [10, 0, 2, 3])
                {
                    return None;
                }
                report(bytes);
                return Some((ip.octets(), gw.octets(), dns.octets()));
            }
            syscall(7, 0_u64, 0_u64, 25_i32);
        }
    }
    None
}

fn check_route(gw: Ip, vm: bool) -> bool {
    let mut table = [0u8; 512];
    // SAFETY: Static C path and bounded buffer.
    let n = unsafe {
        let fd = open(c"/proc/net/route".as_ptr(), 0);
        if fd < 0 {
            return false;
        }
        let n = read(fd, table.as_mut_ptr(), table.len());
        close(fd);
        n
    };
    let Some(bytes) = usize::try_from(n).ok().and_then(|len| table.get(..len)) else {
        return false;
    };
    let Ok(text) = core::str::from_utf8(bytes) else {
        return false;
    };
    let mut lines = text.lines();
    let Some(header) = lines.next() else {
        return false;
    };
    if !header.starts_with("Iface\tDestination\tGateway") {
        return false;
    }
    let want_gw = u32::from_ne_bytes(gw);
    let mut saw_default = false;
    let mut saw_subnet = false;
    for line in lines {
        let mut cols = line.split_ascii_whitespace();
        let (
            Some(iface),
            Some(dest),
            Some(gateway),
            Some(flags),
            Some(_refcnt),
            Some(_use),
            Some(_metric),
            Some(mask),
            Some(_mtu),
            Some(_win),
            Some(_irtt),
            None,
        ) = (
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
        )
        else {
            return false;
        };
        if iface != "eth0" {
            continue;
        }
        let Ok(dest_val) = u32::from_str_radix(dest, 16) else {
            return false;
        };
        let Ok(gw_val) = u32::from_str_radix(gateway, 16) else {
            return false;
        };
        let Ok(mask_val) = u32::from_str_radix(mask, 16) else {
            return false;
        };
        if dest_val == 0 && gw_val == want_gw && flags == "0003" && mask_val == 0 {
            saw_default = true;
        }
        if dest_val != 0
            && gw_val == 0
            && flags == "0001"
            && (!vm
                || (dest_val == u32::from_ne_bytes([10, 0, 2, 0])
                    && mask_val == u32::from_ne_bytes([255, 255, 255, 0])))
        {
            saw_subnet = true;
        }
    }
    saw_default && saw_subnet
}

fn datagram(protocol: i32, to: &[u8; 16], request: &[u8], reply: &mut [u8]) -> Option<usize> {
    let mut peer = [0u8; 16];
    let mut size = 16u32;
    // SAFETY: All data and address ranges are live for the stated lengths.
    unsafe {
        let fd = syscall(41, 2_i32, 2_i32, protocol) as i32;
        if fd < 0 {
            return None;
        }
        let ok = syscall(
            44,
            fd,
            request.as_ptr(),
            request.len(),
            0_u64,
            to.as_ptr(),
            16_u64,
        ) == request.len() as i64;
        if !ok {
            report(b"sendto failed\n");
        } else if !ready(fd, 1) {
            report(b"no datagram ready\n");
            close(fd);
            return None;
        }
        let n = if ok {
            syscall(
                45,
                fd,
                reply.as_mut_ptr(),
                reply.len(),
                0_u64,
                peer.as_mut_ptr(),
                &raw mut size,
            )
        } else {
            -1
        };
        close(fd);
        if n < 0 {
            report(b"recvfrom failed\n");
        } else if size != 16 || &peer != to {
            report(b"unexpected datagram source\n");
        }
        (n >= 0 && size == 16 && &peer == to).then_some(n as usize)
    }
}

fn datagram_edges(to: &[u8; 16], query: &[u8]) -> bool {
    let mut byte = 0u8;
    let mut name = 0xa5u8;
    let vector = [&raw mut byte as usize, 1];
    let mut msg = [
        &raw mut name as usize,
        0,
        vector.as_ptr() as usize,
        1,
        0,
        0,
        0,
    ];
    let mut event = [0x8000_0001u32, 17, 0];
    // SAFETY: Linux x86-64 msghdr, iovec and packed epoll_event; all referenced
    // data stays live through the synchronous system calls.
    unsafe {
        let fd = syscall(41, 2_i32, 2_i32, 17_i32) as i32;
        let epoll = syscall(291, 0_u64) as i32;
        if fd < 0
            || epoll < 0
            || syscall(42, fd, to.as_ptr(), 16_u64) != 0
            || syscall(233, epoll, 1_i32, fd, event.as_ptr()) != 0
        {
            return false;
        }
        for _ in 0..2 {
            msg[1] = 0;
            msg[6] = 0;
            if write(fd, query.as_ptr(), query.len()) != query.len() as isize
                || syscall(232, epoll, event.as_mut_ptr(), 1_i32, 4000_i32) != 1
                || event[0] & 1 == 0
                || event[1] != 17
                || read(fd, &raw mut byte, 0) != 0
                || syscall(47, fd, msg.as_mut_ptr(), 0x40_u64) != 1
                || byte != query[0]
                || name != 0xa5
                || msg[1] != 16
                || msg[6] != 0x20
            {
                return false;
            }
        }
        syscall(48, fd, 0_i32) == 0
            && read(fd, &raw mut byte, 1) == 0
            && write(fd, query.as_ptr(), query.len()) == query.len() as isize
            && syscall(48, fd, 1_i32) == 0
            && write(fd, query.as_ptr(), query.len()) == -1
            && *__errno_location() == 32
            && close(fd) == 0
            && close(epoll) == 0
    }
}

fn tcp_edges() -> bool {
    let nodelay = 1_i32;
    let timeout = [0_i64, 10_000];
    // No peer owns this address on the isolated QEMU user network.
    let absent = endpoint([10, 0, 2, 201], 8080);
    // SAFETY: The option values and sockaddr remain live for each syscall.
    unsafe {
        let listener = syscall(41, 2_i32, 1_i32, 6_i32) as i32;
        // SO_REUSEADDR precedes every Tokio and Rust std listener bind.
        if listener < 0
            || syscall(54, listener, 1_u64, 2_u64, &raw const nodelay, 2_u64) != -1
            || *__errno_location() != 22
            || syscall(54, listener, 1_u64, 2_u64, &raw const nodelay, 4_u64) != 0
            || syscall(50, listener, 4_i32) != 0
            || syscall(54, listener, 6_u64, 1_u64, &raw const nodelay, 4_u64) != 0
            || close(listener) != 0
        {
            return false;
        }
        let fd = syscall(41, 2_i32, 1_i32, 6_i32) as i32;
        fd >= 0
            && syscall(54, fd, 1_u64, 21_u64, timeout.as_ptr(), 16_u64) == 0
            && syscall(42, fd, absent.as_ptr(), 16_u64) == -1
            && *__errno_location() == 115
            && syscall(42, fd, absent.as_ptr(), 16_u64) == -1
            && *__errno_location() == 114
            && close(fd) == 0
    }
}

fn download(to: &[u8; 16], local: Ip) -> bool {
    let request = b"GET /hatos-net-385.bin HTTP/1.0\r\nHost: hatos.test\r\n\r\n";
    let mut addr = [0u8; 16];
    let mut size = 4_u32;
    let mut error = -1_i32;
    // SAFETY: The syscall argument layouts are Linux x86-64 and the local
    // data buffers cover the advertised sizes, including truncated sockaddrs.
    unsafe {
        let fd = syscall(41, 2_i32, 0x801_i32, 6_i32) as i32;
        if fd < 0 || syscall(42, fd, to.as_ptr(), 15_u64) != -1 || *__errno_location() != 22 {
            return false;
        }
        if syscall(42, fd, to.as_ptr(), 16_u64) != 0 && *__errno_location() != 115 {
            return false;
        }
        let timeout = [0_i64, 10_000];
        let bad = [0_i64, 1_000_000];
        let nodelay = 1_i32;
        if !ready(fd, 4)
            || syscall(54, fd, 6_u64, 1_u64, &raw const nodelay, 4_u64) != 0
            || syscall(54, fd, 1_u64, 20_u64, bad.as_ptr(), 16_u64) != -1
            || *__errno_location() != 22
            || syscall(54, fd, 1_u64, 20_u64, timeout.as_ptr(), 16_u64) != 0
            || syscall(54, fd, 1_u64, 21_u64, timeout.as_ptr(), 16_u64) != 0
            || syscall(72, fd, 4_i32, 0_i32) != 0
            || read(fd, addr.as_mut_ptr(), 1) != -1
            || *__errno_location() != 11
            || syscall(72, fd, 4_i32, 0x800_i32) != 0
            || syscall(55, fd, 1_u64, 4_u64, &raw mut error, &raw mut size) != 0
            || error != 0
            || syscall(52, fd, addr.as_mut_ptr(), &raw mut size) != 0
            || size != 16
            || addr[..4] != to[..4]
            || addr[4..] != [0; 12]
            || syscall(51, fd, addr.as_mut_ptr(), &raw mut size) != 0
            || addr[4..8] != local
            || addr[2..4] == [0, 0]
            || read(fd, addr.as_mut_ptr(), 0) != 0
            || write(fd, request.as_ptr(), request.len()) != request.len() as isize
            || syscall(48, fd, 1_i32) != 0
        {
            return false;
        }
        // Check every byte through multiple descriptor ring wraps and TCP windows.
        let mut buffer = [0; 2048];
        let mut header = [0; 512];
        let mut used = 0;
        let mut body = false;
        let mut count = 0;
        while ready(fd, 1) {
            let n = read(fd, buffer.as_mut_ptr(), buffer.len());
            if n <= 0 {
                return n == 0 && count == 131072 && close(fd) == 0;
            }
            for &byte in &buffer[..n as usize] {
                if body {
                    if byte != (count % 251) as u8 {
                        return false;
                    }
                    count += 1;
                } else {
                    if used == header.len() {
                        return false;
                    }
                    header[used] = byte;
                    used += 1;
                    if header[..used].ends_with(b"\r\n\r\n") {
                        if !header.starts_with(b"HTTP/1.0 200 ") {
                            return false;
                        }
                        body = true;
                    }
                }
            }
        }
    }
    false
}

pub fn run() -> i32 {
    let Some((local, gw, dns)) = lease() else {
        return 91;
    };
    report(b"userspace DHCP: PASS\n");
    let vm = local == [10, 0, 2, 15];
    if !check_route(gw, vm) {
        report(b"userspace route: FAIL\n");
        return 99;
    }
    report(b"userspace route: PASS\n");
    let host = if vm {
        [10, 0, 2, 2]
    } else if let Some(ip) =
        option_env!("HATOS_X86_NET_BENCH").and_then(|s| s.parse::<core::net::Ipv4Addr>().ok())
    {
        ip.octets()
    } else {
        return 96;
    };
    let echo = b"\x08\x00\x00\x00\x00\x00\x00\x01HATOS";
    let mut reply = [0; 512];
    if datagram(1, &endpoint(host, 0), echo, &mut reply) != Some(echo.len())
        || reply[..2] != [0, 0]
        || reply[6..echo.len()] != echo[6..]
    {
        return 92;
    }
    report(b"userspace ICMP: PASS\n");
    let port = if vm {
        env!("HATOS_NET_PORT").parse::<u16>().unwrap()
    } else {
        8080
    };
    let (server, query): (_, &[u8]) = if vm {
        (
            endpoint(host, port),
            b"HT\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x05hatos\x04test\x00\x00\x01\x00\x01",
        )
    } else {
        (
            endpoint(dns, 53),
            b"HT\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x07example\x03com\x00\x00\x01\x00\x01",
        )
    };
    let Some(n) = datagram(17, &server, query, &mut reply) else {
        return 93;
    };
    let first = query.len();
    if n < first
        || reply[..2] != query[..2]
        || reply[2] & 0x82 != 0x80
        || reply[3] & 15 != 0
        || reply[4..6] != [0, 1]
        || reply[6..8] == [0, 0]
        || reply[12..first] != query[12..]
    {
        return 94;
    }
    // The first answer can repeat the QNAME literally or point back to it.
    let answer = &reply[first..n];
    let Some(record) = answer
        .strip_prefix(&[0xc0, 12])
        .or_else(|| answer.strip_prefix(&query[12..first - 4]))
    else {
        return 94;
    };
    if record.len() < 14
        || record[..4] != [0, 1, 0, 1]
        || record[8..10] != [0, 4]
        || record[10..14] == [0; 4]
        || (vm && record[10..14] != host)
    {
        return 94;
    }
    if vm && !datagram_edges(&server, query) {
        return 97;
    }
    report(b"userspace DNS: PASS\n");
    if vm && !tcp_edges() {
        return 98;
    }
    if !download(&endpoint(host, port), local) {
        return 95;
    }
    report(b"userspace HTTP: PASS\n");
    if !vm {
        // Leave the results on the physical GOP console instead of waiting
        // for QMP-driven PS/2 input. exit_group takes just the exit code.
        // SAFETY: No pointer arguments.
        unsafe { syscall(231, 0_i32) };
    }
    0
}

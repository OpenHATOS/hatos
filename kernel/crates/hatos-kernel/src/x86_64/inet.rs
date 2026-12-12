//! Linux IPv4 open-file state. TCP and UDP use the same socket implementation
//! as the Pi. Ping sockets accept echo requests only, not raw IP traffic.

use super::{InetSocket, Ipv4Endpoint, NET};
use alloc::vec;
use kernel_core::abi::{errno, poll, sock};
use smoltcp::{
    iface::SocketHandle,
    socket::icmp,
    wire::{IpAddress, Ipv4Address},
};

pub enum Socket {
    Transport(InetSocket),
    Echo(Echo),
}

pub struct Echo {
    handle: SocketHandle,
    id: u16,
    peer: Option<Ipv4Endpoint>,
}

impl Drop for Echo {
    fn drop(&mut self) {
        if let Some(stack) = NET.lock().as_mut() {
            stack.sockets.remove(self.handle);
        }
    }
}

impl Socket {
    pub fn new(kind: u64, protocol: u64) -> Result<Self, i64> {
        match (kind, protocol) {
            (sock::SOCK_STREAM, 0 | 6) | (sock::SOCK_DGRAM, 0 | 17) => {
                InetSocket::new(kind).map(Self::Transport)
            }
            (sock::SOCK_DGRAM, 1) => {
                let mut guard = NET.lock();
                let stack = guard.as_mut().ok_or(-errno::ENETUNREACH)?;
                let queue =
                    || icmp::PacketBuffer::new(vec![icmp::PacketMetadata::EMPTY; 4], vec![0; 4096]);
                let mut socket = icmp::Socket::new(queue(), queue());
                let id = stack.alloc_ephemeral_port();
                socket
                    .bind(icmp::Endpoint::Ident(id))
                    .map_err(|_| -errno::EINVAL)?;
                Ok(Self::Echo(Echo {
                    handle: stack.sockets.add(socket),
                    id,
                    peer: None,
                }))
            }
            _ => Err(-errno::EPROTONOSUPPORT),
        }
    }

    pub fn transport(&mut self) -> Result<&mut InetSocket, i64> {
        match self {
            Self::Transport(socket) => Ok(socket),
            Self::Echo(_) => Err(-errno::EOPNOTSUPP),
        }
    }

    pub fn set_nodelay(&mut self, enabled: bool) -> Result<(), i64> {
        let socket = self.transport()?;
        if socket.kind != sock::SOCK_STREAM {
            return Err(-errno::ENOPROTOOPT);
        }
        let apply = |stack: &mut super::NetStack, handle| {
            stack
                .sockets
                .get_mut::<smoltcp::socket::tcp::Socket>(handle)
                .set_nagle_enabled(!enabled);
        };
        {
            let mut guard = socket.stack_lock().lock();
            let stack = guard.as_mut().ok_or(-errno::ENETUNREACH)?;
            for &handle in socket.handle.iter().chain(&socket.listen_handles) {
                apply(stack, handle);
            }
        }
        if !socket.wlan_listen_handles.is_empty()
            && let Some(wlan) = super::WLAN.lock().as_mut()
        {
            for &handle in &socket.wlan_listen_handles {
                apply(wlan, handle);
            }
        }
        socket.nodelay = enabled;
        Ok(())
    }

    pub fn connect_timeout(&mut self) -> Result<i64, i64> {
        // The handshake continues asynchronously, as for a nonblocking connect.
        self.transport()?.connect_waiter = None;
        Ok(-errno::EINPROGRESS)
    }

    pub fn address(&self, peer: bool) -> Result<Ipv4Endpoint, i64> {
        match self {
            Self::Transport(s) if peer => s.remote.ok_or(-errno::ENOTCONN),
            Self::Transport(s) => Ok(s.local_addr()),
            Self::Echo(s) if peer => s.peer.ok_or(-errno::ENOTCONN),
            Self::Echo(s) => {
                let ip = NET
                    .lock()
                    .as_ref()
                    .and_then(|n| n.ipv4_cidr)
                    .map_or([0; 4], |cidr| cidr.address().octets());
                Ok((ip, s.id))
            }
        }
    }

    pub fn connect(&mut self, ep: Ipv4Endpoint, nonblocking: bool, tid: i32) -> Result<(), i64> {
        let s = match self {
            Self::Echo(echo) => {
                echo.peer = Some(ep);
                return Ok(());
            }
            Self::Transport(s) => s,
        };
        // poll and SO_ERROR may observe completion before the caller resumes.
        if s.connect_waiter == Some(tid) && s.remote == Some(ep) {
            let result = s.check_connected();
            if result == Ok(false) {
                return Err(-errno::EAGAIN);
            }
            s.connect_waiter = None;
            s.connecting = false;
            if result.is_err() {
                s.remote = None;
            }
            return result.map(|_| ());
        }
        if s.connecting {
            return Err(-114); // EALREADY
        }
        if s.kind == sock::SOCK_STREAM && s.remote.is_some() {
            return Err(-errno::EISCONN);
        }
        match s.connect_start(ep.0, ep.1) {
            Ok(true) => Ok(()),
            Ok(false) if nonblocking => Err(-errno::EINPROGRESS),
            Ok(false) => {
                s.connect_waiter = Some(tid);
                Err(-errno::EAGAIN)
            }
            Err(error) => {
                s.remote = None;
                Err(error)
            }
        }
    }

    pub fn send(&mut self, data: &[u8], dest: Option<Ipv4Endpoint>) -> Result<usize, i64> {
        let echo = match self {
            Self::Transport(s) => return s.try_send(data, dest),
            Self::Echo(echo) => echo,
        };
        if data.len() < 8 || !data.starts_with(&[8, 0]) {
            return Err(-errno::EINVAL);
        }
        if data.len() > 1480 {
            return Err(-90);
        } // EMSGSIZE
        let (ip, _) = dest.or(echo.peer).ok_or(-errno::ENOTCONN)?;
        let mut guard = NET.lock();
        let stack = guard.as_mut().ok_or(-errno::ENETUNREACH)?;
        let packet = stack
            .sockets
            .get_mut::<icmp::Socket>(echo.handle)
            .send(data.len(), IpAddress::Ipv4(Ipv4Address::from_octets(ip)))
            .map_err(|e| match e {
                icmp::SendError::BufferFull => -errno::EAGAIN,
                icmp::SendError::Unaddressable => -errno::ENETUNREACH,
            })?;
        packet.copy_from_slice(data);
        // smoltcp serializes the packet with a fresh checksum on dispatch.
        packet[4..6].copy_from_slice(&echo.id.to_be_bytes());
        stack.poll_once();
        Ok(data.len())
    }

    pub fn recv(&mut self, out: &mut [u8]) -> Result<(usize, Option<Ipv4Endpoint>, i32), i64> {
        let echo = match self {
            Self::Transport(s) => return s.try_recv_msg(out),
            Self::Echo(echo) => echo,
        };
        let mut guard = NET.lock();
        let stack = guard.as_mut().ok_or(-errno::ENETUNREACH)?;
        stack.poll_once();
        let socket = stack.sockets.get_mut::<icmp::Socket>(echo.handle);
        loop {
            let (packet, IpAddress::Ipv4(ip)) = socket.recv().map_err(|_| -errno::EAGAIN)?;
            if echo.peer.is_some_and(|peer| peer.0 != ip.octets()) {
                continue;
            }
            let len = out.len().min(packet.len());
            out[..len].copy_from_slice(&packet[..len]);
            let flags = if len < packet.len() {
                sock::MSG_TRUNC
            } else {
                0
            };
            return Ok((len, Some((ip.octets(), 0)), flags));
        }
    }

    pub fn poll(&mut self, events: i16) -> i16 {
        let echo = match self {
            Self::Transport(s) => return s.poll_events(events),
            Self::Echo(echo) => echo,
        };
        let mut guard = NET.lock();
        let Some(stack) = guard.as_mut() else {
            return poll::POLLERR;
        };
        stack.poll_once();
        let socket = stack.sockets.get::<icmp::Socket>(echo.handle);
        (i16::from(socket.can_recv()) * poll::POLLIN | i16::from(socket.can_send()) * poll::POLLOUT)
            & events
    }
}

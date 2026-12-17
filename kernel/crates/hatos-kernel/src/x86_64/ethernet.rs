//! Polled Ethernet queues. A receive buffer stays CPU-owned until the next
//! receive call. The independent TX token lets smoltcp reply without copying.

#[cfg(feature = "x86-hardware")]
use super::igc;
use super::virtio_net;
use smoltcp::{
    phy::{self, DeviceCapabilities, Medium},
    time::Instant,
};

pub(super) fn uptime_ns() -> u64 {
    super::clock::time_ns(1).unwrap_or_default() as u64
}

pub(super) enum NetDevice {
    Virtio(virtio_net::Rx, virtio_net::Tx),
    #[cfg(feature = "x86-hardware")]
    Intel(igc::Rx, igc::Tx),
}

impl NetDevice {
    pub(super) fn link_up(&self) -> bool {
        match self {
            Self::Virtio(..) => true,
            #[cfg(feature = "x86-hardware")]
            Self::Intel(rx, _) => rx.link_up(),
        }
    }
}

pub(super) struct Frame<'a>(&'a [u8]);

impl phy::RxToken for Frame<'_> {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        // The panic path cannot read smoltcp's neighbour cache.
        super::obs::learn_frame(self.0);
        f(self.0)
    }
}

pub(super) enum Reply<'a> {
    Virtio(&'a mut virtio_net::Tx),
    #[cfg(feature = "x86-hardware")]
    Intel(&'a mut igc::Tx),
}

impl phy::TxToken for Reply<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        match self {
            Self::Virtio(tx) => tx.send(len, f),
            #[cfg(feature = "x86-hardware")]
            Self::Intel(tx) => tx.send(len, f),
        }
    }
}

impl phy::Device for NetDevice {
    type RxToken<'a> = Frame<'a>;
    type TxToken<'a> = Reply<'a>;

    fn receive(&mut self, _: Instant) -> Option<(Frame<'_>, Reply<'_>)> {
        match self {
            Self::Virtio(rx, tx) if tx.ready() => Some((Frame(rx.receive()?), Reply::Virtio(tx))),
            #[cfg(feature = "x86-hardware")]
            Self::Intel(rx, tx) if tx.ready() => Some((Frame(rx.receive()?), Reply::Intel(tx))),
            _ => None,
        }
    }

    fn transmit(&mut self, _: Instant) -> Option<Reply<'_>> {
        match self {
            Self::Virtio(_, tx) => tx.ready().then_some(Reply::Virtio(tx)),
            #[cfg(feature = "x86-hardware")]
            Self::Intel(_, tx) => tx.ready().then_some(Reply::Intel(tx)),
        }
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = 1514;
        caps.max_burst_size = Some(8);
        caps
    }
}

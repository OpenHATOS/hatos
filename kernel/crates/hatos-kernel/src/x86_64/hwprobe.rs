//! Physical-hardware bring-up probes, run after the kernel heap exists: PCI
//! inventory, USB, Ethernet, storage and HD Audio controllers.
//! Enabled by the `x86-hardware` feature, which the mini PC image uses.

use super::{hda, igc, nvme, pcicfg, serial, serial_hex, xhci};

pub(super) fn run() {
    let mut audio = hda::Outputs::default();
    pcicfg::scan(|found| {
        serial("pci ");
        serial_hex(
            u64::from(found.bus) << 8 | u64::from(found.device) << 3 | u64::from(found.function),
        );
        serial(" ");
        serial_hex(u64::from(found.vendor) << 16 | u64::from(found.id));
        serial(" class=");
        serial_hex(u64::from(found.class));
        serial("\r\n");
        audio.probe(found);
        if let Some(report) = xhci::probe(found) {
            serial("xhci ");
            serial_hex(u64::from(report.location));
            serial(" version=");
            serial_hex(u64::from(report.version));
            serial(" ports=");
            serial_hex(u64::from(report.ports));
            serial(" connected=");
            serial_hex(u64::from(report.connected));
            serial(if report.reset_ok {
                " reset=ok"
            } else {
                " reset=FAILED"
            });
            serial(if report.noop_ok {
                " noop+slot=ok"
            } else {
                " noop+slot=FAILED"
            });
            for word in report.detail {
                serial(" ");
                serial_hex(u64::from(word));
            }
            serial(" dev=");
            for word in report.device {
                serial_hex(u64::from(word));
                serial(" ");
            }
            serial("\r\n");
        }
        if let Some(sectors) = nvme::probe(found) {
            serial("nvme ");
            serial_hex(
                u64::from(found.bus) << 8
                    | u64::from(found.device) << 3
                    | u64::from(found.function),
            );
            serial(" sectors=");
            serial_hex(sectors);
            serial("\r\n");
        }
        if let Some(report) = igc::probe(found) {
            serial("igc ");
            serial_hex(u64::from(report.location));
            serial(" bar=");
            serial_hex(u64::from(report.base));
            serial(" status=");
            serial_hex(u64::from(report.status));
            serial(" mac=");
            serial_hex(u64::from(report.mac[1]));
            serial_hex(u64::from(report.mac[0]));
            serial("\r\n");
            if !super::net::has_eth0()
                && let Some((mac, device)) = report.open()
            {
                super::net::start(mac, device);
            }
        }
    });
    audio.activate();
}

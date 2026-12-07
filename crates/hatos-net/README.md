# hatos-net

A small guest IPv4 setup and connectivity tool for QEMU user-mode networking, without an external `ip` or DHCP program.

The normal path configures loopback and the first non-loopback interface with `10.0.2.15/24`, gateway `10.0.2.2`, and DNS `10.0.2.3`. It writes resolver configuration and a readiness file under `/run`. These fixed QEMU defaults are not a general network configuration system.

For a reachable test service, `hatos-net --probe HOST:PORT` sends a TCP probe, and `hatos-net --udp-probe HOST:PORT` sends a UDP probe. Both wait for a response; they require a suitable peer.

## Test

From the repository root, run `cargo test -p hatos-net`. See the [testing guide](../../docs/testing.md) for guest networking verification and the [project README](../../README.md) for system setup.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.

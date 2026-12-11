# HATOS changes

- Rename the upstream package and executable to `hatos-cosmic-notifications`.
- Allow 15 seconds for the startup handshake with the COSMIC panel. On the
  single-vCPU VM, the panel needed longer than the upstream one-second deadline.
- Build without the optional systemd feature for the HATOS guest.

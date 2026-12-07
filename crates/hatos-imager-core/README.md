# hatos-imager-core

The host-side media creation engine shared by HATOS Imager's command-line frontend and desktop wizard components. It separates image and device operations from presentation so both frontends can use the same checks.

## What it provides

- A target registry, TOML and JSON image catalogs, workspace discovery, and an HTTPS download cache.
- Device discovery and eligibility checks, flash plans, and optional first-boot customization.
- Streaming image writes, SHA-256 checks, readback verification, and structured progress events.
- A request/event protocol for the elevated write helper. Linux Raspberry Pi SD handling builds on `hatos-image`.

The first hardware target is Raspberry Pi 3 B SD media. Other registry entries may be planned rather than implemented; inspect the CLI's target list before using them. The core is a library, not a standalone flashing program.

## Development

From the repository root:

```sh
cargo test -p hatos-imager-core
just imager-targets --all
```

See [imager design](../../docs/imager-design.md) for the target model, privilege boundary, and implementation status, and [hatos-imager-cli](../hatos-imager-cli/README.md) for the command-line frontend. Physical writes are destructive; use the inspection and confirmation flow described there.

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.

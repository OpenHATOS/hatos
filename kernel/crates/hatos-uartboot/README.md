# hatos-uartboot

A small AArch64 UART chainloader for Raspberry Pi 3 B and QEMU `raspi3b`. It lets a host upload a kernel instead of rewriting the boot medium for every kernel iteration.

The chainloader relocates itself, announces `HATOS-UARTBOOT v1` on PL011 UART0, receives CRC32-checked framed uploads, and jumps to the uploaded image with the device-tree address. It supports baud-rate switching and device-tree initrd patching, and returns the UART to 115200 baud before handoff.

## Build and verify

From the repository root:

```sh
just build-uartboot
just smoke-uartboot
```

The smoke recipe exercises the chainloader, slim kernel, and external initrd in QEMU. For physical Pi setup and deployment, see the [storage guide](../../../docs/storage.md) and [testing guide](../../../docs/testing.md). The chainloader is bare-metal board-specific software, not a general serial file-transfer utility.

Licensed under GPL-2.0-or-later, as specified by the kernel workspace.

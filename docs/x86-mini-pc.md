# x86-64 mini PC test machine

[Wiki home](README.md) · Related: [kernel and image build](kernel-build.md), [testing](testing.md)

This page records the physical x86-64 machine used to test HATOS on real
hardware, how it is wired, and what has and has not been verified. Facts are
marked **Verified** (seen on the machine or in a log), **Read from screen**
(from a low-resolution capture) or **Not verified**. Dates are 2026-12-10 unless
stated.

## Machine

| Item | Value |
| --- | --- |
| Vendor / model | HC Technology, Ltd. `HCAR5000-M1` (Read from screen). BIOS banner: `AR5000-MI 0.22 x64`. |
| Firmware | AMI Aptio setup, version 2.22.1282, built 2022-10-26, UEFI (Verified). Enter setup with `Del` or `Esc`. |
| CPU | AMD Ryzen 5 5600U with Radeon Graphics, 12 threads, 2.3 GHz (Verified). |
| Memory | 16 GiB DDR4-3200 (BIOS); Linux reports 15,705,916 kB usable (Verified). |
| Storage | One NVMe drive, `nvme0n1`, about 477 GiB, with three partitions (about 600 MiB, 2 GiB, 474 GiB). It holds an existing Fedora install (Verified). Tests must not write to it. |
| Ethernet | Two NICs: Intel I225-V `1C:83:41:32:15:0F` (driver `igc`) and a second NIC `1C:83:41:32:15:10` (type Not verified). |
| Wi-Fi / Bluetooth | `wlan0` exists (not configured). Realtek Bluetooth radio `0bda:c821`. |
| Audio | C-Media USB audio device `0d8c:0014`. |
| USB | Four xHCI controllers. The HID injector (below) is on the front-side port that enumerates as `usb 1-4`. |
| Serial | No COM1 cable. Kernels that only print to the legacy serial port show nothing on screen. |

The machine boots Linux 7.3.7 (Alpine netboot) to a root shell with working
Ethernet, NVMe and USB (Verified). `lsblk`, `lsusb` and `ip -br` are not in
Alpine's BusyBox, so use `/proc`, `/sys` and `ip -4 a`.

## Wiring and control from Kudzu

| Link | Detail |
| --- | --- |
| Power | A Zigbee relay named "Office Work Light" (SONOFF S31 Lite zb, IEEE `00124b0029191a1a`) on the HatchHome controller. Switch it with `hatchhome-cli set 00124b0029191a1a --power on\|off`. The CLI cannot read live power state. |
| LAN | Ethernet on the home LAN. It was seen at `192.168.1.148/24`, gateway `192.168.1.1`, and could ping Kudzu (`192.168.1.199`) at about 0.25 ms. The cable was later moved to the Intel I225-V (`1C:83:41:32:15:0F`), the NIC that stays lit when the machine is off. iPXE got `192.168.1.149` on it (Verified from the HTTP log and Kudzu's ARP table). Ping from Kudzu to `192.168.1.149` got no reply while HATOS was up, so HATOS guest networking on this NIC is Not verified. |
| Screen | The machine's HDMI goes to a CA-FLINT4KP-PRO capture card plugged into Kudzu. Kudzu reads it at `/dev/v4l/by-id/usb-RUIPU-WIFI_CA-FLINT4KP-PRO_00000001-video-index0` (YUYV 1920x1080). "No signal found" means the machine is off. |
| Keyboard and mouse | An ESP32-S3 HID injector: its native USB port goes to the mini PC (shown as `1209:0001 HATOS HID Injector`, full speed), its CH340 UART goes to Kudzu (`/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0`). See [tools/esp32s3-hid-injector](../tools/esp32s3-hid-injector/README.md). The firmware has no `Del` key, so use `esc` to enter BIOS setup. Arrow keys, `enter`, `esc` and `f4` work in the BIOS. Every `hid.py` run resets the injector. |

## BIOS settings that matter

- **Boot order:** network first. The firmware offers UEFI HTTP boot and UEFI PXE
  entries. HATOS uses **UEFI PXE IPv4**; the HTTP boot entry fails with
  `Start HTTP Boot over IPv4...` because DHCP gives no URL.
- **Ac Loss Control:** Advanced > AMD CBS > FCH Common Options > Ac Power Loss
  Options. It was `Reserved`. It was set to **Always On** and saved so the
  machine powers up when the relay restores power. Whether this works after a
  relay cycle is Not verified. Before the change, a relay cycle left the machine
  off until someone pressed the power button.
- **Resume On Lan:** Enabled (Advanced > Power Configuration). Wake-on-LAN
  magic packets to `1C:83:41:32:15:0D`-`:13` did not wake the machine after a
  relay power cut (Verified); soft-off wake is Not verified.

## Network boot setup on Kudzu

1. **UniFi DHCP:** Network Boot enabled, server `192.168.1.199`, filename `ipxe.efi`.
2. **TFTP:** `dnsmasq` with `port=0` (DHCP and DNS off), `enable-tftp` and
   `tftp-root=/srv/tftp`, bound to Kudzu's LAN interface. UDP 69 is open in
   firewalld.
3. **iPXE:** `/srv/tftp/ipxe.efi` is a custom build of iPXE `snponly.efi` with an
   embedded script (`dhcp`, then `chain http://192.168.1.199:8080/boot.ipxe`), so
   it does not loop back to the DHCP-supplied filename.
4. **HTTP:** `python3 -m http.server 8080` in `~/netboot/http` on Kudzu (TCP 8080
   open). It serves `boot.ipxe` and the images. Swap the active image by editing
   `boot.ipxe`.

## What has booted

| Image | Result |
| --- | --- |
| Alpine 3.25 netboot (`vmlinuz-lts`, `initramfs-lts`, `modloop-lts`) | Booted to a `root` login with working network (Verified). |
| `hatos-kernel-x86.efi` (Rust x86-64 kernel, [issue 185](https://github.com/OpenHATOS/hatos/issues/185)) | iPXE downloaded and started it. It prints only to COM1, so the screen showed nothing; the machine neither reset nor produced visible output (outcome Not verified). |
| `build/x86-linux/boot.efi` (Linux with the QEMU config) | Booted; `simpledrm` and the framebuffer console printed the kernel log. It stalled waiting for a root disk because that config has no NVMe or NIC drivers (Verified). |
| `build/x86-netboot/hatos-netboot.efi` | Built with `scripts/build-x86-netboot.sh` (Linux 7.3.7 fallback kernel plus the full HATOS root as an initramfs, with NVMe, `r8169`, `e1000e` and `igc` drivers). Fetched over HTTP at 05:04:16 and **booted to the HATOS launcher** ("Applications": Console, System Monitor, Notes, Uptime Clock, Files, About) on the Flint capture (Verified). This is HATOS's own compositor and launcher, not COSMIC. |

COSMIC runs today only in QEMU on the x86 Rust-kernel VM branch
(`x86/issue-351-cosmic-shell`, built with `just build-x86-cosmic` from a separately
unpacked Alpine COSMIC payload); it has not run on this machine. The HATOS Rust
kernel has not run userspace on this machine either: only the Linux fallback kernel has.

## Limits and cautions

- The Rust x86 kernel has no framebuffer output or real-hardware drivers, so its
  result on this machine cannot be seen without serial access.
- Do not repartition or write to the NVMe drive without the owner's approval.
- The Flint shows only what the firmware or OS draws to HDMI.

## COSMIC on the mini PC (verified 2026-12-10)

The Linux fallback kernel plus the COSMIC payload from the VM image booted
over iPXE to a logged-in COSMIC session (cosmic-comp, panel, launcher, settings
daemon, applets). This is the Linux kernel, not the Rust kernel. The Rust x86
kernel still prints only to COM1 and has no hardware drivers, so it is not
verified on this machine.

Things that broke on real hardware and how they were fixed:

- **Ac Loss Control** (BIOS: Advanced > AMD CBS > FCH Common Options > Ac Power
  Loss Options) is set to Always On. The machine powered on after a relay cycle.
- **Initramfs order.** Linux's unpacker drops entries whose parent directory is
  not yet listed (`dir /usr/share` before `dir /usr` loses the whole subtree).
  `scripts/order-initramfs-manifest.py` puts all `dir` entries first, sorted.
- **Ethernet.** The I225-V needs `CONFIG_IGC`, which in turn needs
  `CONFIG_PTP_1588_CLOCK` and `CONFIG_ETHTOOL_NETLINK`. `hatos-net` assigns the
  QEMU address 10.0.2.15 when `/proc/net/ip` is absent, so a static LAN address
  unit was used for SSH diagnosis.
- **Input.** The VM init tags `event0` as keyboard and `event1` as mouse. Here
  `event0` is a USB audio device, so the keyboard was tagged as a mouse and
  nothing typed. The init must classify devices from `/proc/bus/input/devices`.
  This change is only in a local scratch copy of `init.rs`; it still has to be
  merged into the VM image sources.
- **HID injector.** Opening the serial port resets the ESP32, so use one
  long-lived process that holds the port.
- The first boot after a power cycle often restarts about 30 s after the kernel
  download; the second boot is stable. The cause is unknown.
- The owner allowed wiping the NVMe (it holds a Fedora install) only if needed.
  Nothing was written to it.

## Rust x86-64 kernel on the mini PC (verified 2026-12-10)

`hatos-kernel-x86` (the `x86-uefi` feature) boots on this machine over iPXE and
runs its bring-up `/init`: it switches CR3, enters a ring-3 static musl ELF, and
prints `musl CRT, PID and mmap: PASS` and `/init exit=0`. This is the existing
bring-up payload only. It is not HATOS userspace or COSMIC. The kernel now has a
heap (the largest free region below 3 GiB, capped at 256 MiB; a 1 MiB probe read
back correctly on this machine) and it enumerates PCI through ports 0xCF8/0xCFC (`x86_64/pci.rs`), printing every
function at boot. The result matched Linux: I225-V 8086:15f3 at 04:00.0, NVMe
1d97:2263 at 01:00.0, GPU 1002:1638 at 05:00.0, xHCI 1022:1639 at 05:00.3 and
05:00.4. It also resets both xHCI controllers (version 1.1, 6 ports each) and powers
their ports (`x86_64/xhci.rs`): 05:00.3 reports one connected device and 05:00.4
two, matching Linux. It then sets up the device context array, command ring and an
event ring, runs the controller, and completes a No-Op command and an Enable Slot command (slot ID 1) on both. For the first connected port it then resets the
port, runs Address Device, reads 8 descriptor bytes to learn endpoint 0's packet
size, runs Evaluate Context, and reads the 18-byte device descriptor. On 05:00.4
this returned vendor and product 0d8c:0014 (the C-Media audio device), read by
the Rust kernel from real hardware. On 05:00.3 the first connected port is the
HID injector (full speed) and the first control transfer fails (open problem). The kernel sends Address Device with BSR set first (no
SET_ADDRESS), reads 8 bytes from address 0, then sends the real Address Device.
That made Address Device complete on 05:00.3, but the injector's first control
transfer then times out (no transfer event), while the C-Media device passes
through the same code. At the timeout the endpoint-0 state is Running, the slot
is Default and the dequeue pointer has not moved, so the controller is waiting
on the device for the first Setup packet. Starting with a 64-byte endpoint 0,
as Linux does for full speed, did not change this. At the
hang PORTSC is 0x00020603 (connected, enabled, powered, full speed), USBSTS has
only the port-change bit, and CRCR shows the command ring still running, so the
controller is waiting on the device. Always resetting the port first, a longer
wait, a 64-byte endpoint 0, and three attempts (a fresh port reset, ring and
slot context each time, with a long delay between) did not change this: the
third attempt reports the same result as the first. Port

The Linux fallback kernel cannot enumerate this device either, on a clean
power cycle with the injector freshly reset: `usb 1-4: device descriptor
read/64, error -110`, then `device not accepting address`, then `unable to
enumerate USB device`. So the failure is not a Rust-kernel bug. The injector's
USB side is not answering on the mini PC right now, although it worked under
Linux earlier in the bring-up. Replug its native USB cable on the mini PC side
(or try another cable or port) before debugging the kernel any further. Port
status-change events arrive first and must be skipped. There is no USB device
enumeration, GPU driver or NIC data path yet.

### igc (I225-V) driver

`x86_64/igc.rs` drives the I225-V (`8086:15f3`, 04:00.0) through BAR0
(0xfca00000, below 4 GiB). It resets the device, brings the link up, sets one
receive and one transmit ring of eight advanced descriptors in heap memory,
broadcasts a DHCPDISCOVER and waits for the reply. On the mini PC it printed
`status=0x40380683` (link up, 1000 Mb/s, full duplex), station address
`1C:83:41:32:15:0F`, and `dhcp=0 0x160 0xc0a80195`: the offer was a 352-byte
frame carrying 192.168.1.149.

Two things were needed that a datasheet read would not suggest:

- The PCI bridge above the NIC had bus mastering off (command register 0x0003),
  which silently blocked the NIC's DMA. The transmit queue then never fetched a
  descriptor (head stayed 0, tail 1). The driver now sets bus mastering on every
  bridge whose bus range covers the device.
- A write-back threshold of 8 on an eight-entry ring would never report
  completion; the queues use 1.

Not written: a DHCP request/ACK, ARP, IP and UDP/TCP stacks, interrupts, more
than one ring entry in flight, and a socket interface for userspace.

- **Visibility.** The kernel mirrors its serial log to the UEFI GOP framebuffer
  (`x86_64/fb.rs`, 8x13 font from `font.rs`), because this machine has no COM1.
  The framebuffer must be below 4 GiB; here it is at 0xd0000000.
- **Link base.** The PE default image base is 5 GiB and this firmware loads
  images at their preferred base, which the kernel's 4 GiB identity map does not
  cover. `kernel/.cargo/config.toml` links the UEFI kernel at 0x10000000. Cargo
  reads that file from the working directory, so build from `kernel/`.
- **Next.** HID boot keyboard and mouse input (blocked on the injector's USB
  cable, see above), an IP stack on the igc driver, and a display path are needed before HATOS userspace or COSMIC can run on it.

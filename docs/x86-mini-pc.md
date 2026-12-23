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
| Storage | One 512 GB NVMe drive (`nvme0n1`, about 477 GiB). The [live installer](#live-installer) replaced Fedora with HATOS on 2026-12-12. Use disposable disks for destructive tests. |
| Ethernet | Two NICs: Intel I225-V `1C:83:41:32:15:0F` (driver `igc`) and a second NIC `1C:83:41:32:15:10` (type Not verified). |
| Wi-Fi / Bluetooth | Realtek RTL8821CE at `0000:03:00.0` (`10ec:c821`). The Linux fallback's `rtw88_8821ce` driver and firmware load and expose `wlan0` (Verified 2026-12-11). Realtek Bluetooth radio `0bda:c821`. |
| Audio | C-Media USB audio device `0d8c:0014`, and the AMD HDMI HDA (`HD-Audio Generic`, HDMI 0–3). A kernel with `config/x86-sound.config` exposes both (`aplay -l`). The Rust kernel plays the USB device in QEMU only; see [USB audio on the Rust kernel](#usb-audio-on-the-rust-kernel-issue-390-t066-to-t071). |
| USB | Four xHCI controllers. The HID injector (below) is on a rear port of 05:00.3 (`usb 1-3` or `usb 1-4` depending on the port). |
| Serial | No COM1 cable. Kernels that only print to the legacy serial port show nothing on screen. |

The machine boots Linux 7.3.7 (Alpine netboot) to a root shell with working
Ethernet, NVMe and USB (Verified). `lsblk`, `lsusb` and `ip -br` are not in
Alpine's BusyBox, so use `/proc`, `/sys` and `ip -4 a`, or install `usbutils`
with `apk add`.

## Wiring and control from Kudzu

| Link | Detail |
| --- | --- |
| Power | A Zigbee relay named "Office Work Light" (SONOFF S31 Lite zb, IEEE `00124b0029191a1a`) on the HatchHome controller. Switch it with `hatchhome-cli set 00124b0029191a1a --power on\|off`. The CLI cannot read live power state. |
| LAN | The cable is on the Intel I225-V (`1C:83:41:32:15:0F`). The Rust kernel acquired `192.168.1.149/24` and the guest reached Kudzu (`192.168.1.199`) over ICMP and TCP. See [Intel Ethernet](#igc-i225-v-driver). |
| Screen | The machine's HDMI goes to a CA-FLINT4KP-PRO capture card plugged into Kudzu. Kudzu reads it at `/dev/v4l/by-id/usb-RUIPU-WIFI_CA-FLINT4KP-PRO_00000001-video-index0` (YUYV 1920x1080). "No signal found" means the machine is off. |
| Keyboard and mouse | An ESP32-S3 HID injector: its native USB port goes to the mini PC (shown as `1209:0001 HATOS HID Injector`, full speed), its CH340 UART goes to Kudzu (`/dev/serial/by-id/usb-1a86_USB_Serial-if00-port0`). See [tools/esp32s3-hid-injector](../tools/esp32s3-hid-injector/README.md). The firmware has no `Del` key, so use `esc` to enter BIOS setup. Arrow keys, `enter`, `esc` and `f4` work in the BIOS. Every `hid.py` run resets the injector. |

## BIOS settings that matter

- **Boot order:** NVMe first as of 2026-12-12. For a one-time network boot,
  select **UEFI PXE IPv4**; the HTTP boot entry fails with
  `Start HTTP Boot over IPv4...` because DHCP gives no URL.
- **Ac Loss Control:** Advanced > AMD CBS > FCH Common Options > Ac Power Loss
  Options. It was `Reserved`. It was set to **Always On** and saved so the
  machine powers up when the relay restores power (verified). Before the
  change, a relay cycle left it off until someone pressed the power button.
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

**Bench attempt, 2026-12-18 (verified after Ethernet reconnected).** Relay
power-on alone boots the installed NVMe system to the COSMIC greeter with the
default NVMe-first order; select a one-time PXE entry to netboot. An earlier
attempt returned to the menu because the Ethernet link was down: both Realtek
and Intel UEFI PXE IPv4 reported `Checking Media Presence... No Media Present`,
and the switch port had no link. After the Ethernet cable was reconnected, UEFI
PXE IPv4 Intel booted Alpine 3.25 and leased `192.168.1.148/24`.

Boot-menu findings, verified on the Flint:

- `F7` pressed repeatedly after a relay power cycle opens the AMI boot menu
  (`Entering Boot Menu...`). Entries, top to bottom: `HATOS (512GB SSD)`,
  `UEFI: PXE IPv4 Realtek PCIe GBE`, `UEFI: PXE IPv6 Realtek PCIe GBE`,
  `UEFI: PXE IPv4 Intel(R) Ethernet Controller I225-V`, the matching IPv6
  entry, and `Enter Setup`. The highlight starts on HATOS.
- From HATOS, three `KEY down` presses select `UEFI: PXE IPv4 Intel(R)
  Ethernet Controller I225-V`; Enter boots it. Single keys can be dropped
  (`ERR usb not configured`, `ERR usb write timeout`), so confirm the highlight
  on the Flint capture before pressing Enter.
- Enter with HATOS highlighted boots the installed NVMe system to the COSMIC
  greeter.

**Alpine netboot gotcha:** the Alpine initramfs does not load the Intel I225-V
driver by default and its DHCP step sees only the Realtek NIC, whose link is
down. Add `modules=igc` to the kernel command line so the Intel driver loads;
`ip=dhcp` then selects the interface whose link is up.

The mini PC was left powered off, as found (Flint `No signal found!`). The
`boot.ipxe` script was restored to its previous content.

## What has booted

| Image | Result |
| --- | --- |
| Alpine 3.25 netboot (`vmlinuz-lts`, `initramfs-lts`, `modloop-lts`, with `modules=igc`) | Booted to a `root` login with working network over the Intel I225-V (`192.168.1.148`) (Verified 2026-12-18). |
| `hatos-kernel-x86.efi` (Rust x86-64 kernel, [issue 185](https://github.com/OpenHATOS/hatos/issues/185)) | iPXE downloaded and started it. It prints only to COM1, so the screen showed nothing; the machine neither reset nor produced visible output (outcome Not verified). |
| `build/x86-linux/boot.efi` (Linux with the QEMU config) | Booted; `simpledrm` and the framebuffer console printed the kernel log. It stalled waiting for a root disk because that config has no NVMe or NIC drivers (Verified). |
| `build/x86-netboot/hatos-netboot.efi` | Built with `scripts/build-x86-netboot.sh` (Linux 7.3.7 fallback kernel plus the full HATOS root as an initramfs, with NVMe, `r8169`, `e1000e` and `igc` drivers). Fetched over HTTP at 05:04:16 and **booted to the HATOS launcher** ("Applications": Console, System Monitor, Notes, Uptime Clock, Files, About) on the Flint capture (Verified). This is HATOS's own compositor and launcher, not COSMIC. |

COSMIC also runs on this machine on the HATOS Rust kernel. See
[COSMIC on the HATOS Rust kernel](#cosmic-on-the-hatos-rust-kernel-verified-2026-12-10).

## Wi-Fi on the Linux fallback

The RTL8821CE is `0000:03:00.0`, `10ec:c821`. A Linux fallback kernel built with
`config/x86-wifi.config` loads the driver and firmware:

```text
rtw88_8821ce 0000:03:00.0: Firmware version 24.11.0, H2C version 12
/sys/class/ieee80211/phy0
/sys/class/net/wlan0
```

The following manual test used an overlay initramfs on 2026-12-11:

```sh
iw dev wlan0 set type managed
iw dev wlan0 scan                 # HatchNet at 5180 MHz, -32 dBm
wpa_supplicant -B -i wlan0 -c /tmp/wpa.conf -Dnl80211
udhcpc -i wlan0                   # lease 192.168.1.56 from 192.168.1.1
```

The SSID and PSK come from the SOPS `HATCHNET_SSID` and `HATCHNET_PASS` values;
do not commit them. With both wired links down, `wget
http://192.168.1.199:8099/marker` returned `HATOS-MARKER-1797016573-24547` and
the HTTP server logged source `192.168.1.56` (Verified).

### Provision a COSMIC Wi-Fi RAM boot

**Verified 2026-12-13:** the mini PC booted the packaged Linux image over
Intel PXE. After a single USB keyboard unlock, the RTL8821CE joined
automatically. With both Ethernet interfaces down, the marker server saw
`GET /marker` and `GET /marker/HATOS-WIFI-81f113e7812857e6aa63` from
`192.168.1.56`, both HTTP 200. HDMI showed the COSMIC greeter. No overlay
or manual network commands were needed. The build used the existing Alpine
3.24.4 COSMIC payload with the additional packages below. DHCP renewal and
lease removal were tested separately in an isolated network namespace.

Use the [Alpine COSMIC payload](kernel-build.md#cosmic-login-and-editor-vm)
built with `age`, `wpa_supplicant`, `iw`, `libnl3`, `pcsc-lite-libs`,
`libssl3` and `libcrypto3`. This image boots Linux, not the installed Rust
kernel. It does not install to NVMe. The default COSMIC and installer builds
do not read Wi-Fi credentials or include these extra tools.

Use a trusted, isolated boot network. The host needs SOPS, age, keyutils and
zstd. Keep `HATCHNET_SSID` and `HATCHNET_PASS` in the SOPS-encrypted
`$HOME/secrets/secrets.env` (override with `HATOS_WIFI_SOPS`). Use a
dedicated disposable age identity, never your SOPS identity. The following
commands retain the key in the build user's kernel keyring for one hour:

```bash
set -euo pipefail
umask 077
key=$(age-keygen | keyctl padd user "hatos-wifi-$$" @u)
keyctl timeout "$key" 3600
HATOS_WIFI_RECIPIENT=$(keyctl pipe "$key" | age-keygen -y)
export HATOS_WIFI_RECIPIENT
HATOS_COSMIC_ROOT="$payload" just build-x86-cosmic-wifi
```

Use a unique disposable COSMIC password at the build prompt. The RAM image
contains its hash, not the SSH host key. The build seals a WPA2 configuration
to the disposable recipient. Do not distribute the initramfs or serve any
identity over HTTP. Boot `build/x86-wifi/cosmic.efi` with
`build/x86-wifi/cosmic.cpio.zst` as the initrd and pass
`hatos.target=cosmic-probe.target`. For unattended local boot, a separate
private initrd can supply the disposable identity as `/etc/hatos/wifi.identity`
(mode 0600). Do not add that file to a PXE image.

On the physical bench, verify the masked Wi-Fi unlock prompt on the mini
PC's HDMI output and confirm that the USB injector is attached to that
machine. Only then send the one-boot identity through the keyboard path:

```bash
keyctl pipe "$key" | awk '/^AGE-SECRET-KEY-1/ {print "TYPE " tolower($0); print "KEY enter"}' |
  .agents/skills/hatos-hid-injector/scripts/hid.py --wait-usb 20 --delay 2 - >/dev/null 2>&1
```

After successful unlock, run `keyctl revoke "$key"`. The guest keeps the
decrypted configuration in root-only `/run/hatos-wifi` in RAM. It brings the
wired `eth*` links down, manages `wlan0` through `wpa_supplicant` and runs
BusyBox `udhcpc` in the foreground after the adapter reports carrier.
`hatos-net` installs the IPv4 lease, default route and DNS before notifying
PID 1 once per DHCP client start. Later leases update the network settings
without repeating the startup notification. No wired DHCP is required.
The desktop waits for unlock, not for the access point.

For an optional bench check set `HATOS_WIFI_MARKER_URL` at build time to
`http://PRIVATE_IPV4:PORT/marker`. Serve a fresh ASCII token containing only
letters, digits and hyphens. After DHCP the guest checks that all `eth*`
links are down, fetches the marker and acknowledges it with a second GET
to `/marker/TOKEN`. Check both requests and their source address at the server.

## CPU count and parallelism

Run `nproc` in COSMIC Terminal. The image uses the BusyBox applet, which
reports the scheduler affinity count. The Ryzen 5 5600U has 12 hardware
threads. The session startup log also prints `HATOS COSMIC nproc=`.
`just smoke-x86-installer` expects four in QEMU; `just smoke-x86-rust-uefi`
also checks four processor IDs from CPU-bound pthreads. Run the same
workload on all available CPUs with `/bin/hatos-cosmic-probe --cpus`.
It reports how many distinct APIC IDs the threads observed. The kernel
runs threads in one process in parallel, not multiple processes at once.

On the Ryzen 5 5600U, the RAM-only Rust image started all 12 hardware
threads. After USB login, COSMIC Terminal reported `12` from `nproc` and
`CPUs available: 12, distinct APIC IDs observed: 12` from the probe.
COSMIC Text Editor accepted `multicore 391` and `SMP` with Shift held.
Short synthetic Shift transitions sometimes lost capitalization. This
test did not replace the installed kernel on the NVMe disk.

## Native HD Audio

The Rust hardware image probes PCI HD Audio controllers and exposes the
same `/dev/hatos-pcm` endpoint as VirtIO sound. The driver supports direct
stereo output routes and AMD HDMI. The front headphone jack on this machine
is a separate C-Media **USB** device, not an HD Audio output.

Run `HATOS_X86_SMOKE_EFI_OUT="$PWD/build/hda.efi" just smoke-x86-rust-hda`
to test QEMU playback and save the test image. For the microphone check,
connect an audio-capable HDMI sink and netboot `build/hda.efi`. Record the
speakers as the image starts. Check for a brief burst, about two seconds of
silence and a 750 Hz tone for 2.048 seconds.
A completed DMA transfer without an audible tone does not verify the sink.
The fixture is not the desktop and does not install anything on disk.

For a second signal independent of HDMI, set `HATOS_X86_SMOKE_NET=igb`
and `HATOS_X86_NET_BENCH` to the bench IPv4 address on the same command.
Serve the exported [network test file](#igc-i225-v-driver) beside the EFI.
The fixture requests that file only after the userspace PCM writes and close
succeed. Check `HATOS HDA: drained bytes=0000000000060000` on the console
for DMA progress. Neither check replaces the microphone measurement.

On the RAM-only SMP boot the kernel found AMD codec `1002:aa01` and
reported no HDMI sink on pin 3, converter 2. The second controller
(`1022:15e3`) reported no codecs. This checks discovery, not playback.

QEMU recorded the exact stereo waveform. The first mini PC test fetched
the EFI but gave no visible console result. The 48-second Flint recording
had no 750 Hz tone (peak 5 counts on 16-bit input). The bench microphone
was disconnected. Native playback on the mini PC remains unverified; the
2026-12-18 rerun is recorded below.

## USB and HDMI audio bench measurements (2026-12-18)

T018: On Alpine 3.25 netboot (Linux 7.3.7-1-lts, `modules=igc`), `lsusb -v -d
0d8c:0014` on the mini PC reported the front-jack device as bus 3 device 2,
Full Speed (12 Mbps), `bcdUSB 1.10`, `bcdDevice 1.00`, C-Media Electronics
Inc. USB Audio Device. Configuration 1 has four interfaces:

- Interface 0, AudioControl, alternate 0: class 1, subclass 1, protocol 0,
  header `bcdADC 1.00` — USB Audio Class 1.0 (UAC1).
- Interface 1, AudioStreaming playback: alternate 0 with no endpoints;
  alternate 1 with EP 1 OUT (isochronous adaptive, 200-byte max packet,
  1 ms interval, sampling-frequency control), Format Type I, 2 channels,
  16-bit PCM, discrete 48000 and 44100 Hz.
- Interface 2, AudioStreaming capture: alternate 0 with no endpoints;
  alternate 1 with EP 2 IN (isochronous synchronous, 100-byte max packet,
  1 ms interval, sampling-frequency control), Format Type I, 1 channel,
  16-bit PCM, discrete 48000 and 44100 Hz.
- Interface 3, HID: alternate 0 with EP 7 IN (interrupt, 4-byte max packet,
  2 ms interval).

T019: Built `build/hda.efi` on 2026-12-18 with
`HATOS_X86_SMOKE_EFI_OUT="$PWD/build/hda.efi" just smoke-x86-rust-hda`
(QEMU PASS; sha256 `b85030205e5b057599e13cf5164baf4998cf432ccfc695567229e640158bee7a`)
and netbooted it on the mini PC while recording the Flint HDMI audio input and
the C920 microphone for 35 s. The console reported:

```text
HATOS HDA codec mask=0000000000000001
HATOS HDA codec=000000001002aa01
HATOS HDA codec mask=0000000000000000
HATOS HDA: no supported playback route
HATOS HDA: HDMI no sink detected pin=0000000000000003 dac=0000000000000002
HATOS HDA: drained bytes=0000000000060000
HATOS PCM userspace: PASS
HATOS x86 kernel: /init exit=0000000000000000
```

- Flint (HDMI digital audio): mean amplitude -94.4 dBFS, RMS -90.4 dBFS,
  peak -78.3 dBFS. Maximum 0.5 s 750 Hz amplitude -125.1 dBFS (silence).
- C920 webcam microphone: mean amplitude -31.6 dBFS, RMS -29.6 dBFS, peak
  -14.9 dBFS; maximum 0.5 s 750 Hz amplitude -50.5 dBFS. No 750 Hz tone.
- Earlier silence baselines: Flint mean -90.3 dBFS, C920 mean -30.7 dBFS
  (max -17.1 dBFS).

The fixture's 393216 bytes (`0x60000`, 2.048 s of 48 kHz stereo 16-bit PCM)
drained and the PCM userspace check passed, but the driver selected no audible
sink and neither recorder measured the 750 Hz tone. HDMI playback on the mini
PC remains not audible; the next work is the sink detection and display-side
audio path (T072/T073).

## USB audio on the Rust kernel (issue #390, T066 to T071)

The front jack is the C-Media device `0d8c:0014`. Descriptors read on the
mini PC (2026-12-18, [#390](https://github.com/OpenHATOS/hatos/issues/390)):
USB Audio Class 1.0 (bcdADC 1.00), playback AudioStreaming interface 1 alternate
setting 1 with an isochronous OUT endpoint 1 (adaptive, wMaxPacketSize 200, 1 ms
interval), stereo 16-bit PCM at 48000 and 44100 Hz. Interface 2 has a mono sync
IN endpoint for capture, and a HID interface. Class 2.0 parsing (T067) is not
needed.

The Rust kernel's xHCI driver (`x86_64/xhci.rs`) now configures that isochronous
OUT endpoint, selects the 48 kHz stereo alternate setting, and
`x86_64/usb_audio.rs` sends PCM from `/dev/hatos-pcm` as one packet per service
interval. The pure logic is in `kernel-core/src/xhci_iso.rs` and
`kernel-core/src/usb_class.rs`, with host tests (see
the x86-64 isochronous note in the USB section of [kernel build notes](kernel-build.md)).
A USB playback device takes precedence over HD Audio and VirtIO sound.

| Check | Result |
| --- | --- |
| `just smoke-x86-rust-usb-audio` (QEMU `usb-audio`, full speed) | Passes. The device attaches, the driver sends 32832 bytes (the 8-period test tone plus 64 bytes of padding) with no lost packet, and `usb-audio.wav` holds the exact square wave (32 frames high then 32 low, repeated, with no gap or repeat) at about 0.94 of full scale. QEMU applies its own playback volume, so the check reads the amplitude from the file. |
| Keyboard and pointer HID through `qemu-xhci` (`HATOS_X86_SMOKE_HARDWARE=1`) | Passes after the interval change. |
| Mini PC front jack, Rust kernel | **Not verified.** The code has not been run on the mini PC. Nothing has been played through the front jack with this driver. |

Known limits, all recorded on [#390](https://github.com/OpenHATOS/hatos/issues/390):

- Only full-speed playback is driven. High-speed isochronous scheduling in
  microframes and capture from the sync IN endpoint are not implemented.
- The 48 kHz SET_CUR is sent once and ignored if refused. A device that stalls it
  is still used at its own rate, and the rate is not checked against 48 kHz.
- One playback device at a time. A second one is ignored with a serial line.
- Missed service (23) and ring overrun (15) recover the endpoint with xHCI
  `Reset Endpoint` (falling back to `Stop Endpoint` on Context State Error) and
  `Set TR Dequeue Pointer`, resetting the software ring and frame schedule
  ([#550](https://github.com/OpenHATOS/hatos/issues/550), covered by host
  injected-error tests in `kernel-core/src/xhci_iso.rs`). Lost packets are still
  counted on the `drained` line (`lost=`), and `just smoke-x86-rust-usb-audio`
  requires `lost=0` on a healthy QEMU run.
- The DWC2 (Pi) path still uses bulk transfers and is not changed by this work
  (T069, [#538](https://github.com/OpenHATOS/hatos/issues/538)).

## Sound on the Linux fallback (verified 2026-12-11)

A kernel built with `config/x86-sound.config` loads both codecs:

```text
card 0: Generic [HD-Audio Generic], device 3: HDMI 0 [HDMI 0]
card 0: Generic [HD-Audio Generic], device 7: HDMI 1 [HDMI 1]
card 0: Generic [HD-Audio Generic], device 8: HDMI 2 [HDMI 2]
card 0: Generic [HD-Audio Generic], device 9: HDMI 3 [HDMI 3]
card 2: Device [USB Audio Device], device 0: USB Audio [USB Audio]
```

`aplay -D hw:0,3 /tmp/tone.wav` plays a 440 Hz WAV on every HDMI PCM without an
error. Capturing the HDMI audio through the CA-FLINT4KP-PRO USB audio device
(`arecord -D hw:0,0`) stayed at the noise floor (RMS 0.8, peak 4) for every PCM:
all `eld#0.*` entries report `monitor_present 0` and `eld_valid 0`, so the
capture sink advertises no audio and the GPU does not send an audio stream.
Audible HDMI audio is Not verified; it needs a monitor or sink that supplies an
ELD (or an `snd-aloop` loopback, which is not enabled).

Speaker output is verified. The C-Media USB audio on card 2 drives the front
headphone jack; with the `Speaker` control at 85%, `aplay -D hw:2,0
/tmp/tone.wav` (440 Hz) was recorded by the Kudzu webcam microphone at RMS
-6.6 dBFS, peak 0.0 dBFS, dominant 440 Hz (tonality 94494x).

The guest needs `alsa-utils` and `alsa-lib` (`aplay`, `speaker-test`, `amixer`,
`libasound.so.2`); they are not in the COSMIC payload yet.

## COSMIC on the HATOS Rust kernel (verified 2026-12-10)

The x86-64 Rust kernel booted the Alpine COSMIC payload on this machine over
iPXE, with HATOS PID 1. The Flint capture showed the COSMIC greeter, and the
HID injector logged in as `cosmic`. The panel and dock appeared. A click on
each dock icon opened COSMIC Terminal, COSMIC Text Editor and COSMIC Files, and
text typed through the injector appeared in the terminal.

Build and serve the image:

```sh
HATOS_X86_HARDWARE=1 HATOS_COSMIC_ROOT="$payload" just build-x86-cosmic
cp build/x86-cosmic/boot-hardware.efi ~/netboot/http/hatos-cosmic-hw.efi
```

`HATOS_X86_HARDWARE=1` adds the `x86-hardware` kernel feature (xHCI keyboard
and mouse, on-screen kernel log, Intel Ethernet) and writes `boot-hardware.efi`
(about 780 MiB, because the root filesystem is inside the image). The iPXE
script chains that file. The download takes about one minute.

What the hardware build does differently from the VM build:

- **Display.** With `hatos.firmware-display=1` on the kernel command line and no
  VirtIO GPU, the DRM card presents on the firmware's GOP framebuffer. The
  kernel reports the VirtIO GPU PCI identity so that Mesa uses the same
  software renderer and dumb buffers as in the VM. The original run used
  800x600. Hardware builds now [select a mode](#display-modes-and-frame-copy-cost)
  before boot services exit. There is no native GPU driver.
- **Input.** Keyboard and mouse reports come from USB HID boot devices on the
  xHCI controllers. The driver polls the root ports, so a device that connects
  or resets after boot is found. External hubs are not supported.
- **Kernel log.** The log is drawn on the screen until the compositor presents
  its first frame. It wraps to the top of the screen instead of scrolling.
- **Memory.** The frame pool comes from the firmware memory map (16 GiB here).

That session was not persistent, had no sound, used one CPU and ran at
800x600. The [Ethernet test](#igc-i225-v-driver) below uses a separate
musl init, not the COSMIC session.

Test the hardware build in QEMU first. A VM with `-vga none -device
VGA,vgamem_mb=8,xres=1920,yres=1080 -device qemu-xhci -device usb-kbd
-device usb-mouse` and no VirtIO devices takes the same display and input
paths. The local greeter starts independently of DHCP. With `-nic none`,
`network.service` retries and SSH is unavailable.

### Display modes and frame copy cost

The hardware build selects the largest supported XRGB8888 GOP mode. Other
builds keep the firmware mode. In `/etc/hatos/x86-cmdline` in the initramfs,
set `hatos.display-mode=firmware`, `hatos.display-mode=max` or an exact
size such as `hatos.display-mode=1920x1080`. Alternatively, use
`hatos.display-max=WxH` to select the largest mode within those bounds.
The last valid option replaces the previous one; the cap does not apply to
a later exact mode. If no supported mode matches, the kernel keeps the
firmware mode, even if it exceeds the requested bounds. If switching modes
fails, the kernel tries to restore the firmware mode. These options apply
only at boot.

Each flip copies the visible rows into write-combined video memory. At
1920x1080 that is 8,294,400 bytes. The hardware build reserves 128 MiB for
DMA, including padded scanout buffers. To time the copy, including the
store fence but not rendering or log output, run:

```sh
HATOS_X86_SMOKE_GOP_DISPLAY=1920x1080 just smoke-x86-rust-uefi
```

The fixture enables `hatos.gop-timing=1` with `hatos.firmware-display=1`.
It leaves diagnostic text on the framebuffer for HDMI capture. Do not use
the timing flag for normal sessions.

Verified 2026-12-12 with the Alpine 3.24.4 payload: the same hardware COSMIC
image reached the greeter and a logged-in 1920x1080 desktop on KVM and
the mini PC over iPXE. On the
mini PC, `uname -a` in COSMIC Terminal reported `0.1.0-hatos-rust` and the
USB injector typed into COSMIC Text Editor. This was a RAM boot, not an
installation.

The separate display fixture timed one modeset and two flips. Under QEMU
the three copies took 4.570, 4.704 and 4.450 ms. On the mini PC the final
flip visible over HDMI took **153.901 ms** with aligned streaming stores,
compared with **307.191 ms** with ordinary row copies. These are individual
samples, not frame-rate measurements. The physical copy alone exceeded a
60 Hz frame budget by more than nine times. Both color bars and the final
timing were visible before the unrelated PS/2 test exited with code 36
(the bench has USB input, not an emulated PS/2 keyboard).

## Live installer

With `hatos.installer.target=/dev/nvme0n1`, discovery waits up to five
seconds for that drive. Only the selected disk must be writable and use
512-byte logical sectors. Without a target, multiple candidate disks stop
installation, even if only one of them is compatible.

**Installation erases the selected NVMe disk, including any existing OS
and personal files.** Back it up first. This is a whole-disk installer,
not a dual-boot setup or a secure erase. Never run `/init` on the host.

Start with the [unpacked COSMIC payload](kernel-build.md#cosmic-login-and-editor-vm).
The build needs the Linux submodule, the x86 Rust targets, dosfstools,
mtools, gzip and e2fsprogs. The smoke test also needs KVM, OVMF, QEMU,
`sgdisk`, `blkid` and space for a 12 GiB disposable target.

```sh
HATOS_COSMIC_ROOT="$payload" just build-x86-installer
just smoke-x86-installer
```

The password entered during the build belongs to the installed `cosmic`
account. Serve the matching `build/x86-installer/installer.efi` and
`installer.cpio` only on a trusted provisioning network. Use a one-time
UEFI iPXE selection for the intended machine, not a shared boot default:

```ipxe
#!ipxe
kernel installer.efi initrd=installer.cpio console=tty0 hatos.installer.target=/dev/nvme0n1
initrd installer.cpio
boot
```

The live image uses Linux for NVMe, display, keyboard and UEFI variable
access. It needs a writable namespace with 512-byte logical sectors, at
least 11 GiB plus alignment and GPT space, and writable EFI variables.
When exactly one supported disk is present, the path argument is optional.
Otherwise supply the exact whole-disk path. Check the model, serial and
capacity on the Iced screen before typing the displayed phrase and pressing
Enter. Escape cancels. No boot option grants permission to write.

The layout is a 1 GiB FAT32 ESP, two 1 GiB ext4 system slots and an 8 GiB
ext4 `hatos-data` partition. Remaining space is unallocated. The installer
puts a GPT-specific HATOS entry first in `BootOrder` and preserves previous
entries. At completion press Enter to power off, remove the network boot
selection, then power on.

The installed Rust EFI has no embedded archive. It expects the installation
on the first NVMe controller, namespace 1. Exactly one system partition
must have GPT attribute 48 set (initially `hatos-system-a`). The kernel
mounts it read-only at `/`, runs `/init` from it and mounts `hatos-data`
at `/data`. `/home` and `/var` bind to directories on that volume. `/tmp`
is volatile. The two slots start with the same files. With [signed updates](#signed-nvme-updates)
enabled the boot environment selects the slot instead of the GPT default.

**Aptio boot order:** this firmware reapplies its fixed device priorities
after power-off. Even though the installer read back HATOS first, the next
boot put four PXE entries ahead of it. In **Boot > FIXED BOOT ORDER
Priorities**, set **Boot Option #1** to `NVME:UEFI OS (512GB SSD)` and
save with F4. To boot the installer once without changing that default,
press F7 during startup and select the Intel I225-V UEFI IPv4 PXE entry.
The greeter alone cannot distinguish the installed system from the network
image.

Verified 2026-12-12 with the Alpine 3.24.4 COSMIC payload:

- QEMU refused an absent target and cancelled without allocating blocks on
  either NVMe image. A confirmed run wrote only the selected disk. With no
  NIC or installer, each slot reached the greeter. The test checked the
  active slot in the boot log, ran `e2fsck` on a copy of the data volume
  and verified the owner of `/home/cosmic` after each boot.
- The mini PC first cancelled over USB, then installed to the confirmed
  512 GB drive on a separate iPXE boot. With NVMe first, the machine reached
  the 1920×1080 COSMIC greeter without fetching the network image.
  After USB login, Terminal reported `HATOS-kernel 0.1.0 (x86_64-rust)`.
  Text Editor opened a file created in `/home/cosmic` and saved a second
  line. After a cold power cycle, HDMI showed the read-only `hatos-system-a`
  mount, `/data` and an Ethernet lease. No new PXE request appeared. After
  a second login, Text Editor showed both lines.
- Allow several minutes for the first login. The panel took about four
  minutes to appear and the USB injector temporarily stopped responding
  ([#424](https://github.com/OpenHATOS/hatos/issues/424)). The packaged
  `cat` aborted on a missing file ([#423](https://github.com/OpenHATOS/hatos/issues/423)):
  `rt_sigaction` returned `ENOSYS` for signals other than SIGBUS,
  SIGPIPE, SIGALRM, SIGCHLD, SIGHUP, SIGINT, SIGABRT, SIGTERM and signal 34.
  With the fix, uutils `cat` 0.13.0 over SSH
  printed an existing file (exit status 0) and reported a missing one with
  exit status 1 (Verified 2026-12-15).
  This run did not establish remote access: `sshd.service` exited with status 1.
  The x86 kernel rejected `SO_REUSEADDR`, which Tokio sets before every
  listener bind, with `ENOPROTOOPT`. The kernel now accepts the option.
  With that fix, a reinstalled mini PC accepted a key login as `hatos` at
  its DHCP address (Verified 2026-12-14). Booting from NVMe is faster than
  iPXE: resetting the injector 20 seconds after power-on once froze the
  machine on the firmware logo. A boot without that reset started normally.

Verified 2026-12-20 after the 64 KiB per-CPU kernel stack fix ([#590](https://github.com/OpenHATOS/hatos/issues/590), [PR #591](https://github.com/OpenHATOS/hatos/pull/591)):

- The checked installer (`just smoke-x86-installer` passed all five cases) was served once from
  Kudzu's netboot. The Intel I225-V IPv4 PXE entry, chosen from F7, showed the target
  `/dev/nvme0n1` (512 GB SSD, 488386 MiB). The erase phrase was typed on that screen, and the
  installer reported completion. The netboot script was then changed to return to the firmware, and
  the installer copy was removed from the HTTP directory.
- The first boot from NVMe, chosen from F7 as `HATOS (512GB SSD)`, reached the COSMIC greeter.
- A later cold power cycle, with no key presses, reached the greeter again after about three
  minutes. The previous reset loop did not recur in either boot.
Verified later on 2026-12-20, from a second reinstall that carried the receiver settings
([PR #593](https://github.com/OpenHATOS/hatos/pull/593) forwarder):

- The installer was built with `HATOS_OTLP_ENDPOINT`, `HATOS_OTLP_HEADERS` and `HATOS_OTLP_CA`
  (a per-machine service account, its token in SOPS, the LAN ingest route and the public root
  certificate). Building it exposed a staging bug, where the OTLP step always refused the probe
  target. It is fixed in the same pull request as this record. The checked installer
  (`just smoke-x86-installer`, five cases) was served once, and the installer reported completion
  on `/dev/nvme0n1` (512 GB SSD, 488386 MiB), the same disk as before. The netboot script and
  HTTP directory were then restored.
- Boot 1 from NVMe reached the greeter. The `cosmic` password was typed through the USB injector.
  The session showed a blank screen at 100 s and at 4.5 min, and the COSMIC panel appeared about
  eight minutes after the login. That is slower than the earlier four minutes recorded under
  [#424](https://github.com/OpenHATOS/hatos/issues/424), and it is the same long first login.
- A forced power cycle (relay off and on, no clean shutdown) came back to the greeter. The reset
  loop did not recur. Boot 2 started `boot-log-forward.service` after `network.service` reported
  an address, and it logged `forwarded 0 previous boot log(s)` on boot 1, as expected, because no
  earlier log existed.
- **Previous boot's log reached the receiver.** After the forced reset, the receiver held 13
  records from `hatos-boot-log`, all with boot sequence 1, sent by the mini PC after the network
  came up. They show `hatos-init`, `network.service` (`NETWORK READY` on the LAN),
  `otel-collector.service`, `sshd.service` and `boot-log-forward.service`. A search through the
  receiver's own search API confirmed them. The LAN route accepts ingest only, so searching uses
  the tailnet route.
- Found on the device: `otel-collector.service` logged `journal export failed: Invalid argument
  (os error 22)` on boot 1. The boot log still reached the receiver, because the forwarder does
  not use the journal export. It is tracked in [#595](https://github.com/OpenHATOS/hatos/issues/595).
- The log lines hold init and service messages only. The console output of `cosmic-probe.service`
  is not in the journal, so the log cannot show what the greeter or session did. Use HDMI for
  that.

Found and fixed on 2026-12-20 after a third reinstall ([#597](https://github.com/OpenHATOS/hatos/issues/597)):

- With a COSMIC session running, every SSH remote command (`uname -a`) crashed `brush` at startup.
  The same command worked at the greeter, and in QEMU. A shell that was already running showed
  `failed to execute command 'tr': Resource temporarily unavailable (os error 11)`: the kernel
  refused new processes (`EAGAIN`) at 64 process slots and 512 queued tasks.
- The COSMIC profile now allows 128 process slots and 1,024 queued tasks
  ([kernel-build.md](kernel-build.md)). Installer rebuilt and checked (`just smoke-x86-installer`
  passed all five cases), NVMe erased only after the screen showed the mini PC's own disk (serial
  `MGW7232000953`), boot from NVMe reached the greeter.
- After login, `uname -a` over SSH returned the kernel line 3, 6 and 9 minutes into the session.
- Not known: which of the two limits was the one that fired. The device logs refusals to the
  serial console only. Both were raised together.

### Firefox first run (T065, 2026-12-20)

Firefox was installed from the signed catalog with `rack` and started in the COSMIC session. It
aborts in GTK: `glycin` needs `capget`, which the kernel does not implement. Details, the rack
permission fix and what is not verified: [Firefox first run on the mini PC](firefox.md#first-run-on-the-mini-pc-in-the-cosmic-session-t065-2026-12-20).
Two device limits found on the way: a file piped over SSH stdin stalled after 128 KiB
([#602](https://github.com/OpenHATOS/hatos/issues/602), fixed in the x86 kernel's `EPOLLET`
rearming for pipes and `smoltcp` TCP sockets plus `PIPE_BUF`-aligned pipe `POLLOUT`, verified up
to 12 MiB in QEMU; physical mini PC re-verification pending the next bench run), and the injector
cannot wake a display that went to sleep.

## Signed NVMe updates

This is an opt-in system-root update, not an EFI update. Keep the EFI and
root compatible. With no key, installation still selects the slot by GPT
attribute. With `HATOS_X86_UPDATE_PUB` alone, the installed
`release-update.service` runs `hatosctl update release` after DHCP. It
reads `https://updates.openhatos.org/channels/demo/x86-64/nvme-ab1.json`
once per confirmed boot. It requires working DNS, the correct firmware time,
a valid HTTPS certificate, an unexpired Ed25519 signature and a newer
generation. It does not follow redirects or fall back to the bench. The
service streams the object into the inactive slot. It checks the signed
object length and SHA-256 as well as the decoded image before it writes
the first block. An interrupted download starts over on the next check.

Keep the installer private. Use an isolated provisioning network: signatures
protect authenticity, **not confidentiality**. Release installations store
`shadow`, `machine-id` and the SSH files under `/var/lib/hatos/etc-local`
on the data partition. System slots link to these files. Older bench
installations lack this seed. **Do not serve a public root to an old bench
installation.** Back up local data before reinstalling. Never publish the
installer, a bench bundle, `update.img`, the data volume or the signing key.

### Publish an NVMe release

Use a clean checkout, the reviewed COSMIC payload and a new release key
distinct from every bench key. On the signing machine, start in the checkout
with the locked dependencies available. Generate the key **once**:

```sh
set -eu
umask 077
cargo build --release --locked --offline -p hatos-image --target-dir build/signer
image="$PWD/build/signer/release/hatos-image"
keys="$PWD/build/nvme-release-keys"
"$image" release keygen --out-dir "$keys"
```

Copy only `update.pub` to the build machine. Set `keys` there to the
directory containing that copy, and `payload` to the unpacked COSMIC root.
**The build prompts for the COSMIC password.** Installation copies the
prepared data volume without asking again. Reusing the installer duplicates
the password, machine ID and SSH files. Build a private installer for each
device in a separate checkout with its own `build/x86-linux/ssh` directory.

```sh
set -eu
umask 077
unset HATOS_X86_UPDATE_URL HATOS_JOURNAL_TLS_DIR
HATOS_COSMIC_ROOT="$payload" HATOS_X86_UPDATE_PUB="$keys/update.pub" just build-x86-installer
```

Take only `build/x86-installer/release-root.img` and the matching
`build/x86-cosmic/kernel-target/x86_64-unknown-uefi/release/hatos-kernel-x86.efi`
to the signing machine. Review the root for local additions first. Set
`image` and `keys` to the absolute paths from the signing step, `version`
to the release name, and `generation` to a strictly increasing positive
integer. Use a fresh output directory containing the two inputs. These
commands give the channel a seven-day lifetime:

```sh
set -eu
umask 077
"$image" release build --x86-installed --kernel hatos-kernel-x86.efi \
  --root-image release-root.img --key "$keys/update.key" \
  --version "$version" --generation "$generation" --out release.hrel
"$image" release channel --x86-installed --bundle release.hrel \
  --key "$keys/update.key" --expires-unix "$(date -u -d '+7 days' +%s)" \
  --out nvme-ab1.json
```

Transfer only `release.hrel` and `nvme-ab1.json` to the publisher. The
second command prints the immutable object path. Use an authorized AWS CLI
profile scoped to the `hatos-updates` R2 bucket. Set `R2_ENDPOINT` to the
account's S3 API URL. Upload the bundle first. Compare the bytes through
the public domain before changing the channel. Do not use the Pi publisher.

```bash
set -euo pipefail
origin=https://updates.openhatos.org
meta=$(jq -er '.payload | fromjson' nvme-ab1.json)
generation=$(jq -er .generation <<<"$meta")
digest=$(sha256sum <release.hrel | cut -d' ' -f1)
jq -e --arg sha "$digest" --argjson size "$(stat -c %s release.hrel)" \
  '.bundle_sha256 == $sha and .bundle_len == $size and .expires_unix > now' <<<"$meta"
object=releases/x86-64/nvme-ab1/$generation/$digest.hrel
pointer=channels/demo/x86-64/nvme-ab1.json
put() {
  aws --endpoint-url "$R2_ENDPOINT" --region auto s3api put-object \
    --bucket hatos-updates --key "$1" --body "$2" \
    --content-type "$3" --cache-control "$4"
}
put "$object" release.hrel application/octet-stream 'public, max-age=31536000, immutable'
curl -fsS "$origin/$object" | cmp release.hrel -
put "$pointer" nvme-ab1.json application/json no-store
curl -fsS -H 'Cache-Control: no-cache' "$origin/$pointer" | cmp nvme-ab1.json -
```

Before expiry, repeat only `release channel` on the signing machine with
the same bundle and a fresh output filename. Verify that the public object
still matches, then upload and compare only the new pointer at the same
channel URL. Do not increment the generation for renewal. If the pointer
expires, installed systems keep running but cannot fetch until renewal.

Run `just smoke-x86-release "$generation"` with the matching private
installer still in `build/x86-installer`. It installs on disposable KVM
NVMe, checks the HTTPS download, boots the trial and checks confirmation
on a further boot. This requires an actual published channel. A local
bench run does not verify R2 or the physical network.

### Private bench updates

With the same payload and prerequisites as the [live installer](#live-installer),
`HATOS_COSMIC_ROOT="$payload" just smoke-x86-update` builds a disposable
installer with an ephemeral key and loopback server. It exercises a signed
slot without `/init`, reset to the old slot, a higher generation, confirmation
and a second boot. Rebuild the installer for the physical machine. The VM's
key and server disappear when the test exits.

For an isolated bench, generate a separate key once and keep it offline between builds.
Set `url` to a private HTTP URL with a numeric IPv4 address. Use the same public
key and URL when rebuilding a compatible release. Provide the account password
at the prompt. **Installing again erases the drive; staging a release does not.**

```sh
umask 077
cargo run --release --locked -p hatos-image -- release keygen --out-dir build/nvme-keys
HATOS_COSMIC_ROOT="$payload" HATOS_X86_UPDATE_URL="$url" \
  HATOS_X86_UPDATE_PUB="$PWD/build/nvme-keys/update.pub" just build-x86-installer
build/x86-linux/guest-target/release/hatos-image release build --x86-installed \
  --kernel build/x86-cosmic/kernel-target/x86_64-unknown-uefi/release/hatos-kernel-x86.efi \
  --root-image build/x86-installer/update.img --key build/nvme-keys/update.key \
  --out build/x86-installer/release.hrel --version bench-1 --generation 1
```

Serve only `release.hrel` at the configured URL. After DHCP the installed
`bench-update.service` runs `hatosctl update bench` once. This mode does not
contact R2. Its root contains the local password hash and SSH material.

### Trial and confirmation

For either source, read the result with
`/bin/busybox cat /run/hatos-update`. Wait for a verified generation and a
pending trial before restarting. Save open files first. The service does not
force a reboot. It checks the Ed25519 signature and `x86-64`/`nvme-ab1`
manifest before writing. It writes the first block last, checks SHA-256 on
the stream and again on disk, then arms one trial. Increase the generation
for each new release, including after a failed trial. Publish a new signed
channel pointer or replace the private bench bundle at its fixed URL, then
restart the confirmed system. The service does not poll. If an NVMe command loses its completion,
the kernel stops using that controller until reset.

GPT attribute 49 on `hatos-data` marks this layout. Two 16 KiB boot-state
copies start at 128 KiB in the reserved first MiB. Before loading the trial,
the EFI consumes the attempt, flushes the other copy and reads it back.
The running root has no raw device node. During a trial the old root is
write-protected too. Confirmation requires network readiness, the COSMIC
home directory and a listening greeter compositor. If the machine hangs or
fails before confirmation, reset it to return to the last confirmed slot.
There is no x86 hardware watchdog. Without DHCP a trial stays unconfirmed.

On 2026-12-12 the disposable QEMU run verified the first signed image,
consumed the trial of B, and stopped because B had no `/init`. Resetting
booted A. Generation 2 passed read-back, booted B and reached the greeter.
A further boot reported `confirmed: b`, `generation: 2` and no pending trial.

On the same day, the mini PC downloaded a 754,230,612-byte signed release
over Ethernet while running A. COSMIC Terminal showed generation 389
verified and B pending. After a power cycle, the kernel reported
`trial consumed: b` and mounted `hatos-system-b` read-only. The updater
confirmed B and exited with status 0. After login, Terminal reported
`hatos.nvme-slot=b`, generation 389 and `last trial: ok:b`. A home file
created on A still contained `before-update`. Only QEMU ran the failed trial.

## Limits and cautions

- The hardware build mirrors the boot log to HDMI until the first desktop
  frame. Use a VM with serial logging to diagnose later startup failures.
- Do not repartition or write to the NVMe drive without the owner's approval.
- The Flint shows only what the firmware or OS draws to HDMI.
- **HID input works on the mini PC (Verified 2026-12-11).** The injector's boot
  reports are valid: `/dev/hidraw*` read `00 00 53 00 00 00 00 00` for a Num Lock
  press, evdev emitted `EV_KEY` code 69, and typing through the injector logged
  in at the COSMIC greeter as `cosmic`, ran `uname -a` in COSMIC Terminal, and
  typed into and saved COSMIC Text Editor (`/home/cosmic/hatos.txt` became
  `HATOSbefore`). The earlier "no evdev events" result was a
  harness error: the helper read stdin to end-of-file before opening the port,
  so its "delayed" keys reset the injector only at the end; the guest shell has
  no `timeout`; and the `dd | od` output was read before `od` flushed. The helper
  now has `--delay` and `WAIT`, and its unit tests cover them. A reset still
  removes the event node the compositor holds, so make the new node writable by
  `seat` and let the compositor (re)open it before the first key.

## COSMIC on the mini PC (verified 2026-12-10)

The Linux fallback kernel plus the COSMIC payload from the VM image booted
over iPXE to a logged-in COSMIC session (cosmic-comp, panel, launcher, settings
daemon, applets). This run used the Linux kernel. See the separate
[Rust kernel results](#cosmic-on-the-hatos-rust-kernel-verified-2026-12-10).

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
  nothing typed. `config/cosmic-vm/init.rs` now classifies devices from
  `/proc/bus/input/devices` and writes a udev record for each keyboard and
  pointer. The Rust kernel has no such file, so the init uses a built-in
  description of `event0` (keyboard) and `event1` (pointer). Until 2026-12-14
  the parser skipped `Handlers=event1`, because the event name follows `=`
  directly. The installed system wrote no record for `event1`, so COSMIC
  ignored the pointer while the keyboard worked. Reading `event1` over SSH
  showed the kernel delivering `EV_REL` motion from the injector. With the
  parser fixed and the system reinstalled (2026-12-14), the injector moved
  the pointer at the greeter and in the logged-in session. A left click on
  the panel clock opened the calendar (Verified on the Flint capture).
  After a click on **Applications**, that panel button disappeared and no
  launcher opened. The cause is Not verified.
- **HID injector.** Opening the serial port resets the ESP32. Put all commands
  for one action in one helper run and use `--delay`/`WAIT` to order them around
  the reset and the compositor restart.
  The ESP32 keeps power from its UART cable when the mini PC is off, and its
  firmware can stay stuck after the mini PC power cycles: `STATUS` still says
  `usb=configured`, but every key or mouse command answers `usb write timeout`.
  Pulse the CH340 RTS line (the ESP32 EN pin) to hard-reset it once the HATOS
  kernel is running. The kernel then enumerates it again.
  COSMIC accelerates the pointer: send small `MOUSE` steps (about 20 counts)
  and expect the pointer to move about 1.9 times the counts sent.
- The first boot after a power cycle often restarts about 30 s after the kernel
  download; the second boot is stable. The cause is unknown.
- The Linux fallback session did not write to the disk. See the later
  [live installation](#live-installer) for the current layout.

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
HID injector (full speed). It is read the same way: `dev=0 0x12090001 0x102ef`
is vendor 1209, product 0001, class 0xef, full speed, on port 1 of 05:00.3
(Verified on the Flint capture).

**The injector's USB state is the catch.** For a while the injector timed out on
every transfer, under both this kernel and the Linux fallback
(`usb 1-4: device descriptor read/64, error -110`, then `device not accepting
address`). Nothing in the kernel was wrong: retries, a 64-byte endpoint 0 and
several port resets changed nothing. The cause was the ESP32's own USB state. If
the ESP32 is reset (for example by opening its serial port) *before* the mini PC
applies USB power, it comes up wedged and never answers at address 0. Resetting
it *after* the mini PC is powered fixes it. So the working order is: power-cycle
the mini PC, wait about 20 seconds (iPXE is running), then reset the ESP32 (restart
the HID daemon), and only then let the kernel scan USB. Port status-change
events arrive first and must be skipped. There is no GPU driver, HID report
handling or NIC protocol stack yet.

### igc (I225-V) driver

`x86_64/igc.rs` drives the I225-V (`8086:15f3`, 04:00.0) through BAR0
(0xfca00000, below 4 GiB). It resets the device, brings the link up, sets one
receive and one transmit ring of 32 advanced descriptors in the DMA pool,
and hands the queues to the same smoltcp IPv4 stack as VirtIO-net. The
earlier eight-descriptor discovery-only probe on the mini PC printed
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

`just smoke-x86-rust-net` runs the musl `/init` fixture twice. QEMU 11.1
provides `igb` (82576), not an I225-V model. The first boot uses that
device with the Intel advanced descriptor driver, the second uses modern
VirtIO-net. The fixture reads the DHCP lease from `/proc/net/ip`, sends
an ICMP echo to the QEMU gateway, queries an isolated DNS zone over UDP
and downloads and checks 128 KiB over TCP. It sets `TCP_NODELAY` and
`SO_REUSEADDR`, configures send and receive timeouts, and checks that a blocking read before the request
expires with `EAGAIN`. The DNS and HTTP services use
a temporary high port on host loopback. This does not test an upstream
resolver, the public Internet or the mini PC's PHY.

The kernel selects one Ethernet interface, polls on system calls and socket
operations, and does not use NIC interrupts. Open `/proc/net/ip` again to
refresh the lease, gateway and DNS address. ICMP datagram sockets support
echo requests only. DNS is available to userspace over UDP; the kernel
does not rewrite `/etc/resolv.conf`.

**Verified on the I225-V:** the same EFI tested with QEMU `igb` obtained
`192.168.1.149/24` with gateway and DNS server `192.168.1.1`. The Flint
showed DHCP, ICMP, DNS and HTTP PASS and `/init` exit zero. The guest
checked all 131,072 bytes from the bench host, spanning multiple ring wraps.

To prepare a RAM-only mini PC test, run this from the project root:

```sh
mkdir -p build/net-385
HATOS_X86_NET_BENCH=192.168.1.199 HATOS_X86_SMOKE_NET=igb \
  HATOS_X86_SMOKE_EFI_OUT="$PWD/build/net-385/hatos-net-385.efi" just smoke-x86-rust-uefi
```

Serve the exported EFI and `hatos-net-385.bin` together at the root of the
[netboot HTTP service](#network-boot-setup-on-kudzu) on port 8080. Chain the
EFI once, then restore the original iPXE script. On the bench LAN the fixture
uses the DHCP-supplied DNS server to look up `example.com`, pings the bench
host, and checks the HTTP body from that host. Read the four PASS lines and
`/init exit=0000000000000000` on the Flint. No disk is mounted.

- **Visibility.** The kernel mirrors its serial log to the UEFI GOP framebuffer
  (`x86_64/fb.rs`, 8x13 font from `font.rs`), because this machine has no COM1.
  The framebuffer must be below 4 GiB; here it is at 0xd0000000.
- **Link base.** The PE default image base is 5 GiB and this firmware loads
  images at their preferred base, which the kernel's 4 GiB identity map does not
  cover. `kernel/.cargo/config.toml` links the UEFI kernel at 0x10000000. Cargo
  reads that file from the working directory, so build from `kernel/`.

### NVMe driver (#386)

`x86_64/nvme.rs` drives the mini PC's NVMe controller (`1d97:2263`, 01:00.0)
through BAR0. It resets the controller, creates the admin queue and one I/O
queue pair, identifies the controller and namespace, and implements 512-byte
sector reads, writes and flushes as a `kernel_core::block::BlockDevice`.
Bring-up identifies the controller and namespace without touching the media.
On the mini PC the boot log prints `nvme 0000000000000100
sectors=000000003a91b2b0` (verified on the Flint capture): the controller at
01:00.0 and its 512-byte namespace were read, and no write was issued.

Only the embedded-root test uses `hatos.nvme-data=1` in
`/etc/hatos/x86-cmdline`. Installed boot selects `/data` automatically and
refuses that flag. The kernel verifies the GPT header and entry-array
checksums, then mounts only the partition named `hatos-data` with the Linux
filesystem type GUID. `/data/home` and `/data/var` are bound over
`/home` and `/var` as with the VirtIO data volume.

The QEMU check builds a disposable 64 MiB NVMe disk in the installed layout
and boots the hardware build with that command line:

```sh
just smoke-x86-rust-nvme
```

It asserts the `/data` mount, then the `/init` fixture writes a file, calls
`fsync` (which commits the ext4 journal and flushes the block device), reads
the file back and removes it. The volume uses the pinned ext4 profile
(`config/mke2fs.conf`, `config/ext4-features.conf`); the kernel refuses
features it does not implement, including `64bit`, `csum_seed`, `dir_index`
and `resize_inode`. The driver polls one I/O queue pair. The installed kernel
uses the primary GPT and writes only to `hatos-data`.

### Build for the mini PC and what is verified

The physical-hardware code is behind the `x86-hardware` Cargo feature, so the
QEMU builds are unchanged. Build from `kernel/` (Cargo reads `.cargo/config.toml`
from the working directory, which sets the 0x10000000 link base):

```sh
N=build/x86-rust-kernel/netboot
CARGO_TARGET_DIR=$N/target HATOS_INITRAMFS_CPIO=$N/initramfs.cpio \
  cargo build --locked --release --target x86_64-unknown-uefi -p hatos-kernel \
  --features x86-hardware --bin hatos-kernel-x86
```

The branch merges the native multi-process x86 kernel (fork, exec, clone, epoll,
futex, Unix sockets, device files, VirtIO GPU scanout; baseline `0b22d8d` from
`x86/issue-351-cosmic-shell`). That work was verified under QEMU only. The
hardware files are `fb.rs` (GOP text console), `pcicfg.rs` (raw PCI config
access; the upstream `pci.rs` is VirtIO-only), `xhci.rs`, `igc.rs` and
`hwprobe.rs` (boot-time inventory).

| Requirement | State on the mini PC |
| --- | --- |
| HID reports | Verified: the xHCI driver enumerates the injector, including after an injector reset, and its keyboard and mouse reports drive the COSMIC session. |
| Storage | [Installed NVMe boot](#live-installer) on the mini PC. `just smoke-x86-installer` checks both system slots in QEMU; `just smoke-x86-rust-nvme` checks data writes and flushes separately. |
| Network stack | The [Intel Ethernet test](#igc-i225-v-driver) covers the DHCP lease, ICMP, UDP DNS and HTTP separately from the earlier discovery-only probe. |
| Display path | Verified 1920x1080 COSMIC login on the mini PC and QEMU. Boot-time GOP selection, software rendering and [whole-frame copies](#display-modes-and-frame-copy-cost), no GPU acceleration. |
| HD Audio | [Native PCM](#native-hd-audio) verified in QEMU only. The USB speaker path was tested on Linux; the Rust kernel's [USB playback](#usb-audio-on-the-rust-kernel-issue-390-t066-to-t071) is verified in QEMU only. |
| Multi-process ABI | Verified by the COSMIC session above. |


## On-device rustup and cargo (research)

This section records research for running `rustup` in a COSMIC session on the
x86-64 Rust kernel and building crates there with `cargo`. Nothing in it is
implemented yet. The tracking issue is
[#412](https://github.com/OpenHATOS/hatos/issues/412). The facts below come
from the source tree (2026-12-12) and from host measurements with Rust 1.100.1.
The official musl `rustup-init` was **Not verified** on HATOS or on the host.

**Already in place.** COSMIC already runs dynamically linked musl programs on the Rust kernel.
The payload ships `/lib/ld-musl-x86_64.so.1` and `/usr/lib/libgcc_s.so.1`.
Threads, `fork`, vfork-style `posix_spawn`, futexes, epoll, `flock` and
`fcntl` locks, kernel DHCP, and DNS over UDP and TCP all work. `/home` is on the
persistent ext4 data volume.

**Linking without a C compiler (Verified on the host).** For the
`x86_64-unknown-linux-musl` target, this cargo setting links static programs,
including crates with proc-macro dependencies. It uses rustc's bundled musl
start files and `libc.a`, with no `cc` and no `PATH` change:

```toml
[target.x86_64-unknown-linux-musl]
linker = "rust-lld"
```

Dynamic musl output also needs startup objects, an interpreter and
library search paths. The [persistent COSMIC configuration](kernel-build.md#cargo-in-the-cosmic-data-vm)
provides a `cargo musl-dynamic` alias for a single executable.

**Blockers in the x86 kernel:**

- Each process has a sparse 128 GiB address space with a 4 GiB commit limit (`USER_SIZE` and
  `COMMIT_LIMIT` in `x86_64/vm.rs`; ADR 0005). The rustc shared libraries alone are about 372 MB
  (`librustc_driver` 164 MB, `libLLVM` 208 MB). On a Linux host, a
  `--release -j1` build of `hatos-git` for musl ran rustc 234 times. Six runs
  peaked above 400 MB resident. `gix` peaked at 766 MB and the `hgit` binary
  at 808 MB. Under the old 768 MiB window most real crates failed with `ENOMEM`
  ([#408](https://github.com/OpenHATOS/hatos/issues/408)). The 4 GiB commit limit has not
  yet been measured against a real crate build.
- Files in the boot archive are mapped in place. A mapping of any other file is
  read on first touch through a page cache, so the libraries that rustc maps
  are shared between processes and are not copied whole at each start (the 372 MB
  measurement above predates this). A writable `MAP_SHARED` file mapping is
  refused with `EACCES` ([#409](https://github.com/OpenHATOS/hatos/issues/409)).
- The x86-64 Rust kernel supports `link`/`linkat` for rustc object files,
  `symlink`/`symlinkat` for rustup proxies, `utimensat` (including the
  descriptor form used by `futimens`) for Cargo fingerprints and `umask`
  for file creation on MemFs and ext4
  ([#410](https://github.com/OpenHATOS/hatos/issues/410)).
  Hard links must stay on one mount. `linkat` supports `AT_SYMLINK_FOLLOW`
  but does not accept `AT_EMPTY_PATH`. `sendfile` and `copy_file_range`
  return `ENOSYS`, so callers still need a conventional I/O fallback;
  `fallocate` supports mode 0, `FALLOC_FL_KEEP_SIZE`, and
  `FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE` with ext4 block reservation
  and hole punching ([#540](https://github.com/OpenHATOS/hatos/issues/540)).
  The stack and descriptor limits can be queried with `prlimit64`.
  Other resource classes return `EINVAL`.
  Hard-link aliases can miss parent-directory modification notifications
  ([#498](https://github.com/OpenHATOS/hatos/issues/498)), and a device alias
  in another directory can fail to open after its original name is removed
  ([#499](https://github.com/OpenHATOS/hatos/issues/499)).
- The original single-CPU test ran one build job at a time. The new scheduler
  can run sibling threads concurrently, but still serializes separate processes.

**Payload support.** Persistent COSMIC images include the CA bundle,
DHCP resolver writer, system Cargo config, musl link files and
`~/.cargo/bin` on the session path. The toolchain itself is separate.
Use `rustup-init --default-host x86_64-unknown-linux-musl --profile minimal`,
because a glibc host toolchain cannot run on the payload. Crates whose build
scripts compile C (`ring`, `aws-lc-rs`, `*-sys`) also need a C compiler, which
requires a C/C++ ledger decision.

The AArch64 kernel cannot run dynamically linked programs yet
([#95](https://github.com/OpenHATOS/hatos/issues/95)), so this work starts on
x86-64.

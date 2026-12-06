# Transfer boot files over Ethernet in U-Boot

The Pi 3 B Rev 1.2 bench booted U-Boot 2026.10, pulled files over its onboard
SMSC95xx Ethernet, and saved and verified them on the SD card. This is a
manual recovery and provisioning procedure for a card that already boots
U-Boot. The standard `just sd-image-pi` image boots HATOS directly by default.
The [system update design](system-updates.md) describes planned signed
deployments and rollback.

## Serve the file

Put the files in a dedicated read-only TFTP export on a trusted Ethernet
segment. The host and Pi need addresses on the same subnet. This host example
starts a temporary dnsmasq TFTP server on UDP port 69 with DNS disabled.
Replace the address and the absolute export path with the ones on your bench.
`sudo` supplies permission to bind the port. dnsmasq then runs as your
user and serves files you own. Run it in a dedicated host terminal. The
foreground server stops after 10 minutes.

```sh
sudo timeout 10m dnsmasq --conf-file=/dev/null --keep-in-foreground --pid-file --port=0 \
  --bind-interfaces --listen-address=192.168.1.199 \
  --enable-tftp --tftp-root=/absolute/path/to/boot-files \
  --tftp-secure --tftp-port-range=40000,40031 --user="$(id -un)"
```

Export only the files for this operation. The Pi sends its first request to
UDP port 69. dnsmasq uses a separate UDP port for the transfer. If a firewall
filters this traffic, allow the request to port 69 and the transfer traffic
between the Pi and the example server range, UDP 40000–40031. Substitute
an approved transfer range in both the server command and the firewall rules.
TFTP has no peer authentication. Verify the files against a trusted local
copy before changing the SD card. CRC32 checks for transfer and storage errors.

In a second host terminal, record the byte count and CRC32 for each file.
For example, with `hatos-splash.bmp` in the current directory:

```sh
python3 -c 'from pathlib import Path; import zlib; b = Path("hatos-splash.bmp").read_bytes(); print(len(b), format(zlib.crc32(b), "08x"))'
```

## Receive and check in RAM

Open the Pi's UART at 115200 baud, reboot cleanly and press a key at the
U-Boot countdown. Run each command separately and check its output before
continuing. Stop on any transfer, read, or write error. A failed load can
leave the previous contents in RAM and preserve the previous `filesize`.
Use an address reserved for the Pi. Confirm the Ethernet adapter appears
in `net list` after `usb start`. The startup banner can report no Ethernet
before USB enumeration.

The command below uses the default TFTP port, 69, with either U-Boot network
stack. The tested lwIP build also accepts `server:port:filename`. The bench
used a separate server listening on UDP 1069.
Use `tftpboot 2000000 192.168.1.199:1069:hatos-splash.bmp` only with a server
listening on that port. The legacy network
stack treats the extra port field as part of the filename.

```text
usb start
net list
setenv ipaddr 192.168.1.91
setenv netmask 255.255.255.0
tftpboot 2000000 192.168.1.199:hatos-splash.bmp
crc32 2000000 ${filesize}
```

`2000000` is a hexadecimal RAM address used for the small boot files in
this procedure. Keep the DHCP reservation or check for an address conflict
before setting a static address. These U-Boot settings apply to the current
session.

Check that U-Boot reports the expected byte count and CRC32. This step only
loads RAM. A reset discards the downloaded copy.

## Save a boot file

Check the target with `mmc part` and `fatls mmc 0:1`. On the Pi probe card,
`mmc 0:1` is the FAT boot partition. Choose a new filename so the working
boot file remains available. With the verified image still at `2000000`:

```text
fatwrite mmc 0:1 2000000 hatos-next.bmp ${filesize}
fatload mmc 0:1 2000000 hatos-next.bmp
crc32 2000000 ${filesize}
```

Compare the byte count and CRC32 again before activating the file.
For a bootloader replacement, keep the existing bootloader and save the
current configuration under an unused filename. First load the current
`config.txt` and record its byte count and CRC32. Continue only after the
load succeeds and reports a nonzero byte count.

```text
fatload mmc 0:1 2000000 config.txt
crc32 2000000 ${filesize}
```

Write the backup and read it back. Check that both operations succeed before
comparing the readback byte count and CRC32 with the values from `config.txt`.

```text
fatwrite mmc 0:1 2000000 config.bak ${filesize}
fatload mmc 0:1 2000000 config.bak
crc32 2000000 ${filesize}
```

Once the backup matches, stage the new bootloader under a different filename
and verify its readback. Stage and verify a complete replacement
`config.txt` that points `kernel=` at the new filename and retains the
existing Pi boot settings. If you staged that replacement as `candidate.cfg`,
load it and check its byte count and CRC32 before the final write:

```text
fatload mmc 0:1 2000000 candidate.cfg
crc32 2000000 ${filesize}
```

With the verified candidate in RAM, activate it and check it again:

```text
fatwrite mmc 0:1 2000000 config.txt ${filesize}
fatload mmc 0:1 2000000 config.txt
crc32 2000000 ${filesize}
```

Run `reset` at the U-Boot prompt only after the write and readback succeed
and the byte count and CRC32 match the candidate. Check the serial banner
and HATOS startup.

If the write or readback fails, the byte count or CRC32 differs, or HATOS
fails to start, power off the Pi and put the SD card in a card reader.
Check `config.bak` against the original byte count and CRC32. Copy the
verified backup to `config.txt`. Safely eject and remount the card to check
that the restored `config.txt` has the original byte count and CRC32 before
returning the card to the Pi. Keep a verified whole-card image before
replacing boot files.

## Splash image

The [HATOS cap](../assets/hatos-hat.svg) is the editable source. The bench used
an uncompressed 640 × 480, 24-bit BMP. To render the same image with
ImageMagick, run this from the repository root:

```sh
magick -background none -density 192 assets/hatos-hat.svg -resize 592x592 \
  -background '#12192B' -gravity center -extent 640x480 -alpha remove -alpha off \
  -colorspace sRGB -type TrueColor -depth 8 -compress none BMP3:hatos-splash.bmp
```

The splash probe enables `CMD_BMP` and `BMP_24BPP`, requests an RGBA8888
framebuffer and clears it to `#12192B` before centering the bitmap using
`bmp display 2000000 m m`. It sends boot messages to UART and shows the
splash during the three-second autoboot countdown. The splash probe U-Boot
build and generated bitmap are local test artifacts.

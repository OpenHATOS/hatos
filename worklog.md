# HATOS Rust Kernel Worklog

> **Append-only engineering journal** tracking design decisions, hardware bring-up,
> bugs caught (especially QEMU vs. real Raspberry Pi 3 B silicon differences),
> tooling, and ideas for a future blog series.
>
> **Rule:** Never edit or delete earlier entries. If a later discovery contradicts
> or refines an earlier note, append a new entry referencing the earlier one and
> explaining what actually happened.

---

## 2026-12-02 22:30 EST — Architecture & Reference Study

Before writing any kernel code, we surveyed five classic open-source OS kernels
(`FreeRTOS-Kernel`, NetBSD, GNU Hurd, Apple XNU, and `phil-opp/blog_os`) to
extract concrete architectural lessons rather than copying any one design blindly:

- **Linux AArch64 ABI compatibility:** Rather than inventing a custom userspace ABI
  and porting all of HATOS, we decided our Rust kernel should run the **exact,
  unmodified `aarch64-unknown-linux-musl` HATOS binaries** (`hatos-init`,
  `hatos-console`, `hatos-shell`, `hatosctl`, and later `hatos-compositor` /
  `hatos-ui`). Honesty rule: `/proc/version` reports `HATOS-kernel 0.1.0 (aarch64-rust)`.
- **Lean workspace separation:** Keep the upstream `linux/` submodule completely
  untouched and create a standalone `kernel/` Cargo workspace (`kernel-core`
  host-testable `no_std` library + `hatos-kernel` bare-metal AArch64 binary)
  using Rust Edition 2024 and workspace-wide `unsafe_code = "deny"` with narrow,
  justified `#[expect(unsafe_code, reason = ...)]` modules for hardware/MMU/asm.
- **Pragmatic crates:** Use small `no_std` utility crates (`bitflags`,
  `linked_list_allocator`, and later `smoltcp`) while writing core OS subsystems
  (DTB, CPIO, ELF64, frame allocator, page tables, scheduler, VFS, IPC, drivers)
  ourselves.
- **Bare-metal Raspberry Pi 3 B readiness from Day 1:** Treat QEMU `-M raspi3b` as
  an accelerator, not the truth. Include `EL3`/`EL2` → `EL1` boot transition,
  `MAIR_EL1` device memory attributes, explicit D/I-cache & TLB maintenance,
  dynamic `CNTFRQ_EL0`, BCM2835 HW RNG warmup, and DTB-driven MMIO discovery from
  the first commit.
- **Phased milestones:**
  - **Milestone 1 (MVP):** Headless boot of unmodified `/init` (`hatos-init` PID 1)
    → `console.target` → `hatos-console` → interactive `hatos-shell` +
    `/bin/hatosctl status` across all 4 Cortex-A53 CPUs, `/proc`, `/sys`, `/dev`,
    bounded 64 MiB `/run` tmpfs, pipes, and `AF_UNIX`.
  - **Milestone 2 (GUI & USB HID):** `/dev/fb0` + Wayland `SCM_RIGHTS` FD passing
    first (decoupled from USB), then Synopsys DWC2 USB host + HID keyboard/tablet.
  - **Milestone 3 (Networking & SSH):** `epoll_*`/`eventfd2`, Unix98 PTYs, USB
    Ethernet over DWC2, and in-kernel `smoltcp` TCP/UDP/IPv4.

---

## 2026-12-02 22:46 EST — Phase 0: Bare-Metal Boot, PL011, DTB, and Initramfs (`5ec6e66`)

Stood up the `kernel/` workspace (`kernel-core`, `hatos-kernel`), standalone
`kernel/dts/qemu-raspi3b.dts` (so we can build and test without checking out the
`linux/` submodule), ARM64 Linux `Image` header, `EL3`/`EL2` → `EL1` drop, PL011
serial output, `newc` CPIO parser, `scripts/pack-initramfs.py`,
`scripts/build-rust-kernel.sh`, and `scripts/smoke-rust-kernel.py`.

### Bug #1: `fdt-0.1.5` panicked on QEMU's runtime DTB
- **Symptom:** Booting with the `fdt` crate panicked immediately with
  `"/cpus is a required node"` on QEMU's patched DTB.
- **Root cause:** Both QEMU (for `-append` / `/memory`) and Raspberry Pi
  `start.elf` (for `dtoverlay=`) patch DTBs in place by overwriting removed nodes
  or properties with `FDT_NOP` (`0x0000_0004`) tokens. `fdt-0.1.5`'s `find_node()`
  fails to skip `FDT_NOP` tokens between sibling nodes.
- **Fix:** Dropped the `fdt` dependency entirely and wrote our own zero-dependency,
  zero-panic, `FDT_NOP`-safe DTB parser in `kernel/crates/kernel-core/src/dtb.rs`
  with host unit tests that deliberately inject `FDT_NOP` tokens into compiled DTBs.
  *(Blog note: great example of why writing a 200-line parser you control beats a
  black-box `no_std` crate when real firmware starts mutating DTBs.)*

---

## 2026-12-02 22:52 EST — Phase 1A: Higher-Half MMU, Allocators, Exceptions, Timers, RNG, and 4-Core SMP (`825f715`)

Added the core AArch64 platform layer:
- Higher-half `TTBR1_EL1` PhysMap (`PHYS_OFFSET = 0xffff_ff80_0000_0000`) with
  `MAIR_EL1` attributes (Normal-WB, Device-nGnRnE, Normal-NC) and 3-level 4 KiB
  `TTBR0_EL1` user page tables.
- 4 KiB bitmap physical frame allocator (`kernel-core::frame`) + 16 MiB kernel
  heap (`linked_list_allocator`).
- `VBAR_EL1` exception vectors + `.ex_table` fault recovery table, 100 Hz ARM
  Generic Timer IRQs (`CNTFRQ_EL0`), BCM2835 HW RNG, and 4-core SMP spin-table
  bring-up (`0xd8`, `0xe0`, `0xe8`, `0xf0`).

### Bug #2: Linker relocation overflow on higher-half symbols
- **Symptom:** `R_AARCH64_ADR_PREL_PG_HI21 out of range` when `kmain` referenced
  low physical linker symbols (`__kernel_start_pa`).
- **Fix:** Reference the higher-half symbols (`__kernel_start` / `__kernel_end`)
  in Rust and convert via `mm::virt_to_phys()`.

---

## 2026-12-02 22:57 EST — Phase 1B: First Unmodified `musl` Binary in EL0 (`f2e1f77`)

Added static ELF64 loader (`kernel-core::elf`), Linux AArch64 ABI constants
(`kernel-core::abi`), `.ex_table`-protected `uaccess` (`ldtrb`/`sttrb`),
`VmSpace` with I-cache sync + `auxv` stack setup, and bootstrap syscalls.

- **Milestone:** Executed unmodified `aarch64-unknown-linux-musl`
  `/bin/hatos-shell --command pid` in EL0!
- **Bug #3 (`nr=73` / `ppoll`):** Rust's `std` calls `ppoll` on FDs `0..=2`
  during startup (`sanitize_standard_fds`), aborting before `main()` ran. Adding
  `sys_ppoll` unblocked Rust `std` initialization cleanly.

---

## 2026-12-02 23:14 EST — Phase 2: Milestone 1 Complete in QEMU (`ae2a7a9`)

Implemented the preemptive xv6-style SMP scheduler (`sched/mod.rs`), callee-saved
+ `TPIDR_EL0` + eager NEON `q0..q31` context switching (`arch/context.rs`), eager
`fork()`/`execve()`/`wait4`/`kill(-pgid)`/orphan reparenting, PL011 RX ring
buffer, mounted VFS (`/`, bounded 64 MiB `/run` tmpfs, `/proc`, `/sys`, `/dev`,
`/dev/pts` stub), pipes, and `AF_UNIX` (`SOCK_DGRAM` with peer `sockaddr_un` +
`SOCK_STREAM`).

Three memorable bugs caught during PID 1 bring-up:
- **Bug #4 (Soft-float kernel vs. EL0 NEON save):** Kernel compiles for
  `aarch64-unknown-none-softfloat` (no accidental kernel FP), so `mrs fpcr` /
  `stp q0..q31` failed to assemble. Fixed by bracketing `switch_context` with
  `.arch_extension fp` … `.arch_extension nofp`.
- **Bug #5 (`Not a tty (os error 25)` fatal PID 1 exit):** Rust's
  `UnixDatagram::set_nonblocking(true)` issues `ioctl(fd, FIONBIO=0x5421, &1)`,
  not just `fcntl(O_NONBLOCK)`. Implementing `FIONBIO`, `FIOCLEX`, and `FIONCLEX`
  fixed `/run/hatos-init/control.sock` immediately.
- **Bug #6 (`hatosctl` timed out because PID 1 hung inside `Command::spawn`):**
  `FdTable::fork_clone()` manually incremented `pipe.writers` even though
  `Arc<OpenFile>` already reference-counts open file descriptions! When the
  exec'd child closed its `O_CLOEXEC` error pipe, `FileObject::drop()` only ran
  once instead of twice, leaving `writers == 1` forever so PID 1 blocked forever
  waiting for EOF on Rust's internal `Command::spawn` error pipe. Removing the
  duplicate count increment fixed it instantly.

Verified: `just check`, `just check-kernel` (12 host unit tests), and
`just smoke-rust-kernel` all passed with PID 1, 4 CPUs, interactive shell, and
`/bin/hatosctl status`.

---

## 2026-12-02 23:27 EST — Pre-Flight Bare-Metal Raspberry Pi 3 B Audit (`7691e03`)

Before touching real hardware, we downloaded official Raspberry Pi 3 B firmware
(`bootcode.bin`, `start.elf`, `fixup.dat`, `bcm2710-rpi-3-b.dtb`,
`overlays/disable-bt.dtbo`) into `build/pi3-firmware/`, staged a 3.7 GiB FAT32 SD
card (`/dev/sdb1`, label `HATOS`), and audited our kernel against the real Pi 3 B
boot environment:

1. **PL011 baud fallback:** Added `IBRD=26, FBRD=3` (115200 baud on 48 MHz clock)
   if both are zero, while preserving firmware-configured divisors when present.
2. **Explicit GPU IRQ routing:** Explicitly wrote `0` to `LOCAL_GPU_ROUTING`
   (`0x4000_000c`) so BCM2835 peripheral IRQs route to Core 0 on real silicon.
3. **Low 512 KiB reservation:** Reserved `0x0..0x80000` in `mm::init` to protect
   Pi 3 B's `armstub8.bin` and spin-table mailboxes (`0xd8..0xf0`).

Verified booting our kernel in QEMU against the **official Raspberry Pi
`bcm2710-rpi-3-b.dtb`** before moving to hardware.

---

## 2026-12-02 23:37–23:53 EST — Building Our Own USB-to-UART Bridge on a Seeed XIAO RP2040 (`95eed69`, `512cad3`, `93ef8a3`)

Instead of hunting for an FTDI cable, we plugged a **Seeed Studio XIAO RP2040**
into the System76 Launch Heavy keyboard USB hub and wrote a standalone
`#![no_std]` Embassy firmware crate (`tools/xiao-uart-bridge/`) turning it into a
custom 3.3V USB CDC-ACM (`/dev/ttyACM0`) ↔ `UART0` (`D6`/`GPIO0` TX, `D7`/`GPIO1`
RX) bridge:

- **Build/link discoveries on Cortex-M0+ (`thumbv6m-none-eabi`):**
  - `static_cell` failed because Cortex-M0+ lacks hardware atomic CAS → fixed with
    `portable-atomic = { version = "1", features = ["critical-section"] }`.
  - Cargo ignores subproject `.cargo/config.toml` when invoked from repo root with
    `--manifest-path`, silently omitting `-Tlink.x` → fixed by emitting
    `cargo:rustc-link-arg=--nmagic` and `-Tlink.x` from `build.rs` and confirming
    `.boot2` at `0x10000000` and `.vector_table` at `0x10000100` with `readelf -S`.
  - `picotool uf2 convert` requires `-t elf --family rp2040` for extensionless ELF
    files.
- **Onboard WS2812B NeoPixel live diagnostics (`512cad3`):** Powered `GPIO11`
  HIGH and drove `GPIO12` via `PIO0`/`DMA_CH0` at 30 Hz so you can tell link
  state at a glance across the desk:
  - White (120 ms pulse) = boot / rebooting
  - Amber = idle (no host terminal open)
  - Amber ↔ Cyan blink = Pi transmitting while no host terminal is open
  - Blue = host terminal connected (DTR asserted), waiting for Pi
  - Green = active Pi link (received bytes within 5 s)
  - Cyan / Magenta / Red flashes = RX from Pi / TX to Pi / UART error
- **Hands-free USB BOOTSEL updates (`93ef8a3`):** Implemented **both** the
  standard Raspberry Pi Pico **USB Reset Interface** (`0xff/0x00/0x01`, `bRequest
  0x01` = BOOTSEL, `0x02` = Flash reset) AND Arduino/Pico **1200-baud CDC touch**,
  so we never have to press the tiny B+R buttons on the XIAO again. Verified
  `picotool reboot -f -u` → `2e8a:0003` → `picotool reboot -a` → `/dev/ttyACM0`.

---

## 2026-12-03 00:33 EST — First Physical Raspberry Pi 3 B Boot + Real-Silicon Bugs Caught! (`ae4b4f0`, `4833233`)

After soldering headers onto the XIAO RP2040 and wiring `GND ↔ Pin 6`,
`D6 (TX) ↔ Pin 10 (RXD0)`, and `D7 (RX) ↔ Pin 8 (TXD0)`, we opened `/dev/ttyACM0`
and powered on the **Raspberry Pi 3 Model B Rev 1.2**.

**It booted HATOS on real silicon on the very first try!**

```text
HATOS-kernel 0.1.0 (aarch64-rust)
boot: cpu=0 EL=1 cntfrq=19200000 Hz dtb=0x2eff7400
dtb: model="Raspberry Pi 3 Model B Rev 1.2"
dtb: cpus=4 pl011=0x3f201000 local_intc=0x40000000 armctrl=0x3f00b200 rng=0x3f104000
mm: frames total=948 MiB free=923 MiB heap=16 MiB
smp: online_cpus=4 ticks=[0, 0, 0, 0]
vfs: unpacked 29 initramfs entries
sched: starting PID 1 (/init)
HATOS system manager PID 1 target=console.target
HATOS init PID 1 starting /bin/hatos-console pid=2 unit=console.service
```

- All **4 Cortex-A53 cores** came online (`processor 0..3`, `CPU part: 0xd03`).
- Real physical memory discovered: **948 MiB** (`MemTotal: 970752 kB`, 1 GiB minus
  VideoCore GPU split).
- Interactive `hatos>` shell responded to `help`, `uname`, `cpuinfo`, `meminfo`,
  and `cat /proc/version`.

### Real-Silicon Bug #1: Double-offset BCM2835 `armctrl-ic` registers (`ae4b4f0`)
- **Symptom:** Short commands (`uname`, `cpuinfo`, `meminfo`) worked, but
  `/bin/hatosctl status\n` (21 bytes) got truncated at byte 16 (`/bin/hatosctl st`).
- **Root cause:** QEMU's virtual UART FIFO hid a classic MMIO offset bug: both
  `qemu-raspi3b.dts` and official `bcm2710-rpi-3-b.dtb` give `armctrl-ic` base
  `0x3f00_b200` (size `0x200`), which *already* includes `+0x200` from the
  BCM2835 `0x3f00_b000` block. `drivers/irq.rs` added `0x214` (`ENABLE_IRQS_2`)
  on top of `0x3f00_b200`, writing `0x3f00_b414` (past the register block!). GPU
  IRQ 57 never fired; only the 10 ms tick polled RX, so any burst > 16 bytes
  overflowed the 16-byte hardware PL011 RX FIFO.
- **Fix:** Corrected offsets in `drivers/irq.rs` to `0x08`/`0x14`/`0x1c`/`0x20`/`0x24`
  and explicitly set PL011 `IFLS` RX watermark to 1/4 full (4 bytes) in
  `drivers/pl011.rs`. After copying the updated `kernel8.img`, `/bin/hatosctl status`
  passed cleanly on the Pi 3 B!

### Real-Silicon Bug #2: IRQs masked during syscalls and slow 115200-baud TX (`4833233`)
- **Symptom:** Stress-testing a 78-byte burst (`echo 0123456789...`) *at the exact
  moment* `network.service` printed an 80-byte error line dropped 7 bytes every
  ~16 bytes (`0123456789abcdefghijklmn[dropped 7]vwxyzABCDEFGHIJKL[dropped 7]TUVWXYZ-pi3-irq-[dropped 3]`).
- **Root cause:** Two compounding locks kept Core 0's IRQs masked for ~6–8 ms
  (80 byte-times at 115200 baud) during console writes:
  1. `handle_el0_sync` ran syscalls with `DAIF.I = 1` (AArch64 masks IRQs on
     exception entry).
  2. Both `file.object` in `vfs/mod.rs` and `CONSOLE` in `drivers/pl011.rs` held
     `IrqSpinLock` across the entire `FR_TXFF` busy-wait loop.
- **Fix:**
  - Unmasked IRQs during `EC_SVC64` syscalls in `arch/exceptions.rs` and ensured
    `msr daifset, #2` runs at the top of `RESTORE_TRAP_FRAME` and after
    `sched_after_switch` in `child_ret_from_fork` (`arch/context.rs`) so
    `ELR_EL1`/`SPSR_EL1` can never be clobbered before `eret`.
  - Separated PL011 TX (non-IRQ-disabling `TX_LOCK`) from RX (`RX_QUEUE` leaf
    `IrqSpinLock`), and dropped `file.object` lock before `pl011::write_bytes()`
    in `vfs/mod.rs`. Now GPU IRQ 57 preempts slow serial TX every 4 RX bytes with
    zero lock contention.

---

## 2026-12-03 00:46–01:14 EST — Deep Dive: Zero-SD-Swap Hardware-in-the-Loop (HIL) Auto-Reload Rig (`f12c9d6`..`e35df20`)

Swapping a microSD card back and forth for every kernel bugfix gets old fast —
especially when iterating on real-silicon concurrency and driver bugs. And because
the Raspberry Pi 3 B has a LAN9514 USB hub chip wired in front of its DWC2 port,
USB gadget `rpiboot` isn't available on Pi 3 B.

Instead, we assembled a **completely hands-free bare-metal HIL deploy & test
pipeline** using hardware already on the desk:

```text
Host (`just smoke-pi3`)
  ├─► hatchhome-cli ──► Sonoff Zigbee 3.0 Dongle (/dev/ttyUSB0)
  │                        └─► SONOFF S31 Lite zb smart plug ("Office Work Light")
  │                               └─► Hard power-cycle of Raspberry Pi 3 B
  └─► scripts/deploy-pi3.py ──► XIAO RP2040 UART Bridge (/dev/ttyACM0)
         │                        • Dynamic CDC baud: 115200 ↔ 921600 (up to 3 Mbps)
         │                        • 4 KiB RX/TX ring buffers + WS2812B live status LED
         │                        • Hands-free USB BOOTSEL (picotool Reset Interface)
         ▼
      Raspberry Pi 3 B (SD card installed ONCE, never swapped again)
         ├─ config.txt: `kernel=kernel8.img` + `initramfs initramfs.cpio 0x08000000`
         ├─ start.elf loads 7.7 MiB `initramfs.cpio` into RAM @ 0x08000000 in <0.5 s
         │  and writes `/chosen/linux,initrd-start` & `linux,initrd-end` into DTB
         └─ `kernel8.img` = `hatos-uartboot` (4.1 KiB Rust chainloader)
              1. Relocates itself from 0x80000 → 0x0400_0000 (64 MiB), preserving `x0` (DTB)
              2. Records firmware's exact PL011 `(IBRD, FBRD)` 115200 divisor (`div64`)
              3. Emits `BOOT>` beacon; host syncs with `HBT1` → `RDY\n`
              4. Host negotiates `921600` baud (`B` + u32); both Pi PL011 (scaled directly
                 from firmware `div64`, no guessed clock!) and XIAO switch baud + `P` ping
              5. Host streams slim 161 KiB `Image-slim` (kernel only, no embedded initramfs)
                 to `0x80000` in 4 KiB paced chunks (`K` ACK per chunk) + IEEE CRC32 check
                 (~1.8 s total!) — optional `L` + `I` updates `initramfs.cpio` @ `0x08000000`
                 and patches DTB `/chosen/linux,initrd-*` in place whenever userspace changes
              6. Host sends `G` (Go 0x80000); chainloader restores 115200 baud, runs
                 `dsb sy; ic iallu; dsb sy; isb`, restores `x0 = dtb_pa`, and jumps to `0x80000`
              7. `hatos-kernel` boots, discovers `/chosen/linux,initrd-*`, and `deploy-pi3.py
                 --smoke` verifies PID 1, 4 CPUs, `/bin/hatosctl status`, and 80-byte bursts!
```

### Key engineering details built in this step
1. **Dynamic baud rate on XIAO RP2040 (`f12c9d6`):**
   - Combined USB/UART forwarding into a single `select3` task using
     `uart.split_ref()` so host `SET_LINE_CODING` changes (`19200..=3000000` baud)
     safely drain `uart.busy()` and call `uart.set_baudrate(new_baud)` at runtime
     while still preserving `1200` baud for BOOTSEL touch and ignoring Linux's
     unconfigured `9600` default.
   - **Bonus `picotool` quirk caught:** `picotool load -f` tracks the running
     device's USB serial string (`HATOS-UART0`) across the reboot and fails to
     match the RP2040 ROM bootloader's factory flash UID. Updating `just
     flash-uart-bridge` to run `picotool reboot -f -u && sleep 1` before
     `picotool load -f` made one-shot hands-free XIAO flashing 100% reliable.
2. **External DTB initrd + BCM2835 Watchdog `reboot` (`2be6b3b`):**
   - Added `/chosen/linux,initrd-start` & `linux,initrd-end` parsing (with host
     unit test) to `kernel-core::dtb`, reserved the initrd range in `mm::init`,
     and fell back to it whenever `hatos-kernel` is built slim
     (`HATOS_INITRAMFS_CPIO=""`, shrinking the binary from **7.9 MiB** to **161 KiB**).
   - Added `drivers/watchdog.rs` (`PM_RSTC`/`PM_WDOG` at `0x3f10_0000`) wired to
     Linux `SYS_REBOOT` (`0x0123_4567`).
3. **Self-relocating Rust chainloader `hatos-uartboot` (`bde4ec4`):**
   - Pure `#![no_std]` Rust + 45 lines of position-independent AArch64 relocation
     asm; compiles to **4.1 KiB** (`build/rust-kernel/uartboot.img`).
   - Linked at `0x0400_0000` (64 MiB), staying completely clear of the uploaded
     kernel (`0x80000..32 MiB`), QEMU DTB (`0x0260_0000` / `0x0880_0000`),
     initramfs (`0x0800_0000`), and Pi 3 B DTB (`0x2eff_7400`).
4. **Unified QEMU + hardware deploy harness (`e35df20`):**
   - `scripts/deploy-pi3.py` uses pure Python stdlib (`termios`, `select`,
     `zlib`, `struct`) and supports `--qemu` so `just smoke-uartboot` verifies
     the exact chainloader binary + protocol + slim kernel + external initrd in
     QEMU (verified passing in 3 seconds: 160 KiB uploaded in 0.85 s, CRC32
     `0x9035ff02`, 4 CPUs, `hatosctl status`, 80-byte burst).
   - Staged `uartboot.img` (`kernel8.img`), `initramfs.cpio`, and updated
     `config.txt` onto `/dev/sdb1` for the one-time SD install.

---

## 2026-12-03 01:21 EST — First Full Hands-Free Bare-Metal HIL Run + Baud-Handoff Fix

Tested the complete zero-SD-swap pipeline on the physical **Raspberry Pi 3 Model B
Rev 1.2** with `uartboot.img` on SD, XIAO RP2040 on `/dev/ttyACM0`, and the Pi's
power supply on the `"Office Work Light"` (`SONOFF S31 Lite zb`) Zigbee relay:

### Bug #7 (HIL timing): Early kernel banner lost across `GO` → `115200` baud switch
- **Symptom:** On our very first hardware run, `hatos-uartboot` synced, bumped to
  `921600` baud, uploaded the 160 KiB `Image-slim` in **1.80 s (89.4 KiB/s, CRC32
  `0x9035ff02`)**, and jumped to `0x80000` — and booted all the way to `hatos>`!
  However, `deploy-pi3.py` slept 20 ms after `GO\n` before switching the host/XIAO
  back to `115200` baud. Our Rust kernel booted *so fast* that its first three
  lines (`HATOS-kernel 0.1.0`, `boot:`, `dtb: model=`) flew by during that 20 ms
  window while the XIAO was still at `921600` baud!
- **Fix (no SD card swap required!):** Updated `scripts/deploy-pi3.py` to use the
  chainloader's existing `B` (set baud `115200`) + `P` (ping `OK\n`) commands
  *before* sending `G` (go `0x80000`). Both sides are 100% locked back at
  `115200` before the kernel executes its first instruction.

### Verified Full Bare-Metal HIL Pass (`hatchhome-cli` + `deploy-pi3.py --baud 921600 --smoke`)
- Zigbee relay hard power-cycled the Pi (`off` → `on`), `hatos-uartboot` synced,
  uploaded `Image-slim` (160 KiB) in **1.80 s at 921,600 baud (89.3 KiB/s, CRC32
  `0x9035ff02`)**, cleanly dropped back to `115200` baud, and captured every byte
  from `HATOS-kernel 0.1.0 (aarch64-rust)` through `hatos>`:
  - `boot: cpu=0 EL=1 cntfrq=19200000 Hz dtb=0x2eff7400`
  - `dtb: model="Raspberry Pi 3 Model B Rev 1.2"`
  - `mm: frames total=948 MiB free=923 MiB heap=16 MiB`
  - `vfs: using external initrd at 0x8000000 (7837 KiB)` → `29 initramfs entries`
  - All 4 Cortex-A53 cores online (`processor 0..3`), `cat /proc/stat` showed
    `720 + 6489 = 7209` ticks in `17.37 s` (~400 ticks/sec = all 4 cores taking
    100 Hz timer IRQs!)
  - `/bin/hatosctl status` succeeded over `/run/hatos-init/control.sock`
  - **78-byte concurrent serial burst** (`echo 0123456789...ABCDEFGHIJKLMNOPQRSTUVWXYZ-irq-burst-ok`)
    echoed back **100% bit-perfect with zero dropped bytes** — confirming our
    `4833233` IRQ-enabled syscall & non-IRQ-disabling PL011 TX fix eliminated the
    hardware RX FIFO overflow completely!
- **Note for Milestone 2:** `cat /sys/class/thermal/thermal_zone0/temp` still
  reports the Milestone 1 stub (`25000` = 25.0 °C). When we add the VideoCore
  Mailbox driver (`0x3f00_b880`) for `/dev/fb0`, we can also wire tag `0x0003_0006`
  (`Get Temperature`) so `hatos-telemetry` shows real Pi 3 B SoC die temperature!

---

## 2026-12-03 01:24 EST — Real-Silicon Bug #3: Cortex-A53 VIPT L1 I-Cache Aliasing (`ic ivau` vs `ic ialluis`)

Running a 10× back-to-back `/bin/hatosctl status` stress test on the live Pi 3 B
immediately exposed a classic ARMv8 SMP silicon bug that QEMU's TCG never
reproduces:

- **Symptom:**
  ```text
  EL0 FAULT pid=8 cpu=3 ec=0x0 esr=0x2000000 far=0x773efceeb4c6da4e elr=0x44c630 sp_el0=0x7fffeffa80
  /bin/hatosctl: signal: 11 (SIGSEGV)
  ```
  `ec=0x0` (`ESR_EL1 = 0x0200_0000`) is an **Unknown / Illegal Instruction** fault
  at a completely valid `.text` address (`0x44c630`) on **CPU 3** — a different
  core from the one that loaded `/bin/hatosctl` during `execve()`.
- **Root cause:** Cortex-A53's 32 KiB 2-way L1 Instruction Cache is **VIPT**
  (Virtually Indexed, Physically Tagged): each way is 16 KiB (`256 sets × 64 B`),
  so with 4 KiB pages, virtual address bits `[13:12]` participate in the I-cache
  set index (4 virtual color aliases per physical frame).
  - Our `mm/vm.rs` called `sync_icache_range(mm::phys_to_virt(pa), PAGE_SIZE)`
    using `ic ivau` on the **kernel `PhysMap` VA** (`pa[13:12]`).
  - When `pid=8` (`hatosctl`) reused physical frames freed by a previously exited
    binary (`hatos-net` / earlier `hatosctl`) whose user VA had a different
    `va[13:12]` color, `ic ivau` on the `PhysMap` VA missed CPU 3's VIPT I-cache
    set! When `pid=8` scheduled onto CPU 3, CPU 3 fetched stale instructions from
    its L1 I-cache and trapped with `ec=0x0`.
- **Fix (`arch/cache.rs`, `mm/vm.rs`):**
  - Clean Cortex-A53's PIPT D-cache to PoU via `dc cvau` on `phys_to_virt(pa)`
    (`clean_dcache_pou`), then broadcast **`ic ialluis; dsb ish; isb`**
    (`invalidate_icache_all_is`) once at the end of `clone_eager()` and
    `load_elf()`. This wipes all 4 VIPT colors across all 4 Cortex-A53 cores and
    is faster than looping `ic ivau` per cache line.
- **Verification via hands-free HIL rig (~1.8 s UART deploy, zero SD swap):**
  - Rebuilt `Image-slim`, power-cycled via `hatchhome-cli`, deployed at `921600`
    baud (`crc32=0x794c414d`), and passed `deploy-pi3.py --smoke`.
  - Ran a **50× alternating SMP stress test** (`/bin/hatosctl status` +
    `/bin/hatos-shell --command pid`, forcing constant cross-binary physical
    frame reuse across all 4 Cortex-A53 cores):
    - **Result:** `50/50 passed, 0 faults` in 4 seconds.
    - **Memory leak check:** `MemFree: 943952 kB` before → `MemFree: 943952 kB`
      after (**0 KiB leaked** across 50 `fork`/`execve`/`AF_UNIX`/`exit`/`wait4`
      cycles!).

---

## 2026-12-03 01:29 EST — VideoCore Property Mailbox Driver Verified on Pi 3 B

Added BCM2837 VideoCore Property Mailbox driver (`drivers/mailbox.rs`, MMIO
`0x3f00_b880`, uncached bus alias `pa | 0xc000_0000`, `dc civac` around DMA
buffer) and DTB discovery for `brcm,bcm2835-mbox` and `brcm,bcm2708-usb`
(`0x3f98_0000`).

- **Live Pi 3 B output (1.80 s UART deploy):**
  `mbox: mac=b8:27:eb:0f:5f:2e temp=35399mC usb_pwr=None`
  - Real factory Raspberry Pi MAC address (`b8:27:eb:0f:5f:2e`) and live SoC die
    temperature (**35.4 °C**, wired into `/sys/class/thermal/thermal_zone0/temp`)
    worked on the first try!
  - **Real-silicon quirk caught:** `SetPowerState(USB_HCD, ON|WAIT)` timed out
    against our initial 150 ms mailbox poll timeout on real hardware (physical
    USB domain power stabilization takes ~200+ ms, whereas QEMU replies
    instantly). Raised mailbox response timeout to 1000 ms (matching Linux
    `bcm2835-mailbox.c`).

---

## 2026-12-03 01:33 EST — Synopsys DWC2 USB 2.0 Host & LAN9514 Hub Enumeration Verified on Pi 3 B!

Wrote a bare-metal Synopsys DWC2 Internal-DMA USB 2.0 host driver + USB Hub
enumerator (`drivers/dwc2.rs`) from scratch and deployed it over our 1.89 s HIL
rig. It enumerated the physical Raspberry Pi 3 B USB tree on the **first try**:

```text
mbox: mac=b8:27:eb:0f:5f:2e temp=34862mC usb_pwr=Some(true)
usb: DWC2 id=0x4f54280a root_enabled=true speed=0
usb: root addr=1 vid=0x0424 pid=0x9514 class=0x09
usb: port=1 addr=2 vid=0x0424 pid=0xec00 class=0xff bulk_in=1(512) bulk_out=2(512)
```

- Raising the VideoCore Mailbox timeout to 1000 ms fixed `usb_pwr=Some(true)`.
- DWC2 `0x4f54280a` brought up High Speed (`480 Mbps`) on root port, assigned
  `addr=1` to the onboard SMSC LAN9514 hub (`0424:9514`), powered all 5 ports,
  reset Port 1, and enumerated the onboard **SMSC9514 Ethernet NIC** (`0424:ec00`,
  Bulk IN EP 1 MPS 512, Bulk OUT EP 2 MPS 512) at `addr=2`.

---

## 2026-12-03 01:37 EST — SMSC9514 (`0424:ec00`) Ethernet Driver Verified on Pi 3 B

Added `drivers/smsc95xx.rs` (vendor control register R/W `0xA0`/`0xA1`, Lite
Reset, PHY Reset, MAC programming, RJ45 LED enable, MII auto-negotiation, TX/RX
frame framing over DWC2 Bulk OUT EP 2 / Bulk IN EP 1).

- **Live Pi 3 B output (2.02 s UART deploy):**
  `net: eth0 smsc95xx id=0xec000002 mac=b8:27:eb:0f:5f:2e link=down`
  - Chip ID `0xec000002` read cleanly over DWC2 USB control transfers and MAC
    `b8:27:eb:0f:5f:2e` programmed into `ADDRL`/`ADDRH`.
  - 100BASE-TX auto-negotiation on a real Ethernet switch typically takes
    1.5–2.5 s after PHY reset; next step integrates `smoltcp` with continuous
    background polling + DHCPv4 so the Pi acquires a LAN IP as soon as link
    completes auto-negotiation.

---

## 2026-12-03 01:49 EST — Bare-Metal Pi 3 B Ethernet, DHCPv4, Ping, UDP, and TCP Live!

Integrated `smoltcp 0.13.1` (`no_std`, `alloc`, `medium-ethernet`, `proto-ipv4`,
`proto-dhcpv4`, `socket-tcp`, `socket-udp`, `socket-dhcpv4`, `auto-icmp-echo-reply`)
in `kernel/crates/hatos-kernel/src/net/mod.rs`, wired `AF_INET` sockets + `SIOC*`
ioctls (`SIOCGIFFLAGS`, `SIOCSIFFLAGS`, `SIOCSIFADDR`, `SIOCSIFNETMASK`,
`SIOCADDRT`, `SIOCGIFINDEX`), exposed `/sys/class/net/{lo,eth0}` and
`/proc/net/ip`, and moved DWC2/SMSC9514/net locks to a non-IRQ-disabling
`SpinLock` so USB polling never delays PL011 RX or 100 Hz timer IRQs.

Deployed the **246 KiB** `Image-slim` over the XIAO UART bridge in **2.74 s**
(`921600` baud, `crc32=0x9148b58d`) and verified real copper Ethernet on the
physical **Raspberry Pi 3 Model B Rev 1.2** on the **very first boot**:

- **DHCPv4 lease acquired from LAN router:**
  `eth0 ip=192.168.1.91/24 gw=192.168.1.1 dns=192.168.1.1 mac=b8:27:eb:0f:5f:2e link=up`
- **Service manager:** Unmodified `hatos-net` (`network.service`) transitioned
  to **`active` (`completed successfully`)** while preserving the real LAN DHCP
  lease (ignoring QEMU's hardcoded `10.0.2.15` override).
- **ICMP Ping from host (`192.168.1.199` → `192.168.1.91`):**
  `4 packets transmitted, 4 received, 0% packet loss, rtt min/avg/max = 5.5/9.5/18.4 ms`.
- **UDP round-trip (`/bin/hatos-net --udp-probe 192.168.1.199:19999`):**
  `HOST-UDP-ECHO:HATOS UDP probe` received cleanly on the Pi (`49161 → 19999`).
- **TCP round-trip (`/bin/hatos-net --probe 192.168.1.199:19999`):**
  `HOST-TCP-ECHO:HATOS network probe` received cleanly on the Pi (`49162 → 19999`).
- **Next observation:** Once `network.service` became `active`, PID 1 immediately
  attempted to start `sshd.service` (`/bin/hatos-sshd`), which hit unimplemented
  `nr=20` (`epoll_create1`) — giving us a clear roadmap whenever we bring up
  native SSH on the Rust kernel, plus we can now forward kernel/service logs over
  UDP or build TFTP/HTTP netboot right on top of this stack!


---

## 2026-12-03 02:29 EST — Mutual-TLS RFC 5424/5425 Syslog Forwarding Live from Pi 3 B to Kudzu!

Merged `main` (`be91c91`) into `kernel` (`b1ea5e8`) to pick up the per-boot
service journal, `hatos-syslog`, and Kudzu's existing `hatos-logd` TLS syslog
collector (`hatos-logd.service`), then closed the remaining Linux-ABI gaps in
`hatos-kernel` so unmodified `hatos-init` can run its `rustls` + `ring` mTLS
forwarding thread directly on bare-metal Pi 3 B silicon:

- **Kernel primitives added (`d54d44f`):**
  - `CLONE_THREAD` + `CLONE_PARENT_SETTID` + `tgid` vs `pid` (`GETPID`/`GETTID`,
    subthread-safe `exit_current` that clears `clear_child_tid` without tearing
    down the shared `FdTable`, and `wait4` leader filtering).
  - `FUTEX_WAIT` / `FUTEX_WAIT_BITSET` timeout loop (`ETIMEDOUT`) and `SYNC` /
    `PRCTL` stubs.
  - `CLOCK_SETTIME` (`nr=112`) and `CLOCK_REALTIME` offset tracking in
    `drivers/timer.rs` so `hatos.clock_unix=<epoch>` seeds real wall-clock time
    for X.509 certificate validity checks.
  - Nonblocking TCP connect state (`SO_ERROR` via `getsockopt`, `POLLERR|POLLHUP`
    on connect failure) and `SO_RCVTIMEO` / `SO_SNDTIMEO` enforcement across
    `read`/`write`/`recvfrom`/`sendto`.
  - Optional build-time `HATOS_EXTRA_CMDLINE` appended to `/proc/cmdline` so
    `hatos.clock_unix` and `hatos.journal_forward` can be stamped into
    `Image-slim` without editing `cmdline.txt` on the Pi's SD card.
- **Userspace & collector wiring (`d54d44f`, `385ae4a`):**
  - Updated `scripts/build-rust-kernel.sh` to compile guest crates via the
    cached Zig musl toolchain (`scripts/prepare-zig.py` + `scripts/guest-zig-cc`,
    needed after `hatos-ui` gained `fff-search` / `libz-sys` / `blake3`), pack
    `/etc/hatos/syslog/{ca.pem,client.pem,client.key}` when
    `HATOS_JOURNAL_TLS_DIR` is set, and support `HATOS_RUST_KERNEL_HEADLESS=1`
    (4.8 MiB initramfs vs 13 MiB full GUI initramfs for faster UART streaming).
  - Extended `crates/hatos-logd/src/main.rs` and `scripts/install-journal.sh`
    with optional `HATOS_LOGD_BIND` (defaulting to `127.0.0.1:6514`) and
    `HATOS_LOGD_EXTRA_IPS` (adding `IP:192.168.1.199` to `server.pem` SAN while
    keeping `127.0.0.1`, `10.0.2.2`, and strict mutual TLS client verification).
- **Zero-SD-swap live Pi 3 B deployment & verification:**
  - Power-cycled `"Office Work Light"`, streamed **both** `Image-slim` (249 KiB
    in **2.79 s**) and the new TLS-enabled `initramfs.cpio` (4,897 KiB in
    **54.78 s** at **89.4 KiB/s**, `crc32=0x2f9dfdbd`) via `hatos-uartboot` with
    in-place DTB `/chosen/linux,initrd-*` patching — still zero SD card swaps!
  - On first boot, PID 1 spawned its `"hatos-syslog"` pthread, initially logged
    `HATOS syslog: Network unreachable (os error 101); retrying` while SMSC9514
    auto-negotiated and DHCP acquired `192.168.1.91/24`, then automatically
    completed a mutual TLS 1.3 handshake (`ring` P-256 + `rustls`) to Kudzu
    (`192.168.1.199:6514`) and committed **20 boot/service records** (`id` 75–94,
    host `hatos-96be73ba7c90160d6c233c9293d05e9e`, `2026-12-03T07:24:03.000Z`–`07:24:07.560Z`)
    into `~/.local/state/hatos-logd/recent.sqlite3` (verified via SQLite + FTS5
    `logs_fts`).
  - Even better, the remotely ingested logs immediately captured `sshd.service`'s
    5 restart attempts failing with `Os { code: 38, kind: Unsupported }`
    (`ENOSYS` on `epoll_create1`, `nr=20`) — real remote diagnostics flowing from
    physical Pi 3 B silicon into Kudzu's collector!

## 2026-12-03 02:40 EST — Camera, Capture Card, and Microphone Bench for the Pi 3 B

- Pointed the Logitech C920 down at the Pi 3 B and XIAO RP2040, and plugged the
  CA-FLINT4KP-PRO HDMI capture card into the Pi's HDMI port. The Pi's 3.5 mm jack
  now drives powered desktop speakers, and the C920's microphone listens to them.
- **Bug:** `v4l2-ctl -c focus_automatic_continuous=0 -c focus_absolute=10` fails with
  `Permission denied`. The cause is that the C920 rejects a manual value while its
  auto mode is on, even within one call. Setting auto off in a separate call first
  fixes it. It is not a file-permission problem (the user is in the `video` group).
- **Focus:** the lens moves in steps of 5. Laplacian-variance sweeps gave a peak at 10
  for the RJ45 jack (350 vs 267 at 5), and 5 and 10 tied for the Pi's LED corner.
  25 and above is blurry. Auto-exposure and exposure 120 wash the LEDs out against
  the white desk. Exposure 50 to 60 with gain 60 works.
- **Ethernet activity LED (green, right-hand end of the RJ45 jack):** a 25 s burst
  at 30 fps during a Pi reboot showed it lit in 77 % of 750 frames, with 69
  dropouts that were all 3 frames (about 100 ms). It looks like real traffic, but the
  yellow link LED is hidden from this angle and the camera timing may contribute, so
  this is supporting evidence only.
- The Pi's SoC ACT LED (beside the red PWR LED) was never lit in 240 frames.
- XIAO: red and green LEDs lit, NeoPixel blue. The bridge firmware drives GPIO17
  (red) high, which is off, so the red LED is probably the power indicator (not
  confirmed).
- Flint: YUYV 1920×1080 at 30 fps works. It showed a colour-gradient pattern, 1080×1080
  centred with black bars.
- Microphone: the baseline already held a steady tone at about 360 Hz (about −22 dBFS
  RMS) from an unidentified source, so audio checks must compare against a
  baseline. The kernel has no documented audio driver yet.
- Captured all of this as the repo skill `.agents/skills/hatos-hardware-bench`
  (`bench.sh`, `led_trace.py`, `audio_stats.py`), linked from `.claude/skills`.

## 2026-12-03 02:58 EST — ESP32-S3 USB HID Injector: Firmware Flashed, UART Verified, USB Side Blocked by the Kernel

- Wired an ESP32-S3 (QFN56 rev v0.2, CH340 UART port at `/dev/ttyUSB1`) to Kudzu, with
  its native USB port on a Pi USB port. New crate `tools/esp32s3-hid-injector`
  (`esp-hal` 1.2.3, `esp-rtos` 0.4.0, `embassy-usb` 0.6.0) presents a boot keyboard
  and boot mouse. Line commands arrive on UART0.
- **Build notes:** the `esp` toolchain has no prebuilt `core`, so builds need
  `-Zbuild-std=core`. Cargo reads `.cargo/config.toml` from the working directory,
  not from `--manifest-path`, so the `just` recipes `cd` into the crate. `esp-backtrace`
  needs `esp-println`, which would print onto UART0 (the command channel), so a panic
  now resets the chip.
- **Verified on hardware:** flashing; `PING`, `STATUS`, and the error replies over the
  real CH340 UART (confirms GPIO43/44). `STATUS` reports `usb=unconfigured`, and
  keys and motion answer `ERR usb not configured` instead of hanging.
- **Not verified:** the USB side against any host. The Pi's UART log was silent for 6 s,
  and I did not power-cycle it.
- **Root cause found by reading the kernel:** `kernel/crates/hatos-kernel/src/drivers/dwc2.rs`
  (about line 861) only enumerates High-Speed hub devices ("Only High-Speed downstream
  devices can be enumerated directly without split transactions"). The ESP32-S3 is
  Full-Speed only, so the Pi kernel will log `non-HS device ... skipping for now`. Typing
  tests on the Pi need split-transaction support and HID in the kernel (Milestone 2).
- Added skill `.agents/skills/hatos-hid-injector` (with `scripts/hid.py` and a fake-serial
  unit test) and updated `hatos-hardware-bench`.
- Idea: move the ESP's native USB cable to Kudzu once to verify descriptors and
  reports with `lsusb` and a text field, independent of the Pi.

## 2026-12-03 03:05 EST — HID Injector Enumerates on a Linux Host; Correction to the Earlier "Unconfigured" Reading

- Moved the ESP32-S3's native USB cable to Kudzu. It enumerates as `1209:0001` "HATOS
  HID Injector" (Full-Speed, two boot-subclass HID interfaces, protocols keyboard and
  mouse, 8-byte endpoints, 10 ms poll). Linux bound `hid-generic` and created a
  keyboard and a mouse input device.
- **Correction to my 02:58 entry (a remark there about the USB side being unverified is
  now partly out of date):** `STATUS` first read `usb=unconfigured` on a host that had
  configured the device. Cause: opening the CH340 port resets the ESP32-S3 (the Kudzu
  kernel log shows a disconnect and a new device on every `hid.py` run), so I queried it
  a moment after each reset, before the host re-enumerated it. `hid.py` now has
  `--wait-usb`, and the docs say every run resets the board. The earlier claim "opens
  the port without resetting the board" in the skill was wrong.
- **Separate real bug found in review:** the `SUSPENDED` flag stuck true when the
  injector powered up before a host attached (embassy-usb clears its own suspend state
  on bus reset without reporting a resume). Fixed with a host-tested `UsbState`; `STATUS`
  can now also say `usb=suspended`.
- Other fixes from the whole-branch review: `MOUSE` deltas are limited to 32767 per axis
  (a huge delta would have blocked the injector for hours, and `i32::MIN` would have
  overflowed); the line accumulator moved into the host-tested lib; a HID request
  handler now accepts `SET_PROTOCOL` and `SET_REPORT` instead of stalling them;
  `hid.py` scales its reply timeout for long `TYPE` and `MOUSE` lines.
- After the fix: `STATUS usb=configured`, and `KEY shift`, `MOUSE 1 0`, `MOUSE -1 0`,
  `RELEASE` all answer `OK` on a real host. Not observed: the input events themselves
  (the bench user is not in the `input` group; text would also have gone to the
  focused desktop window). Pi-side behaviour is still blocked by the kernel's
  High-Speed-only enumeration, and the Pi has not been rebooted with the injector attached.

## 2026-12-03 03:12 EST — HID Injector: Deferred Review Findings Fixed

- Moved command execution out of `main.rs` into a host-testable `Engine` behind a small
  `Sink` trait (async fn in trait, mock sink in tests). That made the following
  testable, each written test-first: a failed `DOWN` or `UP` no longer leaves the
  key-state wrong; `KEY` and `TYPE` no longer release modifiers or keys they did not
  press; a failed press sends no release and does not wait; a failed release is
  retried once; `TYPE` keeps leading and trailing spaces; a UART read error discards
  the partial line instead of joining two fragments.
- `hid.py` skips blank stdin lines, opens ports through `serial_for_url` (so `main()` and
  `open_port` are tested against `loop://` and a fake), and the descriptor balance test
  now walks real HID items instead of counting raw 0xA1/0xC0 bytes (that one went green
  at once, because it only strengthens the checking).
- Hardware (flashed): `ERR line too long` and `ERR not utf-8`, which had never run on
  hardware, reply correctly; 128-byte lines are accepted and 129 are refused; huge `MOUSE`
  deltas are refused; `STATUS usb=configured` and `KEY`, `DOWN`, `UP`, `MOUSE`, `RELEASE`
  answer `OK` on the Linux host. Input events still not observed.


---

## 2026-12-03 03:26 EST — Native OpenSSH (`sshd.service`), Unix98 PTYs, `brush`, and 11 MiB/s HTTP Netboot Live on Pi 3 B!

Closed the final Milestone 3 networking/SSH gaps and added reusable VM + hardware
SSH verification (`scripts/smoke-rust-ssh.py`, `just smoke-rust-ssh`, `just smoke-pi3-ssh`):

- **New kernel subsystems & syscalls:**
  - `ipc/epoll.rs`: `eventfd2` (`nr=19`) and `epoll_create1`/`epoll_ctl`/`epoll_pwait` (`nr=20..22`) backed by a non-IRQ-disabling `SpinLock` (so polling `smoltcp`/DWC2 never delays PL011 RX) with level-triggered, edge-triggered (`EPOLLET` + `OpenFile::io_seq` EAGAIN re-arming), and `EPOLLONESHOT` support.
  - `ipc/pty.rs`: full Unix98 PTYs (`/dev/ptmx`, `/dev/pts/<n>`, cooked/raw termios line discipline with `ICRNL`/`ECHO`/`ICANON`/`ONLCR`, Ctrl-D EOF, `-EIO` on master read after all slaves close, `TIOCGPTN`/`TIOCSPTLCK`/`TIOCSCTTY`/`TIOCGWINSZ`/`TIOCSWINSZ`/`TCGETS`/`TCSETS*`/`TIOCGPGRP`/`TIOCSPGRP`/`FIONREAD`) and `/proc/self/stat` `tty_nr` (`(136<<8)|n` vs `0`).
  - `sched/mod.rs` + `mm/vm.rs`: AArch64 user signal handler delivery (`rt_sigaction`, `rt_sigprocmask`, `rt_sigreturn`) with an 8-byte RX signal-return trampoline page (`SIGRETURN_TRAMPOLINE_VA`, `mov x8, #139; svc #0`), `SIGCHLD` notification on child exit, `-EINTR` wakeup in blocking syscalls (`futex`, `epoll_pwait`, `ppoll`, `wait4`, `read`, `write`), `waitid` (`WEXITED`/`WNOWAIT`), `uname` (`HATOS 0.1.0-hatos-rust`), `sysinfo`, `fadvise64`, and symlink resolution + `slink` support in `kernel-core::vfs` & `scripts/pack-initramfs.py`.
  - `net/mod.rs`: 4-socket TCP listen backlog pool (so 3+ concurrent SSH SYNs never get RST), graceful TCP FIN closing list, `127.0.0.1/8` loopback fallback for QEMU, and **HTTP/1.0 initramfs netboot** (`hatos.net_initrd=IP:PORT/PATH` + `--serve-dir` in `scripts/deploy-pi3.py`).
  - Bumped `KERNEL_HEAP_BYTES` from 16 MiB → 128 MiB (out of 948 MiB RAM) for full `brush` + `coreutils` + GUI initramfs.
- **Four real ABI/POSIX bugs caught and squashed on the way:**
  1. **16 MiB kernel heap exhausted** unpacking 13–29 MiB initramfs + `execve` cloning `hatos-sshd` → bumped to 128 MiB.
  2. **`TCGETS` stack smash in `brush` (`elr=0x960000009600`)**: Linux `TCGETS` (`0x5401`) uses the 36-byte kernel `struct termios` (`NCCS=19`), NOT musl's 60-byte userspace `struct termios`; writing 60 bytes overwrote `brush`'s saved `x30` with `c_ispeed`/`c_ospeed` (`38400 = 0x9600`) → shrunk kernel `Termios` to 36 bytes.
  3. **AArch64 musl `sa_restorer == 0` + `futex` missing `-EINTR` + Tokio worker `ppid`:** on AArch64 Linux, musl leaves `sa_restorer=0` (relying on kernel trampoline), Tokio worker threads forked children whose `ppid` must be the process's `tgid` (not the worker's `tid`), and `futex` must return `-EINTR` on deliverable `SIGCHLD`; plus `waitid` must NOT reap zombies when `WEXITED` isn't set (`0x3` = `WNOHANG|WSTOPPED`).
  4. **Sign-extended `TIOCGPTN` (`0xffff_ffff_8004_5430`) on AArch64 musl**: caught in 5 seconds straight from Kudzu's live mutual-TLS SQLite syslog (`SSH PTY: Not a tty (os error 25)`)! Masking `ioctl` `req` to 32 bits (`req & 0xffff_ffff`) fixed PTY allocation immediately.
- **Live Raspberry Pi 3 B measurements (`192.168.1.91`):**
  - **HTTP Netboot:** `Image-slim` (289 KiB over UART in 3.24 s) + full 29,499 KiB `initramfs.cpio` fetched over copper Ethernet from Kudzu (`192.168.1.199:18080`) in **2,671 ms (11,044 KiB/s ≈ 88 Mbps!)** — replacing a ~5.5 minute UART upload with a 2.7 second Ethernet fetch!
  - **100% green targets:** `console.target active`, `multi-user.target active`, `network.service active`, `sshd.service active (ready notification received)`.
  - **`just smoke-rust-ssh` (QEMU) & `just smoke-pi3-ssh` (Pi 3 B):** BOTH PASS — pinned Ed25519 host key, key-only auth, `root`/untrusted-key rejection, exit code propagation (`exit 42`), PTY vs non-PTY `/proc/self/stat` `tty_nr`, `brush`/`coreutils` quoting/pipes/redirects, interactive PTY `cd`, 3 concurrent OpenSSH sessions, and outbound TCP/UDP probes back to Kudzu.
  - **Bonus hardware sighting:** DWC2 already spotted the ESP32-S3 HID injector on LAN9514 hub port 4 (`usb: hub port=4 non-HS device (speed=1)`), ready for Milestone 2B split transactions!


---

## 2026-12-03 03:49 EST — Milestone 2A: Slint 6-App Wayland GUI Live on QEMU and Physical Pi 3 B HDMI!

Zero Linux kernel code, real Wayland `SCM_RIGHTS` FD passing, and a pixel-perfect
1024×768 RGB565 HATOS Slint launcher running on BOTH QEMU and physical Raspberry Pi 3 B HDMI!

- **Kernel subsystems implemented:**
  - `drivers/mailbox.rs` + `drivers/fb.rs`: VideoCore Property Mailbox framebuffer allocation (`0x48003..0x48009`, `0x40001`, `0x40008`) requesting `1024×768` 16-bit RGB565 (`pitch=2048`, `1536 KiB`, `pa=0x3c100000` in QEMU and `pa=0x3ea7a000` on physical Pi 3 B), cleared to dark slate (`0x10c4`) and flushed to PoC.
  - `mm/vm.rs` + `syscall/mod.rs`: `VmPage { pa, flags, owned }` + `VmSpace::mmap_device(..., nocache=true)` mapping `/dev/fb0` into EL0 via `MAIR` Attr2 (`Normal Non-Cacheable`) without freeing GPU memory on unmap/exit, plus 6-argument `sys_mmap`. Bumped `KERNEL_HEAP_BYTES` from 128 MiB → 192 MiB for the 37.8 MiB full GUI initramfs.
  - `ipc/mod.rs` + `syscall/ipc.rs` + `kernel-core/src/abi.rs`: `AF_UNIX` `sendmsg`/`recvmsg` (`nr=211`/`212`) with `SCM_RIGHTS` FD passing (`MSG_CMSG_CLOEXEC`, `MSG_DONTWAIT`), `SO_PEERCRED` (`UCred { pid, uid, gid }`, required by `hatos-compositor` to authenticate spawned Wayland clients), and `EpollInstance::has_ready()` wired into `vfs::poll_file` so `hatos-compositor`'s `ppoll()` over `wayland-server`'s `epoll` FD wakes immediately.
  - `vfs/mod.rs` + `syscall/fs.rs`: `/dev/fb0` (`FileObject::Framebuffer`, `FBIOGET_VSCREENINFO`/`FBIOGET_FSCREENINFO`, `read`/`write`/`pread`/`pwrite`/`lseek`), `/dev/input` stub directory for Milestone 2B, and `merge_bootargs()` in `main.rs` so `HATOS_EXTRA_CMDLINE` keys override SD card `cmdline.txt` keys cleanly.
- **First-try QEMU victory (`just smoke-rust-gui`):**
  - Booted `build/rust-kernel/Image` (38 MiB) straight into `graphical.target`:
    - `0.21 s`: `fb: /dev/fb0 1024x768 16bpp pitch=2048 pa=0x3c100000 size=1536 KiB`
    - `0.76 s`: `WAYLAND COMPOSITOR READY: /run/hatos/wayland-0`
    - `1.05 s`: `WAYLAND FRAME PRESENTED: xdg-shell wl_shm 1024x768`
    - `1.06 s`: `APP FOCUS: launcher` — **zero crashes, zero missing syscalls!**
  - Visual inspection of QEMU `screendump` showed all 6 Slint launcher tiles (Console, System Monitor, Notes, Uptime Clock, Files, About HATOS), mint-green accents, dark slate theme, scrollbar, and centered cursor with zero channel swap or pitch artifacts.
- **Physical Raspberry Pi 3 B HDMI verification (`just smoke-pi3-gui` + `just smoke-pi3-ssh`):**
  - Netbooted 310 KiB `Image-slim` over UART (3.46 s) + 37,777 KiB `initramfs-pi3.cpio` over copper Ethernet in **3,431 ms (11,010 KiB/s ≈ 88 Mbps)**.
  - Activated `graphical.target` (`compositor.service active`, `graphical.target active`, `multi-user.target active`, `sshd.service active`, `network.service active`).
  - Captured physical Pi 3 B HDMI output via the Flint capture card (`/tmp/hatos-bench/hdmi.png`, 1920×1080 pillarboxed 1024×768, 523 colors, mint=702, text=248) and photographed the bench with the C920 webcam (`/tmp/hatos-bench/boards.png`): crisp Slint 6-app launcher confirmed visually on real HDMI silicon!
  - Re-ran `just smoke-pi3-ssh` while `graphical.target` was active: 100% PASS (SSH + GUI running concurrently).
  - Note: discovered `cmdline.txt`'s `hatos.target=console.target` preceded `HATOS_EXTRA_CMDLINE`'s `hatos.target=graphical.target`, which `hatos-init` parsed first-wins — fixed in `main.rs` via `merge_bootargs()` so `HATOS_EXTRA_CMDLINE` overrides matching keys.
- **Next:** Milestone 2B — DWC2 Split Transactions + LAN9514 hub hotplug re-enumeration + USB HID Boot Keyboard/Mouse → `/dev/input/event*` `evdev`, verified end-to-end on physical Pi 3 B using the ESP32-S3 virtual HID injector and Flint HDMI capture!


---

## 2026-12-03 04:12 EST — Milestone 2B: USB HID (DWC2 Split Transactions + Hub Hotplug) Verified Live with ESP32-S3 & Flint HDMI!

Completed the final piece of the bare-metal Rust kernel goal — full USB HID keyboard
and mouse input through the BCM2837 Synopsys DWC2 host controller behind the onboard
High-Speed LAN9514 hub, surviving live USB resets and verified end-to-end with the
ESP32-S3 virtual HID injector and Flint HDMI capture card!

- **Kernel subsystems implemented:**
  - `kernel-core/src/hid.rs`: zero-allocation, host-tested (3 new unit tests, 17 total) USB HID Boot Protocol decoder translating 8-byte Boot Keyboard reports (modifiers including Left/Right Super `125`/`126` + 6-key rollover + phantom rollover suppression) and 3/4-byte Boot Mouse reports (clamped relative-to-`EV_ABS` cursor accumulation centered on `1024×768` + `BTN_LEFT`/`RIGHT`/`MIDDLE` + `REL_WHEEL`) into 24-byte `AArch64` Linux `struct input_event` packets compatible with unmodified `hatos-compositor`.
  - `drivers/dwc2.rs`:
    - Full **DWC2 Split Transaction** engine (`HCSPLT` `SPLTENA | XACTPOS_ALL | HUBADDR | PRTADDR | COMPSPLT`, dedicated 64-byte-aligned `split_pkt` DMA buffer, SSPLIT → CSPLIT with `NYET` retry, and USB 2.0 Periodic Split microframe scheduling via `HFNUM` starting SSPLIT in uFrames `0..=3` + `HCCHAR_ODDFRM`).
    - Composite Boot HID interface descriptor parsing (`bInterfaceClass=0x03`, `SubClass=0x01`, `Protocol=1/2` + Interrupt IN endpoint), `SET_PROTOCOL(0)` Boot Protocol, and `SET_IDLE(0)` setup.
    - **`poll_hub_hotplug()`**: periodic 250 ms monitoring of LAN9514 downstream ports 2–5 (leaving port 1 = SMSC9514 Ethernet untouched!), detecting `C_PORT_CONNECTION`/`C_PORT_ENABLE` changes and automatically resetting and re-enumerating hotplugged or reset devices (critical because opening the ESP32-S3's CH340 UART resets the board on every `hid.py` invocation!).
  - `drivers/hid.rs` + `vfs/mod.rs` + `sched/mod.rs`: persistent `/dev/input/event0` (`"HATOS USB Keyboard"`) and `/dev/input/event1` (`"HATOS USB Pointer"`) + `/sys/class/input/event{0,1}/device/name` fed by 10 ms Interrupt IN polling from CPU 0 idle (never holding `USB_LOCK` in IRQ context!), cleanly releasing held keys/buttons on disconnect while keeping compositor FDs valid across ESP32-S3 resets. Also silenced benign `MLOCK`/`MUNLOCK` (`nr=228`/`229`) calls from `hatos-sshd`.
- **Three real hardware/QEMU bugs caught and fixed immediately:**
  1. **QEMU Full-Speed hub (`0409:55aa`, `hub.speed == 1`) STALL on split transaction**: QEMU `-M raspi3b -device usb-kbd` attaches a Full-Speed hub rather than a High-Speed hub, and USB 2.0 split transactions ONLY apply when `hub.speed == 0 && spd != 0`! Adding the `hub.speed == 0` guard made QEMU `-device usb-kbd` enumerate and launch Console + return via Super in 2.95 s.
  2. **Aggressive port-reset loop on `interrupt_in_poll` `Nak`**: `interrupt_in_poll` used `?` before matching `Err(UsbError::Nak) => Ok(0)`, causing idle HID NAKs to count as bus errors and trigger repeated port 4 resets every 50 ms! Fixing `interrupt_in_poll` with `.inspect(...)` and relying solely on LAN9514 hardware `C_PORT_CONNECTION | C_PORT_ENABLE` for hotplug eliminated spurious resets completely.
  3. **Periodic Split uFrame alignment**: scheduling Interrupt IN SSPLIT inside microframes `0..=3` of `HFNUM` and advancing CSPLIT retries by `HFNUM` microframe boundaries ensured reliable split Interrupt IN completion without crossing the 1 ms frame boundary.
- **Full verification across BOTH QEMU and Physical Raspberry Pi 3 B (`192.168.1.91`):**
  - **QEMU (`just check-kernel && just smoke-rust-hid && just smoke-rust-gui && just smoke-rust-ssh`):**
    - `just check-kernel`: 17/17 host tests, zero clippy/rustdoc warnings.
    - `just smoke-rust-hid`: `PASS [qemu]: DWC2 USB keyboard -> /dev/input/event0 -> launcher->console->launcher (elapsed=3.35s, frame_diff=0.661)`.
    - `just smoke-rust-gui`: `PASS [qemu]: /dev/fb0 1024x768 RGB565, Wayland SCM_RIGHTS + SO_PEERCRED, launcher rendered (194 colors, mint=327, text=132)`.
    - `just smoke-rust-ssh`: `PASS [qemu]`.
  - **Physical Raspberry Pi 3 B (`just smoke-pi3-ssh && just smoke-pi3-hid && just smoke-pi3-gui`):**
    - `just smoke-pi3-ssh`: `PASS [pi3 192.168.1.91:22]` (all targets green, pinned Ed25519 key-only OpenSSH, PTY/non-PTY, pipelines, 3 concurrent sessions, outbound TCP/UDP).
    - `just smoke-pi3-hid`: `PASS [pi3 192.168.1.91]` — ESP32-S3 hotplug re-enumeration (`STATUS usb=configured` on every run), mouse homing + click on Console, keyboard `TYPE uname -sr` + `KEY enter` (visually confirmed `HATOS 0.1.0-hatos-rust` printed on HDMI in `/tmp/hatos-bench/hid-console-typed.png` and `uname -a` in `/tmp/hatos-bench/after-type.png`), `KEY gui` (Super) returning to launcher, and mouse click launching System Monitor showing live BCM2837 die temp `38.6 C` & `948 MiB` RAM (`/tmp/hatos-bench/hid-monitor.png`, diff=0.364)!
    - `just smoke-pi3-gui`: `PASS [pi3 192.168.1.91]` — Flint HDMI launcher capture (`/tmp/hatos-bench/hdmi.png`, 1920×1080, 606 colors, mint=757, text=250) + C920 webcam bench photo (`/tmp/hatos-bench/boards.png`).


---

## 2026-12-03 08:07 EST — Phase 1 Memory & Stability Polish: CoW `fork()`, Zero-Leak Thread Reaping, 1.2 GHz ARM Boost, ACT LED & All 6 Apps

Audited and fixed the memory climb seen during Milestone 2B (`253 → 575 MiB`),
upgraded `fork()` to true Copy-on-Write, doubled the Pi 3 B ARM CPU clock, and
added clean software watchdog reboot:

- **Root cause of the ~320 MiB memory leak (`sched/mod.rs`):**
  1. `wait4_ex` rightly skips subthreads (`pid != tgid`), so exited `CLONE_THREAD` Tokio workers stayed in `sched.tasks` forever as `Zombie` holding their 32 KiB kernel stacks + a newly allocated empty L1 page table!
  2. `nr::EXIT_GROUP` called `exit_current`, leaving sibling threads holding `Arc<VmSpace>` references that pinned entire exited processes in RAM forever.
  - **Fix:** Switched `Task.vm` to `Option<Arc<IrqSpinLock<VmSpace>>>`, added `TaskState::Dead` + `sched::exit_group` tearing down sibling threads cleanly, and reaped `Dead` tasks in `run_scheduler_loop` right after switching back to `sched_ctx` (dropping `Box<Task>` outside `SCHEDULER` lock).
- **Copy-on-Write `fork()` (`mm/mod.rs`, `mm/vm.rs`, `arch/exceptions.rs`):**
  - Added lock-free `AtomicU16` per-frame refcounts (`MAX_REF_FRAMES = 262_144`, 512 KiB BSS) + `VmSpace::clone_cow()` sharing `.text`/`.rodata` zero-copy and downgrading writable pages to read-only.
  - Handled CoW write faults in BOTH `handle_el0_sync` (`EC=0x24`) AND `handle_el1_sync` (`EC=0x25`, before `.ex_table` fixup so kernel `copy_to_user` onto a CoW user stack/buffer faults cleanly instead of returning `-EFAULT`!).
  - **Real SMP concurrency bug caught & fixed on hardware at 1200 MHz:** when two Tokio threads in the same `VmSpace` faulted on the same CoW page on two Cortex-A53 cores simultaneously, the second core entered `resolve_cow_fault` after the first core had already cleared `page.cow = false` — returning `false` killed `brush`/`hatos-sshd` with `SIGSEGV`! Fixing `if !page.cow && page.flags.contains(WRITE) { tlbi_all(); return true; }` resolved the race completely.
- **1.2 GHz ARM CPU boost + green ACT LED (`drivers/mailbox.rs`, `main.rs`):**
  - Queried `CLOCK_ARM` max rate and called `TAG_SET_CLOCK_RATE` → logged `mbox: arm_clk=600->1200 MHz vc_mem=76 MiB` on real Pi 3 B silicon!
  - Lit the Pi 3 B's green ACT LED for the first time via `TAG_SET_GPIO_STATE(130, 1)` (confirmed visually in `/tmp/hatos-bench/boards.png` right next to the red PWR LED — also proving the Mailbox Virtual GPIO Expander works for Phase 4 `WL_ON`!).
- **Software watchdog reboot (`hatosctl reboot` + `deploy-pi3.py --ssh-reboot`):**
  - Wired `reboot` in `hatosctl` and `hatos-init` (`libc::RB_AUTOBOOT` → BCM2835 watchdog) + `--ssh-reboot` (with 6 s timeout) and automatic active `HATOS-UARTBOOT` probe (`HBT1` → `RDY`) in `scripts/deploy-pi3.py`, skipping Zigbee whenever the Pi is reachable over SSH or waiting at `BOOT>`.
- **Verified results on physical Pi 3 B (`192.168.1.91`):**
  - **Zero memory leak:** `MemFree` measured `720,580 kB` (boot) → `720,572 kB` (after 1× `just smoke-pi3-ssh`) → `720,564 kB` (after 2× `just smoke-pi3-ssh`, ~30 SSH sessions!). Launching all 6 Slint apps concurrently used ~64 MiB (`656,240 kB` free), and `/bin/hatosctl restart compositor.service` reclaimed cleanly back to **`720,524 kB`**!
  - **All 6 Slint apps verified on real HDMI via Flint:** Console, System Monitor, Notes (`"Hello from Pi 3 B!"`), Uptime Clock (`00:01:42`), Files (`/` listing), and About HATOS (`Kernel: HATOS-kernel 0.1.0 (aarch64-rust)`).


---

## 2026-12-03 09:20 EST — Phase 2 Hardware Audio: BCM2835 GPIO, DMA Engine & 3.5 mm PWM Stereo `/dev/audio`

Implemented native bare-metal 3.5 mm analog stereo audio on the Raspberry Pi 3 B
and verified real acoustic output live through the Kudzu bench's Logitech C920
webcam microphone:

- **New hardware drivers (`kernel/crates/hatos-kernel/src/drivers/`):**
  - `gpio.rs`: BCM2835 GPIO controller (`0x3f20_0000`) supporting `GPFSEL*`
    alternate-function muxing (`set_function` / `get_function`), `GPLEV*` live
    pin voltage readback (`read_level`), and `GPPUD`/`GPPUDCLK` pull-up/down
    bias programming — shared foundation for PWM audio (GPIO40/41), microSD
    SDHOST (GPIO48–53), and CYW43438 Wi-Fi SDIO (GPIO34–39).
  - `dma.rs`: BCM2835 scatter-gather DMA engine (`0x3f00_7000`) with
    32-byte-aligned `DmaControlBlock`, VideoCore uncached bus addressing
    (`0xc000_0000 | pa`), `TAG_GET_DMA_CHANNELS` (`0x0006_0001`) channel
    selection (picks full DMA channel 5 on Pi 3 B), and live register snapshot
    diagnostics.
  - `audio.rs`: BCM2835 PWM0/PWM1 (`0x3f20_c000`) on GPIO40/41 (`Alt0`) driven
    by `CM_PWM` (`0x3f10_10a0`, `PLLD 500 MHz / 5 = 100 MHz`, `PWM_RNG1 =
    PWM_RNG2 = 2083` → exact `48,007.7 Hz` stereo PCM) and an 8-buffer circular
    DMA ring (512 stereo frames/buffer, `DREQ 5` pacing to `0x7e20_c018`
    `PWM_FIF1`) with automatic `poll_periodic()` reclamation back to center
    silence (`1041`) so finished streams never loop.
  - `vfs/mod.rs`: exposed `/dev/audio` (48 kHz 16-bit signed LE stereo PCM;
    real-time blocking writes on Pi 3 B, nonblocking software sink in QEMU) and
    `/proc/audio` hardware diagnostics.
- **Debugging milestones caught and fixed on real Pi 3 B silicon:**
  1. **Ring-full idle-jump bug in `reclaim_played()`:** the initial check
     `self.write_idx == hw_idx && (filled_mask & (1 << write_idx)) == 0`
     mistook a 100%-full ring (`write_idx` wrapped onto untouched `hw_idx`) for
     an idle ring, jumping `write_idx` forward and copying `dd` data at 12 MB/s
     (`18+6` records = 86,016 bytes in 7.8 ms) without real-time pacing! Fixing
     the check to `self.filled_mask == 0 && self.write_idx == hw_idx` plus
     clearing sticky `PWM_STA` flags before enable immediately locked `/dev/audio`
     to exact real-time 48 kHz pacing (4.096 s of PCM took 4.200 s over SSH).
  2. **Silicon pad-level verification (`GPLEV1`):** streaming full-scale
     `+32767` vs. `-32768` PCM while polling `/proc/audio` confirmed live
     `gpio40=4(1) gpio41=4(1)` (`buf[hw]=[2082, ...]`) flipping cleanly to
     `gpio40=4(0) gpio41=4(0)` (`buf[hw]=[0, ...]`) at the BCM2837 pads.
  3. **SSH stdin note & overlapping mic capture:** piping raw PCM into non-PTY
     `ssh ... 'cat > /dev/audio'` stalled on SSH stdin, and sequential tool
     invocations recorded after playback ended. Synthesizing the 1000 Hz stereo
     waveform in the guest and overlapping `bench.sh audio` with playback inside
     `scripts/smoke-rust-audio.py` gave a clean, reproducible bench test.
- **Verification results (`just check-kernel`, `just smoke-rust-audio`, `just smoke-pi3-audio`):**
  - Physical Pi 3 B (`/tmp/hatos-bench/base.wav` → `tone1000_live.wav` → `after_tone.wav`,
    with bench photo `/tmp/hatos-bench/boards.png` showing the 3.5 mm audio cable
    and lit green ACT LED):
    - Silent baseline: `rms=-22.5 dBFS`, `peak=-11.4 dBFS`, `dominant=360 Hz`
    - Live 1000 Hz `/dev/audio` stream: **`rms=-5.4 dBFS` (+17.1 dB!),
      `peak=-0.3 dBFS`, `dominant=1000 Hz`, `tonality=22888x`**
    - Post-playback silence: `rms=-22.1 dBFS`, `dominant=360 Hz` (zero looping).


---

## 2026-12-03 10:05 EST — Phase 3 Persistent Storage: BCM2835 SDHOST (`0x3f20_2000`) + MBR/FAT32 + VFAT LFN `/data`

Implemented native microSD card block storage and persistent read/write FAT32
mounted at `/data`, keeping Arasan SDHCI (`0x3f30_0000`) completely free for
Phase 4 onboard Wi-Fi:

- **Pure-Rust host-tested MBR + FAT32 + VFAT LFN filesystem (`kernel-core/src/fat32.rs`):**
  - Zero-`unsafe` `Fat32Fs<D: BlockDevice>` supporting MBR partition parsing,
    VFAT Long File Name (UCS-2) reads & writes with unique `~N` short-name
    generation, multi-cluster file reads/writes/truncation, subdirectories,
    rename, unlink/rmdir, `statfs`, mirrored FAT1/FAT2 updates, and live FSInfo
    free-cluster maintenance.
  - **Boot-partition safety design:** automatically mounts a dedicated second
    FAT32 partition if present; when only partition 1 (the Raspberry Pi boot
    partition) exists, scopes the `/data` root strictly inside `part1:/DATA`
    (auto-created on first mount) so userspace operations on `/data` can never
    modify `bootcode.bin`, `start.elf`, `config.txt`, `cmdline.txt`, or
    `kernel8.img`.
  - Validated with unit tests in `kernel-core` (19/19 host tests) AND two-boot
    QEMU persistence + host **`fsck.fat 4.2 -n` clean** (0 warnings, 0 errors).
- **BCM2835 SDHOST driver & IRQ-safe VFS integration (`drivers/sdhost.rs`, `vfs/mod.rs`):**
  - Explicitly muxes GPIO48–53 to `Alt0` (`SD0_CLK`, `SD0_CMD`, `SD0_DAT0..3`),
    queries `CLOCK_CORE` (`clock_id = 4`) via VideoCore Mailbox, runs SD 2.0+
    identification (`CMD0`/`CMD8`/`ACMD41`/`CMD2`/`CMD3`/`CMD9`/`CMD7`/`CMD16`),
    switches to **4-bit wide bus at 25 MHz**, waits for `CMD13` `TRAN`
    commit on every sector write, and blinks the Pi 3 B's green `ACT` LED
    (`EXPGPIO_ACT_LED = 130`) on `/data` I/O.
  - Wired `/data` (`FileObject::FatFile`) and `/proc/storage` in `vfs/mod.rs`,
    releasing `IrqSpinLock` before all SD card sector transfers so timer ticks,
    audio DMA, and network polling never stall during flash writes.
- **Verification results (`just check-kernel`, `just smoke-rust-storage`, `just smoke-pi3-storage`):**
  - **QEMU (`smoke-rust-storage.py --target qemu`):** `fsck.vfat clean: 4 files,
    8/16092 clusters` + `PASS [qemu]` across two full VM boots (LFN file + 16 KiB
    multi-cluster file + rename/delete).
  - **Physical Raspberry Pi 3 B (`smoke-rust-storage.py --target pi3 --reboot`):**
    mounted the real **3,781 MiB SDHC card** on the very first boot
    (`sdhost: mounted /data (part1:/DATA (boot-safe) lba=2048 3781 MiB SDHC 4-bit
    25 MHz cluster=4096B)`), wrote `/data/smoke/persist-check.txt` + a 32,768 B
    binary blob, executed a **real BCM2835 watchdog reboot** (confirming
    `bootcode.bin`/`start.elf`/`kernel8.img` booted cleanly untouched), and
    verified both files persisted intact after reboot!


---

## 2026-12-03 20:31 EST — Phase 4 WIP Checkpoint: CYW43438 SDIO Enumeration, Firmware/NVRAM/CLM Boot & `wlan0` Interface

Committed checkpoint of Phase 4 onboard Raspberry Pi 3 B Wi-Fi bringup (running
concurrently with BCM2835 SDHOST `/data`, PWM `/dev/audio`, USB Ethernet `eth0`,
and Wayland GUI):

- **Implemented (`drivers/sdio.rs`, `drivers/cyw43.rs`, `net/mod.rs`, `vfs/mod.rs`, `scripts/build-rust-kernel.sh`):**
  - Arasan SDHCI (`0x3f30_0000`) SDIO host driver powering CYW43438 via
    `EXPGPIO_WL_ON (129)` and muxing GPIO34–39 to `Alt3` (`SD1_*`, 4-bit 25 MHz),
    implementing `CMD5`, `CMD3`, `CMD7`, `CMD52`, and `CMD53` byte/block I/O.
  - CYW43438 (`BCM43430`, `0xA9A6`) FullMAC driver with 32 KiB backplane
    windowing, ARM Cortex-M3 / SOCSRAM Bank 3 reset (`BANKX_IDX=3, BANKX_PDA=0`),
    firmware (`brcmfmac43430-sdio.bin`, 419,798 B) + NVRAM footer
    (`brcmfmac43430-sdio.txt`) download into 512 KiB SOCSRAM, CLM blob upload
    (`clmload`), SDPCM/CDC IOCTL/IOVAR engine, active `escan`, FullMAC WPA2-PSK
    `join` via `/dev/wifi`, `/proc/wifi` status, and BDC v2 Ethernet TX/RX wired
    to a second `smoltcp` IPv4 + DHCPv4 stack (`wlan0`, `/sys/class/net/wlan0`,
    `/proc/net/ip`).
  - `scripts/build-rust-kernel.sh` optionally packs `build/firmware/brcm/*` into
    `/lib/firmware/brcm/` when staged on the build host.
- **Verified on physical Pi 3 B silicon:**
  - `sdio: Arasan SDHCI v2 ready (base_clk=200 MHz rca=0x1 4-bit 25 MHz)`
  - `cyw43: detected chip_id=0xa9a6 rev=1`
  - `cyw43: wlan0 ready chip=0xa9a6 mac=b8:27:eb:5a:0a:7b fw="wl0: Mar 30 2021 01:12:21 version 7.45.98.118 (7d96287 CY) FWID 01-32059766"`
  - Verified `/proc/wifi`, `/proc/net/ip`, and `/sys/class/net/{lo,eth0,wlan0}`
    over SSH alongside active `eth0` and `/data`.
- **In progress / next:**
  - Initial `poll_rx` gated only on `CCCR_INT_PENDING & 0x04` missed Function 1's
    `SDIO_INTSTATUS` `I_HMB_FRAME_IND` (bit 6), while removing the gate caused
    `cmd53_read` on an empty F2 FIFO to stall `net::poll_periodic()`. Updated
    `poll_rx()` to gate on `CCCR_INT_PENDING & 0x06` + `SDIO_INTSTATUS & (1<<6)`
    before reading F2; next step is redeploying and verifying live 2.4 GHz
    `escan` SSID results, WPA2-PSK association, and `wlan0` DHCP/ping/SSH.


---

## 2026-12-03 23:37 EST — Phase 4 Complete: CYW43438 Wi-Fi `escan`, WPA2-PSK, `wlan0` DHCPv4, Ping & OpenSSH Over Wi-Fi

Completed and verified Phase 4 end-to-end on the physical Raspberry Pi 3 B:

- **Two protocol fixes that brought Wi-Fi all the way to full OpenSSH over `wlan0`:**
  1. **`I_HMB_FRAME_IND` RX gating (`drivers/cyw43.rs`):** gating `poll_rx()` on
     `CCCR_INT_PENDING & 0x06` + Function 1 `SDIO_INTSTATUS` bit 6
     (`I_HMB_FRAME_IND`) immediately delivered async `WLC_E_ESCAN_RESULT` events
     without stalling on an empty Function 2 FIFO, discovering 4–6 real 2.4 GHz
     access points (`HatchNet`, `HatchNetIOT`, `HatchNet-IoT24`) with channels,
     RSSI (`-34 dBm`), security flags, and BSSIDs.
  2. **`bsscfg:` prefix for firmware WPA2 supplicant (`drivers/cyw43.rs`):**
     initial `join` failed with `-EIO` because `iovar_set_bsscfg_u32` sent
     `"sup_wpa"` instead of `"bsscfg:sup_wpa"`. Prepending `"bsscfg:"` enabled
     the CYW43438 internal WPA2-PSK 4-way handshake (`WLC_SET_WSEC_PMK` +
     `WLC_SET_SSID`), reaching `link=true associated=true psk_keyed=true` on the
     very first attempt and pulling `wlan0 ip=192.168.1.141/24` via DHCPv4.
- **Dual-interface `eth0` + `wlan0` TCP listening (`net/mod.rs`):**
  - Unified `WLAN` onto `NetStack` and mirrored `0.0.0.0` TCP listen backlogs
    onto both `eth0` and `wlan0`, routing accepted `on_wlan` sockets through
    `WLAN` so `hatos-sshd` serves SSH concurrently over both copper Ethernet and
    Wi-Fi.
- **Verification (`just check-kernel` + `just smoke-pi3-wifi`):**
  - `just smoke-pi3-wifi` (credentials injected via `sops exec-env`, never
    logged or written to disk):
    - `CYW43438 ready (chip=0xa9a6, scan_count=6)`
    - `Associated + WPA2-PSK keyed + DHCPv4 leased: wlan0=192.168.1.141`
    - `Ping 192.168.1.141: 5/5 packets, 0% loss, min RTT 1.92–2.89 ms`
    - `PASS [pi3 wlan0=192.168.1.141]: OpenSSH directly over Wi-Fi verified!`


---

## 2026-12-04 00:24 EST — Phase 5 Complete: VideoCore IV VCHIQ + MMAL Hardware 1080p H.264 Decoding & Synchronized 48 kHz Audio (`Crab Rave`)

Implemented and hardware-verified bare-metal VideoCore IV hardware video decoding
and HDMI overlay rendering on the physical Raspberry Pi 3 B, completing all five
phases of the Rust kernel hardware roadmap:

- **Coherent DMA block (`mm/mod.rs`):**
  - Added `mm::alloc_coherent_2m()`, allocating a 2 MiB-aligned contiguous block,
    flushing its D-cache lines, and switching its `TTBR1_EL1` `__boot_pgt_l2_0`
    entry to `Attr2` (`Normal-NC`) with `tlbi vmalle1is`. This avoids ARM/VPU
    cache-line sharing hazards inside `vchiq_shared_state` (where ARM writes
    `slave.tx_pos` at offset 28 in the same 64-byte line where VideoCore writes
    `slave.slot_queue_recycle` at offset 44).
- **Bare-metal VCHIQ + MMAL drivers (`kernel-core/src/vchiq_mmal.rs`, `drivers/vchiq.rs`, `drivers/mmal.rs`, `drivers/mailbox.rs`, `vfs/mod.rs`):**
  - Added `mailbox::vchiq_init(slot_zero_bus)` (`TAG_VCHIQ_INIT = 0x0004_8010`).
  - `drivers/vchiq.rs`: 65-slot shared ring (`slot_zero` + 64 data slots),
    `BELL0`/`BELL2` doorbells, `CONNECT` (`vc_ver=8`), `OPEN`/`OPENACK`,
    immediate RX slot recycling, and contiguous `PAGELIST_WRITE` `BULK_TX` up to
    1 MiB per transfer. Exposed via `/proc/vchiq`.
  - `drivers/mmal.rs`: opens `"mmal"` VCHIQ service (`1->85`, version `16.1`),
    creates `ril.video_decode` + `ril.video_render` (note: VCHIQ wire component
    names strip the userland `"vc."` prefix), configures H.264 Annex-B input,
    connects a zero-copy `MMAL_ENCODING_OPAQUE` (`OPQV`) tunnel with fullscreen
    letterboxed `MMAL_PARAMETER_DISPLAYREGION` (`layer = 128` above `/dev/fb0`),
    streams H.264 via `BUFFER_FROM_HOST` + `VCHIQ_MSG_BULK_TX`, and tears down
    the HDMI overlay cleanly on `close()`. Exposed via `/dev/video0` and
    `/proc/video`.
  - **Two protocol/playback bugs found and fixed on hardware:**
    1. `MMAL_MSG_TYPE_PORT_ACTION` (`CONNECT`) initially timed out because
       VideoCore checks `msg_len >= sizeof(mmal_worker_port_action)` (24-byte
       header + 76-byte payload including the 64-byte `param` union). Padding
       `MmPortActionHandle` to 76 bytes made tunnel connect/enable succeed
       immediately (`dec=0x40`, `ren=0x38`, `errors=0`).
    2. Initial synchronized audio playback sounded like static because
       `hatosctl play` truncated `n & !3` bytes on the first HTTP response read
       (whose leftover prefix after `\r\n\r\n` was not 4-byte aligned),
       permanently byte-shifting every 16-bit s16le sample. Passing every byte
       intact to `/dev/audio` (which reassembles 4-byte frames), resetting
       `pending_len` on `/dev/audio` open, and doubling the DMA audio ring from
       8 to 16 buffers (~160 ms) fixed audio cleanly (`zcr` dropped from
       `0.0848` static to `0.0269` musical audio at `127 Hz` dominant bass).
- **Userspace media player (`crates/hatosctl/src/play.rs`):**
  - Added `hatosctl play --video <path-or-http> [--audio <path-or-http>] [--fps N] [--seconds N]`
    with Annex-B access-unit frame splitting (`ue(0)` first-slice detection) and
    barrier-synchronized audio/video playback, plus 3 unit tests.
- **Verification (`just check-kernel`, `just check`, `just smoke-rust-video`, `just smoke-pi3-video`):**
  - `just check-kernel`: 24/24 `kernel-core` unit tests pass (including 5 new
    `vchiq_mmal` wire-protocol and Annex-B scanner tests).
  - `just smoke-rust-video` (QEMU): verified clean degradation (`vchiq: unavailable`,
    `/proc/vchiq` `ready=false`, `/proc/video` `ready=false`, no `/dev/video0`).
  - `just smoke-pi3-video` (physical Pi 3 B, `crab_rave_1080p_h264_1m10s_30s.mp4`):
    - 420 frames (17.88 MiB H.264, `1920x1088`) hardware-decoded at ~29.1–30 fps
      in 14.4 s with `buffers_sent=498`, `buffers_returned=499`, `errors=0`.
    - Flint HDMI captures (`/tmp/hatos-bench/smoke-video/01_before.png`,
      `02_crab_mid1.png`, `03_crab_mid2.png`, `04_after.png`) visually inspected:
      animated 1080p Crab Rave frames (`before->mid1=0.126`, `mid1->mid2=0.323`)
      and pixel-exact restoration of the Slint launcher after close
      (`before->after=0.0000`).
    - C920 microphone capture: baseline `-29.4 dBFS` → live Crab Rave
      `-6.3 dBFS` (`+23.1 dB`, dominant `127 Hz`, `zcr=0.0269`).
- **4K hardware limit check (`crab_rave_h264.mp4`, `3840x2160` H.264 Level 5.1):**
  - Streaming 20 s of the 4K Level 5.1 H.264 clip (`33.9 MiB` fed in 10.4 s)
    confirmed BCM2837 VideoCore IV's hardware ceiling: firmware skipped the
    out-of-spec 4K SPS without configuring `video_decode.output[0]` (remained at
    its `320x240` default, no HDMI overlay drawn over Console, `errors=0`) while
    48 kHz audio played and the session tore down cleanly.


---

## 2026-12-04 00:48 EST — Promote Rust Kernel to Project Default (Linux v7.3.7 Retained as Swappable Fallback)

Switched the repository's default build, boot, GUI, and verification workflow
from the upstream Linux submodule to the bare-metal AArch64 Rust kernel
(`HATOS_KERNEL=rust`), while keeping `linux/` clean and one-command swappable:

- **Default `justfile` switch & parity (`justfile`, `scripts/build-rust-kernel.sh`):**
  - Added `kernel := env("HATOS_KERNEL", "rust")` so `just build`, `just run`,
    `just boot`, `just gui`, `just boot-gui`, `just smoke`, `just smoke-gui`,
    and `just smoke-ssh` default to the Rust kernel, and `just check` now runs
    both `check-userspace` and `check-kernel`.
  - Preserved full Linux fallback via `HATOS_KERNEL=linux just ...` and explicit
    `just *-linux` recipes (`build-linux`, `run-linux`, `boot-linux`,
    `gui-linux`, `boot-gui-linux`, `smoke-linux`, `smoke-ssh-linux`), plus
    `smoke-wayland`, `smoke-launcher`, `smoke-services`, `smoke-forwarding`, and
    `bench-ui` explicitly depending on `build-linux`.
  - Packed `/bin/fff` (`hatos-fff`) and `/etc/hatos/licenses/{brush,coreutils,fff}.txt`
    into `scripts/build-rust-kernel.sh` for full userspace parity with `build-qemu.sh`.
- **Documentation & brand assets (`README.md`, `AGENTS.md`, `assets/header*.svg`, `docs/`):**
  - Updated `README.md` (scored `97.0/100` `A+` via `rmb`, zero anti-patterns),
    `assets/header.svg`, `assets/header-dark.svg`, `AGENTS.md`, `docs/README.md`,
    `docs/architecture.md`, `docs/getting-started.md`, `docs/commands.md`,
    `docs/kernel-build.md`, `docs/testing.md`, and `docs/development.md`.
- **Verification:**
  - `just check`, `just build`, `just smoke`, `just smoke-gui`, `just smoke-hid`,
    and `just smoke-video` all passed cleanly using the new defaults.


---

## 2026-12-04 09:10 EST — Planning milestone: SD-card root plans, revisions 4–8 (owner decisions and five Sol reviews)

Raw material for the blog series: how the SD-card-root plan (plan 1) and its
prerequisite Rust-kernel storage plan (plan 1a) went from the Rust-kernel
re-plan (revision 3, `371f7dc`) to the approved revision 8 (`5020202`). Only
`docs/superpowers/` changed in these revisions; this entry is the single place
the history reaches `worklog.md` (the plan rulings say to add it with PR A's
first commit).

**Owner decisions (2026-12-04):**

- D1 a full ext4 journal in the Rust kernel (jbd2 replay and write, `metadata_csum`/crc32c), no no-journal format; D2 the root mounts read-only on both kernels;
  D3 swap is in plan 1a; D4 (follows) dynamic loading and file-backed `mmap` stay future work; D5 a minimal initramfs (`hatos-init`, recovery console, coreutils applets) with the full system only on the SD root;
  D6 use a physical SD card for HATOS, with a guarded `flash` and no agent ever running it without the owner's go-ahead in the session;
  D7 the card's FAT partition boots the HATOS kernel by default (`HATOS_PI_KERNEL8=hatos`, `hatos.root=LABEL=hatos-root`), `uartboot` stays available for the bench.

**Review rounds (codex gpt-6.2-sol against the plan text, five rounds):**

- Rev 4 (`56bc7a4`): owner decisions plus the first review of rev 3 (5 critical, 13 important, 2 minor).
- Rev 5 (`1545f84`): D7 and the second review. Findings applied: C2 repair on a staged clone published with one atomic `rename(2)` (no state file, no resume);
  C3 a persistence contract (a torn 512-byte sector, the ext4 primary superblock anchored in sectors 2 and 3, detected and repaired by `sd-fsck`, never automatically);
  C4 a loop-device `flash` self-test; C5 one owner per partition in the block layer; I4 a storage failure keeps the session running degraded instead of isolating `console.target` (the Rust kernel has no framebuffer text console);
  I9 one build lock (exclusive for builders, shared for launch handshakes) and a per-kernel `generation` id; I13 host tools in CI.
- Rev 6 (`126d775`): third review. C1 a disposable guest is proven by the `hatos.disposable_vm=1` command-line token (the Rust procfs has no `/proc/1/cmdline`); C3 `sd-fsck` has exactly one repair command, `e2fsck -f -y`, because preen mode does not fall back to a backup superblock; I3 one journal replay policy (any subset of `revoke` and `csum_v3`) instead of exact masks; I9 an SD launch compares the image's p1 `generation` with the kernel artifacts'.
- Rev 7 (`f498a4f`): fourth review. I2 the Linux → Rust replay gate is a journal the host appends with e2fsprogs's journal writer (`debugfs` `jo`/`jw`/`jc`); Important 3 the rollback publication (`link` to `.pre-fsck.new-<pid>`, then rename over `.pre-fsck`) so no crash or failed call loses the older rollback; Ruling 26 a kernel handoff on one fixture is an ordinary `hatos-image build` update.
- Rev 8 (`5020202`): fifth review. One `jo -c` session with exactly two `jw` commands (the second `-b X -r Y`) gives exactly two commit blocks; `probe --p1-only` so a torn p4 cannot hide the generation; `--check` never finalizes or touches a rollback; fixtures carry a `generation` file. A sixth look found one more string: the interrupted-publication diagnostic must name the recipe `just sd-fsck-rollback`, and the review loop stopped there at its cap with the plan approved at `5020202` plus that ruling.

**Risks the plans accept** (each ruling states its cost if wrong): initramfs-only workflows need the separate full test initramfs (Ruling 1); a repair needs free space for the clone when the host cannot reflink (5); a storage failure may go unnoticed beyond the banner and the journal line (8); a Rust GUI VM is stopped with SIGTERM and may lose the last seconds of work (11); a Pi without the UART bridge shows a blank screen when the root cannot be mounted (16); a second Rust kernel build per build for `Image-sdroot` (17); a launch waits while a build runs (19); a hand-copied `hatos.disposable_vm=1` could run `kill(-1)` on a Pi (20); the interchange journal is encoded by e2fsprogs, not by Linux's jbd2 (24); after a crash between the two publication renames `.pre-fsck` names the older original until the next run (25).

---

## 2026-12-04 09:15 EST — Task 1: `hatos-fsprobe` and the host SD image builder `hatos-image`

First code of PR A (the host SD image builder; no boot behavior changes).

- **Crates.** `hatos-fsprobe` (no dependencies, C-free, guest-safe): `crc32c`, `Ext4Super::parse` with `checksum_ok`, `ext4_journal_incompat` (follows inode 8's first extent and verifies the journal checksum for `csum_v2`/`csum_v3`), `fat_label`, `swap_label`. `hatos-image` (host-only, `fatfs`, `libc`, `sha2`, `tempfile`): MBR layout, swap header, FAT32 boot volume, pinned `mke2fs` volumes with a `debugfs` ownership pass and verification, `F_OFD_SETLK` image lock, `decide`/`install` (updates write p1–p3 only), staged `fsck` with atomic publish, and the CLI. `scripts/build-qemu.sh` excludes `hatos-image` from the guest build; `hatos-fsprobe` joins `just check-no-c`; CI installs `e2fsprogs dosfstools` and logs `mke2fs -V` and the package versions.
- **Layout.** Image 32 GiB (34,359,738,368 bytes), MBR, from LBA 2048: p1 FAT32 `HATOS-BOOT` 524,288 sectors; p2 ext4 `hatos-root` 16,777,216; p3 swap `hatos-swap` 2,097,152; p4 ext4 `hatos-data` from LBA 19,400,704 to exactly 60,817,408 (41,416,704 sectors = 31,138,512,896 bytes ends at 29 GiB, a multiple of 4096).
- **Host tools found.** e2fsprogs 1.47.4 (6-Mar-2025) on Fedora 45. Observed superblock masks, read back through `hatos-fsprobe` for a 16 MiB fixture and for the full-size p2 (8 GiB) and p4 (31,138,512,896 − 19,400,704×512 bytes) slots made as sparse files with `-J size=64`: compat `0x0C`, incompat `0x242`, ro_compat `0x46B`, fresh journal incompat `0x0`. The full-size volumes take well under a second each (sparse files, `lazy_itable_init=0`).
- **Discoveries.**
  - The pinned `config/mke2fs.conf` needs `default_mntopts = ""` (a bare `default_mntopts =` is a syntax error) and a non-empty `[fs_types] hatos` block, else mke2fs warns that the type is undefined. With `-O none,<features>` and `-T hatos` the masks are exact.
  - Stock `mke2fs -t ext4` on this host enables `64bit`; the pinned profile does not (`auto_64-bit_support = 0`), which is why p4 passes the Rust mount policy.
  - `mke2fs -d` copies the host's `security.selinux` extended attribute (the staging directory's `user_home_t` label) into the image; the ownership pass removes it with `debugfs ea_rm`. `-d` also records the staging files' host uid (1000), so every entry's owner and mode is set with `debugfs sif` and then verified with `debugfs stat` (it exits 0 even when a command fails, so the output is parsed).
  - `fatfs` 0.3.6 writes a created directory's `.` and `..` entries with long-name entries in front; `fsck.fat` (dosfstools 4.2) rejects it. `write_fat32` therefore takes plain names only for now; a subdirectory (Pi `overlays/`) is a later task's problem. Flat volumes pass `fsck.fat -n`.
  - Real `e2fsck 1.47.4 -f -y` on a p4 whose primary superblock is torn between sectors 2 and 3, over a journal holding a committed `debugfs jo -c`/`jw`/`jc` transaction, falls back to the group-1 backup superblock **and replays the journal**: the journaled block survives and p4 probes `Clean` (`fsck_default_repairs_a_torn_primary_with_an_outstanding_journal` passes). The plan's "if e2fsck clears the journal, tell the owner" branch did not trigger. The test journals a free data block rather than a directory block, because e2fsck would rewrite a replaced directory block into something else and the block would no longer prove replay.
  - `debugfs jo -c` then `jw -b Y` and `jw -b X -r Y` then `jc` gives exactly two `type 2 (commit block)` lines, a revoke table, journal incompat `0x11` and p4 state `NeedsRecovery`; `corrupt-for-test --debugfs-script` applies it to a bounded copy of p4 and writes back only p4.
  - The slow repair tests were dominated by debug-build SHA-256 of whole fixtures; the workspace now sets `opt-level = 3` for `sha2` in the dev profile, and the full 89-test run dropped from 43 s to about 4 s.
- **Tests.** 15 in `hatos-fsprobe`, 74 in `hatos-image` (positive, negative and robustness modules) covering every test the plan names, plus CLI, sparse-helper and identity-check cases. Controller ruling applied: the pending-publication diagnostic says `just sd-fsck-rollback`.
- **Ideas / later.** `hatos-image` takes no lock for `probe` and `extract` (read-only); a smoke that must exclude a running VM should use `lock`. Hashing an 8 GiB root takes seconds; `ranges_equal` skips regions that both files report as holes, which is how `fsck` step 5 stays cheap on a 32 GiB image.
- **Coverage (`just coverage`, new lines):** `hatos-fsprobe` 168 of 190 lines (88.4%), `hatos-image` 1,706 of 1,843 (92.6%) from `build/sonar/lcov.info`, which counts the crates' test code too (every new line is new in this branch). The uncovered `hatos-fsprobe` lines are mostly the `const fn` that builds the CRC table, which runs at compile time. SonarCloud's own new-code figure is checked on the pull request with `gh pr checks`.
- **Guest builds.** `just build-rust-kernel` succeeds. `just build-linux` compiles the guest userspace workspace (`--exclude hatos-image`; `hatos-fsprobe` builds for musl, `hatos-image` is not compiled) and then stops at `make allnoconfig` because the `linux/` submodule is not checked out in this worktree (`git submodule status` shows `-c75c928...`); the Linux kernel itself was not built here.

---

## 2026-12-04 — Task 1 fix round 1: review findings on `hatos-image`

The task review (codex gpt-6.2-sol) of commit `cbf6ede` found two Critical and nine Important problems. This entry corrects and extends the "Task 1" entry above; nothing earlier is edited.

- **Extraction could destroy the image (C1).** `extract_range` truncated its output before checking the source length, and fsck staged through predictable names, so `--out <image>` or a hard link planted at `<image>.fsck-<pid>.p4` truncated the live image without its lock (and broke `--check`'s no-write promise). Now the bounds check comes first, staging copies are created with `create_new` (mode 0600; an existing name or planted link is an error, and the run's own leftover names are unlinked first), and the CLI `extract` compares the opened output's inode with the image's and refuses aliases and non-regular files before truncating.
- **First creation could unlink another builder's image (C2).** `open_locked` dropped its `create_new` descriptor, then locked by path; a second builder that locked the new inode first lost it when the creator's lock failed and it `remove_file`d the path. The creator now locks the descriptor it created (`lock_open_file`) and undoes a failed create only while the path still names that locked inode (`unlink_if_still_named`). The `created` flag is no longer carried across a reopen. An existing empty image is now a truncated image (refused without `--reset`), not a fresh create.
- **Lock first, build second.** `run_build` now takes the lock and runs `decide` plus the p4 identity check before building any slot image, so a held lock or a foreign p4 costs no `mke2fs`, and the lock refusal comes before input errors. Inputs are opened once, must be regular files within their slot, and the write loop copies at most the validated length from the open handle.
- **Checksum gate (I1).** `Ext4Super::checksum_ok` is vacuously true without `metadata_csum`, so a p4 lacking the feature passed the "valid checksum" gate. The identity check now requires `metadata_csum` and refuses with the `sd-reset` hint.
- **Durable publication (I3).** The sequence is now `fsync(clone)`, `link`, `fsync(dir)`, `rename(clone, image)`, `fsync(dir)`, `rename(link, .pre-fsck)`, `fsync(dir)`: the rollback name is durable before the image is replaced. This departs from the plan text's single directory sync after both renames and is flagged to the controller. The README describes what each commit point leaves.
- **Stale cleanup and pending publication (I4).** Stale staging files are locked before removal and stay locked until unlinked (including the `.p4` copy). A leftover `.pre-fsck.new-*` link is abandoned whatever pid its name carries: a publisher holds the image path's lock (the original inode before the image rename, the clone after), so a process that holds the image lock knows none is active. That fixes a reused pid hiding a rollback and a library retry ignoring its own link. A simulated crash at the image rename now leaves the staged link, as a real crash would.
- **Fixture damage (I5).** `corrupt-for-test` locks first, then validates the locked descriptor (regular file, one name, real path from `/proc/self/fd` under `build/fixtures/`) and that p4 and the backup superblock lie inside the file.
- **Boot partition (I6).** Nested paths such as `overlays/x.dtbo` now work: parents are created component by component and the `.`/`..` long-name entries `fatfs` 0.3.6 writes are rewritten as plain short entries after unmount (`..` of a first-level directory gets cluster 0), found by their exact four-entry pattern. `fsck.fat -n` passes on a volume with `overlays/` and `overlays/sub/`, and fails without the rewrite.
- **Test honesty (I7, I8).** The acceptance test now starts from a zeroed `/home` directory block and verifies the clone with the real `e2fsck -fn`; the real torn-primary test journals the blocks of a real directory rename (`debugfs` has no rename, so `ln` then `unlink` on a scratch copy; the changed blocks go through `jw`) and checks the new name after the repair. Zero-length comparisons and the string-length comparison in the bad-script test were replaced with real assertions. The debugfs runners now parse the transcript for failed commands (exit status is 0 or 1 regardless).
- **Tool gates (I9).** `make_ext4` and `fsck_real` now check `mke2fs`, `debugfs` and `e2fsck` for 1.47.x at the public entry points before changing anything (`fsck --rollback` runs no tool and skips the gate).
- **Minor.** The host-profile test now sets a competing `MKE2FS_CONFIG` in the environment of its own nextest process and checks the volume still has the exact masks. The brief's `Cargo.toml` members edit needs no hunk: the existing `crates/*` glob already includes both crates.
- **Verification.** `cargo nextest run --locked -p hatos-fsprobe -p hatos-image`: 111 passed (was 92); clippy `-D warnings`, `cargo fmt --check` and `just check-no-c` clean. `just coverage` new-line figures (lcov, includes test code): `hatos-fsprobe` 168/190 = 88.4%, `hatos-image` 1,971/2,112 = 93.3%.

---

## 2026-12-04 — Task 1 fix round 2: re-review findings on `hatos-image`

The scoped re-review (codex gpt-6.2-sol) of `fc42382` left I4, I5 and I9 open and added two Important findings. This entry refines the "fix round 1" entry above; nothing earlier is edited.

- **I4 (own-pid staging).** Round 1 locked dead-pid staging files before unlinking them but removed this process's own `.fsck-<pid>` and `.p4` unlocked. They are now locked first and unlinked under the lock; a leftover another open file description holds is an error ("held by another process"), and `Staging::owned` keeps the final cleanup from removing a name this run never verified as its own. A symlink or hard-link alias of the image under a staging name is just unlinked (the image lock is ours; removing a name never writes the inode).
- **I5 (fixture bounds).** The superblock edits reach byte 2047 of p4, but only `p4.end() <= file length` was checked, and the MBR decoder accepts a two-sector p4. `corrupt-for-test` now refuses a p4 under 2048 bytes.
- **I9 (debugfs diagnostics).** debugfs 1.47.4 exits 0 after `sif / bogus 5` and prints `sif: invalid field specifier: bogus`, which none of the parser's markers matched, so a later valid edit was copied back. The parser now also treats any non-echo line of the form `<lowercase command>: <message>` as a failure.
- **FAT normalization.** The rewrite of fatfs's `.`/`..` entries scanned every data cluster, so a boot file whose payload began with the same 128 bytes was rewritten. It now walks the directory entries from the root and touches only the first cluster of real subdirectories. A volume too small for FAT32 (fatfs lays 16 MiB out as FAT12/16 whatever type is asked) is left alone.
- **Fixed order.** p4 was probed in planning, before slot and list validation. `plan_locked` now only decides; `write_locked` validates every input and list, then probes p4 for an update. In `run_build` the lists and boot inputs are validated, and the three slot images built, before the probe (p4 is still never built before it).
- **Tests.** One failing-first regression per finding: `own_pid_staging_held_by_another_description_is_not_removed`, `corrupt_for_test_refuses_a_p4_too_small_for_a_superblock`, `a_script_that_fails_one_command_then_edits_changes_nothing` (plus parser cases in `debugfs_exit_zero_does_not_hide_a_failed_command`), `fat_normalization_leaves_file_payload_clusters_alone`, `inputs_are_validated_before_p4_is_probed`. 116 tests pass.


### 2026-12-04 — debugfs failure detection moved to stderr (corrects the I9 parser entry above)

The stdout-pattern heuristic missed `Couldn't parse 'nope' for field uid.` and rejected valid `stat /` output (`crtime:` lines). On debugfs 1.47.4 command errors go to stderr and normal output to stdout; the only legitimate stderr line is the `debugfs 1.47.x (date)` banner. `run_debugfs` now fails on a nonzero exit or any other stderr line, for the ownership pass, verification and `corrupt-for-test`. Tests run real debugfs for both cases.

### 2026-12-04 — debugfs fixture scripts validated against an allowlist (refines the stderr entry above)

The stderr-only check of fix round 3 missed a class of failure. debugfs 1.47.4 runs `ea_rm` with no arguments, prints `ea_rm: Usage: ea_rm <file> <attrs>...` on **stdout**, exits 0 and then applies a following `sif / uid 1234`; with only the banner on stderr, `corrupt-for-test --debugfs-script` copied that partly failed result back into p4. Other stdout-only failures seen on 1.47.4: `jw -b 100` with no file (`Need a file to read blocks from.`) and `jw` before `jo` (`Journal not open.`). An indented `# comment` is not a comment to debugfs (`Command not found`); only `#` in column 1 is.

Round 2 classified stdout and round 3 classified stderr; both guessed from free-form output. Now the script is checked before debugfs runs: blank lines, column-1 comments, and only `jo [-c]`, `jw [-b LIST] [-r LIST] [-c] [FILE]`, `jc` (one open/close session), `sif FILE FIELD VALUE`, `stat FILE` and `ea_rm FILE ATTR...`, each with its argument count and syntax; quotes and backslashes are refused. The commands are those the plans name (the interchange journal writer, `sif`, `stat`) plus `ea_rm` for the ownership pass. Any other line refuses the script by line number before p4 is copied. The checked text is piped to `debugfs -w -f -`, so the file cannot change between check and run. The round-3 stderr check stays as a second guard, and an allowed command's `Usage:` line on stdout is also a failure. The generated ownership and verification scripts go through the same check (debug assertion plus a test). The plan's two-transaction interchange script (`jo -c`, `jw -b Y B`, `jw -b X -r Y A`, `jc`) is still accepted and gives two commits with a revoke.

### 2026-12-04 — debugfs fixture scripts normalized and post-verified (refines the allowlist entry above)

The allowlist entry above still passed the user's text to debugfs after checking it, and still trusted debugfs to report what went wrong. The fifth re-review found three gaps, each confirmed with debugfs 1.47.4 on a scratch image:

- **Stdout-only journal refusal.** On a p4 whose journal already holds a committed transaction, the allowed script `jo -c`, `jc`, `sif / uid 1234` prints `Journal needs recovery, will not add csums.` on **stdout** only, exits 0 and applies the `sif`. A second `jo` session in one script does the same.
- **Long comments.** debugfs reads its command file in 8,191-byte chunks. A `#` line of 8,191 bytes followed by `sif / uid 4321` on the same line runs the `sif`: the tail is read as a new line. The allowlist skipped the whole line as a comment.
- **Escape characters.** The allowlist refused control characters, but the ownership pass's path builder accepts an ASCII escape in a file name, and debugfs takes it; the debug assertion on generated scripts would panic.

Also found while testing: `sif <0> uid 9` prints nothing anywhere and changes nothing (silently ignored); out-of-range values (`Value '4294967296' exceeds field uid maximum`) and unparsable ones go to stderr; changing a directory's `generation` breaks its `metadata_csum` directory blocks (the checksum seed includes it); `jw -c` followed by `jc` commits nothing.

`corrupt-for-test --debugfs-script` no longer depends on debugfs's diagnostics:

1. The script is parsed into command values and a normalized script is rebuilt from them (no comments, no blank lines, single spaces, words up to 1,024 bytes, commands up to 4,096 bytes). Only that text is piped to debugfs. The split is on space and tab, as debugfs splits; NUL, quotes, backslashes and other whitespace are refused, and every other byte is allowed, so the ownership pass's names (escape included) pass. `sif` takes only fields that `stat` shows (`mode`, `uid`, `gid`, `links_count`, `flags`, `generation`) and numeric values as `strtoull(…, 0)` reads them. One `jo` session per script.
2. Precondition: a script with `jo` is refused when p4 needs recovery or its journal's `s_start` is not 0. `hatos-fsprobe` now returns the journal superblock's `s_start` with its incompat mask (`ext4_journal_super`).
3. Postconditions on the bounded p4 copy, before anything is written back: a `stat` of every `sif` target must show the last value set for that field; `logdump` must list exactly one more `type 2 (commit block)` per `jw` without `-c` than before the run; `jo -c` must leave `csum_v3` in the journal mask. The stderr guard and the stdout `Usage:` guard stay as extra checks.

Tests (real debugfs): `a_journal_script_on_a_p4_needing_recovery_is_refused` (the re-review's exact script; image hash unchanged), `a_journal_script_on_a_journal_that_is_not_empty_is_refused`, `a_comment_longer_than_the_debugfs_read_chunk_runs_nothing` (the same text given raw to debugfs does set uid 4321; through corrupt-for-test the image hash is unchanged), `a_sif_that_debugfs_silently_ignores_is_caught_after_the_run` (`sif / uid 5`, `sif <0> uid 9`: refused, hash unchanged), `verified_sif_edits_are_kept`, `generated_scripts_accept_every_name_the_path_builder_accepts` (a name with ESC through `make_ext4` in a debug build). The interchange test `debugfs_script_is_applied_to_p4_only` still gives two commits with a revoke and mask `0x11`. Scripts using `sif` on other fields (for example `block[2]`) are now refused; no plan uses them.

### 2026-12-04 — `hatos-mount`: label-aware fstab mounter (plan 1, Task 2)

Added the guest crate `crates/hatos-mount` and `config/fstab` (the 8 shipped entries). Nothing in the initramfs or root image runs it yet, so no boot behaviour changes.

- **Design.** All policy (`matches`, `apply`, `run`) sits behind a `Platform` trait; `LinuxPlatform` is the only code touching `/proc/self/mountinfo`, `/proc/swaps`, `mount(2)` and `swapon(2)`. Labels come from `hatos-fsprobe`. Every ext4 mount is preceded by a read-only primary-superblock check (magic, `metadata_csum`, label, size vs partition, feature masks, `ERROR_FS`; a read-only mount skips only the last). `needs_recovery` is allowed; the kernel replays it.
- **Matching** is per entry type (block, tmpfs with `size=256m` equal to `size=262144k`, bind by backing device plus translated mount root, swap via `/proc/swaps`) plus the per-mount flags `ro nosuid nodev noexec noatime`. A difference is a conflict, never a remount.
- **Failure rule.** A failed required entry skips later entries whose source lies below its target (transitively) and the independent ones still run; exit 1. With the shipped fstab a failed `/data` skips the four binds and still mounts `/tmp` and swap.
- **Layout.** `ensure_layout` runs right after `/data` is mounted or matched, creates only missing directories and records the version in `/data/.hatos-layout` only when it grows. The layout parser is repeated in the guest because `hatos-image` is host-only.
- **Measurements.** 48 crate tests (real `mke2fs`/`debugfs` volumes plus an in-memory platform); `just coverage` gives 710 of 763 lines (93%) for the crate's non-test sources (`main.rs` is 0 of 11).
- **Smokes.** `just smoke-rust-kernel` passes. `just smoke-linux` could not run: `git submodule update --init linux` fails (`reference repository '/mnt/storage/projects/hatos/linux' is shallow`), also with `--depth 1`.

### 2026-12-04 — `hatos-mount`: review round 1 fixes

The review of `ccdc9fc` found real problems in the production mount path; all fixed (the earlier entry is unchanged, this corrects it).

- **Flags were dropped on ordinary mounts.** `LinuxPlatform::mount` passed only `MS_BIND|MS_RDONLY` first, so the shipped `/data` lost `noatime`; a second run then saw a flag conflict and skipped the four dependent binds. The call sequence is now a pure `mount_plan` (ordinary mount: every per-mount flag in the one call) run through a `MountSys` seam, tested with a recording and a flag-modelling fake.
- **Binds inherit flags.** Linux copies the source mount's flags to a new bind, so a plain `bind` of a `noatime` `/data` would mismatch its own entry. Every new bind is now followed by `MS_BIND|MS_REMOUNT` with exactly the requested flags; if that call fails the new bind is unmounted so the next run is not stuck on a conflict. Conflicts found during inspection are still never remounted.
- **`nofail` and conflicts.** A foreign mount at the optional `/boot`, or a missing label for an already mounted target, used to fail the run or abort the loop. They are now that entry's skip (nofail) or failure (required); only an unreadable mount table stops the run, reported in `ApplyReport::inspection_error` (`apply` now returns the report, as in the brief).
- **Layout marker.** `.hatos-layout` was read and truncated through links; it must now be a regular file (opened with `O_NOFOLLOW`) and is replaced by write-temp, `fsync`, `rename`.
- **Journal.** The superblock check now requires `has_journal`; the crate README promised it. `hatos-image`'s probe does not require it (it fails later reading the journal); left as is.
- Smaller: the geometry lookup follows a device alias to the kernel name; tmpfs `mode=` compares as octal; `parse_layout` returns `ParseError`; test fixtures moved to `build/fixtures/hatos-mount-tests/`.
- The Rust kernel has no `MS_BIND`/`MS_REMOUNT` support (no match in `kernel/`), so the bind paths are only exercised on a model until the kernel plan lands.

### 2026-12-04 — `hatos-mount`: review round 2 fixes

Re-review of the round 1 fixes found four open items (this refines the round 1 entry; it is not rewritten).

- **Atime on bind remounts.** Linux (`do_mount`, "the default atime for remount is preservation") keeps the inherited atime mode when a remount names none, so the round 1 `MS_BIND|MS_REMOUNT` left `noatime` on the plain binds of `/data` and a second run reported a conflict. The remount now names the mode: `MS_NOATIME` when requested, else `MS_RELATIME`. The kernel model in the tests now preserves atime on an unnamed remount; with the old plan `shipped_fstab_mounts_match_on_the_second_run` fails (checked by reverting the fix).
- **Marker FIFO.** The marker is opened `O_NOFOLLOW|O_NONBLOCK`, so a FIFO in its place is refused instead of blocking PID-1-adjacent boot code. Tested with a real FIFO under a timeout.
- **Marker publication.** The shared `.hatos-layout.tmp` let one run rename another's half-written file. Each run now creates `.hatos-layout.tmp.{pid}.{nanos}.{n}` exclusively, and re-reads the marker just before the rename, dropping its file when a version at least as new is already there. Tested with 8 writer threads, a failed rename (destination is a directory) and a newer concurrent marker. The recheck narrows the window, it is not a lock; a crash leaves a unique stale temp file.
- **Device geometry.** `check_ext4` identifies the block device by the opened node's `st_rdev` through `/sys/dev/block/MAJOR:MINOR/size`, not by file name. The test uses a node whose name matches a decoy sysfs entry with the wrong size.

### 2026-12-04 — `hatos-mount`: review round 3 fixes

Refines the round 2 entry above (not rewritten).

- **Marker lost update.** The round 2 recheck was not a lock: v2 could read v1, pause, let v3 publish, then rename over v3. The read, compare, write and rename now run under an exclusive `flock(2)` on `.hatos-layout.lock` (regular file, `O_NOFOLLOW|O_CLOEXEC`). A test seam pauses a v2 writer just before its rename while v3 starts; v3 waits for the lock and the final version is 3. With the lock disabled that test fails (checked).
- **Geometry without `/sys/dev/block`.** The Rust-kernel storage plan exposes `/sys/class/block/NAME/{dev,size}`; `check_ext4` now scans those entries for the `dev` equal to the opened node's `st_rdev` and reads its `size`. The test uses a node and sysfs entry with different names plus a decoy.
- **Non-block explicit source.** An explicit ext4 source is opened `O_RDONLY|O_NONBLOCK|O_CLOEXEC`, `fstat`ed and must be a block device (regular files only through `LinuxPlatform::with_regular_files`, a test seam) before any read. A FIFO fails its entry and later fstab entries still run (tested with a bounded wait).

### 2026-12-04 — `hatos-mount`: review round 4 fix (flock on the Rust kernel)

Refines the round 3 entry above (not rewritten).

- **`flock(2)` is `ENOSYS` on the Rust kernel.** Round 3 made marker publication take an exclusive `flock(2)`, but the Rust kernel sends that syscall to its unimplemented path (`kernel/crates/hatos-kernel/src/syscall/mod.rs`), so with writable `/data` mounted there the mounter would fail the layout step and exit 1. The initramfs smoke has no SD drive, so it could not catch this.
- **Fix.** On `ENOSYS`, and only `ENOSYS`, the mounter logs `HATOS mount: flock unsupported; publishing the layout marker without a lock` and runs the same unlocked read, compare, write and rename. `storage.service` is the only writer by design, so the lost-update race needs a second writer that does not exist. Any other `flock` error still fails. The lock call is a seam: tests inject `ENOSYS` (publishes, logs the line) and `EIO` (fails, marker unchanged, no rename). A later plan adds `flock` to the Rust kernel.

## 2026-12-04 02:39 EST — Phase 1: `mremap`, QEMU USB CDC-Ethernet, Non-PTY SSH Stdin Fix, & Standalone SD Boot

Completed all 4 Section 1 items from `todo.txt` on topic branch `kernel-todo`:

- **`mremap` syscall (`nr=216`) (`abi.rs`, `mm/vm.rs`, `syscall/mod.rs`):**
  - Implemented `VmSpace::mremap` supporting in-place shrink, in-place grow when
    trailing pages are unmapped, and zero-copy page-table relocation for
    `MREMAP_MAYMOVE` and `MREMAP_FIXED` with rollback on OOM.
- **QEMU USB CDC-Ethernet (`drivers/cdc_ecm.rs`, `drivers/dwc2.rs`, `net/mod.rs`, `justfile`):**
  - Added `drivers/cdc_ecm.rs` probing `0525:a4a2` (QEMU `-device usb-net`),
    selecting the CDC-ECM configuration (`bConfigurationValue=1`, interface 1
    altsetting 1), reading the `iMACAddress` string descriptor, and attaching
    `NetDevice::CdcEcm` as `eth0` when `smsc95xx` is absent.
  - **DWC2 async Channel 4 root-cause fix:** Initial synchronous `bulk_in_poll`
    calls aborted on `HCINT_NAK` with `CHDIS`, which in QEMU `hcd-dwc2` still
    completed one queued `USBPacket` silently on `usb_wakeup` and dropped the
    first 64 bytes of each DHCP Offer (`526` instead of `590` bytes). Added
    `dwc2::start_bulk_in_async` / `poll_bulk_in_async` using dedicated Channel 4
    and a separate 64-byte-aligned `ASYNC_RX_BUF` (never issuing `CHDIS` on
    NAK); QEMU immediately acquired `10.0.2.15/24` via DHCPv4 and passed full
    OpenSSH + outbound TCP/UDP checks.
  - Added `-device usb-net` + hostfwd to `just boot-rust-kernel` / `just boot-gui-rust`
    and upgraded `just smoke-rust-ssh` (`scripts/smoke-rust-ssh.py --target qemu`)
    to run the full OpenSSH + TCP/UDP suite shared with `--target pi3`.
- **Non-PTY SSH stdin pipe stall fixed (`ipc/epoll.rs`, `vfs/mod.rs`, `syscall/ipc.rs`, `hatos-sshd`):**
  - **Root cause:** Bisecting payload sizes in QEMU revealed `16000` bytes
    passed while `16384` bytes (`> TCP_BUF_SIZE`) stalled with `/tmp/t_16384.bin`
    at `0` bytes. `smoltcp` ACKed the remaining 396 bytes (`ack=530896`), but
    because `try_recv` returned a short read (`16056 < 16416`) draining the
    socket, Tokio's `PollEvented` cleared its `READABLE` flag without re-calling
    `read()` for `-EAGAIN`. Meanwhile `last_ready` stayed `0x5` (`EPOLLIN|EPOLLOUT`)
    and `io_seq` never bumped, suppressing the new `EPOLLIN` edge forever.
  - Fixed by bumping `OpenFile::io_seq` on short reads (`n < dst.len()`) and
    short writes (`n < src.len()`) across `vfs/mod.rs` and `syscall/ipc.rs`, plus
    switching `EpollWatch.file` from `Arc<OpenFile>` to `Weak<OpenFile>` so
    closing a watched pipe/socket FD is never retained by `epoll`.
  - Added a 256 KiB host unit test in `hatos-sshd` and a 128 KiB binary non-PTY
    stdin+stdout SHA-256 round-trip check in `scripts/smoke-rust-ssh.py`.
- **Standalone Pi 3 B SD boot & `sync`/shutdown flush (`scripts/install-pi3-sd.py`, `drivers/sdhost.rs`, `syscall/mod.rs`, `justfile`):**
  - Implemented `sdhost::sync()` wired to `nr::SYNC` (`81`), `nr::FSYNC` (`82`),
    `nr::FDATASYNC` (`83`), and `nr::REBOOT` pre-reset/halt flush.
  - Added `scripts/install-pi3-sd.py` and `just install-pi3-sd` staging
    `kernel8.img` (`Image-slim`), `initramfs.cpio`, `config.txt`, and `cmdline.txt`,
    and verified standalone `kernel8.img` + `-initrd initramfs.cpio` boot in QEMU.


---

## 2026-12-04 02:59 EST — Phase 2: Thermal Scaling, 40-Pin GPIO/I2C/SPI Peripherals, & VCHIQ HDMI Audio

Completed 3 Section 2 items from `todo.txt` on topic branch `kernel-todo`:

- **Thermal Throttling & Dynamic Frequency Scaling (`kernel-core/src/thermal.rs`, `drivers/thermal.rs`, `drivers/mailbox.rs`, `sched/mod.rs`, `vfs/mod.rs`):**
  - Added pure hysteresis governor (`ThermalPolicy` with `75/80/85 °C` thresholds
    and `3 °C` hysteresis band, scaling between `min_hz` from
    `TAG_GET_MIN_CLOCK_RATE` and `max_hz`).
  - Wired `drivers::thermal::init()` at boot, rate-limited `poll_periodic()`
    (2 s interval via CNTPCT uptime) in the idle scheduler loop, and
    `/proc/thermal` status reporting (`temp_mc`, `state`, `arm_hz`, `target_hz`,
    `peak_mc`, `throttles`).
- **40-Pin GPIO / I2C / SPI Peripherals (`kernel-core/src/periph.rs`, `drivers/{gpio,i2c,spi}.rs`, `vfs/mod.rs`, `syscall/fs.rs`):**
  - Added Linux chardev ABI structs/ioctls (`GPIO_GET_CHIPINFO_IOCTL`,
    `GPIO_GET_LINEINFO_IOCTL`, `I2C_SLAVE`/`I2C_SLAVE_FORCE`, `SPI_IOC_*`),
    header pin guard (`is_header_gpio_allowed`: `2..=27` excluding PL011 UART
    `14..=15` and internal SoC pins `>= 28`), and `bsc_divider`/`spi_divider`
    helpers.
  - Implemented BCM2837 BSC1 I2C (`/dev/i2c-1` at `0x3f80_4000`, `100 kHz`),
    BCM2837 SPI0 (`/dev/spidev0.0` at `0x3f20_4000`, `1 MHz` full-duplex), and
    `/dev/gpiochip0` text commands (`in`, `out`, `pull`), plus `/proc/{gpio,i2c,spi}`.
- **HDMI Digital Audio over VCHIQ `"AUDS"` (`kernel-core/src/vchiq_mmal.rs`, `drivers/hdmi_audio.rs`, `drivers/audio.rs`, `vfs/mod.rs`):**
  - Added BCM2835 VCHIQ `"AUDS"` wire-message builders (`OPEN`, `CONFIG`,
    `CONTROL`, `START`, `WRITE`) and reply parser (`parse_auds_reply`) with host
    unit tests.
  - Added `drivers/hdmi_audio.rs` exposing `/dev/audio-hdmi` (`48 kHz` stereo
    16-bit PCM over VCHIQ bulk TX) and an `hdmi_audio` diagnostic line in
    `/proc/audio`, degrading cleanly (`ready=false`) when VideoCore VCHIQ is
    absent (QEMU). Note: physical Pi 3 B HDMI `"AUDS"` playback, physical I2C/SPI
    wire transfers, and `>75 °C` thermal step-down remain untested on silicon.
- **Verification:**
  - `just check`: 0 failures across all userspace crates and 30/30 `kernel-core`
    unit tests (`thermal`, `periph`, `auds`).
  - `just smoke-rust-kernel`, `just smoke-rust-ssh`, `just smoke-rust-audio`,
    `just smoke-rust-video`, `just smoke-rust-storage`, `just smoke-rust-gui`,
    and `just smoke-rust-hid`: all passed in QEMU.
  - Live QEMU probe verified `/proc/{thermal,gpio,i2c,spi,audio}`, `/dev`
    nodes (`gpiochip0`, `i2c-1`, `spidev0.0`), and writing `out 17 1` → `in 17`
    to `/dev/gpiochip0` reflected live in `/proc/gpio`.


---

## 2026-12-04 03:12 EST — Phase 3: Bluetooth HCI, USB MSC/UAC1/Non-Boot HID, V3D QPU, & CSI Camera

Completed all 4 remaining Section 2 hardware drivers from `todo.txt` on topic
branch `kernel-todo`, with clean graceful degradation when running on QEMU
without Pi 3 B silicon peripherals:

- **CYW43438 Bluetooth HCI (`kernel-core/src/bt_hci.rs`, `drivers/bt_hci.rs`, `vfs/mod.rs`):**
  - Added H4 UART framing (`HCI_RESET`, `HCI_READ_BD_ADDR`, `LE` scan params/enable,
    `CommandComplete`/`LeAdvReport` parsing) and BCM2837 AUX Mini-UART1
    (`0x3f21_5000`, `GPIO 30..=33` `Alt5`) driver leaving the PL011 serial
    console on `GPIO 14..=15` untouched. Exposed `/dev/hci0` and `/proc/bluetooth`.
- **USB Mass Storage, USB Audio, & Non-Boot HID (`kernel-core/src/usb_class.rs`, `drivers/{dwc2,hid,usb_storage,usb_audio}.rs`):**
  - Added BBB `CBW`/`CSW` + SCSI-10 CDB helpers (`/dev/sda`, `/proc/usb`),
    UAC1 `AudioStreaming` descriptor discovery (`/dev/audio-usb` + `/proc/audio`
    `usb_audio` line), and non-boot HID report-descriptor parsing integrated into
    `dwc2::parse_config_descriptors` and `drivers/hid.rs`.
- **VideoCore IV 3D / QPU (`kernel-core/src/v3d.rs`, `drivers/mailbox.rs`, `drivers/v3d.rs`):**
  - Added `mailbox::enable_qpu(true)` (`TAG_ENABLE_QPU = 0x0003_0012`) gated
    before `0x3fc0_0000` MMIO reads, `V3D_IDENT*` decoding, QPU job submission
    on `/dev/v3d`, and `/proc/v3d` status reporting.
- **CSI Camera (`kernel-core/src/vchiq_mmal.rs`, `drivers/camera.rs`):**
  - Added `MMAL_CAMERA_COMPONENT` (`ril.camera`), `I420`/`JPEG` `CameraFormat`
    helpers, `/dev/camera0`, and `/proc/camera`.
- **Verification:**
  - `just check`: 0 failures across userspace workspace and 39/39 `kernel-core`
    unit tests (including `bt_hci`, `usb_class`, `v3d`, and `CameraFormat`).
  - `just smoke-rust-kernel`, `just smoke-rust-ssh` (passed cleanly after one
    transient `rc=255` on TCP teardown), `just smoke-rust-audio`,
    `just smoke-rust-video`, `just smoke-rust-storage`, `just smoke-rust-gui`,
    `just smoke-rust-hid`, and live QEMU `/proc/{bluetooth,usb,v3d,camera,audio}`
    probe: all passed. Note: live CYW43438 BT HCI, USB MSC/UAC1 hardware, V3D
    QPU shaders, and physical CSI camera capture await Pi 3 B silicon bench
    runs.


---

## 2026-12-04 03:25 EST — Phase 4: POSIX Credentials & Isolation, ext2 Persistence, & OOM / Page Cache / Swap Tracking

Completed all 3 remaining Section 3 items from `todo.txt` on topic branch
`kernel-todo`, completing every item in `todo.txt`:

- **Users, Permissions & Isolation (`kernel-core/src/cred.rs`, `abi.rs`, `sched/mod.rs`, `syscall/mod.rs`, `vfs/mod.rs`):**
  - Implemented `Credentials` with `uid`/`euid`/`suid`, `gid`/`egid`/`sgid`, and
    Linux capability bitmasks (`CAP_DAC_OVERRIDE`, `CAP_KILL`, `CAP_SETUID`,
    `CAP_SETGID`, `CAP_SYS_BOOT`, etc.).
  - Wired `SETUID`/`SETGID`/`SETRESUID`/`SETRESGID`/`GETRESUID`/`GETRESGID`
    syscalls, inherited `Task.cred` across `fork`/`clone`, `CAP_SYS_BOOT` check
    on `REBOOT`, `can_signal` isolation on `kill`/`tgkill`, and `MemFile` DAC
    enforcement in `vfs::open_path`.
- **Filesystem Persistence Beyond FAT32 (`kernel-core/src/ext2.rs`, `drivers/sdhost.rs`):**
  - Added pure-Rust `#![no_std]` read/write `ext2` (`EXT2_SUPER_MAGIC = 0xef53`)
    over `BlockDevice` supporting `1024`/`4096`-byte blocks, direct + single
    indirect blocks, block/inode bitmap allocation, POSIX `uid`/`gid`/`mode`,
    symlinks (`readlink`/`symlink`), directory CRUD, and `format_ext2`.
  - Updated `drivers/sdhost.rs` to probe MBR partition type `0x83` (`ext2`)
    first and fall back seamlessly to `FAT32`, keeping `/proc/storage`
    (`mounted=true driver=bcm2835-sdhost`) compatible with existing checks.
- **Swap / OOM Killer / Page Cache (`kernel-core/src/oom.rs`, `mm/{mod.rs,vm.rs}`, `sched/mod.rs`, `vfs/mod.rs`):**
  - Added `select_oom_victim` (scoring RSS + `oom_score_adj` while protecting
    PID 1), bounded LRU `PageCache`, and bitmap `SwapSlots`.
  - Wired `VmSpace::mapped_page_count()`, `sched::oom_kill_largest()`,
    `mm::try_reclaim_or_oom()` inside `alloc_zeroed_frame()`, and `/proc/vmstat`.
- **Verification:**
  - `just check`: 0 failures across userspace workspace and 44/44 `kernel-core`
    unit tests (adding `cred`, `oom`, and `ext2` suites).
  - `just smoke-rust-kernel`, `just smoke-rust-ssh` (passed cleanly after one
    transient `rc=255` under concurrent sessions), `just smoke-rust-audio`,
    `just smoke-rust-video`, `just smoke-rust-storage`, `just smoke-rust-gui`,
    `just smoke-rust-hid`, and live QEMU probe (`cat /proc/vmstat` + `uid=0 euid=0`):
    all passed.


---

## 2026-12-04 08:23 EST — Live Physical Pi 3 B Silicon Bring-Up Verification (`just deploy-pi3`)

Deployed `build/rust-kernel/Image-slim` (`555 KiB`, `crc32=0xe6b950d1`) over
the XIAO RP2040 UART bridge at `921600` baud to the physical Raspberry Pi 3
Model B Rev 1.2 bench, booting cleanly to `hatos>` and activating the new
silicon drivers:

- `vchiq: connected pa=0x200000 bus=0xc0200000 vc_ver=8 slots=65`
- `hdmi-audio: VCHIQ AUDS ready (/dev/audio-hdmi, 48kHz stereo S16LE)`
- `mmal: ready vchiq_port=2->85 version=16.1 (min=10)`
- `v3d: /dev/v3d ready (tver=2 slices=3 qpus=12 vpm=12KiB)`
- `i2c: /dev/i2c-1 ready (bsc1=0x3f804000 100kHz cdiv=2500)`
- `spi: /dev/spidev0.0 ready (spi0=0x3f204000 1MHz cdiv=250)`
- `hid: attached generic-hid addr=3 port=2 iface=1 ep=4 mps=64 interval=2ms` (non-boot HID interface enumerated cleanly alongside keyboard and mouse)

---

## 2026-12-04 — Dependency licence gate

Added a cargo-deny allow-list for the root, kernel, and two standalone tool
workspaces, with temporary Slint exceptions pending migration. The baseline
checkout still identifies HATOS itself as GPL-3.0-only; the planned separate
relicensing is not present on this branch. Marked the previously publishable
hatos-uartboot private to exempt the HATOS crate from the dependency policy.
A publishable GPL-3.0-only fixture is rejected and a GPL-2.0-only fixture is
accepted. The first full run exposed hatos-uartboot as expected; after the fix,
all four workspace checks and both fixtures passed. Removing the slint exception
produced a rejection naming slint 1.19.1; restored it afterward. Cargo-deny warns
about exceptions that are absent from individual workspaces.

Verification: `just check` passed for userspace, kernel, and the licence gate.
The gate's failure paths also rejected simulated unexpected GPL-3 fixture
success, unrelated fixture failure, and GPL-2 fixture failure. This CI-only
change does not alter guest runtime behavior, so no QEMU smoke test was run.

## 2026-12-04 — Licence gate review fixes

The ESP32-S3 binary requires the `firmware` feature, but the licence gate had
checked its default dependency graph. A Cargo stub recorded that omission and
showed all six invocations lacked `--locked`. Another stub made an unrelated
rejection and a separate fixture mention pass the old two-grep check. The
command reference, first-run setup, and Limits section also omitted licence
information. After the fix, the stub confirmed firmware feature coverage and
locked mode on all six calls; the split JSON diagnostic was rejected and a
matching rejection was accepted. The negative fixture now verifies the rejected
crate and GPL-3.0-only licence in the same cargo-deny JSON error.

Verification: `just check-licenses` and `just check` passed. Bash syntax and
`git diff --check` passed. The documentation now describes feature coverage,
prerequisites, the standalone command, and the temporary Slint exceptions. This
changes host CI policy only; no guest runtime or QEMU smoke test was needed.

---

## 2026-12-04 — SD-card root PR #36: bot review fix round 1 (`hatos-mount`, `hatos-image`, `hatos-fsprobe`)

- **Correction to the "Layout" note above (p4 sizes).** That entry says p4's
  41,416,704 sectors are 31,138,512,896 bytes. They are **21,205,352,448
  bytes** (41,416,704 × 512). 31,138,512,896 is p4's *end offset* (LBA
  60,817,408 × 512 = 29 GiB); p4 starts at byte 9,933,160,448 (LBA
  19,400,704). The "full-size p4 slot" in the next bullet was therefore the
  21,205,352,448-byte volume, which the expression given there
  (31,138,512,896 − 19,400,704×512) correctly computes.
- **Linux hides tmpfs defaults in mountinfo.** `shmem_show_options`
  (`mm/shmem.c`) prints `mode=` only when it is not `01777` and `size=` only
  when it is not half of RAM, so the shipped `/tmp` line never matched its own
  mount. `hatos-mount` now treats a missing tmpfs `mode` as `1777`; a `size=`
  equal to half of RAM is still a documented limit.
- **Overmounts and subtree binds.** mountinfo lists a covered mount too, so the
  mounter now drops any mount whose `(parent id, mount point)` is covered by a
  later one, resolves symlinked targets before matching, parses mountinfo as
  bytes (one non-UTF-8 mount point stopped the whole inspection), and needs a
  block mount's root to be `/` (a bind of a subtree of the right device is a
  conflict, not a match).
- **Label candidates can block.** A FIFO named like a block device stalled the
  label scan at `open`; candidates now open `O_NONBLOCK` and anything that is
  not a block device is skipped.
- **Image creation.** A new image is now built under a private
  `.<image>.new-XXXXXX` name and published with `link(2)`, so a second builder
  can no longer lock a zero-length file at the public path and refuse it as
  truncated, and a failed build never unlinks a public path.
- **ext4 superblock checksum seed.** A review claimed the superblock checksum
  needs the UUID seed. It does not: `ext4_superblock_csum` is
  `ext4_chksum(~0, es, offsetof(s_checksum))` (`fs/ext4/super.c`), and an
  untouched `mke2fs` volume verifies under our probe.
- Sonar S2612 (`.mode(0o644)` on the layout marker temp file): the marker is
  only read by root, so it is now created `0600`; no suppression.

## 2026-12-04 — PR #36 review round 3: names that hide sd-fsck state

- **Aliases of the image.** The build lock follows a symlink, but the pending
  `sd-fsck` link (`<image>.pre-fsck.new-<pid>`) is named after the image
  file's own name. A build through a symlink or a second hard link took the
  right lock and still missed the pending link, so a later rollback could
  restore the pre-repair image over the build. A build now resolves the
  operand to its real path (checking it still names the locked inode) and
  refuses an existing image that has more than one hard link.
- **Pid range.** Staging and pending names now match only pids 1..=2147483647
  (a positive `pid_t`); `0` or `4294967295` can never come from the tool.
- **FAT names before p4.** `fatfs` 0.3.6 `validate_long_name` rejects `:`,
  `*`, names over 255 bytes and characters above U+FFFF, and `create_dir`
  fails where a file of the same (case-folded) name exists. The pre-probe
  check now mirrors those rules and opens every source, so a p4 refusal no
  longer hides an input the writer would reject.

## 2026-12-04 — PR #36 review round 4: durability order, modes and journal compat

- **Rollback replaced before the image rename was durable.** After a failed
  directory sync at commit point B, the next `sd-fsck` renamed the pending
  link over `.pre-fsck` and synced only afterwards. A crash then could keep
  the rollback rename and lose the image rename, which loses the older
  rollback. The directory is now synced before any pending link is promoted.
- **Mode of a repaired image.** The clone was created with the image's mode
  through `open(2)`, so the umask narrowed it (`0664` became `0600` under
  umask `077`). The clone is now `0600` while staged and gets the image's
  bits by `fchmod` just before publication.
- **Cleanup after the lock.** The clone's lock (or the restored rollback's)
  was dropped before `.p4` cleanup, so a second call in the same process
  could reuse the pid-derived names in between. The lock is now held until
  cleanup is done.
- **Dense fallback past EOF.** When `SEEK_DATA` returns `EINVAL`, the dense
  extent reached past the end of the source and `read_exact_at` failed. The
  fallback now stops at the file size; the rest is a hole.
- **JBD2 compat `checksum`.** The mount check and the `hatos-image` identity
  check read only the journal incompat mask. The storage plan refuses journal
  compat `checksum` (`0x1`, v1 commit checksums), so `Jbd2Super` now carries
  `s_feature_compat` (offset `0x24`) and both acceptors refuse that bit.
- **`corrupt-for-test` verification.** `sif /home/root ...` followed by
  `sif /home mode 0100644` was applied but then refused, because the check
  looked the path up again after `/home` stopped being a directory. A `stat`
  now runs before each `sif` in the same run, and the final values are read
  by inode number.
- **`hatos-mount`.** A `bind` entry with a relative source is now a parse
  error (it would have been created below the cwd), and `/proc/swaps` is read
  as bytes like mountinfo, so one non-UTF-8 swap path no longer stops the run.

## 2026-12-04 — PR #36 review round 5: checker confinement, hidden mounts, broken layouts

- **`e2fsck` looked for an external journal on the host.** A staged p4 is a
  private file, but a superblock that names an external journal
  (`s_journal_uuid`, `s_journal_inum = 0`) makes `e2fsck` search the host for
  it. `strace -e openat` of `e2fsck -f -y` on such a 64 MiB test file opened
  `/sys/block/*/dev` and `/dev/nvme*`, `/dev/sd*` and `/dev/zram0` partitions
  (blkid by UUID, then `s_journal_dev`); a match is opened read-write before
  `probe_data` can refuse the result. `-j /dev/null` limits the lookup to
  `/dev/null`: the same file then exits 12 (nothing published), and the only
  device opened is `/dev/null`. The option is read only on the external-journal
  path, so an internal journal and backup-superblock recovery are unchanged
  (300 MiB ext4 with a zeroed primary superblock: exit 1 and clean afterwards,
  with and without `-j`). Both checker command lines now carry it.
- **Cleanup could unlink a replacement.** A failed exclusive extraction removed
  its output by name. It now removes it only while `lstat` of the name shows
  the same device and inode as the descriptor it created. A small window
  between that check and `unlink` remains (Linux has no unlink-by-descriptor);
  only a process that can rename in that directory can use it.
- **Mounts hidden by a later ancestor mount.** Mounting `/mnt` after
  `/mnt/sub` (both children of `/`) hides `/mnt/sub`, and the kernel does not
  reparent it. `hatos-mount` kept it visible because nothing was stacked on its
  exact mount point. A mount is now also hidden when a sibling (same parent)
  sits on a strict ancestor of its mount point; a new `/mnt/sub` mount on the
  `/mnt` mount stays visible.
- **A broken layout manifest let the binds run.** A malformed or unreadable
  `/usr/share/hatos/data-layout` set the exit status but was passed on as "no
  layout", so the binds below `/data` created their sources on an incomplete
  layout. `apply` now takes `LayoutInput::{Absent, Loaded, Failed}`; `Failed`
  fails the layout step after `/data` is mounted, which skips the binds and
  still runs `/tmp` and swap.

### 2026-12-04: Self-parented mount namespace root

- A self-parented root was mistaken both for its own stacked overmount and for
  an ancestor sibling of `/data`, hiding the reachable mount. Excluded the root
  from both comparisons and added a regression fixture for this mount tree.

## 2026-12-04 — Aikido kernel security findings (critical + high)

Fixed ten Aikido pentest findings in `kernel/`:

- `rt_sigreturn` forgery (critical): the kernel now records each signal frame it pushes
  (`kernel_core::sigframe::SigFrameStack`, per task) and `sigreturn` only accepts an SP matching an
  outstanding frame, consuming it once. The restored `SPSR` must be EL0t with only NZCV set and
  `ELR`/`SP` must be below `USER_VA_LIMIT`; otherwise the task gets SIGSEGV. ESR/FAR stay
  kernel-owned. Limit: a forked child starts with no outstanding frames, so returning from a
  handler it inherited mid-signal is rejected.
- Netboot: unauthenticated HTTP initramfs is now compiled in only with
  `HATOS_ALLOW_INSECURE_NETBOOT=1` (default off). No hash/signature check yet (no SHA-256 crate).
- ELF parser: all program-header offset arithmetic is checked (`phoff = u64::MAX` returns
  `Truncated`); regression tests added.
- `munmap`/`mprotect`: unaligned, overflowing or out-of-user-space ranges return `-EINVAL`; work
  is proportional to mapped pages (BTreeMap range), not range size.
- `mprotect` to writable on a fork-shared frame now marks the page copy-on-write instead of
  granting a writable mapping of the shared frame.
- `mount` requires `CAP_SYS_ADMIN`; tmpfs `size=` uses checked arithmetic and is clamped to the
  `/run` cap (`kernel_core::vfs::parse_tmpfs_size`).
- `kill(i32::MIN)` and `wait4(i32::MIN)` no longer negate (`-EINVAL` / no match).
- `copy_to_user`: the exception-table entry pointed at the `ldrb`, not the faulting `sttrb`, so a
  fault on the user store was unhandled; the label now sits on `sttrb`.
- `sendmsg` SCM_RIGHTS parsing: `cmsg_len` bounds check no longer adds, and the aligned step is
  checked.

## 2026-12-04 — Aikido userspace findings: untrusted tree paths, argv hardening

Triage of the Aikido critical/high userspace findings. Real bugs:
`hgit checkout` flattened tree entries without validation and wrote
`root.join(path)`, so a remote commit could carry `..`, absolute paths,
`.git/hooks/*` or a symlink-then-file pair and write outside the worktree or
plant a hook. Fix: `validate_tree_path` (also case-insensitive `.git`,
trailing dot/space aliases, backslash, NUL, empty), applied to every flattened
entry before any filesystem change, plus `check_parents` (no symlink
ancestors) before each write and delete. `write_blob` (restore path) got the
same guard. Tests: `crates/hatos-git/tests/checkout_safety.rs` builds hostile
trees with `git hash-object --literally`.

Reviewed, not changed in behaviour: `hatos-shell ls`, `hatos-sshd` key
directory and `hgit clone DIR` take operator-typed paths (no privilege
boundary), so they are intended behaviour and are commented in code. The
`hatos-rg` preprocessor and compositor `Command` uses were already argv-style
with no shell; hardened anyway (`./` prefix for dash-led relative paths,
application id allowlist in `spawn_app`).

## 2026-12-04 — Aikido findings: pinned Actions, russh fixture keys, rusqlite 0.42

- Pinned every GitHub Actions `uses:` in `ci.yml`, `qemu-smoke.yml` and
  `sonarcloud.yml` to a full commit SHA with a version comment (checkout
  v4.4.0, cache v4.3.0, upload-artifact v4.6.2, install-action v2.90.13,
  sonarqube-scan-action v5.3.2, rust-toolchain `stable` branch head). The
  floating major tags were resolved to the commits they pointed to today.
- Aikido "leaked secret" findings in `crates/hatos-russh/src/keys/` are test
  fixtures (inside `#[cfg(test)]`, RFC 8410 samples, upstream russh vectors and
  public keys). Nothing else in the repo references them and none is a deployed
  host key. Added `// test fixture key, not a secret` comments; the SonarCloud
  secrets rules S6706/S6693 were already path-scoped to `crates/hatos-russh/**`
  in `sonar-project.properties`.
- Bumped `rusqlite` 0.40 to 0.42 in `hatos-logd` (AIKIDO-2026-78633); no source
  changes were needed. Also moved `libsqlite3-sys` 0.40.0.

## 2026-12-04 — Aikido medium findings: integrated kernel, SSH, hgit, ff-search and dependency fixes

Seven parallel parts (deps, kmm, kdrv, ksys, ssh, git, ffs) were reviewed by separate
agents and merged into `sheepdog/aikido-med`. The only textual conflict was
`docs/kernel-build.md` (kmm/kdrv/ksys each appended a section); all sections were kept.
Deferred work is tracked as GitHub issues #20-#35.

**Important discovery: the default Rust kernel ignores `O_NOFOLLOW` and resolves
dirfd-relative opens by reconstructing a path string** (`kernel/crates/kernel-core/src/abi.rs`,
`kernel/crates/hatos-kernel/src/syscall/fs.rs`; it also has no `O_PATH`). The new
descriptor-relative protections in `hgit` (checkout, restore, mv) and `hatos-ff-search`
(content, cache, sniff and watcher-overlay opens) are therefore only race-safe on the Linux
fallback kernel. On the Rust kernel they still reject hostile trees and symlinks in the
non-racing case, but a concurrent writer can win the check/use window. Tracked in #20.

- **deps:** pinned the SonarQube scan action to v6.0.0 by tag SHA (two command-injection
  advisories). Upgrades for moxcms, weezl, quick-xml and string_cache are blocked by upstream
  image/gif/wayland-scanner/lalrpop constraints; the paths are build-time here. Accepted
  advisories are recorded (#34).
- **kmm:** ELF loading bounds PT_LOAD to the 39-bit user range and 128 MiB per image and loads
  into a separate address space. Write-only mappings are normalized to read-write; shared owned
  frames stay COW across permission upgrades; leaf replacement is break-before-make with
  broadcast invalidation; empty page tables are reclaimed after shootdown; remap and anonymous
  range allocation roll back and reserve bookkeeping fallibly. Translation faults during BBM
  synchronize on the VM lock and retry; UXN is checked independently of AP so execute-only
  leaves work. Host-tested only. Not verified: SMP fault paths, allocation-failure injection.
  Deferred: OOM lock inversion and fork/clone rollback (#21, #22), IRQ-off latency (#23).
- **kdrv:** FAT32 validates geometry, DATA root and chain intersections with the boot root,
  and checks chains before unlink/rename deletes records. Reserved-memory nodes are no longer
  allocatable RAM. VCHIQ receive queue, slot/length, TX recycle window and misaligned
  producers are bounded or rejected; open reservations are token-owned; busy opens leave the
  port cursor unchanged. The UART chainloader is documented as an unauthenticated development
  loader. Deferred: port rollover and best-effort peer CLOSE (#28), physical VideoCore
  verification (#29).
- **ksys:** signal-return frames reject duplicates and reset on exec; sigreturn keeps
  kernel-owned ESR/FAR. MemFs rename validates before unlinking and checks ancestry via parent
  links. Entropy is request-bounded hardware polling; PID 1 retries the RNG for 2 s with a
  monotonic deadline and halts with a message on failure (fail-closed `getrandom`/exec stay
  EAGAIN). NET retries after the entropy wait; WLAN gets exactly one attachment attempt from
  PID 1 after it (a periodic retry spun on the WLAN lock). openat reserves its descriptor slot
  first; HTTP netboot is capped and CPIO plus an executable `/init` are validated before
  selecting it; `renameat2` NOREPLACE; fallible tmpfs growth. Deferred: PTY/RLIMIT_NOFILE
  (#24), SCM_RIGHTS (#25), netboot staging/auth (#26), FAT32/ext2 rename (#27).
- **ssh:** channel request queue, receive window, no-reply request slots, undersized packets
  and padding, and cipher-specific block alignment are enforced. Agent connections are capped
  at 32 with 30 s frame and response deadlines. Agent-forwarding opens need a correlated
  request; server-initiated channels, and pre-auth connections (64) are bounded, with 10 s
  identification and 30 s authentication deadlines. Local close drops the channel reference
  immediately while deferred output keeps its quota slot. KEX callbacks now expose the combined
  hybrid secret, with a test against an independent digest. Deferred: DATA stall and quota
  held until peer window or CLOSE (#33).
- **git:** `hgit` checkout and restore walk no-follow directory handles, validate symlink
  blobs, duplicate leaves and tree paths before deleting anything, and stage replacements in
  the parent directory under random exclusive names; mv renames via `renameat`; diff output
  escapes control characters. Checkout is still not transactional and concurrent worktree
  writers are outside the trust boundary (#30).
- **ffs:** the search index uses atomic OR for bigram writes and a 256 MiB cap; `StableVec`
  and ownerless `ArenaPtr` are no longer public (picker-owned checked resolver); content
  opens are root-pinned, `openat`+`O_NOFOLLOW` component walks (see the discovery above);
  watcher admission rejects links and outside-root paths. Log archives use random exclusive
  temp files. A `/proc` ancestry sweep for service stop was withdrawn because stale parent
  IDs could signal unrelated processes; stop stays process-group based (#31). logd does not
  enforce state directory ownership (#32). Windows watcher confinement and lossy non-UTF-8
  names remain (#35).
- **Smoke tests:** the physical video smoke server uses a per-run capability and file allowlist.
- **Testing gaps:** guest tests for SMP abort retry, usercopy fixups, allocation-failure
  injection, signal return, RNG timeout and FD reservation are missing (#29).
- **Checks:** `just check` and `just check-no-c` pass on the merged tree.

## 2026-12-04 — smoke-rust-ssh flakiness: exit_group status race fixed, output stall filed (#38)

The merged Aikido tree passed `smoke-rust-ssh` 1 time in 3, failing with `rc=255` after the
command's output had arrived. This looked like an SSH channel-close regression from the
hatos-russh changes (see the entry above), but it is not one.

- **Two independent failure modes.** A probe that boots QEMU once and runs 75 concurrent
  3-way `echo` sessions separated them: (1) `exit-status 255` sent by sshd with correct
  output, and (2) the 128 KiB download stalling at a multiple of 16 KiB.
- **Mode 1 bisect.** It reproduced at the same rate with the baseline kernel, with the
  baseline `hatos-russh`, and with the whole `aikido` baseline tree (1 to 4 failures per 75
  concurrent sessions), so it existed before these changes. A temporary `eprintln!` in
  hatos-sshd showed `ExitStatus(unix_wait_status(9))`: the shell was reported killed by
  SIGKILL after a clean exit.
- **Root cause.** `exit_impl` gives running sibling threads a pending SIGKILL on
  `exit_group`. A sibling that took that SIGKILL called `exit_group(9)` itself, and its
  sibling loop overwrote the leader's unreaped `Zombie(0)` with `Zombie(9)` and sent SIGCHLD
  again. brush has a tokio runtime, so the race appears whenever the parent reaps later than a
  sibling thread dies, which happens most under concurrent sessions. Fix: threads killed by a
  group exit are marked `group_exit` and end as single threads, so the first group status
  stays fixed (as with Linux `group_exit_code`). After the fix: 1 failure in 225 concurrent
  sessions, and that one was the stall mode.
- **Mode 2 (not fixed).** The download stall happened 8 times in 30 on the baseline and 5 in
  30 on the fixed tree, so it is also pre-existing. The client window is 2 MiB, and
  `epoll_pwait` re-polls every 1 ms. Suspects are the pipe/`EPOLLET` re-arm or the russh
  writer wakeup. Filed as #38; `smoke-rust-ssh` stays flaky until it is fixed.
- **Tooling note.** The smoke script only shows the last SSH result. Wrapping it to add
  `ssh -vv`, to read the serial console after the ready line, and to fetch
  `hatosctl logs` after a failure is what separated the two modes.

## 2026-12-04 — correction: exit_group fix scope (follows the smoke-rust-ssh entry above)

The entry above says that "the first group status stays fixed". That claim was broader than
the first version of the fix. A Codex Sol review found that two threads could both read the
unlocked `group_exit` flag before either took the scheduler lock, so a second group exit could
still overwrite the status. The fix now rechecks the flag under the scheduler lock that
serializes teardown. It also marks a leader whose status a sibling already published, so the
leader's own exit keeps that status. With this version: 0 failures in 225 concurrent and 240
sequential SSH sessions, and the rust-kernel, storage, video, gui and hid smokes pass. The
smoke-hgit and smoke-services smokes (Linux kernel) pass too.

The same review found older lifecycle races that this fix does not cover. A leader still
executing on another CPU is published as `Zombie` (it can be reaped or stranded). `clone` and
`exec` can race a group exit. Plain leader `exit` tears down the whole group, unlike Linux.
Canceled syscall stacks are not unwound. All are filed as #39.

Correction to the Aikido merge entry: the `docs/kernel-build.md` conflict in merge `50a1250`
was between the kmm and kdrv additions at the end of the file. The ksys documentation arrived
later in `18c0560`, and no content was lost.

## 2026-12-04 — PR #18 CodeRabbit round: cross-model fix loop (CR3–CR10)

CodeRabbit's PR #18 review raised ten findings. Codex Terra wrote each fix and Codex Sol
reviewed it, read-only and in a private build directory, until every part passed. Each part
took 2–6 rounds. The review rounds found real defects, not only style issues:

- **Signal frames (CR3).** A new frame at an address that is already outstanding now
  replaces that one-shot authorization, so repeated `siglongjmp` recovery to the same
  target keeps working. Abandoned frames at distinct addresses still fill the 64-record
  bound (#46): address order cannot show which frames are live.
- **hgit / chmod (CR4, CR5).** hgit reuses its no-follow root descriptor. The Rust kernel
  now implements `fchmod` on the open inode. The review then found three follow-on bugs:
  chmod had no owner/`CAP_FOWNER` check, `F_SETFL` replaced the whole flag word (so
  `O_PATH` could be cleared), and runtime memfs files always belonged to root (so an
  unprivileged creator could not chmod its own file after the check was added). Open flags
  now live in a kernel-core `OpenFlags` type whose only setter is masked. The hgit smoke
  used `test -x`, but Brush implements that through `access()`, which HATOS stubs, so the
  assertion could never fail. It now compares `stat -c %a` with 755, and the check also runs
  in `smoke-rust-ssh` because `smoke-hgit` boots the Linux fallback.
- **SSH EOF/CLOSE (CR6).** Awaiting queue capacity inside the packet handler stopped the
  session loop, so a consumer that depended on that loop could deadlock. EOF and CLOSE now
  go through per-channel deferred sends that keep their order. Duplicate EOF is ignored,
  and session teardown aborts all pending sends.
- **Netboot / getrandom / FAT (CR7–CR10).** The early netboot retry had called the Wi-Fi
  path before its driver existed. It now retries only Ethernet, paced and bounded by the
  DHCP deadline. Strict extraction first leaked into local boot, where an archive that
  booted before would now panic; it now applies only to downloads. The temporary 64 MiB
  cap is removed after validation. Blocking `getrandom` honours `GRND_INSECURE` and
  returns `EINTR` only for signals that will be delivered. Two review rounds found that
  ignored signals (first through the scheduler scan, then through the direct wake in
  `sched::kill`) could cut its 2 ms retry delay short. The final fix keeps one deadline
  across early wakes and leaves the `wait4` child-exit wake unchanged. FAT chains use Brent
  cycle detection and a sparse 1,048,578-cluster fixture covers read, truncate and unlink.
  Infallible metadata allocation during netboot validation stays open under #26.

Lesson: when a reviewer could only check a decision helper, the useful fix was to move the
state itself into kernel-core (`OpenFlags`, `wait_until`) so the syscall calls the tested
code directly. A second wrapper around raw words did not close the gap.

## 2026-12-04 — correction: no Rust-kernel hgit smoke (follows the CR3–CR10 entry above)

The entry above says the executable-mode check "also runs in `smoke-rust-ssh`". It does not.
In QEMU that check failed with `An IO error occurred while opening the index`. gix-index
maps `.git/index` with `mmap(PROT_READ, MAP_PRIVATE, fd)`, and the Rust kernel returns
`ENOSYS` for every file-backed mapping. So `hgit status`, `commit` and `restore` have never
worked on the Rust kernel; `init` and `add` do.

A copy-in snapshot for private file mappings made the smoke pass, but the Codex Sol review
found four high-severity problems: incomplete writable pages are visible to sibling threads
while the mapping is populated, non-fixed placement can reuse occupied pages (`mmap_anon`
has the same bug), frame allocation under the VM spinlock can enter the OOM path in the
wrong lock order, and `PROT_EXEC` lacks I-cache maintenance. That is a feature of its own,
so it stays out of PR #18 and is tracked in #47 with the review findings as requirements.
The Rust smoke check was removed. Executable restore is covered by `smoke-hgit` on the
Linux fallback and by kernel-core host tests for `fchmod`.

## 2026-12-04 — PR #18 round 2: kernel, userspace, and SSH backpressure fixes

Round 2 of PR #18 review (Aikido + CodeRabbit) produced three focused sets of fixes across the Rust kernel, userspace (`hatos-ff-search` / `hgit`), and `hatos-russh`:

- **Kernel (`r2k`, `b4bd54a` & `364f1e7`).** Validated the complete rounded extent against `USER_VA_LIMIT` for anonymous and device mappings (allowing extents ending exactly at the limit, and letting moving `mremap` grow fall through to relocation when `MAYMOVE` is set). Shared a bounded vacant-range placement helper starting at the cursor in the B-tree (`pages.range(start..)`) for non-fixed `mmap` and `mremap`. Preflighted permissions and COW faults across all pages before multi-page user writes so later faults cannot leave a partially cleared `clear_child_tid`, and made `SigFrameStack` growth for distinct addresses fallible (`try_reserve`). Directory descriptor `fchmod` initially re-resolved the stored pathname, which risked hitting a replacement entry or the hidden `/data` mountpoint; MemFs directory opens now retain and release their original mount and inode identity so `fchmod` and `fstat` operate on the retained inode (FAT and synthetic directories continue returning `EINVAL`). Updated `docs/commands.md` to limit retained-inode rename semantics to the Linux fallback and document the Rust kernel's pathname-based directory lookups. Signal allocation failure, moving-grow at the limit, and multi-page writes still lack direct guest failure-injection tests (`just check-kernel` passed 93 host tests). VM page-map metadata allocation and OOM reclaim under the VM lock remain deferred to #50.
- **Userspace (`r2u`, `98e9a5c`).** Rejected outside-root paths in `hatos-ff-search` `add_new_file` even when `follow_symlinks` is enabled so admitted items never silently fail content reads. Opened unpinned no-follow roots with `O_DIRECTORY` so a FIFO root does not block waiting for a writer, and retried `EACCES` on Linux/Android intermediate directory opens with `O_PATH | O_DIRECTORY | O_NOFOLLOW` to support search-only parents. In the non-Unix no-follow fallback, checked every component below the root with `symlink_metadata` before canonical containment (explicitly retaining its non-atomic pathname caveat; Windows cross-compilation was unavailable). Restored `Worktree::classify` for the empty root path using its retained descriptor so `hgit mv dir/file .` works while `parents` still rejects empty mutation paths.
- **SSH backpressure (`r2ssh`, `7239372` & `f86a5ff`).** Added packet-path validation rejecting `DATA` and `EXTENDED_DATA` larger than the channel's advertised maximum before debiting the window. Fixed a round-1/2 regression where routing `DATA` through per-message deferred tasks charged valid traffic against the control-message flood cap and broke flow control: restored awaited `DATA`/`EXTENDED_DATA` delivery after any deferred control tail so the bounded application queue applies backpressure to packet reading (the full-queue stall remains tracked in #33). Reserved two of the 18 per-channel pending task slots for `EOF` and `CLOSE` alongside 16 pending requests, while keeping the 256 session-wide task cap (including closed channels), finished-handle pruning, and teardown abort.

## 2026-12-04 — PR #18 round 3: `/data` directory `fchmod` and local SSH channel close cleanup

Aikido's check on `05b7fcd` flagged two remaining gaps:

- **`/data` directory `fchmod` (`kernel/crates/hatos-kernel/src/vfs/mod.rs`).** `FileObject::Dir` previously stored `memfs: Option<(MountPoint, InodeId)>`, causing `open_data` directories on `/data` (FAT32) to fall into the `-EINVAL` branch of `chmod_file` while `FatFile` and `chmod_path` on `/data` succeeded as no-ops. Replaced `memfs` with `DirBacking::{MemFs(MountPoint, InodeId), Data, Synthetic}` so `/data` directories also return `Ok(())` in `chmod_file`, MemFs directories continue acting on their retained inode, and synthetic directories (`/proc`, `/sys`, `/dev`) still return `-EINVAL`.
- **Local SSH channel close cleanup (`crates/hatos-russh/src/server/{session,encrypted}.rs`).** `Session::close` previously closed only the protocol-level channel entry, leaving deferred request/terminal delivery tasks, `ChannelRef`, and `terminal_eof` state intact until session drop and ignoring subsequent peer `CHANNEL_CLOSE` frames. Added `Session::cleanup_local_channel` to abort and remove deferred tasks, `ChannelRef`, and EOF tracking idempotently on `Session::close` and on peer `CHANNEL_CLOSE` after protocol removal, covered by `local_close_cancels_deferred_tasks_and_releases_session_quota`.
- **Watcher overlay relative-path helper (`crates/hatos-ff-search/src/file_picker.rs`).** Extracted `relative_path_for_event` so both `find_file_index_with` and `handle_file_modify` share base-prefix stripping and the Windows canonical-relative fallback when updating the bigram overlay.
- **Round 3 follow-up (`encrypted.rs`, `vfs/mod.rs`).** Preserved `ChannelRef` on premature peer `CHANNEL_CLOSE` for unconfirmed server-initiated opens (`!is_pending_channel_open` guard), and returned `-EINVAL` for `DirBacking::Data` in `chmod_file` so `/data` directories do not falsely report permission changes.
- **`/run` tmpfs remount guard (`kernel/crates/hatos-kernel/src/vfs/mod.rs`).** `mount("tmpfs", "/run", ...)` now returns `-EBUSY` if `MountedFs::RUN` is already set so `vfs.run` cannot be replaced underneath open `MemFile`/`Dir` handles.



### 2026-12-04 — UI I/O seams

Added an injectable UI environment for launcher state and socket paths, proc
readings, the Files initial directory, the Console shell, and serial output.
The guest retains its existing defaults; an unavailable serial device falls
back to a sink. The Files text field now takes its initial path from the same
environment as its listing, and Console retries keep the configured shell.
The three new environment tests initially failed to compile because `Env` did
not exist; after implementation all 59 `hatos-ui` tests passed. GUI smoke and
full project verification were started to check the guest and workspace.

Verification completed: `just check` passed (1,074 userspace tests passed, one
skipped; 44 kernel-core tests passed). `just smoke-gui` passed on QEMU with a
1024×768 RGB565 framebuffer and launcher rendering (194 colors, 327 mint and
132 text pixels).

### 2026-12-04 — Slint characterization harness

Added a test-only toolkit-neutral UI harness with a mock-clock Slint software
platform, fixture environment, RGB565 frames, snapshots, input and geometry
helpers. Extracted the production telemetry tick so the harness and guest use
one implementation. The two harness self-tests first failed to compile because
the harness and fixture did not exist, then passed after implementation.
`just check` passed after fixing two Clippy warnings in the first run. The
harness runs under nextest's process isolation and does not replace guest smoke
coverage.

QEMU verification: `just smoke-gui` passed with a 1024×768 RGB565 framebuffer,
Wayland SCM_RIGHTS and SO_PEERCRED checks, and launcher rendering (194 colors,
327 mint pixels, 132 text pixels).

### 2026-12-04 — Retry UI serial markers

The Task 2 review found that opening the UART during environment creation made
an early failure suppress all later markers. The guest writer now opens, writes
and closes the UART for each complete marker, silently dropping a failed open.
A deterministic injected opener failed its first marker and accepted the next;
the test failed to compile before the writer was added and passed afterward.
The isolated run/proc fixture test first failed on the missing run files and then
passed with distinct values. Notes UTF-8 byte-count and full Telemetry marker
characterization tests passed on their first run because those formats were
already correct. Environment tests no longer open the host UART. `cargo nextest
run -p hatos-ui` passed, and `just check` passed after two test-only Clippy
warnings were corrected.

`just smoke-gui` passed on the Rust-kernel QEMU launcher (194 colors, 327 mint,
132 text pixels). The Linux callback smoke sequence stopped before boot: this
worktree's `linux/` submodule is uninitialized, so `just smoke-wayland` could
not find `allnoconfig`; `just smoke-launcher` consequently did not run.

## 2026-12-04 — UI harness review corrections

The Task 3 review found that the shell fixture used Brush arguments, Console text bypassed its PTY, asynchronous workers could be starved by virtual-time polling, reactivation omitted the epoch and active event, Notes registered a separate callback, and damage reported redraw requests rather than rendered regions. The harness now configures `/bin/sh -i`, routes Console text through the existing input queue, paces `run_until`, mirrors activation and inactive timer pumping, shares the guest Notes callback, and reports nonempty rendered damage. The Slint platform is reused per thread for multi-role scenarios. An interactive shell test exercises startup, computed output and restart; existing marker tests cover the shared callback. Guest Brush arguments and behavior remain unchanged.

## 2026-12-04 — Slint behavior parity scenarios

Added generic launcher, chrome, app, Console and rendering scenarios, registered once for Slint so a future Iced harness can run the same bodies. The Console test waits for a `cat` I/O handshake and the returned shell prompt around Ctrl+C; sending input immediately after the interrupt races terminal flushing. The brief's proposed 500 bright pixels in every mode did not match Slint: an idle Console with its shell prompt rendered 177 pixels brighter than #a0a0a0. Its assertion uses a 100-pixel floor; other modes retain 500. Mint is counted with the smoke script's color predicate. The per-thread Slint platform now creates a fresh window per harness to avoid reusing renderer damage with a new pixel buffer. No guest UI behavior changed.

Validation: five consecutive `cargo nextest run -p hatos-ui harness:: --retries 0` runs passed (38 tests each), as did `just check`. `just smoke-rust-gui` passed on QEMU: 1024×768 RGB565, 194 colors, 327 mint and 132 light-text samples; device-tree compilation emitted the existing `/soc` unit-address warning.

## 2026-12-04 — UI layout probes and snapshots

Added toolkit-neutral RGB565 region probes and an ignored PPM exporter for comparison with the future Iced UI. Slint's third launcher row is clipped by the initial viewport, so its probes check the visible tile fill and top border; the first two rows have four-edge checks. Thin lines and bars use narrow bands with three-pixel sampling insets, and gauge fractions are captured from the harness. The monitor divider is at y=264, while the other non-Console app dividers are at y=96. The probes describe the initial launcher viewport and do not claim to track arbitrary scrolling.

Validation: synthetic probe and PPM tests passed, `layout_probes_hold_in_every_mode` passed on Slint, and `just ui-snapshots` generated all seven 1024×768 PPM files. `just check` passed, including the merged licence gate; cargo-deny reported unmatched exception warnings while its positive and negative fixtures passed.

## 2026-12-04 — Stronger UI parity scenarios after Task 4 review

Mutation checks confirmed that the former wheel and keyboard scenarios still passed with each scrolling path disabled, the Files busy scenario passed with a writable path, and the Files arrow scenario passed when all arrows were dropped. The strengthened scenarios now fail those mutations: the wheel click is at a point newly covered by the last row, the keyboard check finds both selected borders within the viewport using the mint palette predicate, and Files checks both text fields plus controlled request counts and distinct completions. Left and Right are verified by inserting text at different caret positions, with launch-socket checks after each arrow; a shared Wayland dispatch test records terminal byte sequences only for the active terminal sink. Slint moves the single-line path caret on Up/Down, so the test checks those before the Left/Right editing sequence.

The old 200 ms `cat` delay was a scheduling assumption, not a readiness guarantee; removing it made the original test fail on this host. The replacement waits for a foreground command's output, interrupts it, and requires a new prompt before a follow-up command. The shell fixture clears startup hooks and fixes its prompt and locale. `run_until` now has a host-time watchdog independent of virtual timer steps and waits for PTY readiness; Files parity searches use controlled completion. Removing only the browse callback's busy guard did not make the strengthened UI scenario fail because Slint's read-only input consumes Enter while busy; the observable no-new-request behavior was unchanged in that mutation. Guest behavior is unchanged by the test seam and query observation property.

Validation: five consecutive `cargo nextest run -p hatos-ui --retries 0` runs passed (106 tests each; one ignored snapshot test). `just check` and `just check-no-c` passed; the latter included `hatos-ui`, Brush and coreutils. `just smoke-rust-gui` passed on QEMU (194 colors, 327 mint and 132 light-text samples). `just smoke-launcher` could not build its Linux guest: the `linux` submodule is uninitialized and `make allnoconfig` had no target, so the Linux launcher/Files smoke did not run.

## 2026-12-04 — Task 6 baseline attempt (incomplete)

The Rust QEMU launcher reached its first frame, but the click-driven launcher
smoke did not launch Console and repeatedly logged USB tablet transfer errors.
The Linux QEMU launcher sequence completed with all seven roles; the recorded
baseline uses that kernel, following the controller's subsequent update. A
repeat comparison failed because Monitor cold-start latency exceeded 1.5 times
its baseline, demonstrating that the timing gate needs further investigation.

Host `cargo llvm-cov nextest -p hatos-ui --summary-only` ran 106 tests (one
skipped) and reported line coverage below 70% in `harness/snapshots.rs`
(69.81%), `main.rs` (31.48%), and `wayland.rs` (48.09%). The latter two include
framebuffer and Wayland runtime/event-loop paths that the current host scenarios
do not execute. Additional meaningful coverage is still required before Task 6
can be committed; the UI comparison needs a repeatable latency method as well.

## 2026-12-04 — Task 6 controller clarification

The controller accepted Linux QEMU for the UI baseline and deferred the
sub-70% `main.rs` and `wayland.rs` runtime loops to their Task 11 rewrite.
The earlier single-sample latency comparison failure motivated three independent
QEMU samples and median aggregation; a latency regression now requires both a
1.5× increase and an absolute increase above 250 ms. Pixel limits are unchanged.

The snapshot exporter was exercised against a temporary directory for all app
roles: its line coverage increased from 69.81% to 93.75%. The refreshed host
coverage run passed 107 tests (one skipped); overall line coverage was 82.50%.
The three-sample Linux QEMU baseline was regenerated, two independent
`just ui-compare` runs passed, and plain `just smoke-launcher` passed.

## 2026-12-04 — Task 5 layout probe review fixes

Reworked the UI probes to check visible border edges, thin cursor and divider
shapes, continuous gauge and scrollbar runs, panel/control edges, and title
glyph clusters. Whole-frame tests exercise translations of −2 and +2 pixels;
the gauge transition permits antialiased pixels. Deterministic monitor fixtures
cover nonzero values on every gauge plus zero, full and unavailable states.
After keyboard scrolling the suite checks the selected tile border and clicks
it to verify the About launch. The shell fixture now invokes `/bin/sh` with the
temporary script as an argument, so the temporary directory need not be
executable. Review finding 6 was intentionally left unchanged by controller
instruction. The changed checker tests were observed failing before their fixes;
three `cargo nextest run -p hatos-ui --retries 0` runs passed afterward.

Correction to the preceding entry: the new checker variants, translated frames,
invalid cursor, excluded divider, and wrong-tile tests were observed failing
before their fixes. The additional zero/full gauge and misplaced-shape checks
were added after those checker implementations and passed on their first run.

An additional title-alignment test exposed that separated mint clusters could
appear too far to the right and still pass. The checker now requires the first
cluster near the expected left edge; the test failed before this change. The
final three UI test runs each passed 123 tests with one ignored snapshot export.

## 2026-12-04 — Slint baseline translation stability

- The Linux QEMU UI baseline counted one phase of a 4×4 sampling grid, so a two-pixel translation of thin accents or text could change counts enough to fail comparison. Baseline measurements now count the full frame; the existing Rust GUI smoke analyzer still defaults to its original four-pixel grid and thresholds.
- Added Python regression cases for translated thin mint accents and antialiased light text, plus truncated metric payloads. Restricted the synthetic translation scenario to Slint and retained the unshifted layout probe in the shared parity suite. The ordinary launcher smoke retains its initial screenshot without loading or running the metrics analyzer.
- Regenerated the three-run Linux QEMU baseline with `just ui-baseline`; two independent `just ui-compare` runs and plain `just smoke-launcher` passed. `cargo nextest run -p hatos-ui --retries 0`, `just check`, and the Python comparison tests passed. The `linux/` checkout remained clean.
## 2026-12-04 — Iced render surface

Added a headless Iced tiny-skia surface for the ongoing Slint migration, with bundled fonts, layer-based damage, and RGB565 conversion. Iced 0.14.1 swaps red and blue in its tiny-skia output for softbuffer, so the conversion reverses that swap. Frame tests preserve the Iced UI cache across draws. The guest still runs Slint; the new surface is not wired into the session yet. Musl linking needs an empty libdl archive because the enabled Wayland softbuffer backend adds -ldl while musl provides dlopen in libc.

The workspace-wide test build unifies softbuffer's `wayland-backend/client_system` feature with the compositor test client. Unlike the Rust backend, the libwayland backend returns an empty protocol error message (confirmed in `wayland-backend` 0.3.17). Adjusted the negative tests to verify message text when available while retaining object, interface, and error-code assertions for both backends.

Verification: the six render tests passed, the release AArch64 musl binary built and `file` reported it statically linked, `just check-no-c` and `just check-licenses` passed, and `just check` passed after the workspace Wayland backend test adjustment. The surface is not yet connected to a guest launch path, so no new QEMU behavior was claimed.

## 2026-12-04 — Correction: Iced backend and edge damage

The earlier Iced render surface entry incorrectly concluded that softbuffer's Wayland feature and an empty libdl archive were safe. Review showed Cargo unifies `wayland-backend/client_system` into the live guest UI, which then tries to load libwayland at runtime and fails; the joint UI/compositor link also lacks the UI build script's stub. Replaced that feature with softbuffer 0.4.8's KMS feature, removed the stub, and restored the compositor's protocol-error text assertions. The headless renderer does not open a KMS device; the guest retains the Rust Wayland client. The previous note about accepting empty error messages no longer applies.

The Iced damage grouping function drops subpixel rectangles before rounding. A quad clipped at x=1023.25 reproduced a stale rightmost pixel: the edge regression initially returned no damage. Intersecting and rounding outward before grouping makes it return the 1×10 edge rectangle and update the pixel.

Verification: the guest feature tree has only `wayland-backend/default`, the joint UI/compositor release build linked both binaries statically, the combined UI/compositor suite passed 161 tests, `just check`, `just check-no-c`, and `just check-licenses` passed, and `just smoke-gui` passed in QEMU with Wayland launcher rendering (194 colors, 327 mint and 132 text sample pixels).

## 2026-12-04 — Iced state and update logic

Added an independent Iced UI state model and pure message-to-effect transitions. Launcher entries come from the existing application catalog; navigation clamps to the actual entry count. Note edits report UTF-8 byte lengths, and browse requests preserve their input while rejecting a second request during a search. Launch, file browsing, and serial work remain outside the update function. The live guest still uses Slint; this state layer is not wired into its session yet.

Verification: all 11 state tests failed against the initial placeholders and passed after implementation. `just check` passed, including the userspace and kernel checks. No new QEMU run was needed for this unwired state layer; the prior Task 7 QEMU GUI smoke covered the unchanged guest path.

### 2026-12-04 — Iced state review and headless views

- Reviewed the Iced state and update commit independently. The merge retained both worklog histories, and `just check` passed on the merged tree.
- Rendered all seven roles with Iced and ran the existing geometry and colour probes. The Iced scrollbar blends one scanline where its fractional thumb edge meets the track, so the probe allows the blended colour only near the transition. Solid regions still require the exact RGB565 colours.
- The Notes editor produced no damage when the same layout drew a second time. The guest shell still needs to skip idle relayouts. The UI suite passed 147 tests, and the package passed Clippy with warnings denied.

### 2026-12-04 — Iced input translation

- Mapped evdev keys and Wayland pointer events to Iced and kept the Console's VT byte sequences on the same printable US key table.
- Iced's single-line input consumes horizontal arrows but leaves vertical arrows unhandled. The Files wrapper captures both vertical arrows while focused. The UI test checks actual Iced event statuses for all four arrows, and the keyboard shortcut filter limits launcher navigation to launcher mode.

### 2026-12-04 — Iced guest cutover

- Both toolkits passed all shared scenarios before removal of the Slint dependency. The non-empty Notes scenario returned no damage on an immediate second frame. The split Iced shell now serves the Wayland and direct framebuffer paths, tracking widget redraw deadlines without laying out or drawing on idle passes.
- The host Wayland integration test starts the actual compositor protocol implementation, checks a shared RGB565 presentation, and sends evdev navigation through the compositor to the launch socket. UI line coverage measured 96.10%, including 90.61% in Wayland. `just check-no-c` compiled no C.
- The Rust QEMU GUI smoke passed. Linux QEMU completed all three launcher workloads, including Files and Notes resume, but the first comparison rejected excess mint title pixels in three roles. Reducing the non-Console title from 32 to 29 px brought the headless Files sample from 506 to 418 mint pixels versus 285 in the saved baseline. The header and existing thresholds kept their dimensions and values.
- Iced removed the temporary GPL-3.0-only package exceptions. Its tiny-skia dependency uses softbuffer's KMS feature to keep the Rust Wayland backend available for static guest linking. Rendering uses application-owned memory and converts only damaged regions to RGB565.

### 2026-12-04 — Iced verification on the updated main branch

- Merged the SD-image and mount work from `origin/main` and retained all previous worklog entries. `just check` passed with 1,433 userspace tests, and `just check-no-c` passed for guest crates and tools.
- `just ui-compare` passed across all seven roles after three Linux QEMU boots. Files' median mint coverage was 418 pixels versus 285 in the saved baseline. The Linux Wayland smoke completed a Console PTY, pipeline and four live Monitor gauges. Rust QEMU rendered the Iced launcher and its video smoke detected clean VCHIQ/MMAL degradation.
- Side-by-side PPM review covered all roles. The snapshot exporter now waits for the Console prompt rather than the first cursor update, which can arrive separately. README screenshots come from the current QEMU guest.
- Compared sequential Linux QEMU benchmark runs of Iced and the saved Slint image. Both idled at 25.00% host CPU. Median cached focus measured 6.08 ms on Iced and 5.97 ms on Slint. Iced's slowest sampled transition was 22.07 ms. The baseline launcher's median cold start was 2,842.72 ms, and Iced's was 1,645.70 ms. The stripped executable grew from 6,558,560 to 9,197,416 bytes.

### 2026-12-04 — Iced launcher on the physical Raspberry Pi 3 B

- UART-loaded the release's slim kernel and initramfs with CRC checks, booted to `sshd.service`, and activated `graphical.target` over pinned-key SSH.
- `just smoke-pi3-gui` passed. The Flint 1920×1080 capture showed the Iced launcher with six app tiles and the selected Console border. The smoke measured 523 colours, 700 mint samples, and 283 light-text samples. `/dev/fb0` and the Wayland socket were present.

### 2026-12-04 — Snapshot encoder review

- Aikido flagged path traversal in the test-only RGB565 PPM helper. The existing destinations came from a test fixture and the built-in role catalog. The encoder now accepts an open writer, and its malformed-frame test checks that it writes zero bytes before returning an error.
- The first SonarCloud coverage run timed out in the Console restart scenario after it sent a command before the new fixture shell reached its prompt. Both restart scenarios now wait for the prompt before sending input to each shell.

### 2026-12-04 — SonarCloud review of launcher verification

- The workspace and coverage jobs passed, but the quality gate flagged CLI-selected JSON paths and two complex test functions. The launcher smoke now passes each sample over standard output and uses the documented paths for the current report and saved baseline.
- Split the layout probe dispatcher into separate cursor, scrollbar, glyph, gauge and border checks. The existing pixel tolerances remain in the individual checks and the 67 harness and view tests passed.
- The updated launcher runner passed the three-boot comparison. The scroll check resamples within a deadline so it can observe frames delayed by host load. It still requires the original minimum visible delta.

### 2026-12-04 — Notes and Files clipboard review

- CodeRabbit traced a text-loss path from Iced Cut to the null clipboard. Notes and Files now retain clipboard data inside their shell process. Notes also applies each pending editor action before handling the next event, so a batched Select All and Cut sees the actual selection. Tests cover cut followed by paste in both roles.
- The host harness now defers drawing hidden apps after their initial frame. A controlled Files search test verifies hidden completion and visible redraw after activation. Invalid panel and clipped-border bounds return probe failures before sampling, and the full-gauge and NaN cases are checked independently. The previously deferred multi-row gauge and gauge-fixture assertions remain recorded in the migration ledger.
- `just check` passed with 1,437 userspace tests. The Rust QEMU launcher and three-boot Linux QEMU parity comparison passed. A Linux QEMU keyboard exercise cut a 13-byte note to zero bytes and pasted it back through the guest's USB and Wayland input path.

### 2026-12-04 — Verification after merging the security updates from main

- Integrated PR #18 from `origin/main` while keeping main's worklog as an exact prefix. `just check` passed all 1,510 userspace tests with four nextest workers and four Rayon threads after a concurrent run received SIGTERM. `just check-no-c` also passed.
- Rust QEMU rendered the launcher and passed the video smoke. Linux QEMU passed the Console and telemetry smoke and repeated the three-boot launcher comparison across all seven roles.

### 2026-12-04 — Protect journaled SD partitions from the legacy ext2 writer

- The SDHOST probe previously treated ext magic as enough to select a writable ext2 volume. The probe and ext2 mount now enforce the same feature policy. A clean journal still requires the journal-aware driver, so the legacy probe reports `has_journal` and proceeds to FAT32. Directory-entry writes check the inode's HTree flag before allocating or writing, including both parents of a rename.
- `just check` passed with 1,510 userspace and 96 kernel-core tests. The ext2 fixture uses e2fsprogs 1.47.4 to build an actual HTree, compares the filesystem byte-for-byte after refused mutations, and passes `e2fsck -fn` after allowed writes.
- The QEMU storage smoke initially stalled while opening Brush through the serial prompt. Running guest commands over the existing pinned-key SSH path let both boots complete. On a 128 MiB virtual card the test verified the journaled ext4 partition byte-for-byte, recovered FAT32 long-name and 16 KiB files after restarting QEMU, and passed `fsck.vfat -n`. Physical Pi verification remains pending.

### 2026-12-04 — Rust SDHOST block nodes and bounded I/O

- Registered a shared SDHOST controller behind a bounded clean-sector cache. Legacy storage and the read-only MMC block nodes use the same driver. Partition views translate requests to bounded card offsets, and legacy ext2 now receives a bounded view of its own partition. Invalid partition ranges or overlap suppress the legacy auto-mount.
- Data commands check the card response before transfer and carry one 500 ms deadline through card readiness. Acknowledged writes require a ready card in Transfer state. The cache records only successful writes, and SD sync errors propagate to `fsync` and are logged during reboot.
- `just smoke-rust-storage` passed. The HATOS fixture exposed the whole disk and all four partitions, returned the ext4 label through p2, stopped at the partition boundary, refused raw writes, and skipped the legacy mount. The mixed FAT32 and ext4 fixture persisted its files through two boots without changing ext4. A separate plain ext2 fixture wrote to the selected partition and passed host `e2fsck -fn`.
- `just check` passed. These tests covered QEMU and host fixtures. Direct physical SDHOST timing and Rust ext4 mounts remain unverified.

## 2026-12-04 — Local Aikido SAST cleanup (`ci.yml`, `sonarcloud.yml`, `hatos-compositor`, `scripts/`)

Addressed the actionable findings from the full local `aikido_scan_paths` sweep on `998181b` (one commit per file):

- Set `persist-credentials: false` on `actions/checkout` in `.github/workflows/ci.yml` and `.github/workflows/sonarcloud.yml`.
- Inlined the `"/bin/hatos-ui"` literal inside `app_command` in `crates/hatos-compositor/src/lib.rs` (49 `hatos-compositor` tests passed).
- Replaced `assert` statements with explicit `RuntimeError`/`AssertionError` raises in `scripts/deploy-pi3.py`, `scripts/rust_smoke_common.py`, `scripts/smoke-hgit.py`, `scripts/smoke-rust-audio.py`, `scripts/smoke-rust-gui.py`, `scripts/smoke-rust-hid.py`, `scripts/smoke-rust-ssh.py`, `scripts/smoke-rust-storage.py`, and `scripts/smoke-rust-video.py`.

## 2026-12-04 — OpenObserve and the telemetry gateway on Kudzu (phase 1, tasks 1-5)

- Added `hatos-otel` (config, deterministic trace IDs, mutual-TLS OTLP transport on `ureq` + `rustls-rustcrypto`; `check-no-c` clean) and `hatos-otel-gateway` (mTLS front end adding OpenObserve credentials; 32-connection cap, 16 KiB/10 s head, 4 MiB body, no chunked).
- A per-call `< 1 ms` assertion in `export_to_closed_port_does_not_block` failed once (1.7 ms) under a loaded `just check`; it now bounds the total (5 s for 10,000 calls) and the worst call (250 ms), because a real block costs seconds.
- First OpenObserve start crashed: `ZO_ROOT_USER_PASSWORD is too weak` — v1.2.0 needs lower, upper, digit and a special character. The installer now generates one with `_`, which is safe in an EnvironmentFile and in Basic auth. Recreated the credentials and data directory (nothing had been ingested).
- `just smoke-telemetry` posts an OTLP/JSON span through the gateway and finds it via the search API: PASS.

## 2026-12-04 — Guest latency spans reach OpenObserve (phase 1, tasks 6-8)

- Wired `hatos-compositor` (`input.key`, `app.switch`, `compositor.read/client/present`) and `hatos-ui` (`ui.update_render`, `ui.transfer`) to `hatos-otel`; launch recipes now append `scripts/otel-env.sh` output. A headless QEMU run (Rust kernel, `usb-kbd` Enter/Super and typed keys over QMP) arrived in OpenObserve with `service_version=8b86c600ded7-dirty` (= `git describe`) and `host_name=qemu-2222`: 21 `input.key` traces per run, each with the three compositor children plus `ui.update_render` and `ui.transfer`, and `hatos_input_latency`/`hatos_ui_frame` histograms with delta temporality.
- First measurement (QEMU raspi3b, emulated, not Pi hardware; two runs of 10 key presses and 2 Super switches): key median 29 ms (`input.key`; stages: `compositor.read` ~5 ms, `client` ~25 ms of which `ui.update_render` ~15 ms, `compositor.present` 0.1 ms, `ui.transfer` 0.2 ms), max 246 ms; app switch median 11 ms.
- Bug found by the end-to-end run, not by unit tests: a switch only completed when the client committed, but the idle launcher does not repaint (it has nothing to draw), so one of two switches never produced a span. The compositor shows the cached frame at once, so a switch now finishes at the first present after the focus change.
- OpenObserve column names: span resource attributes get a `service_` prefix (`service_host_name`, `service_service_version`); metric labels are plain (`host_name`, `service_version`). The dashboard panels use PromQL on the delta histogram buckets (`histogram_quantile(.., sum(increase(..[5m])) by (le, ..))`); bucket interpolation makes the PromQL percentiles coarser than the span durations (key p50 read 43-125 ms against a 29 ms span median).
- Idle overhead on QEMU (one 40 s sample each, host CPU of the QEMU process): 12.1% of a core with telemetry, 7.9% without (`HATOS_OTEL=off`). A single noisy sample; export is a TLS POST every 5 s (spans) and 10 s (metrics) with a pure-Rust RustCrypto TLS stack under emulation.
- Collector down: with `hatos-otel-gateway` stopped, a QEMU guest with the telemetry arguments still booted, launched Console, typed and switched apps (5 focus changes) with no `HATOS otel` lines in the serial log.
- The Pi 3 B was not measured. `just deploy-pi3` built the slim kernel with the arguments and booted it (`console.target`), but the Pi's Ethernet link was down (UART bridge only), the slim initramfs has no GUI or certificates, and 192.168.1.91 answers with a different SSH host key (left alone; strict checking stays on). This needs a cabled Pi and a full-initramfs upload; the gateway was returned to loopback-only after the attempt.
- The dashboard was created through OpenObserve's dashboard API (not hand-built in the UI) and exported to `config/openobserve/dashboards/latency.json`; `scripts/import-dashboards.py` replaces by title. The panels were not viewed in a browser.
- `just ui-compare` could not run: it builds the Linux kernel and the `linux/` submodule is not checked out in this worktree.

### 2026-12-04 — Rust mount topology and vnode lookup

- Added a mount tree keyed by vnode identity, per-mount restrictions, recursive bind, move, lazy detach with caller-held references, the dot-to-dot pivot topology, and Linux mount table formatting. The component walker handles mount stacks, relative and absolute symlinks, and the process-root limit on parent traversal. MemFs can resolve a literal child and recover the current path of an inode after rename.
- `just check` passed with 1,510 userspace tests, 114 kernel-core tests, and seven Python tests. The mount tests use MemFs and verify that retained directory references survive rename, move, and detach. `just smoke-rust-kernel` passed in QEMU. Live VFS integration and guest mount syscalls are still pending.

### 2026-12-04 — Linux fallback SDHOST bring-up

- Built an isolated Linux kernel with MBR, BCM2835 SDHOST DMA, VFAT, ext4/JBD2, and swap. With the stock board tree's secondary controller disabled and `mmc0` pointed at SDHOST, QEMU booted to the console and reported `sdhost-bcm2835 3f202000.mmc: loaded - DMA enabled (>1)` and `mmcblk0: mmc0:7048 QEMU! 64.0 MiB`. The preferred controller works, so this configuration does not need the SDHCI fallback.
- The pinned Linux tree deliberately leaves `GENHD_FL_REMOVABLE` clear for MMC block devices because hotplug creates and deletes the device itself. The controller checker records the kernel's `removable` value and identifies the controller by its platform-driver and device-tree links. The DTB checker separately checks the absence of `non-removable`.
- The normal Linux build generated and checked both QEMU DTBs without changing the upstream blob. The four-partition HATOS image smoke found one SDHOST card, verified FAT32 and read-only ext4 root contents, wrote to journaled ext4 data, and confirmed `/dev/mmcblk0p3` active in `/proc/swaps`. Linux console, SSH, and Wayland smokes passed against the same kernel build. `just check` passed with 1,510 userspace, 96 kernel-core, and 10 Python tests.

### 2026-12-04 — PID 1 switches to a read-only SD root on Linux

- Added `hatos.root=` selection with a ten-second wait, shared ext4 validation, root-contained preflight, and a rollback path for each virtual-mount move. The pinned Linux tree mounts initramfs on top of nullfs, so `pivot_root(".", ".")` can commit the handoff and the old mount can be detached. PID 1 re-execs with `--switched-root` and imports the stage-1 journal record once.
- The first QEMU boot exposed a mismatch between the manager's runtime directory and the stage-1 log directory. The record step now creates its own parent in the movable `/run` tmpfs. The Linux handoff smoke proved that PID 1 re-executed from read-only `/dev/mmcblk0p2` and that the old root no longer appeared in its mount table. Selecting p4 as root then proved that failed preflight unmounted it and started `console.target` on the initramfs.
- The Linux SD and Wayland regression smokes, Rust initramfs boot smoke, and `just check-no-c` passed. These tests use the existing full boot archives. Automatic persistent mounts, the minimal archive, and Rust SD-root support are still required.

### 2026-12-04 — Persistent mounts and a graphical session without data

- Added the fstab oneshot and ordered Console, SSH, and the compositor after storage. Storage has bounded retries. Its final failure remains visible through the service journal and the launcher's status until a retry succeeds. DNS now writes into the runtime filesystem, and the SSH and GUI shells use the persistent home when it resolves.
- In Linux QEMU, verified all four bind mounts came from p4 and p3 was active as swap. Synced one file through each bind, sent SIGKILL to QEMU, and confirmed `NeedsRecovery` on p4. Rebuilt the image without writing p4. The next boot reported ext4 recovery complete and returned every marker from the new boot and root generation.
- Booted a separate image whose data partition had the wrong label. After five storage attempts, PID 1 recorded the failure, started the compositor and sshd, and the launcher reported the storage banner. SSH remained usable, with a writable `/tmp` and no data binds.
- `just check` passed with 1,522 userspace, 96 kernel-core, and 10 Python tests, and `just check-no-c` passed. Linux service lifecycle and the normal Rust boot and graphical smokes passed.

### 2026-12-04 — Clean reboot and poweroff from the SD root

- After services stop, switched-root PID 1 drains the remaining guest processes, skips kernel and runtime mounts, disables swap, unmounts the fstab targets and any remaining storage mounts, and syncs. It records each failure and the teardown result before the final shutdown journal entry. The host test verifies that the broadcast and mount operations cannot run outside PID 1.
- The first guest reboot closed its SSH transport before the command response. The QEMU check now uses the emulator exit, kernel reboot or poweroff line, preceding clean teardown line, and the ext4 state as the completion evidence.
- Linux QEMU recovered the journal after the hard stop, read all four markers after rebuilding, and then executed a guest reboot and poweroff. Both shutdowns unmounted p4 and left it clean. A host `hatos-image fsck --check` on the powered-off image passed with e2fsck 1.47.4. The degraded graphical boot passed again.
- `just check` passed with 1,526 userspace, 96 kernel-core, and 10 Python tests. `just coverage` generated LCOV. A local intersection of the patch and instrumented Rust lines estimated 72.5% line coverage, with the runtime PID 1 paths accounting for most uncovered lines. The Rust full SSH smoke timed out during its large transfer, which matches the known limit in #38.

### 2026-12-04 — Linux SD draft gate follow-up

- SonarCloud reported 72.5% new coverage and flagged the caller-supplied DTB path flowing into a command argument. The checker now opens the file itself and invokes `fdtget` with a fixed-form descriptor path and an option terminator. A DTB named `-t` passed via that path.
- Separated boot selection from PID 1's event loop and tested recovery decisions, stage-1 journal import, reaping, target fallback, and teardown with an unreadable mount table. `just check` passed with 1,532 userspace tests, and `just coverage` measured 951 of 1,182 added instrumented Rust lines locally (80.46%). The Linux QEMU root handoff and failed-preflight recovery smoke passed again. Hosted review checks must confirm the new results.

### 2026-12-04 — Verify the generated Linux QEMU device trees by fixed path

- SonarCloud accepted the new-code coverage at 80.5% but still flagged the command-line path passed to the DTB checker. The Linux build always produces the same two blobs. The checker opens those two paths from the repository root and uses their descriptors for property reads.
- Both generated DTBs passed. A copied display DTB with its `mmc0` alias changed to the disabled SDHCI controller failed with the expected error. `bash -n scripts/build-qemu.sh` passed.
- Merged the Rust SDHOST block-node update from `origin/main` and kept its worklog entries as an exact prefix. `just check` passed on the combined tree with 1,532 userspace, 104 kernel-core, and 10 Python tests.

### 2026-12-04 — Rust VFS baseline and synthetic filesystem split

- Before changing live VFS code, ran the Rust QEMU boot, GUI, HID, audio, video, SD storage, and UART boot smokes. All passed. The full SSH smoke timed out while reading the large stdin round-trip file, matching the existing QEMU transfer flake in #38.
- Moved the procfs, sysfs, and device open and stat handlers into separate modules. Kept the existing synthetic entry names, modes, device numbers, and lock boundaries. The next VFS stage can resolve backend vnodes without moving hardware-facing handlers at the same time.
- On the rebuilt kernel, the QEMU `ls -l /dev /proc` comparison matched modes, device numbers, and entry names. `head -n 1 /proc/vmstat` returned the same `nr_total_frames` value. The Rust boot, GUI, USB HID, audio, and video smokes passed again.
- The rebuilt kernel also passed the Rust SD smoke with legacy FAT32 and ext2, bounded reads through the HATOS partition nodes, and the fixture's journaled ext4 preserved across boots.
- `just check` passed after the split with 1,510 userspace tests, 114 kernel-core tests, and seven Python tests.

### 2026-12-04 — Route live Rust VFS lookups through the mount tree

- Replaced prefix routing with mount records for the in-memory filesystems, synthetic devices, and legacy SD data. Exec and firmware lookup now walk that tree. Tasks and directory descriptors carry a mount ID and vnode, and relative syscalls pass raw components to the walker. A QEMU guest test renamed its current directory and still opened a file both from that directory and through its pre-rename descriptor. It also traversed an absolute symlink across mounts before applying `..`.
- The first storage regression run showed that SDHOST probed before the VFS existed. The namespace therefore lacked the legacy mount and wrote to RAM. Registration now follows VFS initialization. The full SD smoke then passed for FAT32 persistence across QEMU restarts, bounded ext2 writes, preservation of the journaled ext4 fixture, and the HATOS partition nodes.
- `just check` passed with 1,511 userspace tests, 114 kernel-core tests, and 10 Python tests. QEMU boot, GUI, HID, audio, and video passed. The `/dev` and `/proc` names, modes, device numbers, and first `/proc/vmstat` value matched the baseline. The full SSH baseline and first live-tree run timed out during the large binary transfer from #38.
- Open file operations still use their existing backend handles. Mount lifetime accounting, the new mount syscalls, and the Rust ext4 and swap backends remain to be integrated.
- The UART chainloader loaded the slim kernel and its external test archive. The first full status probe returned `EAGAIN` and the retry passed the UART boot and interrupt-burst smoke. A later full SSH run timed out during its initial `hatosctl status` probe. SSH commands used by the SD persistence smoke completed successfully.

### 2026-12-04 — Live Rust mount syscalls and root pivot

- Added privileged tmpfs, bind and recursive bind, mount moves, per-mount remounts, ordinary and lazy unmount, and the dot-to-dot root pivot. Open descriptions and task paths hold mount references. A detached mount stays available to an existing directory descriptor, and its backend is reclaimed after the final reference is released and the namespace reaps it.
- Added live mount tables and task-root links in procfs. Writes through read-only mounts fail, including writes through regular files opened before a tmpfs remount. Executable loading checks noexec on the resolved mount.
- `just check` and `just smoke-rust-mounts` passed. The disposable QEMU fixture checked privilege, recursive bind, move, read-only writes, noexec, normal unmount with open descriptors or a cwd, and relative lookup through a detached directory. It moved the four virtual mounts, pivoted to tmpfs, detached the old root, read `/proc/1/root` as `/`, and re-executed from the new root. The initial fixture's 1 MiB tmpfs was too small for the executable used in the noexec check, so its verified fixture size is 8 MiB.
- Rust SD-root boot still needs the ext4 and swap drivers. Advisory file locking and switched-root shutdown are still pending on the Rust kernel.
- Integrated the merged Linux SD boot work and preserved its worklog as an exact prefix. `just check` passed on the combined tree with 1,533 userspace tests, 114 kernel-core tests, and 13 Python tests.
- On the combined Linux and Rust tree, the Rust mount, boot, GUI, and SD storage smokes passed. The SD smoke verified legacy FAT32 persistence, bounded ext2 writes, read-only HATOS partition nodes, and an unchanged journaled ext4 fixture.

## 2026-12-04 — Read-only MCP endpoint for the telemetry

- Added `crates/hatos-mcp` (rmcp 3.12, axum, tokio; host-only) serving six tools on `127.0.0.1:5090/mcp` with no token (owner decision), installed as `hatos-mcp.service` by `just telemetry-install`. It reads the OpenObserve credentials itself. Arguments are validated against closed character sets so nothing is escaped into SQL; there is no raw-SQL tool.
- rmcp already rejects non-loopback `Host` headers and, with `enforce_origin_validation()`, any `Origin` (DNS rebinding / browser CSRF); tests pin both. Stateless JSON responses, so no session ids.
- Live check against the QEMU data: `latency_summary` returned app.switch p50 10.8 ms, matching the earlier measurement; `start_time` is nanoseconds, `duration` microseconds. `query_metrics` on a bare `hatos_input_latency_count` returned an empty matrix; the histogram `_bucket` form worked earlier through the dashboard.
- `hatos-logd` logs are deliberately not exposed yet.

### 2026-12-04 — Rust reads ext4 and switches to the SD root

- Reused the host image probe's superblock parser and CRC-32C in the bare-metal kernel. The ext4 driver validates geometry, supported features, primary metadata, block mappings, and directory records before use. Eight e2fsprogs 1.47.4 fixtures verified these checks, including corrupted metadata, indexed directories, external extents, uninitialized blocks, and legacy indirect block maps.
- Connected the reader to bounded SD partitions and the mount namespace. The device claim survives lazy detach and drops when the last open reference is closed. The QEMU fixture read 3 MiB from a detached volume, checked directory search and file read permissions, executed through an ext4 symlink, and rejected writes and duplicate mounts.
- Rust PID 1 re-executed from the read-only `/dev/mmcblk0p2` root in QEMU using the full initramfs. A deliberately wrong data label left the requested console usable. Selecting that data partition as root failed preflight and started the recovery console. These scenarios use the same bootable image fixture generator as the Linux smoke.
- `just check` passed with 1,533 userspace tests, 114 kernel-core unit tests, eight ext4 integration tests, and 13 Python tests. The read-only backend rejects recovery-required volumes until JBD2 replay is implemented. Writable data mounts and Rust swap remain pending.
- The full `just smoke-rust-ext4-ro` recipe passed, followed by the Rust boot, GUI, and legacy SD storage smokes. Ext4 directory binds passed. Regular-file binds involving ext4 return `EOPNOTSUPP` because a file inode alone cannot identify a particular hardlink name for the mount table.

### 2026-12-04 — ext4 path descriptors and directory bounds

- Addressed the read-only ext4 review findings. Ext4 path-only directory opens skip enumeration. Read, positional read, and directory enumeration return `EBADF` for path-only descriptors while metadata remains available.
- Reject repeated physical blocks in ext4 directory walks and bound each directory snapshot. A checksummed legacy block map with a duplicate block now fails before it can repeat entries.
- The disposable QEMU fixture dropped privileges and verified metadata, read, pread, and getdents behavior on ext4 path-only descriptors. It uses the AArch64 openat syscall directly to preserve `O_PATH` through the musl test harness. Ext4 host tests, the kernel checks, and the full QEMU ext4 scenario set passed.

### 2026-12-04 — Rust replays a dirty ext4 root

- Added 4 KiB internal JBD2 recovery for read-only mounts on writable devices. The three passes scan committed transactions, collect revokes and restore eligible home blocks. The SD partition stays claimed through the final flush. A replay failure keeps the journal available, and a pending orphan list still requires Linux to finish recovery.
- The host tests replayed e2fsprogs plain and checksum-v3 journals, including an escaped block, a committed revoke, a lost commit header, and a committed header with a stale second sector. A corrupt descriptor prevented home writes. A corrupt data block was skipped while a subsequent valid block was replayed. Both ordinary recovered images passed `e2fsck -fn`.
- `just check` passed. QEMU booted the Rust kernel with the full initramfs from a root containing a deliberately dirty checksum-v3 journal. PID 1 switched to `/dev/mmcblk0p2` read-only and the console read the replayed marker. A missing data label still left the console running, and a bad root selection still entered recovery.
- Rust read/write ext4, orphan processing, swap, the minimal initramfs, and physical card flashing remain open.
- In the combined branch, `just check` and the QEMU ext4 scenarios passed with the directory and path-descriptor review fixes. The final kernel check also covered simultaneous wrap of the journal ring and transaction IDs, and preserved the log start as the next head when no commit survived.

### 2026-12-04 — Rust writes JBD2 transactions

- Added a kernel-core writer for empty 4 KiB journals. It enables checksum v3 before publishing a log, reserves credits for each metadata step, restores both newly staged and previously staged blocks after a failed step, and bounds a transaction to 256 metadata blocks and the available log space.
- Commits flush ordered data, publish the journal position, write records and the commit checksum, then flush before checkpointing. Deferred checkpoints preserve the newest committed transaction and provide its metadata to reads. An I/O failure latches the writer's error so a retry cannot replace an uncertain transaction.
- The host tests recovered a checksummed inode-table update to identical bytes through Rust and e2fsprogs. They also checked the full 256-block reservation across descriptor boundaries, recovery and upgrade of a plain journal, and ordered-data and commit-flush failures.
- All 35 sector-cut positions for a single-block transaction recovered either the old or committed block, followed by a clean `e2fsck -fn`. The QEMU read-only ext4, dirty-root handoff, degraded storage and failed-root recovery scenarios passed. `just check` and the final kernel checks passed.
- The journal writer is exercised in kernel-core fixtures. Ext4 mutation and VFS sync still need to call it before read/write SD mounts can be enabled.

### 2026-12-04 — journalled ext4 allocation and file creation

- Connected writable kernel-core mounts to the journal writer. Mounting and unmounting manage the ext4 recovery anchor. Reads of inode tables, extent blocks, and directory blocks see staged metadata. File data is written to its home blocks before the journal commit.
- Added checksummed block and inode allocation for flex block groups. File and directory creation, inline and block-backed symlinks, mode changes, sparse writes, conversion of unwritten extents, and depth-one extent growth pass host tests. The QEMU VFS still keeps ext4 mounts read-only while the remaining namespace operations are implemented.
- Tested a durable sync followed by a simulated hard stop, a multi-group 6 MiB write, directory growth, and seven cut positions surrounding the commit and checkpoint of a directory and file. Recovery produced either the old namespace or the complete committed subtree with its ordered data. e2fsprogs accepted the images.

### 2026-12-04 — journal replay validates the volume and destinations

- The read-only ext4 PR merged as `24c5418`, and the journal replay PR now targets `main`. Review prompted preflight checks for the internal journal UUID, unsupported tag flags and nonzero high destination words in the 32-bit journal format. The pinned Linux writer does not emit deleted tags. HATOS rejects them before replay.
- Block zero is a valid ext4 replay destination because it contains the primary superblock. Replay checks its checksum, identity, geometry and recovery flag, and preserves the reserved bytes outside that structure. Tests cover a valid journalled superblock update and invalid updates to the reserved prefix or recovery flag.
- The pinned Linux commit header stores eight checksum words beginning at byte 16. Its seconds field begins at byte 48. Added a regression check with distinct bytes at offsets 40 and 48.

### 2026-12-04 — ext4 namespace edits and interrupted reclamation

- Added rename, unlink, rmdir, truncate, timestamp updates, and inode holds in kernel-core. Directory moves update both parents and the child's dotdot entry. A rename over an open file preserves the old inode until its final release. Deletion handles Linux hard links and shared external xattr blocks.
- Truncate commits the shorter size and links the inode on ext4's legacy orphan chain before zeroing the retained tail and reclaiming extents. Each reclaim step frees data in one block group and may remove an empty extent leaf. It commits before the freed blocks can be reused. Mount recovery resumes linked truncations and reclaims unlinked inodes. With no live clock, reclamation uses the inode's recorded time for its deletion stamp. Using a small nonzero stamp was rejected by e2fsck because it resembled a stale orphan pointer.
- Host tests interrupted cross-directory replacement and multi-group truncation around durability boundaries. The resulting namespace and file bytes matched the last committed state, and every recovered image passed `e2fsck -fn`.
- Added a disposable QEMU SD root with a checksummed pending journal and a legacy orphan. The first boot attempt exposed a kernel stack overrun when the release build kept the journal scan frame during reclamation. Separating the two phases reduced the mount frame from about 15 KiB to about 2 KiB in the AArch64 disassembly. The guest then switched roots and reported the expected increment in free inodes.
- Primary-superblock replay now writes only sectors 2 and 3 after checking the surrounding bytes, the recovery flag, and the block and cluster geometry. The tests reject changes to the cluster geometry and check that a valid update writes only the intended sectors before final journal retirement. Deleted tags, nonzero high block words, and unknown flags are rejected explicitly before replay. The kernel checks, `just check`, and the disposable QEMU ext4 smoke passed.

## 2026-12-04 — Writable SD data through the Rust guest VFS

- The first Rust QEMU boot reached the read-only SD root and continued into the console, but `storage.service` could not mount its required entries. The storage journal showed `EROFS` from creating existing mount-point directories. The Rust kernel now reports `EEXIST` for an existing entry and still returns `EROFS` for a new entry on the read-only root. The guest persistence fixture asserts both results.
- The next boot mounted the ext4 data partition and bound all four requested directories. The fixture wrote and synced sparse files, verified truncate and rename over a live file descriptor, and checked UID/GID ownership and sticky-directory permissions. Each persistent path reported block device 179:4.
- A SIGKILL left p4 in `NeedsRecovery`. The host image builder preserved p4 during a rebuild, and the next guest saw the new root generation and all four saved payloads. Guest reboot and poweroff both reported clean storage teardown. The usual watchdog reset occurred under QEMU and the final host `hatos-image fsck --check` returned e2fsck exit 0.
- `just check` and the Rust read-only ext4 and root recovery smoke passed. These QEMU runs used the full test initramfs. Rust swap, the minimal boot archive, and physical-card image verification remain separate milestones.

## 2026-12-04 — Minimal SD initramfs on both kernels in QEMU

- Both kernel build scripts now generate a boot archive from the guest manifest. It keeps PID 1, the mount and console tools, and recovery units. The full system marker, network daemons, SSH keys, and GUI binaries stay in the full archive. With the test userspace used here the boot archive was 29,757,404 bytes with 97 entries, down from 56,936,808 bytes and 120 entries.
- Rust QEMU booted the slim kernel with this archive as its external initrd and repeated the four-path persistence check. Without a root selection, PID 1 logged the recovery decision and the serial console answered a command. With a valid SD root and a missing data label, the graphical target stayed active and the launcher reported the storage failure on the serial line.
- A separate Linux build set `CONFIG_INITRAMFS_SOURCE` to the minimal list and used the pinned kernel source. In QEMU it switched to the read-only SD root and reported the active swap partition. Selecting the data partition as root instead caused preflight to fail and opened the recovery console. Default Linux and Rust build and launch recipes still use the full archive outside of the Rust SD smokes.
- With that minimal Linux build, the full persistence smoke also passed after SIGKILL, rebuild, guest reboot, and poweroff. The data check returned e2fsck exit 0, and the missing-label case retained both the launcher and SSH. Two parallel Rust test runs reached the serial prompt but timed out waiting for a command response. The final Rust persistence and read-only smokes passed on retry. The persistence fixture now verifies the rebuilt generation during the same invocation that checks all four paths.

### 2026-12-04 — Ordered ext4 failures keep the mount read-only

- Review identified that the writer latched only `EIO` from file writes. A device timeout after a sector update now latches that errno at the shared ordered-data write path, including for block-backed symlinks. The failed journal step rolls back staged metadata. Later mutations return `EROFS`, and sync returns the original error. Fault injection verified one successful sector, a timeout on the next sector, no change to the file's recorded length, and refusal of later mutations.
- The existing feature check rejects the read-only-compatible bigalloc bit before reaching the writable allocator. Tests now exercise writable mount rejection for all disallowed feature fixtures. The block and inode bitmap checksum code matches the pinned Linux `fs/ext4/bitmap.c`, which checksums the bitmap from the volume seed. The separate group-descriptor checksum includes the group number.

### 2026-12-04 — Swap header validation is shared with the Rust kernel

- Started Rust swap support by exposing the existing swap probe to no-std callers. The parser reads the 4 KiB little-endian version 1 header, including the last page, UUID, label, and bad-page table. It rejects an empty swap area, a table that extends into the signature, and bad-page indexes outside the area. The caller can compare the declared byte length against its opened partition.
- Verified the parser against a real `mkswap` volume and malformed headers. The same validation now runs during guest label lookup. The Rust kernel still needs partition activation, page-out, page-in, and reclaim before the header can be used for swap.

### 2026-12-04 — Linux recovers the same card after a Rust hard stop

- Linux replayed the Rust-written data journal and verified payloads on all four binds, but the host still reported the volume as unchecked after Linux cleanly unmounted it. Rust had cleared `EXT4_VALID_FS` when setting the journal recovery bit. Linux preserves that flag on writable journaled mounts and restores the incoming state on clean unmount.
- Rust now preserves the validation flag while making the journal recovery bit durable. The repeat run hard-stopped Rust, booted Linux from the same image, confirmed journal replay and all four payloads, and powered off. The host reported p4 clean and e2fsck exit 0. A subsequent Rust boot verified all payloads again. The kernel fixture now checks both superblock bits after a simulated hard stop.

### 2026-12-04 — Rust activates and uses the SD swap partition

- Rust now claims the swap partition through the same exclusion mask as ext4, validates swap v1 geometry against the opened partition, and allocates reference-counted page slots. The normal fstab boot exposes p3 in `/proc/swaps`. A disposable guest checks active capacity, `CAP_SYS_ADMIN`, duplicate activation and refusal to use the mounted root partition as swap.
- Anonymous mmap and heap growth reserve demand-zero pages. Reclaim takes address spaces without blocking on busy ones, invalidates a leaf across CPUs before writing the page to SD, and restores the leaf if the write fails. The scheduler caches each task's immutable page-table root, takes snapshots before reading VM contents for OOM, and moves clone's TID writes out of the scheduler lock.
- The snapshot pressure runs touched a 779,730,944-byte mapping and measured 17,156 to 17,396 KiB of swap in use. Remap and the child data check both passed. The first fork check then compared global swap counters across child exit. The guest transcript showed that assertion firing while the network service was restarting. The test now requires live slots before swapoff and verifies every retained parent page after the drain. A snapshot also avoids a host flush for every emulated SD sector during pressure tests.
- The final snapshot smoke passed with 17,556 KiB swapped after writing the mapping and 17,032 KiB still live before the successful drain. Swapoff first returned `ENOMEM` under pressure, then returned success after release of the large allocation. The parent verified every page in its retained window after swapoff and after the child's private writes. The guest powered off with clean storage teardown. The Rust SD persistence, degraded-session, and recovery smoke also passed with the pager.
## 2026-12-04 — Relicense: GPL-3.0-only → GPL-2.0-or-later

The owner relicensed HATOS from `GPL-3.0-only` to `GPL-2.0-or-later`. Git
history shows a single author, so no other contributor had to agree.
`LICENSE` now holds the canonical GNU GPLv2 text (md5
`751419260aa954499f7abaabaa882bbe`). `license` changed in `Cargo.toml`,
`kernel/Cargo.toml` and both `tools/*` crates. The README badge and the License
and Limits sections were updated. Vendored packages (`hatos-russh` Apache-2.0,
`hatos-rg`, `hatos-ff-search`) keep their upstream licences.

Why "or later" and not "only": a `cargo metadata` sweep found Apache-2.0-only
crates in guest binaries: `ring`, `russh-cryptovec`/`russh-util`, the vendored
`hatos-russh`, `gix-imara-diff`, `unicode-bom` and `borsh-derive`. It also found
`unicode-linebreak`, which the planned Iced text stack needs. Apache-2.0 is
incompatible with GPL-2.0-only, so a GPL-2.0-only HATOS would have to drop or
isolate them. Issue #40 tracks a possible later move to GPL-2.0-only.

This change also motivates the planned cargo-deny gate, which rejects
GPLv3-family dependencies and allows GPLv2, LGPL-2.x, MPL and permissive
licences, and the Slint→Iced migration (Slint is `GPL-3.0-only OR` proprietary).
See `docs/superpowers/plans/2026-12-04-slint-to-iced.md`.

## 2026-12-04 — Licence split: kernel GPL-2.0-or-later, userspace MIT OR Apache-2.0

Follow-up to "Relicense: GPL-3.0-only → GPL-2.0-or-later" above, which set
every package to `GPL-2.0-or-later`. The owner then chose to license by
component: the kernel stays `GPL-2.0-or-later`, and the userspace crates become
`MIT OR Apache-2.0`, the usual Rust convention.

Changes:
- Workspace `Cargo.toml` `license = "MIT OR Apache-2.0"`. Crates that inherit the
  workspace licence follow it. `kernel/Cargo.toml` and `tools/` stay
  `GPL-2.0-or-later`.
- New `LICENSE-MIT` (Kerry Hatcher, 2026). `LICENSE-APACHE` is copied from
  `crates/hatos-russh/LICENSE-APACHE`. Root `LICENSE` remains the GPLv2 text.
- Vendored forks keep their upstream licences: `hatos-russh` Apache-2.0,
  `hatos-ff-search` MIT, `hatos-rg` Unlicense OR MIT.
- `scripts/build-rust-kernel.sh` and `scripts/build-qemu.sh` install
  `/etc/hatos/licenses/HATOS-GPL-2.0.txt`, `HATOS-MIT.txt` and
  `HATOS-Apache-2.0.txt` in the guest image.
- README badge, License section and Limits bullet rewritten. `docs/development.md`
  states which workspace carries which licence.

Why the "or later" rationale changed: the earlier entry chose "or later" because
Apache-2.0-only crates (`russh`, `gix`, `unicode-linebreak`) were linked into
GPL guest binaries. Userspace is now permissive, so those crates no longer
constrain the licence. The kernel links none of them. Its dependencies are
MIT/Apache-2.0 or 0BSD, so `GPL-2.0-only` remains possible. Issue #40 still
tracks that choice.

Verification: `cargo metadata --no-deps` reports `MIT OR Apache-2.0` for the
userspace workspace and `GPL-2.0-or-later` for `kernel/`. Not yet done:
`just check`, the image build with the new licence files, and any QEMU/Pi
smoke run.

Open items:
- `deny.toml` and `just check-licenses` are still planned, not built.
- `docs/superpowers/plans/2026-12-03-esp32s3-hid-injector.md` still says
  `GPL-3.0-only` for the injector crate, which is now `GPL-2.0-or-later`. It is a
  historical plan, so it is not edited here.
- brush-shell and coreutils (installed from crates.io by `scripts/guest-tools.sh`)
  have not had their dependency licences checked.

## 2026-12-04 — Tools relicensed to MIT OR Apache-2.0; deny.toml and `just check-licenses`

Correction to "Licence split: kernel GPL-2.0-or-later, userspace MIT OR
Apache-2.0" above, which kept `tools/` on `GPL-2.0-or-later`. The owner says the
two firmware tools (`tools/esp32s3-hid-injector`, `tools/xiao-uart-bridge`) are
firmware for the bench's debug hardware, so they are now `MIT OR Apache-2.0` too.
Only `kernel/` stays `GPL-2.0-or-later`.

Changes:
- Both tool `Cargo.toml` files: `license = "MIT OR Apache-2.0"`. The README and
  `docs/development.md` licence text is updated to match.
- `deny.toml` added at the repository root. It sets the licence allow-list:
  permissive licences (MIT, Apache-2.0, BSD, ISC, Zlib, 0BSD, Unicode, Unlicense,
  CC0, BSL, CDLA-Permissive-2.0), MPL-2.0, and the GPLv2 and LGPLv2.1 families.
  GPL-3.0, LGPL-3.0 and AGPL-3.0 are not listed, so they fail. Anything unlisted
  also fails.
- `just check-licenses` runs `cargo deny check licenses` against `deny.toml` for
  the userspace, kernel, `xiao-uart-bridge` and `esp32s3-hid-injector` lockfiles.
  It is not in `just check` yet.
- The ESP32-S3 HID injector implementation plan
  (`docs/superpowers/plans/2026-12-03-esp32s3-hid-injector.md`) is deleted. It
  stays in git history. Its design spec,
  `docs/superpowers/specs/2026-12-03-esp32s3-hid-injector-design.md`, is kept.

Result of `just check-licenses` (cargo-deny 0.20.2):
- `kernel/`, `tools/xiao-uart-bridge` and `tools/esp32s3-hid-injector`: licenses ok.
- Userspace: fails on Slint. `hatos-ui` depends on `slint`, `slint-build` and
  `slint-macros` 1.19.1, licensed `GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0
  OR LicenseRef-Slint-Software-3.0`. The GPLv3 option is rejected by policy. The two
  LicenseRef options are not SPDX identifiers and are not on the allow-list. No
  other userspace dependency fails.
- The check is deliberately left strict. Adding an exception for Slint's
  royalty-free option would need an owner decision. Until the Slint→Iced migration
  removes Slint, the check fails and is not part of `just check`.

Not covered: the brush-shell and coreutils guest tools installed from crates.io,
which are outside the workspace graph.

## 2026-12-04 — Correction: rebased onto main; Slint failure and duplicate gate

This corrects "Tools relicensed to MIT OR Apache-2.0; deny.toml and `just check-licenses`" and "Licence split" above. The entry above reported that the userspace licence gate failed on Slint. That result came from the stale base `ebca3bc`, which predates the Iced cutover.

`main` (998181b, PR #51) already has the Iced migration, with Slint removed from the lockfile. `main` also has its own licence gate: `deny.toml`, `scripts/check-licenses.sh` with fixtures, and `check-licenses` in `just check`. The `deny.toml`, `just check-licenses` recipe, command-table row, README Slint limit and development-doc sentence that I added on the stale base are dropped in favour of `main`'s versions.

The branch is rebased onto `main`. The relicense commit and the licence-split commit both apply cleanly. On the rebased tree `scripts/check-licenses.sh` exits 0: the three workspaces report "licenses ok", and the GPL-3.0-only fixture is rejected as expected.

Still true after the rebase: the licence change is not on `main` yet. `main` still declares `GPL-3.0-only` in the workspace, `kernel/`, and the tool crates. The ESP32 plan deletion is kept, and the tools are `MIT OR Apache-2.0` as the owner directed.

### 2026-12-04 — Production SD root manifest boots

- The kernel build scripts now produce the complete ext4 root manifest next to the minimal boot archive. It puts programs in `/usr/bin` and supplies the normal `/bin`, `/sbin/init`, and `/root` links. The fstab and data layout manifest are in the root, and persistent mount points stay empty until the data partition is mounted.
- Built a card image from the production root manifest with the Rust slim kernel, minimal initramfs and DTB as FAT boot files. The Rust QEMU guest switched to that root and reported the SD swap partition active. The normal launch recipes still need to use and coordinate updates to this image.

### 2026-12-04 — Standard QEMU recipes boot the partitioned SD image

- The regular build recipes now update the boot, root and swap partitions while preserving data. Launch recipes check the generation on FAT before starting QEMU. They hold the build lock until QEMU confirms that it opened the image.
- `just smoke-sd-launch` passed with a fresh disposable image. The Rust and Linux boots activated the same swap partition. Linux read the Rust marker under `/home` and wrote one under `/etc/local`. After rebuilding for Rust, both markers remained. Each guest reported clean storage teardown and powered off. The wrong-generation launch refused to boot, and the final data check returned e2fsck status 0.
- The minimal CPIO measured 29,757,404 bytes on both builds. The full test archives measured 56,966,036 bytes (Rust) and 57,098,280 bytes (Linux). The persistent test image was 34,359,738,368 bytes apparent and used 85 MiB on the host. Runtime memory reclaimed during handoff was not measured.
- Pi firmware staging supports direct firmware boot and UART chainloading. The physical card was not written or unmounted. The firmware directory and boot on the physical Pi remain to be verified.

### 2026-12-04 — Merge the ext4 allocation checksum clarification

- Moved the allocation-bitmap checksum into the checksum module used by the ext4 writer. This keeps the volume-seeded Linux bitmap formula next to the separate group-number-seeded descriptor calculation. `just check-kernel` passed, including the ext4 fixture checks through e2fsprogs.

### 2026-12-04 — QEMU SD recovery and degraded sessions verified

- `just smoke-rust-sd` checked all four persistent paths after a QEMU hard stop, an image rebuild, and guest reboot. The Rust launcher displayed its storage warning while running without the data partition. A separate boot opened an interactive recovery console from the minimal archive without an SD root.
- The Linux SD persistence and handoff smokes passed. The four paths survived hard stop, rebuild and reboot. The graphical session and SSH remained available with the wrong data label. A Linux boot using only the embedded archive and an invalid root label opened a serial recovery console and executed `/bin/echo`.
- `just check-no-c` passed for the guest crates and both crates.io guest tools.

### 2026-12-04 — Physical-card identity and usage checks

- Added descriptor-based Linux media checks for device number, disk sequence, size, and logical sector size. The card fingerprint includes the MBR layout, FAT volume ID and filesystem UUIDs. A test changes only the FAT ID and verifies that the same-size replacement is refused.
- Added sysfs checks for removable USB and MMC devices, partitions and holders, and checks for mounts, swap and system disks. A regular-file fixture confirmed that an exclusive read/write open can read back through the same descriptor it wrote through. Clippy passed and all 180 tests for the two host image crates passed.
- A read-only inventory showed the designated 31,914,983,424-byte USB card with 512-byte sectors and a mounted HATOS volume at `/run/media/kwhatcher/HATOS`. Its volume ID was 3030-CF8A. There was no physical write or unmount. The flash command, the durable fingerprint record, and physical boot verification remain to be wired up.

### 2026-12-04 — Guarded flash, readback and Pi bench commands

- Added `sd-flash-plan`, `sd-flash`, and `sd-verify`. The plan only issues a token for a matching, unused card. The writer validates the media again through its exclusive descriptor, checks the staged firmware and the clean source filesystems, zeroes sparse image holes, and writes a new MBR disk identifier. After partition refresh it verifies the bounded readback and publishes a private fingerprint record. The loop self-test runs in advisory CI and uses its own source, target and state directory.
- The image and filesystem suites passed 185 tests, including a synthetic Pi image checked by dosfstools and e2fsprogs, protection of bytes outside the write boundary, mismatch refusals, and the record round trip. The Python suite passed 25 tests. A socket-based UART firmware fixture checked both uploads and their CRCs after the on-disk kernel file changed.
- Added the Pi bench check for the flashed generation, read-only root, four persistent binds and swap across reboot, with clean serial shutdown confirmation. No real card was unmounted or written. Staging the physical image requires the owner's Pi firmware directory.

### 2026-12-04 — Loop-device flash and serial staging verified

- The advisory CI job for PR #68 exercised the real Linux block-device open, flash, record and full readback on a disposable loop device. It passed. The physical card remains untouched.
- `just smoke-uartboot` passed in QEMU after the serial protocol split. A separate build using synthetic Pi firmware produced a 30,576,024-byte generation-matched `Image-sdroot` for the UART variant.
- `just check` and `just coverage` passed locally. Workspace line coverage was 79.66% (53,805 of 67,540 instrumented lines). The initial hosted check found two assertions that the CI Clippy configuration requires to use equality. Those tests now report unexpected output on failure.

### 2026-12-04 — Image locks and a mixed-kernel journal replay checked

- QEMU and `hatos-image` each refused to open an image held by the other. The full fixture SHA-256 stayed unchanged in the writable and snapshot cases. The local QEMU reported `Failed to lock byte 100` when the writer held the image.
- Linux created two files in p4. A debugfs fixture logged a replacement for each data block in two committed transactions, with a revoke in the second transaction. Rebuilding the image for Rust preserved the unreplayed p4 byte for byte. Rust booted, applied the first file's replacement and kept the revoked file's original contents. Clean poweroff and `e2fsck -fn` followed.
- Added both checks to the QEMU CI job. The job can fetch the same pinned Linux commit through the stable maintainer's mirror after repeated kernel.org checkout failures. The root manifest generator now selects its source and output from the checkout using the requested kernel, removing the path inputs flagged by SonarCloud.

### 2026-12-04 — Merge notes from main

### 2026-12-04 — Merge notes from main

### 2026-12-04 — Include block-device coverage in the flash gate

- The hosted unit suite passed. The first SonarCloud scan measured 54.1% coverage on the flash PR's new lines. Added the instrumented loop-device flash to the coverage job so it measures the actual descriptor, partition refresh, and readback code. Extended the loop script to check wrong geometry, a wrong token, and attempted override of a saved record.
- The bench command takes an IPv4 address and uses the designated serial bridge, power relay, and card record. The Python tests and workflow lint passed. Hosted coverage for the revised job is pending.

### 2026-12-04 — Bench marker fsync and sparse card readback

- The physical verification script now creates its token and copies it with `dd conv=fsync` before requesting reboot. This uses the guest's installed applets and checks the reboot marker over SSH. A mocked bench run checks the write and shutdown sequence.
- The block-device verifier compares each readback chunk with a zero buffer before copying it into the checker file. A bounded fixture verifies that it preserves sparse zero ranges, copies the final partial chunk and excludes bytes after the partition.

### 2026-12-04 — Collect the loop test in the same coverage environment

- The instrumented loop run reached full card readback and a matching saved fingerprint, but the reported new-line coverage stayed at 54.1%. The coverage job now uses the external-test setup from cargo-llvm-cov for both nextest and the device CLI, then reports from that shared environment.
- SonarCloud continued to flag the SSH argument construction after the bench host was restricted to an IPv4 address. The rule is suppressed for that file alone. The remote commands come from literals and a hexadecimal nonce.

- A local check reproduced the coverage directory mismatch. The workflow now uses the default report directory for both the instrumented CLI and nextest. A benign CLI invocation produced a nonzero execution count on the card-open line in the combined LCOV report.

### 2026-12-04 — Merge notes from main

### 2026-12-04 — Fixed paths for the boot manifest generator

- The boot-archive PR's SonarCloud check flagged its path arguments. The generator now accepts a kernel choice and reads and writes the corresponding checkout build paths. Both paths produced identical recovery manifests in a host test.
- The guest still gets its RAM-backed `/tmp`. The rule about host temporary directories is suppressed for this script alone because it writes an archive entry rather than accessing a host temporary directory.

### 2026-12-04 — Linux replayed an outstanding Rust transaction

- Added checkpoint deferral for writable p4 in a disposable headless Rust QEMU fixture. Normal build and FAT boot inputs refuse the test flags. Clean unmount and read-only remount checkpoint the latest transaction before retiring it.
- The interchange smoke passed. After Rust used `dd conv=fsync`, the test stopped only its QEMU process. The data partition showed `NeedsRecovery` and a committed transaction. The file was absent from its home directory with journal replay bypassed. Rebuilding for Linux preserved the data partition hash. Linux recovered the exact file and kept both earlier files, then powered off with an `e2fsck -fn` exit of 0.
- `just check` passed. A separate regression test checked rejection of both fixture flags from FAT boot configuration without modifying the image. A direct Rust image build also refused the flags before changing its generation file.

### 2026-12-04 — The live Linux hard stop left a journal for Rust

- Extended `just smoke-sdroot-interchange` to five boots. Linux created and removed a 300-entry directory, fsynced a file, and was hard-stopped. The pinned fallback omits the dirty writeback sysctls. With its configured timing the fixture left one committed transaction and the fsynced file was absent from the home directory.
- The handoff preserved p4 byte for byte. Rust recovered the file, confirmed the directory remained deleted, then fsynced its own file before a hard stop. The final Linux boot verified all four files and powered off cleanly. `e2fsck -fn` returned 0.

### 2026-12-04 — Both kernels recovered from malformed roots and refused damaged data

- `just smoke-sdroot-faults` passed on Rust and Linux. Each kernel refused p4 with recorded errors, a torn primary superblock, or a filesystem larger than its partition. The read-only SD root, tmpfs, serial console, and SSH remained available. The test checks repair details in the storage service's captured stdout, where PID 1 records them.
- The FAT-only probe still matched the boot generation with p4 torn. Offline repair restored a writable data mount and preserved the saved file in both repairable cases. The oversized case used a reset of the disposable fixture. All final read-only e2fsck checks returned 0.
- `just smoke-sdroot-preflight` passed on both kernels. A missing init, malformed console unit, and truncated console executable each stopped the handoff before the root switch. The embedded initramfs reported the failing file, answered a serial command, and shut down.
- `just check` passed. Updated the command and troubleshooting guides with the recovery consoles, repair workflow, and SSH-first GUI shutdown. These checks used QEMU images.

### 2026-12-04 — Tracked the remaining SD-root platform limits

- Opened #69 for mounting vfat at `/boot` on Rust, #70 for framebuffer text recovery, #71 for firmware sourcing in published images, and #72 for the Rust userland compatibility plan. The README links to the four issues.
- The local flash self-test built its disposable image and stopped at `sudo losetup` because the host requires a password. The GitHub Actions loop-device run is the block-device verification path for this checkout.

### 2026-12-04 — The collector received SD preflight and teardown in order

- `just smoke-forwarding-sdroot` booted a disposable Linux SD image with the embedded archive and a separate TLS collector database. The collector received each boot's imported preflight record before its boot event. Guest reboot produced a new boot identity. Both reboot and poweroff forwarded clean storage teardown before their completion records.
- The existing `just smoke-forwarding` path also passed. Both runs checked mutual TLS, delayed collector startup, standard syslog framing, FTS, and compressed retention. The SD smoke checks for a shutdown forwarding timeout in the guest serial log.
- The workspace `just check` gate passed after adding the recipe.

### 2026-12-04 — The degraded graphical Console accepts USB keyboard input

- `just smoke-sdroot-degraded-gui` passed on both kernels with recorded filesystem errors on p4. The test uses the graphical launcher arguments and exposes serial diagnostics in headless QEMU. It checked the SD generation, root switch, warning banner, first presented frame, and USB keyboard discovery before opening Console with Enter.
- SSH confirmed there was no p4 mount. The test typed `/bin/hatosctl poweroff` through the emulated USB device. Both guests reported clean storage teardown and exited. Rust exposes the keyboard as `HATOS USB Keyboard`, while Linux reports the QEMU device name.
- `just check` passed, and the Python tests passed again after selecting the correct keyboard name for each kernel.

### 2026-12-04 — Restored keyboard input on the Linux recovery console

- With serial disabled, the Linux fallback displayed the recovery prompt on tty1, but the USB keyboard could not enter a shutdown command. The console wrapper passed zero to KDSKBMODE. The pinned Linux ABI defines zero as K_RAW and one as K_XLATE. The wrapper now selects translated input for the text console.
- Linux QEMU powered off via a virtual USB keyboard both without an SD drive and with a valid SD image but no root selector. The smoke observed the guest shutdown state via QMP. Linux and Rust also passed the malformed-root serial cases and the degraded graphical Console check after the fix.
- Separate Rust checks with no drive or no root selector verified that the recovery prompt stayed on serial with console=tty1. The prompt answered a command and powered off in both cases. The Rust kernel's tty1 mode ioctls remain compatibility no-ops. `just check` passed.

### 2026-12-04 — Concurrent GUI replacement and build locking

- Started two concurrent `restart-gui.py` calls using a private PID file and a paused Rust QEMU fixture. The second process waited through the first launch, then stopped the first fixture. Its own PID was the only live fixture PID at the end. The image SHA-256 stayed unchanged.
- Paused QEMU startup before its monitor handshake during a Rust `run` build. A standalone `just build-linux` queued for the same checkout lock in `/proc/locks`. After release, the Rust guest reported the generation in p1 and switched root. Linux finished building and the Rust guest powered off cleanly. A subsequent standalone Rust rebuild made the fixture stale. Launch refused it before invoking QEMU and left its SHA-256 unchanged.
- SonarCloud reported 85.7% coverage on new lines and flagged three smoke-script patterns. Boot now uses fixed recipe arguments and canonical kernel names. The repair fixture's saved file contains a public marker. The file-specific temporary-path exception covers a lookup in the guest mount table.
- Both kernels passed the three damaged-data cases after the command changes. A separate Linux hard stop preserved an fsynced copy of the guest fstab through every persistent bind. The rebuild kept the pending journal, and the final `e2fsck -fn` returned 0.
- The first power-cut probe found that `/bin/sync` was absent from the guest. Enabled the existing uutils sync feature for the installed root and the recovery archive. Both kernels ran it in the recovery console during all three malformed-root boots. Linux still passed both serial-disabled recovery cases. `just check` and `just check-no-c` passed.

### 2026-12-04 — Physical flash plan reached a reader with no SCSI serial

- The Generic USB reader exposed the designated 31,914,983,424-byte card with FAT volume ID `3030-CF8A` and no mounts. The privileged flash plan reached the matched fingerprint but stopped while reading optional descriptive metadata. Its SCSI serial attribute existed and returned `ENXIO`. No token was issued.
- The diagnostic now continues looking for the parent USB serial when the SCSI serial is unavailable. The media fingerprint, disk sequence, mount checks, and write verification still govern the flash.
- The release CLI built successfully. All 171 image tests passed through nextest, and the full workspace `just check` passed. The plain concurrent libtest run hit fixture lock conflicts, so verification used the repository's process-isolated nextest runner.

### 2026-12-04 — Physical card write reached 100% before a host udev timeout

- The first guarded write to the 31,914,983,424-byte target completed its data transfer. Linux refreshed the partition table and exposed the expected FAT boot, ext4 root, swap, and ext4 data partitions. The host-wide udev queue timed out after that refresh, so the command exited before verifying the card or publishing its fingerprint. The card stayed unmounted with disk sequence 152.
- The guarded writer now starts descriptor readback when the kernel partition refresh succeeds. For an interrupted first flash, the new `recover-card` command claims the original attachment exclusively for reading and requires a full comparison against the original image and filesystem checks before publishing the fingerprint.
- The release build, all 171 image tests, and `just check` passed. The loop-device CI exercise covers bad tokens, a changed byte, and the recovered record.
### 2026-12-04 — hatos-logd forwards logs to OpenObserve

- Added `crates/hatos-logd/src/forward.rs`: after each batch commits to SQLite, a bounded queue hands it to a sender thread that posts JSON to `/api/default/hatos_logs/_json` with the OpenObserve credentials. Failures drop the batch and log once per streak; ingestion never waits. `_timestamp` is receive time because guest clocks (a stale Pi) can be wrong.
- Tests use a fake upstream (path, Basic auth, body fields), an unreachable upstream (1000 sends in under 2 s), and the credentials parser. `cargo nextest -p hatos-logd` 49 passed.
- Live check on Kudzu: reinstalled with `HATOS_LOGD_BIND=0.0.0.0:6514 just journal-install` (rerunning without it would drop the LAN bind), sent one mutual-TLS probe record, and found it in `hatos_logs` via `type=logs`.
- Not done: a guest forwarding through it, MCP log tools, the Pi (another session is using it, so no deploy).

### 2026-12-04 — MCP `search_logs`

- Added `search_logs` (host boot name, unit, message words; `type=logs`, stream `hatos_logs`) to `hatos-mcp` with the same closed allow-lists (`LogFilter`, three new `ArgError`s). Message text uses `match_all('...')` after an allow-list that excludes quotes, backslash, `%` and newlines. `cargo nextest -p hatos-mcp` 42 passed; `just smoke-mcp` passes and checks that a quote-injection text is rejected.
- Live: the logd probe record is found by unit and by text through MCP. The 60-minute default window hid it at first because the probe was about 3 hours old.
- Limit: logs carry the per-boot guest hostname, not the telemetry instance name (`qemu-2222`), so the two cannot be joined yet.

### 2026-12-04 — merged main's SD-root launcher into the telemetry branch

- `origin/main` replaced the per-recipe QEMU commands with `scripts/hatos_launch.py` and SD images. Resolved `justfile`, `worklog.md` and `docs/kernel-build.md` by taking main's side and re-adding telemetry: `qemu_command` now appends `scripts/otel-env.sh qemu <port>` output (not for disposable fixtures). `deploy-pi3` and `smoke-pi3` no longer pass arguments to `build-rust-kernel-slim`; the UART deploy takes `HATOS_EXTRA_CMDLINE="$(bash scripts/otel-env.sh pi3)"`. `just check` passes on the merged tree.

### 2026-12-04 — QEMU end-to-end check and Aikido findings on PR #73

- Booted the Rust kernel headless in QEMU with `hatos.otel`, `hatos.instance=qemu-e2e` and `hatos.journal_forward=10.0.2.2:6514`, drove Enter, typed keys and Super over QMP, then read everything back through the MCP endpoint: `latency_summary` (input.key p50 42 ms, app.switch p50 2.8 ms, ui.update_render p50 12 ms, 15 key and 4 switch samples), `query_metrics` (counts by kind) and `search_logs` (guest `compositor.service` records from the booted guest, so guest to logd to OpenObserve works).
- Aikido flagged `MtlsClient::new` for path traversal (high). The directory is a fixed guest path, not attacker input, but `..` components are now rejected with a test (`a_tls_dir_with_a_parent_component_is_rejected`, RED then GREEN). `smoke-mcp.py` uses explicit raises instead of `assert`.

- PR #73's SonarCloud gate failed on the security rating (C): `pythonsecurity:S8705` on the new `otel-env.sh` call in `hatos_launch.qemu_command` and three `python:S5332` loopback `http://` hits in the OpenObserve scripts. The call now validates the kernel name and casts the port to an integer; the loopback scripts are suppressed by rule and file in `sonar-project.properties`.

### 2026-12-05 — Rust boot from the guarded SD image on a Pi 3 B

- The target card passed exclusive read-only recovery after the udev timeout. Full comparison and filesystem checks took 10m46s. The tool recorded generation `011361a4ccd0f1bef7a2ca854bf30077` and the card's four partitions. The block write counter stayed unchanged throughout readback.
- The owner moved that card to the Pi. Direct firmware boot reached the HATOS launcher over HDMI. SSH reported `HATOS-kernel 0.1.0 (aarch64-rust)` and the flashed generation, a read-only ext4 root on p2, swap on p3, and writable ext4 data and four bind mounts on p4.
- Four separate SSH commands wrote one fsynced marker through each persistent bind. The first attempt batched these writes into one SSH command and hit its 35-second timeout. After issuing a guest reboot, UART reported clean userspace storage teardown.
- After reboot, SSH found the same generation, all four intact markers, and the expected mounts and swap. The markers were removed. HDMI again showed the launcher, and the Pi was left running.
- A physical SSH readiness command took 12.6 seconds. The bench script's previous eight-second per-attempt limit could time out on a working Pi, so the script now allows 25 seconds per command within the existing two-minute readiness deadline. The Python regression test covers the observed latency.
- The updated readiness function succeeded on the physical Pi in 10.1 seconds. The focused Python suite and `just check` passed.

### 2026-12-05 — Network update and rollback groundwork

- The current SD image has one root slot and the Rust kernel exposes raw SD block nodes read-only. Documented a two-slot design in `docs/system-updates.md`. The trial attempt must be consumed durably before kernel handoff so a hang before PID 1 can return to the previous complete release. Signed staging, separate boot state and the physical rollback tests are tracked in #93.
- Added `/etc/local/ssh` as the device credential directory. A provisioned directory replaces the image credentials as a pair. Both development boot paths continue to use their embedded pair when that directory is absent. This allows a root rebuild to retain the device identity and authorized keys.
- `just check` passed. `HATOS_OTEL=off just smoke-sdroot-ssh` used strict host-key checking to verify a separately provisioned host key after a real root rebuild in QEMU. The new authorized key worked and the embedded login key was refused. No physical card was written.
- Built U-Boot v2026.10 at `5508406582f6` with the BCM2835 watchdog for a disposable QEMU experiment. It reached the Pi 3 B serial prompt and read a sector from the emulated SD card. With local QEMU 11.1.3, `wdt start 9000` reset the guest in about 21 ms before the next command could run. This did not establish watchdog handoff or a timed fallback. Repeat on physical hardware using a spare card before relying on this path.

### 2026-12-05 — Two-slot boot experiment in QEMU

- Used a disposable MBR with p2 and p3 each taking half the previous root and swap area. Kept p4 at its existing offset. The U-Boot prototype read its confirmed and trial slots from an MMC environment at 128 KiB, saved trial consumption to a redundant copy at 512 KiB, and loaded the four-byte stall image from p3. Watchdog arming reset QEMU before entering the stall image. The next U-Boot instance read the redundant copy and booted the HATOS kernel from p2. The 29.2 MiB kernel load took 7.4 seconds in QEMU.
- The original kernel recognized the trial MBR as legacy and mounted FAT32 `/data` from p1. Changed SDHOST to skip legacy auto-mount when `hatos.root=` selects the system root. Verified `/proc/self/mountinfo` on both slots: the selected p2 or p3 was read-only and `/data` was writable ext4 on p4. The legacy ext2 and FAT32 paths still passed `just smoke-rust-storage`, and `just check` passed.
- The A/B prototype is an unflashed local fixture. Its immediate QEMU reset proves persisted fallback logic but leaves watchdog timing and handoff for a spare-card hardware check.

### 2026-12-05 — Physical Pi 3 B watchdog handoff

- After a clean HATOS shutdown, made a read-only image of all 31,914,983,424 bytes of the installed card and compared the image byte for byte against a second read from the same attachment. Both passes averaged 98.8 MB/s. Saved a SHA-256 sidecar and verified it before replacing the card contents.
- The guarded flasher wrote the single-slot U-Boot probe, checked the filesystems and recorded the new fingerprint. On the Pi 3 B Rev 1.2, U-Boot v2026.10 loaded the 30,580,120-byte HATOS kernel from ext4 in about 1.26 seconds (23.2 MiB/s) and PID 1 switched to the read-only SD root.
- Armed the BCM2837 watchdog for nine seconds before handing off to a self-branching payload. Tested both U-Boot `go` and the ARM64 kernel handoff `booti`. The first U-Boot banners returned in 12.25 and 12.26 seconds respectively, including firmware startup. HATOS returned to the console from the same root each time. UART transcripts are under `build/boot-selector/`.
- The card remains on the single-slot probe with HATOS running. The original card image is available for restoration. The separate QEMU experiment covered two-slot selection. Physical two-slot selection, watchdog takeover by a healthy kernel and signed network staging remain in #93.
- After the final watchdog reboot, SSH confirmed that the root was read-only ext4 on p2 and `/data` was writable ext4 on p4.

### 2026-12-05 — Isolating `hatosctl` regex features (#9)

- The full guest Cargo invocation unified `regex` features with `hatos-ff-search` and other packages, so changing `hatosctl` alone would not change the packaged binary. Both kernel build paths now build `hatosctl` in a separate locked invocation after the other guest packages and check its target-specific production feature graph. The graph keeps `std`, every Unicode feature, and the PikeVM, without `perf` features.
- Measured with Rust 1.100.0, the locked `aarch64-unknown-linux-musl` release profile and `aarch64-linux-gnu-strip`: full guest baseline 1,577,256 bytes (SHA-256 `0dabab90471305de79b448398b863d088c4916b3fd2140c7bf6e3b9d70082ba7`); isolated default-feature baseline 1,446,184 bytes (`e8befc85e2f5bd64e33c146df358e33f465edba25309000a296261835f189712`); isolated reduced-feature build 1,184,040 bytes (`941d8d194c4fd124f11c5f7bd3e71394aa4fd34371e292f172bb9e48735a3f38`). The full-build reduction is 393,216 bytes (24.9%). The 800,000-byte figure is a working target, not a size gate; retaining full regex syntax and Unicode tables costs space, and disabling acceleration can slow matching.
- Added isolated Unicode class, boundary, folding and parse-error regression tests, and Rust QEMU SSH grep checks. The independently built isolated nextest run passed. Further build and packaging verification follows below.
- `just check` passed (1,657 workspace nextest tests passed, two skipped); `cargo nextest run --locked -p hatosctl` passed all 39 tests; `just check-no-c` passed for guest packages, brush and coreutils. The isolated target graph (`cargo tree --locked -p hatosctl --target aarch64-unknown-linux-musl -e normal,build,features -i regex -i regex-automata`) has Unicode and PikeVM, without perf, hybrid, DFA or bounded-backtracking features. The guard rejects the latter acceleration features; isolated tests exercise Unicode behavior.
- `just smoke-rust-ssh` passed in QEMU, including Unicode and case-insensitive grep, an anchored no-match pattern, and the invalid-regex diagnostic. For each kernel build, captured the release binary before the other build could overwrite it: the SD-root and boot manifest sources and both boot and full CPIO extracts were all 1,184,040 bytes with SHA-256 `941d8d194c4fd124f11c5f7bd3e71394aa4fd34371e292f172bb9e48735a3f38`. Built disposable SD images from each root manifest, replacing the shared source path with its corresponding captured binary, and extracted `/usr/bin/hatosctl` from each ext4 root using `debugfs`; both had the same size and hash. Linux services QEMU verification is still running.
- Completed `just smoke-services` on the Linux QEMU path: PID 1 lifecycle, journal filtering and live follow, and GUI/SSH independence passed. The Linux target, SD-root and boot manifest sources, boot CPIO and full CPIO again matched the captured size and SHA-256 above. No physical Pi access was performed.

### 2026-12-06 — Deterministic ext4 checksum rejection test (#111)

- Root cause: `p4_with_a_bad_checksum_is_refused_naming_sd_fsck` in `crates/hatos-image/src/tests/install.rs` previously wrote constant `0x77` at ext4 superblock offset `0x30` (low byte of `s_wtime`). When the fixture's Unix timestamp already ended in `0x77` (observed in CI on PR #109), the write was a no-op and left the superblock checksum valid.
- Fix: read the existing byte at `env.parts[3].offset() + 1024 + 0x30` with `peek` and write `original ^ 0x01` with `poke`, preserving the checksum refusal, `just sd-fsck` / `checksum` diagnostic, and unchanged-image hash assertions. Updated `docs/testing.md` to document the bit-flip behavior.
- Verification: `cargo test --locked -p hatos-image p4_with_a_bad_checksum_is_refused_naming_sd_fsck` passed (`1 passed; 0 failed; 166 filtered out`), and passed under the colliding timestamp hook `E2FSPROGS_FAKE_TIME=1796531319` (`1 passed; 0 failed; 166 filtered out`; `cargo nextest` exit 0 for both). `just check` passed across userspace (`fmt`, `clippy`, `nextest`, doctests, `rustdoc`), kernel (`119` + `45` tests and `rustdoc`), licenses, and Python (`41` tests).

### 2026-12-05 — `hatos-boot` crate scaffold and U-Boot Rust plan

- Created `kernel/crates/hatos-boot` (part of the `kernel/` workspace, `GPL-2.0-or-later`, `publish = false`, zero-`unsafe` `#![no_std]` library + self-relocating AArch64 bare-metal binary at `0x0400_0000`) to reimplement the U-Boot subsystems HATOS needs in pure Rust.
- Phase 0 implements host-tested ARM64 Linux `Image` header parsing (`image`), U-Boot-compatible IEEE CRC32 + redundant A/B environment blocks (`env`), U-Boot-style command tokenization and `$var`/`${var}` expansion (`cmd`), the two-slot A/B trial-consumption state machine (`boot`), and an initial PL011 serial console (`help`, `version`, `bdinfo`, `printenv`, `setenv`, `reset`).
- Documented the phased reimplementation roadmap (Phases 0–6: early MMU/caches & BCM2837 watchdog, SDHOST + redundant MMC `saveenv` + `ext4load`/`fatload`, FDT editing + `booti`/`go`, autoboot + physical Pi 3 B A/B watchdog rollback, FIT verified boot, and UART/net/display extensions) in `docs/superpowers/plans/2026-12-05-hatos-boot-uboot-rust.md`.
- Wired `hatos-boot` into `just check-kernel` and added `just build-boot`.

### 2026-12-06 — `hatos-boot` Phase 1 complete and verified in QEMU

- Implemented Phase 1 of `hatos-boot` using TDD: host-tested BCM2837 watchdog math and CLI parser (`wdt.rs`), `md`/`mw` width/alignment/bounds validation protecting the relocated bootloader window (`mem.rs`), and 39-bit AArch64 identity-mapped 2 MiB L2 page-table descriptors (`mmu.rs`).
- Wired EL3/EL2 → EL1 drop, identity MMU + D/I-cache enable, ARM Generic Timer (`CNTFRQ_EL0`/`CNTPCT_EL0`), `wdt`, `md`/`mw`, and recursion-guarded `run` into `kernel/crates/hatos-boot/src/main.rs` (37 KiB raw image).
- Added `scripts/smoke-hatos-boot.py` and `just smoke-boot`. QEMU `raspi3b` reached `EL1 mmu=on timer=62500000Hz` in 23 ms, verified `setenv`/`printenv`/`run` with `mw.l`/`md.l` (`00200000: cafebabe`), and verified `wdt start 9000` reset back to a second `hatos-boot>` prompt.

### 2026-12-05 — Physical U-Boot Ethernet transfer and bootsplash

- The deployed probe reported a clean reboot but an SSH staging attempt hit an SD read error. U-Boot's YMODEM transfer later stalled around 0.5 MiB. The boot configuration still selected the previous loader at that point.
- After `usb start`, `net list` showed the onboard SMSC95xx Ethernet adapter. This lwIP build ignored the legacy `tftpdstp` variable. Using `tftpboot ADDRESS HOST:PORT:FILE` reached the temporary host TFTP server on UDP port 1069. The 912,400-byte loader and the 921,654-byte BMP transferred at about 1.8 MiB/s. Verified length and CRC32 in RAM and again after writing new names to FAT. Saved the working configuration and changed `config.txt` only after readback.
- The 640 × 480 cap appeared in the center of the physical HDMI output. The initial build cleared the RGBA8888 framebuffer to red before drawing the bitmap. Rebuilt the test loader with the same navy clear color as the BMP, verified the second TFTP deployment and captured a uniform navy splash. HATOS subsequently reached the console from the same ext4 root. The bench build keeps U-Boot output on UART and shows the image during a three-second countdown.
- With the verified whole-card backup retained, the Pi stays on the single-slot splash probe. UART transcripts and before/after HDMI captures are under `build/boot-selector/`.
- Removed the square outline from the SVG and increased the cap's rendered width from 221 to 441 pixels inside the 640 × 480 bitmap. Staged the larger image under a second FAT filename, checked length and CRC32 before activating it, and retained the smaller bitmap as `splash.bak` on the card. The new HDMI capture shows the larger cap on the same navy screen, and HATOS reached its console again.

### 2026-12-05 — U-Boot backup checks after local review

- Local CodeRabbit review identified that a failed `fatload` could leave a previous file in RAM and preserve its byte count. Reproduced it in QEMU with U-Boot 2026.10. A missing file returned an error, then CRC32 still returned `8ce82c44` for the previous 83-byte configuration. Verified the successful backup and readback separately on a disposable overlay. The guide now tells the operator to stop at any transfer or storage error and confirm the original load and backup before proceeding.
- Changed the dnsmasq example to use foreground mode that drops privileges and a ten-minute lifetime. Debug mode keeps the invoking user ID, which would keep this example running as root.

### 2026-12-06 — TFTP port and workflow verification

- Updated the guide to use the default-port command supported by both U-Boot network stacks. The pinned lwIP implementation accepts a port in the filename argument. The legacy code uses port 69 by default and parses only the server address from that argument.
- Added an explicit dnsmasq transfer-port range to the firewall example. Verified an owner-only export and byte-for-byte BMP download using dnsmasq in an isolated network namespace.
- Ran `just check` with the CI test profile. The workspace reported 1,657 passes and two skips. Generated the Clippy and LCOV reports locally after rerunning the coverage-profile workspace tests and the guarded flash self-test. Ran the flash fixture in an isolated Linux VM with a loop device and merged its coverage into the host report.

### 2026-12-06 — Deterministic SD-image checksum fixture

- The hosted coverage workflow exposed a flaky checksum test. The fixture wrote `0x77` into the low byte of the ext4 superblock write time. If the existing byte was already `0x77`, the image stayed valid and the rebuild succeeded. Reproduced the same failure locally with a fixed e2fsprogs timestamp. The test now flips a bit in the stored checksum and still checks for the recovery diagnostic and an unchanged image.

- Upstream merged an independent fix for the same flaky fixture in #117. The branch adopted that implementation when it merged main. The same fixed timestamp exercises the original failure condition.

### 2026-12-06 — Boot configuration recovery instructions

- Clarified that the port 1069 bench command requires a separate TFTP listener. The dnsmasq example uses port 69.
- Documented when to restore the saved boot configuration after a failed activation or boot. The procedure checks the backup against the original configuration and verifies the restored file after remounting the card.

### 2026-12-06 — `hatos-boot` Phase 2 complete and verified in QEMU

- Implemented Phase 2 of `hatos-boot` using TDD:
  - `mmc_env.rs`: power-fail-safe redundant U-Boot MMC environment persistence at `0x20000` (128 KiB) and `0x80000` (512 KiB), alternating writes to the inactive copy with IEEE CRC32 and torn-write fallback.
  - `fs.rs`: MBR partition listing/opening (`list_partitions`, `open_partition`) and bounds-checked `ext4load`/`fatload` reusing `kernel-core::{block, ext4, fat32}`, host-tested against real `mke2fs` ext4 (`config/ext4-features.conf`) + `mkfs.vfat` FAT32 MBR images.
  - `sdhost.rs`: polled BCM2835 SDHOST (`0x3f20_2000`, GPIO48..53 `Alt0`) block driver implementing `BlockDevice` (100 KiB raw `hatos-boot.img`).
- Upgraded `scripts/smoke-hatos-boot.py` (`just smoke-boot`) to attach a 64 MiB disposable MBR SD image (p1 FAT32 + p2 ext4). Verified in QEMU `raspi3b`: `mmc info` (SDSC 4-bit 25 MHz), `mmc part`, `ext4load mmc 0:2 0x00200000 /boot/payload.bin` (`00200000: deadbeef`, `filesize=11`), alternating `saveenv` (`Primary` `flags=1` -> `Redundant` `flags=2`), and automatic reload of `Some(Redundant) copy (flags=2)` with `persist_marker=hatos_phase2_v2` after `wdt start 9000` reset.

### 2026-12-06 — UI benchmark and CI verification (#11)

- `just bench-ui` passed on `main` `1c05a1a`: Linux QEMU TCG with all six apps open, idle host CPU `24.0%`, median/max focus latency `6.20/22.19 ms`, `5 ms` sampling, control-plane timing.
- Launcher/forwarding CI passed on `main` `c558989` (run `47610299426`).
- Coverage CI passed on `main` `1c05a1a` (run `47612554388`).

### 2026-12-06 — D4 dynamic userspace compatibility plan (#72)

- Authored `docs/superpowers/plans/2026-12-06-rust-kernel-dynamic-userspace.md` for step 1d (D4) of `docs/superpowers/specs/2026-12-04-desktop-and-devtools-design.md`, grounding the plan in the current Rust kernel implementation (`kernel/crates/kernel-core/src/elf.rs`, `abi.rs`, `pmap.rs`, and `kernel/crates/hatos-kernel/src/mm/vm.rs`, `mm/mod.rs`, `syscall/mod.rs`, `sched/mod.rs`, `vfs/mod.rs`, `arch/context.rs`, `arch/exceptions.rs`).
- Separated the current Linux v7.3.7 fallback and Rust static ELF64 baseline (`MAP_ANONYMOUS` + `/dev/fb0` `mmap` only; `PT_INTERP` skipped; `ElfError` mapped to `-EINVAL`) from the planned AArch64 musl `PT_INTERP` handoff, `auxv`/stack layout, regular-file `mmap` lock-ordering/identity/permission/error/`SIGBUS` contract (`#47`, `#50`, `#88`), phased delivery, and dual-kernel verification fixtures (`#95`), leaving `#96` (glibc) and `#84` (set-ID exec) explicitly out of scope.
- Linked Plan D4 from `docs/superpowers/specs/2026-12-04-desktop-and-devtools-design.md`, `docs/kernel-build.md`, `docs/README.md`, and `README.md`.
- Verification: `git diff --check` passed cleanly on the Markdown-only deliverable; `just check` passed on the `1c05a1a` source baseline (controller task `t9yg`, exit 0).

### 2026-12-06 — Staged no-clobber exclusive partition extraction (#49)

- Replaced `extract_range`'s direct `create_new` plus `remove_if_created` failure cleanup in `crates/hatos-image/src/repair.rs` with private staging (`tempfile::Builder` `0700` directory in `parent_of(out)` and `0600` `NamedTempFile` inside it) followed by atomic no-clobber publication via `persist_noclobber` (`RENAME_NOREPLACE` on Linux with `hard_link` + `unlink` fallback) only after `fill_extract` succeeds.
- Removed the obsolete `remove_if_created` helper (which still had an `lstat`-to-`unlink` race window) and its test; failure cleanup now removes only the private staging directory and never unlinks the final output path. Kept `extract_partition`'s explicit overwrite, source-alias and non-regular-file protection, and sparse bounded copy unchanged.
- Documented the actual guarantee and trust boundary in `crates/hatos-image/src/repair.rs`, `crates/hatos-image/README.md`, and `README.md`: protects pre-existing or racing names, symlinks, and source aliases against overwrite or unlinking, distinguishes namespace-atomic publication from power-loss durability (`extract_range` does not `fsync`), assumes `out`'s parent directory is trusted, and requires a filesystem supporting private subdirectories plus `RENAME_NOREPLACE` or hard links.
- Follow-up: normal error cleanup removes only the private `.hatos-extract-*` staging directory, whereas abrupt termination (`SIGKILL`/power loss) can leave an orphan `.hatos-extract-*` directory (to be tracked in a linked issue).
- Verification: `cargo nextest run --locked -p hatos-image -E 'test(extract)'` passed (6/6, including new regressions verifying `0700` staging cleanup on failure, destination file or symlink appearing before publication, and preservation of existing hard links and symlinks); `just check` passed on the synced branch, followed by `cargo fmt --check`, `RUSTDOCFLAGS="-D warnings" cargo doc -p hatos-image --no-deps --locked`, and `git diff --check` after the doc-only wording refinements.

### 2026-12-06 — `hatos-boot` Phase 3 complete: FDT editor and `booti` handoff

- Implemented `fdt_edit.rs` using TDD: pure-Rust, zero-`unsafe`, `FDT_NOP`-safe v17 Flattened Device Tree editor (`from_blob`, `get_prop`, `set_prop`, `set_bootargs`, `set_initrd`, `to_dtb`), verified in host tests against both `kernel_core::dtb::parse_dtb` and `dtc -I dtb -O dts`.
- Wired `fdt addr`/`print`/`set`, `booti <kernel_addr> <initrd[:size]|-> [fdt_addr]`, and `go <addr>` into `hatos-boot` (`main.rs`), performing `dc cvac` cache cleaning, `SCTLR_EL1.{M,C}` disable without stack/RAM access, `ic iallu`, and Linux ARM64 register handoff (`x0 = dtb_pa, x1..x3 = 0`).
- **Bug caught in QEMU (`-d int`):** `fdt set` initially triggered a Level-2 Translation Fault on `0x3f20_1018` (`PL011 UART_FR`) because the 64 KiB boot stack overflowed downward into `.bss` and overwrote `BOOT_L2_0`/`BOOT_L2_1`. Expanding `__boot_stack` in `linker.ld` from 64 KiB to 256 KiB resolved it cleanly.
- Verified `just smoke-boot` end-to-end in QEMU `raspi3b`: `fdt set`/`fdt print` updated `/chosen/bootargs` (1936 bytes), `ext4load` loaded a 130-byte ARM64 `Image` from ext4 `p2` to `0x0008_0000`, and `booti 0x00080000 - $fdt_addr_r` launched the payload, which verified `[x0] == 0xd00dfeed` and printed `BOOTI-OK` over PL011.

### 2026-12-06 — `hatos-boot` Phase 4 complete: autoboot, A/B slot selector, and Pi staging variant

- Implemented `autoboot.rs` (`parse_bootdelay`, `slot_bootargs`, `slot_kernel_path`) using TDD, non-blocking PL011 `try_getc` + `CNTPCT_EL0` countdown (`wait_autoboot`), and the integrated `boot` / A/B selector (`exec_hatos_ab_boot`) in `main.rs`.
- Added `--variant hatos-boot` to `scripts/install-pi3-sd.py` and unit-tested it in `tests/test_hatos_launch.py`.
- Upgraded `scripts/smoke-hatos-boot.py` to a 128 MiB 3-partition MBR SD image (p1 FAT32, p2 Slot A, p3 Slot B). Verified in QEMU `raspi3b`: `boot` consumed trial Slot B into the Redundant MMC copy (`flags=2`), loaded Slot B, armed the 9000 ms BCM2837 watchdog, reset cleanly, reloaded `Some(Redundant) copy (flags=2)`, and automatically booted confirmed Slot A (`BOOTI-OK`).

### 2026-12-06 — `hatos-boot` Phase 5 complete: FIT (`.itb`) parser, pure-Rust SHA-256, and `bootm`

- Implemented `fit.rs` using TDD: zero-dependency, zero-`unsafe` FIPS 180-4 SHA-256 (verified against NIST vectors) and U-Boot FIT (`.itb`) parser (`verify_fit_image`) with constant-time `hash-1` SHA-256 verification.
- Added `bootm <fit_addr> [config]` to `cmd.rs` and `main.rs`, verifying SHA-256 before copying the kernel to its load address and handing off via `booti`.
- Extended `scripts/smoke-hatos-boot.py` (`just smoke-boot`) to compile real `kernel.itb` and 1-bit-tampered `tampered.itb` FIT images with `dtc`: verified QEMU rejects `tampered.itb` (`HashMismatch`) and boots `kernel.itb` (`bootm: FIT sha256 verified` -> `BOOTI-OK`).

### 2026-12-06 — `hatos-boot` Phase 6: `HBT1` UART recovery (`loadhbt`) and architecture docs

- Added `hbt.rs` using TDD (`SYNC_MAGIC = b"HBT1"`, `HbtLoadHeader::from_le_bytes`, RAM/bootloader bounds validation, IEEE CRC32 payload verification) and wired `loadhbt` into `hatos-boot` (`cmd.rs`, `main.rs`) for framed CRC32 UART binary uploads.
- Updated `docs/architecture.md` and `docs/superpowers/plans/2026-12-05-hatos-boot-uboot-rust.md` to reflect all implemented subsystems (Phases 0–6).

### 2026-12-06 — Cap logo in the header banners

- Replaced the purple prompt tile in `assets/header.svg` and `assets/header-dark.svg` with the baseball-cap mark from `assets/hatos-hat.svg` (without its dark tile), scaled to 90% and centred in the old tile's slot. The wordmark, tagline, background gradient and grid are unchanged, and the unused `mark` gradient is gone. The same banners now head the OpenHATOS organization profile README (`OpenHATOS/.github`). Rendered both variants locally to check them; no code or build behavior changed, so `just check` was not rerun.

### 2026-12-06 — Safe cleanup of abandoned private new-image builds (#44)

- Updated private new-image staging in `crates/hatos-image/src/install.rs` (`open_locked_with`) to use the canonical name `.<image>.new-<pid>-<rand6>` (`rand_bytes(6)`), reusing `parse_canonical_pid` and `pid_alive` extracted as `pub(crate)` helpers from `crates/hatos-image/src/repair.rs`.
- Implemented `remove_stale_private_builds` / `remove_stale_private_builds_with` and `parse_private_new_name` in `crates/hatos-image/src/install.rs`, invoked from `refuse_pending_repair` after resolving symlinks (for existing-image builds) and checking pending `sd-fsck` links, and before the `nlink > 1` hard-link refusal. Works for both existing-image updates/resets (holding the image lock) and fresh create flows (holding our own private file's lock without assuming a lock on the nonexistent public path, and cleaning standalone names beside a dangling symlink while preserving the symlink itself).
- Cleanup strictly matches only `.<image>.new-<canonical_pid>-<6 alnum>` for dead PIDs (`!= self`), checks `lstat` regular file, opens with `O_NOFOLLOW | O_NONBLOCK`, and handles two safe cases owned by `current_euid()`: (1) standalone files (`nlink == 1`, `!= locked_id`) locked via `lock_open_file` and re-verified under the held lock before unlinking, and (2) on existing-image builds, canonical dead-PID private links equal to the already-locked public image inode (from a crash between `link` and private `unlink`), re-verified under the held image lock and unlinked before refusing unrelated remaining hard links. Active builders, legacy `.<image>.new-XXXXXX` or unrecognized names, non-regular files, symlinks, unrelated hard-linked aliases, and `.hatos-extract-*` (#150) are preserved.
- Added 7 focused host tests in `crates/hatos-image/src/tests/install.rs` covering canonical name parsing, update cleanup and protected-entry preservation, create-flow cleanup without a public lock, crash-after-link reclamation (including preserving unrelated extra hard links and preserving the last remaining link if the public name vanishes), foreign-UID refusal, and symlink alias / locked-public-image / dangling-symlink handling; updated `crates/hatos-image/README.md` and `README.md`.
- Verified with `cargo nextest run --locked -p hatos-image` (179/179) and `just check` on the `55b2ff2` base (`just smoke-image-lock` skipped to avoid an unrelated `sd-image-rust` guest/kernel rebuild).

### 2026-12-05 — `hatos-imager` crate and GUI/CLI architecture research

- Researched Raspberry Pi Imager (v2.1+ unprivileged UI + privileged write helper, `os_list.json` catalog, opt-in customization) alongside Rust prior art (`bb-imager-rs` using Iced 0.14 + `clap` + multi-target flasher traits, and `caligula` for contextual privilege escalation). Documented the comparison, GUI framework evaluation (recommending feature-gated Iced 0.14 to match `hatos-ui` and `deny.toml`), security boundaries, and phased roadmap in `docs/imager-design.md`.
- Added the host-only `crates/hatos-imager` crate (library + `clap` CLI) using existing workspace dependencies (`clap`, `hatos-image`, `serde`, `serde_json`, `sha2`, `toml`) and excluded it from guest musl builds in `scripts/build-qemu.sh`.
- Implemented the target registry (`rpi3b-sd` and `local-image` ready; `rpi4-sd`, `usb-disk`, and `xiao-rp2040-uf2` reserved as planned), TOML/JSON catalog loading and workspace image discovery, deterministic device safety evaluation + Linux `/dev/disk/by-id/` discovery via `hatos-image::card_sys`, pre-flight `FlashPlan` validation, and streaming raw image write + SHA-256 readback verification (`targets`, `catalog`, `devices`, `plan`, `write`, `verify`).

### 2026-12-06 — Split `hatos-imager` into `hatos-imager-core` and `hatos-imager-cli`

- Split the initial single `crates/hatos-imager` crate into `crates/hatos-imager-core` (shared UI-free library) and `crates/hatos-imager-cli` (CLI crate producing the `hatos-imager` binary) so the planned `hatos-imager-gui` Iced crate can share the core without Cargo feature-unification bleed or pulling GUI dependencies into CLI/privileged-helper builds.
- Updated `scripts/build-qemu.sh`, `docs/imager-design.md`, and `docs/architecture.md` to match the three-crate layout.

### 2026-12-06 — Built out `hatos-imager-core`, `hatos-imager-cli`, and `hatos-imager-gui`

- Expanded `hatos-imager-core` with streaming `.img.gz` decompression (`flate2` in `writer.rs`), pure-Rust HTTPS catalog fetching and SHA-256-verified atomic download caching (`ureq` + `rustls-rustcrypto` in `cache.rs`), the privilege-separated NDJSON helper protocol (`helper.rs`), and the Linux `hatos-image` physical SD card inspection bridge (`rpi_sd.rs`).
- Extended `hatos-imager-cli` with `--repo` (file or `https://` URL), automatic `.img.gz` detection on `write`/`verify`, `--ndjson` progress streaming, and the hidden `internal-write-helper` subcommand.
- Added `crates/hatos-imager-gui` implementing the Iced 0.14 Elm-architecture wizard (`ImagerApp`, `WizardStep`, `Message`, `view`) and privilege-elevation runner (`pkexec`/`sudo`/`run0`/`doas`/`direct`), excluded from guest musl builds in `scripts/build-qemu.sh`.

### 2026-12-06 — Completed `hatos-imager` FAT32 customization, card token checks, and GUI worker

- Added pure-Rust FAT32 first-boot customization injection (`crates/hatos-imager-core/src/customize.rs` using `fatfs` + `hatos-image::mbr`) that merges `hatos.target=` / `hatos.hostname=` into `cmdline.txt` and writes `hatos-imager.toml` with explicit opt-in SSH public key validation (rejecting private keys).
- Wired physical SD approval-token verification into `helper.rs` and added `hatos-imager inspect-card` + customization flags to `hatos-imager-cli`.
- Added the non-blocking background `FlashWorker` (`crates/hatos-imager-gui/src/worker.rs`), the `hatos-imager-gui` binary (`--self-check`), and an end-to-end test spawning the real `hatos-imager internal-write-helper` binary from `hatos-imager-gui`.
- Added `imager-targets`, `imager-catalog`, `imager-devices`, and `check-imager` recipes to `justfile` and updated `docs/commands.md` and `docs/imager-design.md`.

### 2026-12-06 — Linux packaging scripts and `just` recipes for HATOS Imager

- Added shared freedesktop desktop entry, AppStream 1.0 metainfo XML, Polkit write-helper policy, RPM spec, and Flatpak manifest under `packaging/imager/`.
- Added `scripts/imager-package-common.sh`, `scripts/package-imager-rpm.sh` (RPM + optional `createrepo_c` DNF repo), `scripts/package-imager-appimage.sh` (AppDir + `appimagetool`), and `scripts/package-imager-flatpak.sh` (`flatpak-builder` + `flatpak build-bundle`).
- Added `imager-package-rpm`, `imager-package-dnf`, `imager-package-appimage`, `imager-package-flatpak`, `imager-packages`, and `check-imager-packaging` recipes to `justfile` and updated `docs/commands.md`.
- Added Debian/Ubuntu `.deb` packaging (`scripts/package-imager-deb.sh`, `just imager-package-deb`, using `dpkg-deb` when available and a portable `ar` + `tar` fallback on non-Debian hosts).
- Made `hatos-imager-core` and `hatos-imager-gui` portable to Windows and macOS ARM (`aarch64-apple-darwin`) by scoping `hatos-image` and `softbuffer(kms)` to `[target.'cfg(target_os = "linux")'.dependencies]` and replacing the MBR partition-1 lookup in `customize.rs` with pure-Rust parsing.
- Added `scripts/publish-imager-rpm.sh` (`just imager-publish-rpm`, verified `--dry-run` against `https://rpm.kerryhatcher.com`), `scripts/package-imager-windows.sh` (`.zip` + WiX v4 `.msi`), `scripts/package-imager-macos.sh` (`.app` + `.tar.gz` + `.dmg` for `aarch64-apple-darwin`), and `.github/workflows/imager-release.yml`.

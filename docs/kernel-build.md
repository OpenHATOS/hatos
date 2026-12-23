# Kernel and image build

[Wiki home](README.md) · [Architecture](architecture.md) · [Testing](testing.md)

## Selecting the kernel backend (Rust default, Linux fallback)

HATOS defaults to its bare-metal AArch64 Linux-ABI Rust kernel
(`HATOS_KERNEL=rust`), built by [scripts/build-rust-kernel.sh](../scripts/build-rust-kernel.sh).
The AArch64 linker scripts (`kernel/crates/{hatos-kernel,hatos-boot,hatos-uartboot}/linker.ld`)
declare explicit `PHDRS` separating `.text` (`R+X`), `.rodata` (`R`), and `.data`/`.bss` (`R+W`)
into distinct `PT_LOAD` segments so GNU `aarch64-linux-gnu-ld` produces no RWX `LOAD` segment
warning ([#507](https://github.com/OpenHATOS/hatos/issues/507)).
The pinned upstream Linux v7.3.7 submodule (`linux/`) stays clean and untouched;
set `HATOS_KERNEL=linux` (or invoke `just build-linux`, `just gui-linux`,
`just run-linux`, `just smoke-linux`) to build and boot the Linux fallback at
any time.

## x86-64 Linux VM

`just build-x86-linux` builds the pinned Linux submodule with
[`config/qemu-x86-64.config`](../config/qemu-x86-64.config) and static
`x86_64-unknown-linux-musl` HATOS userspace. The shared Linux guest manifest
feeds the boot initramfs and the ext4 root volume, including the
[Hat Rack app manager](hat-rack-format.md#application-generation-commands).
The script writes `boot.efi`,
`root.ext4`, and `data.ext4` to `build/x86-linux/`. The VM runner packages
the EFI stub at `EFI/BOOT/BOOTX64.EFI` and attaches the root and data volumes
on a separate GPT disk through virtio-blk. The driver moves a run of up to 128 sectors (64 KiB)
per request. `read_bytes` and `write_bytes` in `kernel-core` batch whole, aligned sectors into
such runs; partial sectors and short tails still go one sector at a time
([#512](https://github.com/OpenHATOS/hatos/issues/512)).

## x86-64 hardware netboot image

`just build-x86-netboot` builds `build/x86-netboot/hatos-netboot.efi`: the pinned
Linux kernel (with [`config/x86-64-netboot.config`](../config/x86-64-netboot.config)
adding NVMe, Realtek and Intel Ethernet drivers) with the full HATOS root
embedded as an initramfs. Because the image has no `hatos.root=` option and
contains `/etc/hatos/full-system`, `hatos-init` runs the whole system from RAM
and writes nothing to disk. It uses its own `build/x86-netboot/` directory and
lock. Boot it from iPXE (`chain http://HOST:8080/hatos-netboot.efi`) as a UEFI
application. It booted to the HATOS launcher on the
[x86-64 mini PC](x86-mini-pc.md); guest networking and COSMIC on that machine are
not verified.

## Experimental x86-64 Rust kernel

The optional `hatos-kernel-x86` binary boots as an EFI application under
QEMU/Q35 and OVMF. It takes ownership of the EFI memory map, switches to
kernel page tables, unpacks the embedded initramfs into a RAM filesystem,
and loads a static x86-64 ELF from it. Its smoke fixture tests musl startup,
PID 1, anonymous mappings, serial writes, and process exit. It also mounts
procfs and reads `/proc/cmdline`, exercises read-only sysfs, and creates
directories on the device and runtime RAM filesystems. It also mounts
`devpts`, unlocks a pseudo-terminal, exchanges bytes in both directions,
and checks slave EOF after master close. It also verifies that an unprivileged
process can open its own slave by path or with `TIOCGPTPEER`, claim it as a
controlling terminal after
creating a session, and read and set terminal attributes and window size.
The fixture also checks both blocking and nonblocking reads on the slave. It
verifies the controlling terminal alias `/dev/tty` and foreground group ioctls.
The fixture verifies the x86-64
`stat` layout for regular files, symbolic links, and open descriptors.
It checks `statfs` and `fstatfs` on bounded tmpfs, regular-file `lseek`,
and file permission changes through `fchmod`. It also checks empty-directory
removal through `rmdir` and `unlinkat`, including refusal of nonempty
directories and invalid flags. The x86 mapping smoke exercises private ELF
segments with the legacy loader flags and anonymous mappings with the stack
hint used by glibc. The native thread entry point accepts the Linux pthread
flags used by musl and glibc, including the optional legacy detached flag.
The x86-64 kernel starts with a creation mask of `0022`. New files, directories
and pathname sockets use the process mask. A fork copies the current mask.
Hard links share inode metadata, including explicit access and modification
times. `utimensat` handles `UTIME_NOW`, `UTIME_OMIT`, `AT_SYMLINK_NOFOLLOW`,
empty names with `AT_EMPTY_PATH` and null names for `futimens`. MemFs stores
explicit timestamps in RAM and does not automatically timestamp every write.

The native x86 kernel supports nonblocking POSIX byte-range locks on
regular files through `F_GETLK` and `F_SETLK`. Its UEFI smoke checks
cross-process visibility, contention, and release when the owner closes
another descriptor for the same file.
Set `HATOS_X86_SMOKE_VIRTIO_BLOCK=1` when running
`just smoke-x86-rust-uefi` to include a disposable VirtIO block device.
The kernel reads a fixture marker, writes it to a second sector, flushes
the device, and reads it back. The smoke also checks the backing file on
the host. The block probe can run alongside the VirtIO GPU probe.
The native x86 desktop uses RAM-backed volumes by default. To persist Rack
and user data in QEMU, create a disposable ext4 image and boot with it.

```sh
mkdir -p build
cargo run --locked --release -p hatos-image -- build-volume --data-layout config/data-layout --out build/x86-data.ext4
just run-x86-rust-persistent build/x86-data.ext4
```

The kernel mounts the VirtIO disk at `/data` and uses its `home` and `var`
directories at `/home` and `/var`. This places the default Rack store and
application data on disk. The root filesystem still comes from the initramfs.
For apps that exceed the stock kernel's private memory window, such as
RustyWX, use `just run-x86-rust-persistent-large build/x86-data.ext4`.
It uses the desktop memory profile and assigns the VM 4 GiB of RAM.
The raw block probe and the ext4 mount use separate boots. The stock desktop
smoke opened Notes with an ext4 disk attached.
The fixture also sets and reads back runtime directory permissions and
exercises pathname Unix datagrams with bounded queues and nonblocking
receives. It checks directory iteration and directory-relative file
opens and metadata. Monotonic time uses the VM timestamp counter calibrated
with UEFI Stall. Realtime is seeded from the firmware RTC. The smoke checks
both clocks, relative and absolute timer waits, and the no-child `wait4` result. Abstract addresses and blocking socket waits are pending.
Unix stream socket pairs support bounded byte queues, descriptor flags, and
peer close. Anonymous pipes use directional descriptors, preserve small
writes atomically, and report EOF once the final writer descriptor closes.
Descriptor duplication shares the open file and its status flags. Each
descriptor retains its own close-on-exec flag. Pathname Unix stream sockets
support bind, listen, connect and accept with a bounded queue. Unnamed peers
can send bytes before accept. `SO_PEERCRED` reports the PID recorded at
connect or listen and the guest’s current root-only UID and GID. Connected Unix streams support vectored `sendmsg` and `recvmsg`.
`SCM_RIGHTS` retains queued descriptors until receipt or discard. Supported descriptors
include regular files, `/dev/null`, graphics and input devices, memfds, Unix stream
sockets and listeners, and anonymous pipe ends. A transfer that would create a
cycle through queued descriptors or pending connections returns `ETOOMANYREFS`.
An empty accept queue returns `EAGAIN`. Empty, zero-timeout `poll` and `ppoll`
calls let queued tasks run before returning zero. The x86 epoll API exposes packed
readiness events, level-triggered and edge-triggered watches, and one-shot
rearming. It accepts `epoll_pwait2` timeouts. A successful event counter write
can notify an edge-triggered watcher again while the counter stays readable. File unlink supports absolute and directory-relative paths and
keeps open files readable after their names are removed. Reads and writes that would block return `EAGAIN`.
RAM files support create, truncate, append, same-filesystem rename, and
`lseek` relative to the start, current offset, and end of the file.
The stock Wayland launcher uses `memfd_create` for its shared pixel buffer on
kernels that support it. The launcher falls back to an unlinked runtime file
when the syscall is unavailable. It sizes and writes the buffer with
`ftruncate` and `pwrite64`. The stock compositor reads it through `pread64`. The client uses RGB565
when the compositor advertises it and converts damaged rows to XRGB8888
for compositors that offer only the standard formats. Two shared buffers let
the client submit a new frame while the compositor holds the previous one.
Timer waits spin on the calibrated counter in this single-task VM path.
The x86 devtmpfs exposes `/dev/tty1` and `/dev/console` over COM1, plus
`/dev/null`. The serial tty accepts text mode and translated keyboard mode.
Reads return `EAGAIN` when COM1 has no byte ready.
PTY reads use nonblocking
semantics on the single-task x86 path. Both PTY endpoints return `ESPIPE`
from `lseek`. On an attached PTY with `ISIG` enabled, the configured
interrupt character sends SIGINT to the controlling session’s foreground
process group. Pending deliverable signals also interrupt nanosleep and
clock_nanosleep waits. The namespace has no discovered block or network devices.

```sh
rustup target add x86_64-unknown-uefi x86_64-unknown-linux-musl
just smoke-x86-rust-uefi
```

The smoke uses QEMU x86-64 with TCG, OVMF (set `OVMF_DIR` if needed),
dosfstools and mtools. Build artifacts and the serial log are in
`build/x86-rust-kernel/`. The EFI binary is enabled by the
`x86-uefi` Cargo feature in the kernel workspace.

Before `ExitBootServices`, the x86 kernel copies the physical address of
the ACPI Root System Description Pointer (RSDP) from the firmware configuration
table into kernel storage. It prefers ACPI 2.0 or later and falls back to 1.0
as described in [ACPI 6.5 §5.2.5.2](https://uefi.org/specs/ACPI/6.5/05_ACPI_Software_Programming_Model.html#finding-the-rsdp-on-uefi-enabled-systems).
After switching page tables it logs the address, or zero if absent. Missing
ACPI does not stop boot. The OVMF smoke requires a nonzero address. This
handoff does not read the RSDP contents or enumerate ACPI devices.

Before leaving UEFI, the kernel probes the Graphics Output Protocol and logs
the physical address, dimensions and pitch for a supported XRGB8888 mode.
A supported mode appears as `/dev/fb0` with Linux fixed and variable
screen information and a shared, uncached pixel mapping. The VM framebuffer
fixture verifies mode ioctls and pixel writeback.

The VM path runs one task at a time. Each process has a sparse address space
(ADR 0005). Its user window is 128 GiB at 1 TiB, in PML4 slot 2. A reservation
(`PROT_NONE`) costs no memory. Committed pages are charged against a 4 GiB limit
per process, and a commit beyond it returns `ENOMEM`. Pages are committed by
`mprotect` or `MAP_FIXED`, or on first touch. The program image loads at the start
of the window, and the stack sits at its top, growing downward on demand with a 256-page guard gap
above lower mappings (see [Stack limit](#stack-limit-and-refused-probes-contracts-k5-k7)). `brk` moves within a 1 GiB span
that starts at 48 MiB (744 MiB in the desktop profile). Position-independent
x86 guest executables load at the start of the window. The kernel's own lazy heap
lies at 512 GiB, above the window.
The x86 VM provides one virtual terminal. Login services can query VT 1
and request automatic activation through `/dev/tty0` or `/dev/tty1`.
A session leader can claim the console with `TIOCSCTTY`. The kernel
releases the claim when that leader exits. A worker can request
a parent-death SIGTERM or SIGKILL. The kernel delivers the signal at
a dispatch boundary and reports signal termination through wait4.
The x86 guest can arm an alarm, interrupt poll or epoll, and return
from a SIGALRM handler. The kernel checks alarms on syscalls and timer
ticks. Handler return restores the saved register state. A child exit
can also interrupt poll or epoll with SIGCHLD. The exit status stays
available through wait4. The x86 guest supports SIGHUP, SIGINT, SIGABRT, and
SIGTERM handlers and delivery to an authorized positive PID. Thread-directed
signals support musl synchronizing effective credential changes across pthreads,
including when a receiving thread is waiting on a futex.

The x86 kernel supports connected Unix datagram pairs for session
workers. Blocking `recvfrom` yields to runnable tasks while waiting for a
packet. Each receive consumes one packet and discards any truncated bytes.
Connected Unix stream and datagram sockets support directional shutdown.
Unix sequenced-packet pairs preserve message boundaries, report
truncation in recvmsg, and can transfer file descriptors with SCM_RIGHTS.
Socket clients can query SO_ERROR after a synchronous kernel connect.
Draining a socket with recvmsg or recvfrom rearms edge-triggered reads
when more data arrives.
Service launchers can set their descriptor limit within the x86 ceiling
of 128 and block on pipe reads while their child starts.
A readlink of `/proc/self/exe` reports the calling process's executable
path as resolved at its last successful exec.

The x86 kernel reports the calling task's user and group IDs and uses its
effective IDs for Unix socket peer credentials. The RAM filesystem checks
credentials for directory traversal, opens, file creation, and execution.
A privileged task can set user IDs, group IDs, and supplementary groups
before launching a session. The RAM filesystem preserves initramfs UID
and GID values for provisioned home directories. Privileged services
can assign owners and groups to runtime paths with `chown` and `lchown`. The x86 UEFI fixture tests the change to a
non-root account and verifies its RAM filesystem permissions. The
COSMIC greeter and authenticated session are still experimental.
The x86 RAM-backed kernel accepts `mlockall` and `munlockall`.
User pages stay resident because the kernel has no swap.

The x86 PS/2 keyboard and pointer expose evdev identity and capability
queries, sysfs input class links, and device-number links. Seat managers
can open the input devices read/write and pass their descriptors over Unix
stream sockets.

Run `HATOS_X86_SMOKE_VIRTIO_GPU=1 just smoke-x86-rust-uefi` to check
the VirtIO GPU control queue on the QEMU root bus. The kernel queries
QEMU for the enabled scanout and its dimensions, then presents a two-color
640×480 frame. The guest smoke queries the DRM/KMS topology, maps a dumb
buffer, writes a new test pattern and presents it using legacy modesetting.
The host checks the new colors in a QEMU screenshot. The smoke also checks
that the card can be found through the DRM class and device-number links
in sysfs and can read the PCI identity through the VirtIO device. It
disables the CRTC and enables it again when setting the guest framebuffer.
It verifies that duplicated descriptors share DRM master ownership
and that independent open files cannot claim it at the same time. Seat
managers can pass the open card to a compositor over a Unix stream socket.
The experimental `/dev/dri/card0` supports up to eight buffers and eight
framebuffers per open file. Each process can map multiple buffers within a
64 MiB graphics aperture, and can unmap individual ranges. The smoke
checks simultaneous aliases and partial unmapping. The driver accepts
linear XRGB8888 and ARGB8888 framebuffers through legacy and AddFB2 ioctls. The visible
mode is 640×480 and the backing buffer can have up to 1024 rows. Capability
queries report
dumb buffers with a preferred depth of 24 and shadow-copy presentation.
The universal-planes client capability exposes the primary
plane and its immutable type property. PRIME exports the same RAM backing
as a DMA-BUF descriptor. It supports CPU mappings and import of writable
descriptors into a DRM card. The smoke writes through the exported
descriptor, closes it, and verifies the pixel through the card mapping.
Legacy page flips report a readable completion event after the VirtIO
flush. The smoke flips between two buffers and verifies the event and the
final screenshot. The timestamp describes command completion. Hardware
vblank synchronization, atomic KMS, and GPU-to-GPU sharing are pending. This opt-in diagnostic
takes over the GPU output. Normal boots continue to use the OVMF GOP framebuffer.
File sync calls complete on the RAM filesystem without device writeback.
Directory-relative rename can atomically replace a file within one RAM
mount. The smoke writes, syncs, renames, and reads back a temporary file.
The kernel stores every signal's disposition per process, shares it across the
threads of a process, copies it at fork and resets caught dispositions on exec.
`rt_sigaction` accepts a handler for every signal except SIGKILL and SIGSTOP,
which return `EINVAL`. A handler for SIGPIPE returns `EOPNOTSUPP`, and a control,
alarm or child-exit handler needs `SA_RESTORER` with a restorer (`EOPNOTSUPP`
otherwise). A user-mode fault runs its handler; see
[Fault mapping and signal frames](#fault-mapping-and-signal-frames-contracts-k1-k2).
Rust programs such as uutils `cat` reset these dispositions at startup. The smoke checks that a vfork child can change its own
disposition without changing the parent’s registration.
The RAM root reads unchanged file bytes directly from the embedded archive
and allocates separate storage on the first write. Private file mappings of
archive files read directly into their reserved process backing pages. Other
regular files are mapped as file pages that are read on first touch and shared
through a page cache (see the address-space section below). The x86 VM reuses
released mmap ranges for later mappings. The x86 smoke also checks creating
and accessing anonymous RAM-backed files with memfd. It verifies writable
shared mappings, visibility through positioned reads, and file seals. A
memfd cannot shrink or move its storage to grow while it is mapped. Shared
mappings of regular filesystem files are still pending.
The dispatcher counts process groups and unreaped children against the
32 child-process slots. Threads share their process slot and count toward
the 64-task runnable limit. The smoke starts a child with 40 sibling threads
present. A new process can fail to allocate memory before those limits.
The framebuffer mapping starts after the private window. The polled QEMU
i8042 keyboard publishes Linux input events at `/dev/input/event0`.
The compositor reads monotonic event timestamps and key press, release and
repeat events. The PS/2 mouse publishes relative motion and button events at
`/dev/input/event1`. The compositor accepts both relative motion and absolute
tablet coordinates. Procfs defaults to `hatos.target=console.target`. Add a UTF-8
`/etc/hatos/x86-cmdline` file to the initramfs to supply a different boot
command line, for example `hatos.target=graphical.target`. On the hardware
build, `hatos.nvme-data=1` mounts the `hatos-data` GPT partition of the NVMe
disk as `/data`. Syscall entry saves the user stack
pointer, return address, flags, arguments, and preserved integer registers
in a frame. Floating-point state is saved separately.

In a diagnostic VM build with temporary syscall shims, stock PID 1 entered
the service loop and attempted `clone(CLONE_VM | CLONE_VFORK | SIGCHLD)`.
The kernel now runs this child context with its supplied stack and a separate
descriptor table and working directory. It suspends the parent until child exit and reports exit
status through `wait4`, including process-group selection. PID 1 loads a static ELF. Child exec also accepts ELF images with a dynamic interpreter and passes argv and envp. The interpreter uses private file mappings and page protections to load shared libraries. A successful exec gives the vfork child private backing pages and releases its parent. Ordinary fork copies the active private image and queues a child with its own descriptor table.
The scheduler switches tasks on a local APIC timer tick, yield, sleep completion,
blocking waits and exit. The x86 kernel runs musl pthreads with a shared
address space and descriptor table, per-thread TLS and basic futex wait and
wake. It discovers healthy, enabled CPUs with UEFI MP Services and reports
the CPUs that started (up to 64) through `sched_getaffinity`. Without MP
Services or two available low startup pages the kernel uses the boot CPU
only. If a processor does not start within one second, the kernel logs its
APIC ID, stops starting processors and continues with those already online.

The kernel maps one process at a time. On a timer tick, other processors
can run user threads of that process in parallel. They return their
registers before the boot CPU handles syscalls or updates mappings. The
boot CPU serializes kernel work, including file and device access. Threads
of different processes do not run simultaneously. `just smoke-x86-rust-uefi`
uses four vCPUs, checks shared memory and pipe writes, and runs CPU-bound
pthreads that read four distinct APIC IDs without yielding.
Services can spawn and reap their own children. Exiting tasks leave
orphaned children for PID 1 to reap. Each task has its own program break in the top portion of the user address range.
The smoke checks heap release and reuse, and vectored pipe reads and writes.
Poll and ppoll check descriptor readiness and reschedule cooperatively while
waiting. The x86 ppoll path accepts a timespec and a null temporary signal mask.
The x86 UEFI smoke also checks nonblocking event counters and monotonic
one-shot timers through epoll. The nested epoll fixture checks repeated writes
to an unread event counter. `uname` reports system name `HATOS`, node name
`hatos`, release `0.1.0-hatos-rust` and machine `x86_64`; the node name is
fixed because `sethostname` is not implemented. The x86 RAM
filesystem also supports advisory locks and reading symlink targets. The
inotify smoke covers entry creation, watch removal, and edge-triggered epoll
readiness after the first event is drained. The x86
watch backend also emits entry deletion and regular-file write notifications.
The x86 smoke also checks binding a kobject uevent monitor for the fixed
VM device set. The monitor has no hotplug event producer.
The runtime supports signal masks and the default or ignored SIGPIPE disposition.
Userspace handlers run for hardware faults, for the control signals that `kill`, `tkill` and
`tgkill` deliver (SIGHUP, SIGINT, SIGABRT, SIGUSR1, SIGUSR2, SIGTERM and SIGRTMIN; contract K18),
and for the alarm and child-exit signals, as described under fault mapping below.
The x86 VM uses CPU RDRAND for `getrandom` and the ELF `AT_RANDOM` entry.
A CPU without RDRAND returns `ENOSYS` for random bytes and omits `AT_RANDOM`.
Timer waits still occupy the CPU until their deadlines. Service launch and desktop startup are tracked in
[the x86-64 kernel port](https://github.com/OpenHATOS/hatos/issues/185).

### Run the stock Rust desktop

`just run-x86-rust-desktop` builds the stock graphical payload and opens an
OVMF QEMU window. `just smoke-x86-rust-desktop` boots the same image headlessly,
clicks Notes with PS/2 input, types into its editor, and checks the resulting
pixels. The build uses the same x86-64 musl guest payload as the Linux lane and
reports the artifact directory under `build/x86-rust-desktop/`. It needs the
Rust x86-64 musl and UEFI targets, OVMF, QEMU, dosfstools, mtools, and readelf.

This Rust desktop smoke uses a RAM root and a single TCG vCPU. It does not
require networking, SSH, a persistent disk, or physical hardware.

### x86 desktop memory profile

The optional `x86-desktop-memory` kernel feature manages up to 256 GiB of
identity-mapped RAM (the default is 4 GiB). It also starts the program break at
744 MiB and accepts program images up to 768 MiB. Both profiles use the same
sparse 128 GiB user window and the same 4 GiB per-process commit limit.

The x86 kernel sizes its memory from the UEFI memory map at boot. It does not
reserve RAM per process. After `ExitBootServices` it builds a pool of free
4 KiB frames from the conventional, boot-services and loader ranges above
1 MiB, and it maps a frame only when a page is first touched:

- The kernel heap is a 128 GiB virtual region at 512 GiB. A page fault on an
  unmapped heap page maps a zeroed frame. Freeing a block of 64 KiB or more
  returns its whole pages to the pool.
- A process image is virtual space in that heap. Pages that were never
  written use no RAM. Fork copies the pages that exist.
- File mappings and ELF segments from the boot archive share the archive's
  own pages, read-only, and the kernel copies a page on the first write.
  `scripts/pack-initramfs.py` pads the archive so that the data of each file
  of 4096 bytes or more starts on a page boundary. The cpio reader skips the
  zero words used as padding.
- Device drivers take physically contiguous memory below 4 GiB from a
  separate pool (128 MiB in the desktop profiles, 16 MiB otherwise).

The desktop profiles identity map the first 256 GiB of physical memory; the
ordinary build maps 4 GiB. RAM above the map is not used. The kernel prints
`RAM frames=` with the pool size at boot. When the pool is empty the kernel
stops with `out of physical memory`; it has no swap and does not terminate
a process to recover.

```sh
HATOS_X86_SMOKE_DESKTOP_MEMORY=1 just smoke-x86-rust-uefi
```

This smoke uses 4 GiB of guest RAM and verifies the x86 Linux ABI fixture
under the larger memory map. Set `HATOS_X86_SMOKE_VIRTIO_GPU=1` as well
to verify the VirtIO scanout when the kernel can be loaded above 4 GiB.

On a process switch, the x86 kernel rewrites both private and shared user
page tables before reloading CR3 once to invalidate the old translations.

Set `HATOS_X86_SMOKE_COSMIC_MEMORY=1` to run the same ABI fixture under the
COSMIC VM memory profile.

### COSMIC login and editor VM

The x86 Rust kernel supports `signalfd` and `signalfd4` for the control, alarm,
and child-exit signals provided by the kernel. The regular
`just smoke-x86-rust-uefi` test checks signal records, descriptor flags, mask
updates, and edge-triggered epoll readiness for a blocked control signal.
The smoke test also checks `getsid` before and after creating a session and
verifies that the `no_new_privs` process flag is retained across exec.
The x86 exec path honors set-group-ID on root-owned boot RAM filesystem
programs with group execute permission and without group or other write
permission. It also checks the interpreter and honors `no_new_privs` and
`nosuid`. The COSMIC image uses that support for Alpine’s `unix_chkpwd`
helper. The desktop account retains its ordinary group membership.

### Fault mapping and signal frames (contracts K1, K2)

`kernel-core` holds the pure logic for turning a CPU exception into a Linux signal and for
building the x86-64 signal frame. The kernel uses it in
`kernel/crates/hatos-kernel/src/x86_64/signal.rs`.

- `kernel/crates/kernel-core/src/fault.rs` maps a vector, error code and fault address to a
  signal, `si_code`, `si_addr` and failure-record cause, following
  `arch/x86/kernel/traps.c` and `arch/x86/mm/fault.c` in `linux/`. Vectors `#DB` (1), `#NM`
  (7), `#MF` (16) and `#XM` (19) have no mapping: in user mode the kernel ends the process
  with SIGSEGV (`SI_KERNEL`, protection cause) instead of the Linux signal. This is an
  approximation until those vectors get the FPU and debug-register details. NMI, `#DF` (8)
  and `#MC` (18) have no IDT entry, so they remain machine-level faults.
- The kernel makes the virtual-memory decision for `#PF`. An address outside the user window
  and its on-demand regions has no mapping for the process, so it is `SEGV_MAPERR` even when
  the hardware reports the page present; the kernel's own low mappings are present but
  supervisor-only. Inside those regions the hardware error code chooses `SEGV_MAPERR` or
  `SEGV_ACCERR`.
- `kernel/crates/kernel-core/src/sigframe.rs`, module `x86_64`, defines `stack_t`,
  `sigcontext`, `ucontext`, `siginfo_t` and `rt_sigframe` with the Linux UAPI sizes and
  offsets. It also builds a frame from saved registers, checks and parses one back for
  `rt_sigreturn`, and computes the frame and FP-state placement. The FP state is only the
  FXSAVE size and alignment; the XSAVE layout is not included.

A user-mode fault takes this path:

1. A page fault in the user window or an on-demand region is resolved, and the instruction
   runs again.
2. Otherwise, if the process has a handler for the signal and the signal is not blocked, the
   kernel builds a Linux `rt_sigframe` on the alternate stack (`SA_ONSTACK`, when one is
   registered) or below the stack, saves the FP state in it, and enters the handler.
   `SA_RESETHAND` restores the default disposition first; `SA_NODEFER` keeps the signal
   unblocked inside its own handler.
3. `rt_sigreturn` (syscall 15) copies the frame from user memory and checks it with
   `parse_frame` before any register changes. A frame that fails the check ends the process
   with SIGSEGV.
4. Otherwise the default action ends the whole process by that signal. The kernel writes one
   failure record line to the serial console, and `wait4` reports the signal as the
   termination status. A signal that `kill` delivers, or a timer raises, takes the same path
   and writes the same line with `cause="killed"` (K26):

```text
HATOS failure: time=122954945 pid=4 tid=4 command=init signal=11 SIGSEGV cause="bad address" address=0000000000000020 pc=00000001000013f4
```

The UEFI smoke runs the contract fixtures on the Rust kernel after the base boot:
`tests/x86-k1-fault-survive.rs` (K1: default actions, failure records and `wait4`),
`tests/x86-k2-signal-handler.rs` (K2: handlers, `SA_*` flags, nested faults, the alternate
stack and `rt_sigaction` refusals), `tests/x86-k5-stack.rs` and `tests/x86-k7-probes.rs`.
`just smoke-x86-rust-uefi` runs them all. `HATOS_X86_SMOKE_CONTRACT=k1` (or `k2`, `k5`, `k7`)
runs one of them. The kernel-core unit tests run in `just check-kernel`.

`HATOS_X86_SMOKE_CONTRACT=k5-heavy` runs `tests/x86-k5-stack-heavy.rs`, the heavier K5 fixture
written for [#567](https://github.com/OpenHATOS/hatos/issues/567). It is not in the default
`just smoke-x86-rust-uefi` set. It may run with `HATOS_X86_SMOKE_COSMIC_MEMORY=1`, the profile the
Firefox smoke boots; no other contract may. The fixture prints `HATOS K5 heavy: step <name>` before
each step, so a stall shows the step that hangs. `tests/test_smoke_rust_uefi_memory.py` checks
the memory-profile rule in `just check-python`.

Not covered yet: no fixture rejects a bad `rt_sigreturn` frame, the XSAVE and AVX state is not
saved in signal frames ([#140](https://github.com/OpenHATOS/hatos/issues/140)), and the
Linux fallback kernel does not run these fixtures (the UEFI harness boots only the Rust kernel).

### AArch64 signal frame (#140)

`kernel/crates/kernel-core/src/sigframe.rs`, module `aarch64`, defines the Linux arm64
`rt_sigframe` (`siginfo_t`, then `ucontext_t` with `uc_stack`, `uc_sigmask` and `uc_mcontext`)
and the `fpsimd_context` record, with the offsets of `arch/arm64/include/uapi/asm/` in
`linux/`. `kernel/crates/hatos-kernel/src/sched/mod.rs` uses it.

Delivery follows Linux `arch/arm64/kernel/signal.c`:

- A frame record (`x29`, `x30`) and the 4688-byte frame go below `sp`, 16-byte aligned.
  The kernel writes the frame up to the end of the record list; the rest of the 4096-byte
  `__reserved` area is left as it was.
- The handler gets the signal number in `x0`. `x1` (`siginfo_t *`) and `x2` (`ucontext_t *`)
  are set only with `SA_SIGINFO`.
- The handler returns to `sa_restorer` with `SA_RESTORER`, otherwise to the kernel's
  `rt_sigreturn` trampoline page.
- `v0` to `v31`, `FPSR` and `FPCR` are saved in the `fpsimd_context`.
- `uc_stack` reports `SS_DISABLE`, and `sigcontext.fault_address` is set for the `SIGBUS` that
  a file-mapping fault raises.
- When the frame cannot be written below `sp`, the kernel prints one `bad signal stack` line
  with the pid, `sp` and errno, and ends the process with `SIGSEGV`.

`rt_sigreturn` checks the whole frame before it changes a register, and ends the thread with
SIGSEGV when a check fails: `sp` must be a 16-byte-aligned user address that holds the whole
frame, `pstate` must be `EL0t` with only `NZCV`, `pc` (4-byte aligned) and `sp` must be user
addresses, and the record list must be well formed, with exactly one 528-byte
`fpsimd_context`. `esr_context` records are ignored; other records are refused, because the
kernel cannot restore them. The kernel keeps no table of frames (#46).

`just check-kernel` runs the layout and parse tests. `just smoke-rust-sigframe` runs
`tests/rust-sigframe.rs` in QEMU: a handler overwrites every FP/NEON register, a handler reads
and edits the frame through musl's `ucontext_t` layout, forged frames are refused, and an
unusable signal stack ends only its process.

Limits:

- There is no alternate signal stack: `sigaltstack` still reports success without acting, so
  `SA_ONSTACK` handlers run on the normal stack
  ([#77](https://github.com/OpenHATOS/hatos/issues/77)).
- `SA_RESTART` is stored and reported by `rt_sigaction`, but an interrupted syscall still
  returns `EINTR` ([#98](https://github.com/OpenHATOS/hatos/issues/98)).
- Of the CPU faults, only the file-mapping `SIGBUS` reaches a handler; the others end the
  process ([#139](https://github.com/OpenHATOS/hatos/issues/139)).
- No `esr_context` record is written, and there is no SVE state (the Cortex-A53 has none).
- The layout is checked against musl and the Linux uapi headers, not against glibc.
- Tested in QEMU `raspi3b` only, not on physical Pi hardware.

### Address-space region map (contract K3)

`kernel-core/src/vmspace.rs` holds the pure region map that the sparse address space needs
(research R3; tasks T039 and T046). A `VmSpace` covers one page-aligned window and keeps its
regions sorted, disjoint and merged. A `PROT_NONE` region is a reservation and costs no commit
charge. Any other protection is committed, and its bytes count against the space's limit. The
map provides:

- reservations of any size up to the window, where an address hint is advisory;
- `MAP_FIXED`, which replaces overlapping pages, and `MAP_FIXED_NOREPLACE`, which fails with `EEXIST`;
- unmap and protect, which split and merge regions and charge or release the committed bytes;
- `ENOMEM` when no free gap fits, when a protected range is not fully mapped, or when a commit
  would exceed the limit.

A refused call leaves the map unchanged. The host tests in `kernel-core` run in `just check-kernel`.
The `vmspace_regions` fuzz target (`fuzz/fuzz_targets/vmspace_regions.rs`) runs in `just fuzz` and
checks the invariants after every random call.

The x86-64 kernel uses the map in `kernel/crates/hatos-kernel/src/x86_64/vm.rs` (ADR 0005,
tasks T047 and T048, [#408](https://github.com/OpenHATOS/hatos/issues/408)). Each process keeps
its regions in a `VmSpace` and owns a PDPT. The PDPT is linked into PML4 slot 2 while the process
runs. `mmap`, `munmap`, `mprotect`, `brk`, `mremap` and `madvise` act on that map:

- `mremap` supports `MREMAP_MAYMOVE` and `MREMAP_FIXED`. It grows in place when the space after
  the mapping is free. Otherwise it moves the mapping, and the frames move with their pages, so
  no bytes are copied. A file mapping always moves, and a grown part reads the file's next bytes. `MREMAP_DONTUNMAP` fails with `EINVAL`.
- `madvise` accepts `NORMAL`, `RANDOM`, `SEQUENTIAL` and `WILLNEED`, which change nothing.
  `DONTNEED` and `FREE` return the range's frames. The range then reads as zeros, or in a file
  mapping as the file's bytes.
  Other advice values fail with `EINVAL`.
- `mmap` with `MAP_FIXED_NOREPLACE` fails with `EEXIST` over a mapping. A file mapping checks
  its descriptor before the range changes, so a failed call keeps the old mapping.

The fixture `tests/x86-k3-address-space.rs` passes in the plain `just smoke-x86-rust-uefi` run,
and k3 is no longer in `PENDING_CONTRACT_FIXTURES`. Its last step re-commits the released chunk with
`MAP_FIXED`, because `mprotect` of an unmapped range fails with `ENOMEM` on Linux too. The base
fixture `tests/x86-uefi-init.rs` checks `mremap` and `madvise` as well (exit status 60 on failure).

File pages (research R4, tasks T043 and T049, [#409](https://github.com/OpenHATOS/hatos/issues/409),
[#465](https://github.com/OpenHATOS/hatos/issues/465)) are the file mappings of regular files outside
the boot archive. `kernel-core/src/filemap.rs` holds the pure record of which address ranges are file
pages, and the file byte each starts at (host tests in `just check-kernel`). `x86_64/lazy.rs` holds
the page cache, keyed by filesystem, inode number, on-disk inode generation (`i_generation` on ext4),
and page index. The first touch of a page reads it into a frame. Later mappings of the same page
share that frame, and each entry that maps it holds a reference. The last reference returns the frame
to the pool, so the cache keeps nothing once a file has no mapping (ADR 0006). `x86_64/vm.rs` maps a
cached frame read-only with the software bit `CACHED`. A write to a private mapping copies the page
first, and a fork adds a reference for each shared page. The mapping costs no frame until a page is
touched, and file-backed regions do not count against the 4 GiB anonymous commit limit.

- `mmap(MAP_SHARED)` of a read-only descriptor maps the file read-only (with optional advisory hint,
  `MAP_FIXED`, or `MAP_FIXED_NOREPLACE`), and the mappings of one file share its frames.
- `mmap(MAP_PRIVATE)` maps the file with the requested protection. A write copies its page.
- `write(2)`, `pwrite(2)`, `fallocate(FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE)`, `ftruncate(2)`,
  and `open(O_TRUNC)` keep live cached pages coherent: writes and hole punches update cached frames
  in place, and truncating a file zeroes the partial tail page and invalidates cached PTEs past EOF.
- Touching a mapped file page at or past EOF raises `SIGBUS` (`BUS_ADRERR`), and a backing read error
  raises `SIGBUS` (`BUS_OBJERR`); bytes in the final partial page past file size read as zeros.
- `sysinfo` (syscall 99) reports the frame pool's total and free bytes in `totalram` and `freeram`,
  so a process can see the frames a mapping takes. Every other field is zero.

The fixture `tests/x86-shared-file-map.rs` runs under `HATOS_X86_SMOKE_CONTRACT=shared-file-map`.
That run attaches a disposable ext4 data volume that holds `/data/shared/large.bin`, a 32 MiB file
written by `scripts/smoke-x86-rust-uefi.py`. The fixture checks that mapping costs no frames before a
touch, that every word matches the file, that a forked child and the parent share one copy of the
file, that a window at a file offset shows the file's bytes, that a writable shared mapping is
refused, that a private write stays private and leaves the file unchanged, that `mprotect`,
`madvise(MADV_DONTNEED)` and `mremap` keep those rules, that `pwrite(2)` and `PUNCH_HOLE` are
immediately coherent with live mappings, that `ftruncate` and beyond-EOF touches raise `SIGBUS`,
that `MAP_SHARED` honors advisory hints, `MAP_FIXED`, and `MAP_FIXED_NOREPLACE`, and that ext4 inode
reuse does not serve stale cached pages. It passes in the plain `just smoke-x86-rust-uefi` run.

Limits of this implementation:

- `mremap` of a range that holds more than one protection fails with `EFAULT`.
- The cache keeps no pages after a file's last mapping goes away (by design in ADR 0006, to bound
  memory without an eviction policy).
- Whole pages of boot-archive files map in place and share their frames, as before. Other regular
  files are file pages (above). Descriptor errors are still caught before the range changes.
- `MAP_SHARED` of a file outside the boot archive is read-only. A writable shared mapping, and an
  `mprotect` that makes one writable, fail with `EACCES`. `MAP_SHARED` of an archive file keeps its
  earlier behaviour: a read-only request is a private snapshot, and a writable one is refused.
- The anonymous commit limit is fixed at 4 GiB per process (file-backed mappings are not charged).
  No per-user or system-wide limit exists yet.
- A kernel-mode allocation failure still halts the machine.

### Stack limit and refused probes (contracts K5, K7)

- The main-thread stack ends at the top of the process window. At `execve` it commits 64 KiB
  (`INITIAL_COMMIT` in `kernel-core/src/stack.rs`). Unmapped space below it grows on demand up to
  the soft `RLIMIT_STACK` (with no fixed 1 GiB cap, bounded by the process 4 GiB commit limit)
  while keeping a 256-page guard gap (`GUARD_GAP`, the Linux `stack_guard_gap`) above the highest
  mapping below the stack (#545). The decision is `growth_start` in `kernel-core/src/stack.rs`.
  The kernel applies it in `vm.rs` (`grow_stack_if_needed`) on both page faults and kernel accesses
  to user memory, so a `read` or `write` into the stack also grows it. Advisory (`Placement::Any`)
  `mmap` hints and in-place `mremap` growth stay below `stack::advisory_ceiling` so non-fixed
  mappings do not block normal stack growth, while explicit `MAP_FIXED` / `MAP_FIXED_NOREPLACE`
  mappings remain free to choose any unmapped address. A fault past the soft limit
  or inside the guard gap ends the process with SIGSEGV, unless it has a SIGSEGV handler on an
  alternate stack.
- `getrlimit(RLIMIT_STACK)` reports a soft limit of 8 MiB and an unlimited hard limit, as Linux
  does. `setrlimit` stores both values for the process. It rejects a soft limit above the hard
  limit with `EINVAL` and a raised hard limit without `CAP_SYS_RESOURCE` with `EPERM`. A fork
  copies the limits, and an exec keeps them. A lowered or raised soft limit applies to later growth.
- Limit: the stack is not shrunk, and `munmap` or `mprotect` of stack pages changes the
  mapping like any other range. A process that remaps its own stack top gets growth on the
  region that replaces it.
- Covered by `tests/x86-k5-stack.rs`, which passes on both HATOS and Linux: the reported limits;
  7 MiB of recursion on the stack (growth past the initial 64 KiB); an overflow with an alternate
  stack and with no handler; a soft limit lowered to 1 MiB (a write 512 KiB below the top grows,
  one 2 MiB below ends by SIGSEGV); a soft limit raised above 1 GiB (1 GiB + 128 MiB, growing to
  1 GiB + 64 MiB below the top, #545); and the 256-page guard gap above a `MAP_FIXED_NOREPLACE`
  mapping placed 16 MiB below the stack (2 MiB above grows; 512 KiB above ends by SIGSEGV, #545).
  Results are in [the Linux control](x86-linux-abi.md#fixture-controls-k1-k2-k5-k7).
- Refused probes: `prctl(PR_SET_SECCOMP)` returns `EINVAL`; `seccomp(2)` returns `ENOSYS`;
  `socket` with `AF_NETLINK` or `AF_INET6` returns `EAFNOSUPPORT`; `setsockopt` with an
  unknown option on an `AF_INET` stream socket returns `ENOPROTOOPT`; `memfd_create` with
  unknown flags returns `EINVAL`.
- Decision: an unknown `prctl` option returns `ENOSYS`, where Linux returns `EINVAL`. The K8
  syscall-log contract pins option 9999 at `ENOSYS` (`HATOS gap: kind=option`), so K7 does
  not probe that option. Changing it requires updating both contracts together.

### Shared memory and process information (contracts K4, K6)

Tasks T041, T042, T050 and T051. Fixtures: `tests/x86-k4-shared-memory.rs` (contract `k4`) and
`tests/x86-k6-procfs.rs` (contract `k6`). Both pass in the plain `just smoke-x86-rust-uefi` run.
Both mount procfs on the initramfs's empty `/proc` first, as the base fixture does, because the
kernel does not mount it before `/init`.

**Shared memory (K4).** The bytes, size and seals of a memfd belong to one object, and each open
descriptor has its own offset and access mode (`x86_64/memfd.rs`, `MemObject` and `MemFile`).

- `memfd_create` accepts `MFD_CLOEXEC` and `MFD_ALLOW_SEALING` and returns `EINVAL` for other
  flags.
- `open("/proc/self/fd/N", flags)` returns a new description of the same memfd with `flags`
  (`fs.rs`, `reopen_descriptor`). With `O_RDONLY`, `write` fails with `EBADF`, and
  `mmap(MAP_SHARED, PROT_WRITE)` fails with `EACCES`. `O_RDWR` and `O_WRONLY` reopens are writable,
  and a read through a `O_WRONLY` reopen fails with `EBADF`.
- `mmap(MAP_SHARED)` of a memfd works with `PROT_READ` or `PROT_READ|PROT_WRITE`, at a non-zero
  page-aligned offset, and with an address hint (advisory, K3). Writes through one mapping are
  visible through every other mapping of the object, in every process.
- A descriptor passes over `SCM_RIGHTS` with the same object.
- Shared mappings live in the framebuffer aperture (`gop.rs`, `user.rs`), which the kernel
  repaints for the active process at each switch. They are not in the sparse user window (ADR
  0005), so the mapping code in `vm.rs` is unchanged. `vm.rs` gains only a read-only `regions()`
  accessor that `/proc/self/maps` uses.

Limits, each a gap against Linux:

- `/proc/self/fd/N` reopens only memfd descriptors. Other kinds return `ENXIO`. Linux also
  reopens pipes and regular files.
- A shared mapping counts against the aperture: 64 MiB per process in the default profile and
  128 MiB in the desktop profile (`APERTURE_BYTES`). A larger one returns `ENOMEM`.
- `MAP_SHARED` is accepted only on its own. Any other flag, such as `MAP_FIXED`, makes the call
  fail with `EINVAL`.
- The hint of a shared mapping is ignored. The mapping goes to the first gap in the aperture that
  fits, so the address is not the hint.
- `O_TRUNC` on a reopen is ignored. `memfd_create` keeps no name, so `/proc/self/maps` lists a
  shared memfd mapping without a pathname.
- `stat`, `lstat` and `readlink` do not see `/proc/self/fd/N`. Only `open` does.

**Process information (K6, and K12 for the per-thread file).** `/proc/self/fd` lists one entry per
open descriptor, and `/proc/self/task` lists the threads of the caller. `/proc/self/stat`,
`/proc/self/status`, `/proc/self/maps`, `/proc/self/task/<tid>/stat`, `/proc/cpuinfo` and
`/proc/meminfo` are in Linux format. `/proc/self/ns/user` and `/proc/self/ns/mnt` read as links.

- The text is built by `kernel-core/src/procfs.rs` (host tests `process_info_tests` and
  `proc_path_tests`) and written into the file when it is opened. The mount and the open paths are
  in `x86_64/fs.rs`, and the per-process facts are gathered in `x86_64/procself.rs`. The mount
  creates the placeholder files and directories, and `open` fills them in.
- Fields HATOS does not supply are zero, as K6 requires. In `stat` only the pid, command, state,
  parent, thread count and virtual size (field 23) are real. `status` takes the names, ids, uids
  and gids and the capability sets from the process credentials, and its memory fields are zero.
  `meminfo` takes `MemTotal` and `MemFree` from the frame pool, with `MemAvailable` equal to
  `MemFree`, and the other keys are zero. `cpuinfo` has one entry per CPU with the `processor`
  and `core id` numbers, `physical id` 0, `siblings` and `cpu cores` 1, and `cpu MHz`, `cache
  size` and `flags` empty or zero.

Limits, each a gap against Linux:

- A generated file is a snapshot taken at `open`. A later read through the same descriptor
  returns that snapshot, where Linux regenerates it on each read.
- `stat`, `lstat` and `readlink` do not see `/proc/self/task/<tid>/stat`. Only `open` does.
- `/proc/self/task/<tid>` for another thread returns `ENOENT`, as an exited thread's directory
  is removed when a new thread's files are made.
- Generated files for the caller exist under `/proc/self`. `/proc/<own pid>/fd/N` also reopens.
  Other live processes' `stat`, `status` and `cmdline` are generated by K27, and the other files
  of another process are not.
- `stat` of a generated file reports the size of its placeholder, which is 0. The text appears
  only when the file is opened.
- `/proc/self/maps` shows no pathnames. The `[stack]` and `[heap]` labels are not supplied.
- `/proc/meminfo` has only the keys listed above, and `/proc/cpuinfo` has only the fields listed
  above. Other Linux keys are absent.

### Refused-request log (contract K8)

Add `hatos.syscall-log=1` to `/etc/hatos/x86-cmdline` and the Rust kernel writes one
serial line for each refused request, in the Firefox gap-list format
([commands.md](../specs/001-firefox-on-hatos/contracts/commands.md#gap-list-log-line)):

```text
HATOS gap: kind=syscall name=9999 result=ENOSYS pid=1 comm=init
```

- `kind=syscall`: a system call that returned `ENOSYS`, named by its number.
- `kind=option`: `prctl` refused with `ENOSYS` or `EOPNOTSUPP`, named `157:0:<option>`
  (prctl has no level, so the level is 0).
- `kind=option` for `setsockopt` refused with `ENOPROTOOPT`, named `54:<level>:<option>`.
- `kind=option` for `sendmsg` (46) and `recvmsg` (47) refused with any errno, named
  `46:0:<flags>` and `47:0:<flags>` (no level, so 0; the flags are the call's third argument). For
  example `46:0:64` is `MSG_DONTWAIT`. `EAGAIN` from `recvmsg` on an empty non-blocking socket is
  logged too, as a refusal.
- `kind=option` for `getsockopt` (55) refused with `ENOPROTOOPT`, named `55:<level>:<option>`. The
  Firefox IPC channel's `getsockopt(SOL_SOCKET, SO_SNDBUF)` is `55:1:7` before K25.
- `kind=option` for `fcntl` (72) refused with any errno, named `72:<command>:<argument>` (no level,
  so the command goes in the level slot).
- `kind=option` for `arch_prctl` refused with `EINVAL`, named `158:0:<code>` (the same
  level-0 convention as prctl). Before K15, Firefox's WebAssembly runtime logged `158:0:4097`
  (ARCH_SET_GS). That code is implemented now, so it no longer appears.
- `kind=path`: `ENOENT` from `open`, `openat`, `stat`, `lstat`, `newfstatat`, `access`,
  `faccessat` or `faccessat2`, named by the encoded path.
- `kind=process` (K20): a `fork` (57), `clone` (56) or `execve` (59) that the kernel refused, named
  `<call>:<reason>`, where the reason is the check that refused it (`process-slots`,
  `runnable-limit`, `exited-limit`, `vfork-pending`, `flags`, `address`, `load`, `threaded`, and so on: the list is
  `kernel_core::gap_log::reason`). The result is the errno the call returned. The first refusal of
  each key in a process also writes `HATOS process refusal: call=<n> reason=<class> errno=<E> pid=<n>`
  followed by the counts it was measured against: the runnable queue, the live process groups, the
  unreaped exits and the parents holding them (`exited_by_parent=<pid>:<count>,...`), whether a vfork
  child is pending, and the frame pool. That line is not a gap line.

The first refusal of each (pid, kind, name, errno) prints its line. Later repeats are counted,
and when the process ends each repeated key prints the same line with ` count=<n>`. A request
that fails with two errnos is two keys, each counted apart.

A call that waits and is resumed on another thread returns that thread's saved result. Only a call that
returns on its own thread is recorded (K25: the check compares thread ids, not process ids). A blocking
`recvmsg` that waited in an earlier build logged another thread's result under its own name.

The `sendmsg` refusal for a descriptor the kernel cannot pass (K25) also writes a diagnostic
`HATOS rights refusal: pid=<n> fd=<n> file=<kind>` line for its first 64 occurrences. That line is
not a gap line.
PID 1's count lines appear before `HATOS x86 kernel: /init exit=`. Without the option
the kernel writes no gap lines, and the existing `syscall unimplemented=` line is unchanged.

Coverage (#455): `ioctl` (16) requests refused with `ENOTTY`, `EOPNOTSUPP`, or `ENOSYS` are
logged as `kind=option` named `16:0:<request>` (low 32 bits); `fcntl` (72) refusals are logged
as `72:<command>:<argument>`; fatal user-mode faults log `kind=fault name=<signal> result=EFAULT`;
non-UTF-8 paths fail UTF-8 decoding in `read_path` with `EINVAL` and are percent-encoded as
`kind=path` (`ENOENT` applies to valid-UTF-8 missing paths that reach filesystem lookup); and a
process tracks at most 1024 distinct keys (raised from 128), writing
`HATOS gap overflow: pid=<n> comm=<name> dropped=<n>` on exit when any new keys were dropped beyond
that cap or when reserving storage for a new key failed. The smoke remains env-gated
(`just smoke-x86-rust-syscall-log`) and has no Linux-fallback control.

A user fault also writes a diagnostic line after its `HATOS failure:` record:
`HATOS fault map: pid=<n> pc=<16 hex> region=<start>-<end> prot=<rwx>`, or `region=none`. It
names the mapped range that holds the faulting instruction, so a binary or library offset can be
found (the Firefox run used it to find `mozalloc_abort`). It is not a contract line. The rules are in `kernel/crates/kernel-core/src/gap_log.rs`, with unit tests run
by `just check-kernel`.

`HATOS_X86_SMOKE_SYSCALL_LOG=1 just smoke-x86-rust-uefi` (or `just smoke-x86-rust-syscall-log`)
boots `tests/x86-k8-gap-log.rs` with the option set. The smoke checks each line and count,
parses the serial log with `scripts/firefox_gaps.py`, and writes `gap-list.json` beside
the serial log in `build/x86-rust-kernel/run-*/`. This mode runs alone.

The experimental COSMIC target uses HATOS PID 1 to start the guest seat,
system bus, session service, account daemon, and greetd. It uses Alpine x86-64 packages for
COSMIC, Mesa, PAM, seatd, and D-Bus. QEMU runs with KVM, OVMF, a VirtIO GPU,
8 GiB of guest RAM, and networking disabled by default. A logged-in session with the
panel and dock used about 3 GiB of host memory. The `x86-cosmic-memory` build
allows 512 open descriptors per process so the
panel can receive shared-memory buffers from its applets. The desktop session
uses Mesa software rendering.
QEMU backs guest pages as they are touched, so the guest RAM setting is larger
than the measured host resident footprint. The image creates a disposable local
user and prompts for a password during the build. The guest image stores
the salted password hash. For unattended builds, supply a single password
line on standard input.

```sh
podman build -t localhost/hatos-cosmic-vm config/cosmic-vm
container=$(podman create localhost/hatos-cosmic-vm)
payload=$(mktemp -d)
podman export "$container" | tar -xf - -C "$payload" --no-same-owner
podman rm "$container"
HATOS_COSMIC_ROOT="$payload" just build-x86-cosmic
just run-x86-cosmic
```

**The payload is not reproducible.** The `alpine:3.25.0` tag stays fixed, but
`apk add` installs the current repository versions. On 2026-12-14 a fresh
build installed `cosmic-comp` 1.12.0 and libinput 1.32.0. Four libraries in
`alpine-files.list` had new sonames, and `lcms2` was no longer installed.
With the list updated to match, the installed system stopped with
`Failed to initialize libinput backend` and did not show the greeter. The
tested package set has `cosmic-comp` 1.0.15, libinput 1.31.3, Mesa 26.1.6
and LLVM 22.1. Keep a payload with those versions and reuse it.

The same Alpine payload supplies the optional [Linux Wi-Fi RAM
boot](x86-mini-pc.md#provision-a-cosmic-wi-fi-ram-boot). Only
`just build-x86-cosmic-wifi` stages the wireless tools and sealed configuration.
It requires a Linux submodule checkout and builds separate EFI and initrd files.

Log into the console window as `cosmic` with the password supplied at
build time. The normal image starts the COSMIC session and uses the
packaged theme defaults, icons, desktop entries, and Pop Launcher plugins.
The greeter and session use the en_US.UTF-8 locale and include XKB Compose tables.
The greetd PAM session hook records the COSMIC login’s POSIX session in a
root-only directory and removes the record on logout. The root-owned D-Bus
service allows COSMIC’s power-menu **Lock Screen** and **Super+Escape** actions
to request a lock for that session. The stock COSMIC locker verifies the
password with PAM. The standard image passed Super+Escape, password unlock,
logout, seat release, and a second login. A native diagnostic image also
passed power-menu lock. See [#351](https://github.com/OpenHATOS/hatos/issues/351).

If graphical startup fails, the COSMIC supervisor stops the services it
started and starts the HATOS recovery shell on the guest serial console.
Connect to the VM’s serial device for recovery. Serial reads block by default,
and callers can request nonblocking reads with `O_NONBLOCK`.

For a COSMIC VM with a persistent home and Hat Rack data directory, build
a data-enabled image and create a separate ext4 data volume. Reuse the same
volume across boots:

```sh
HATOS_COSMIC_ROOT="$payload" HATOS_X86_RUST_DATA=1 just build-x86-cosmic
cargo run --locked --release -p hatos-image -- build-volume --data-layout config/data-layout --out build/x86-cosmic/data.ext4
python3 scripts/hatos-x86-rust-desktop.py --cosmic --data-disk build/x86-cosmic/data.ext4
```

#### Cargo in the COSMIC data VM

The data VM and installed image include the Alpine CA bundle at
`/etc/ssl/certs/ca-certificates.crt`. With Ethernet attached, the existing
`network.service` runs `hatos-net` to read the DHCP DNS address from
`/proc/net/ip` and write `/run/hatos/resolv.conf`. The guest's
`/etc/resolv.conf` links there. Without a lease, DNS can be unavailable.

For a new 8 GiB data file instead of the 256 MiB test volume, use the
following after building the data-enabled image above. The volume command
refuses to replace an existing file. Reuse it by running just the second
command. The optional `--network` flag attaches user-mode VirtIO Ethernet
without host port forwarding. Only enable it for a trusted guest on a
suitable host. Guest programs may reach host services, including those
bound to loopback. Leave the flag off when host isolation is required.

```sh
cargo run --locked --release -p hatos-image -- build-volume --installed-volume data --data-layout config/data-layout --out build/x86-cosmic/rust-data.ext4
python3 scripts/hatos-x86-rust-desktop.py --cosmic --data-disk build/x86-cosmic/rust-data.ext4 --network
```

After login, the COSMIC session adds `/home/cosmic/.cargo/bin` to the front
of `PATH`. Cargo discovers `/.cargo/config.toml` above projects in the
home directory. It selects `rust-lld` for `x86_64-unknown-linux-musl`
without replacing the user's own configuration. Static linking remains
the default. For a single binary, `cargo musl-dynamic` passes the loader
path and startup objects to the final link. The build takes `Scrt1.o`,
`crti.o` and `crtn.o` from the host Rust target's self-contained musl
directory. They live under `/usr/lib` alongside `libc.so` and
`libgcc_s.so` links to the guest musl loader and GCC runtime.

The image does not install Rust or a C compiler. A full in-guest
`rustup-init --default-host x86_64-unknown-linux-musl --profile minimal`
and Cargo build remain part of [#412](https://github.com/OpenHATOS/hatos/issues/412).

The x86 kernel supports alternate stacks for its userspace signal handlers.
It preserves the active thread’s stack registration across signal return
and clears it on exec or creation of a shared-VM thread. Creating an
existing directory reports `EEXIST` even when the caller cannot add entries
to its parent, which lets ordinary `mkdir -p` traverse system directories.

The native kernel mounts the disk at `/data` and binds its home and var
directories at `/home` and `/var`. It checks for aged ext4 journal
transactions about once a second at syscall entry. The default journal
commit interval is five seconds. Use `fsync` for immediate durability.
File renames emit paired inotify move records to watched directories and
a move notification to watchers of the renamed file itself.
The payload stages the shared MIME database and COSMIC desktop associations
used by Files to identify documents and select an application. COSMIC Text
Editor’s Git management uses the Alpine Git executable for local operations.
The image includes the main executable and its runtime libraries.
In a COSMIC Terminal session, run `notify-send "HATOS notification"` to
send a desktop notification over the session bus. The image builds a
HATOS adaptation of System76 COSMIC Notifications Epoch 1.0.15 with a
longer panel handshake on the single-vCPU VM. The notification center
retains messages after the popup closes. The payload includes the hicolor
icon theme index for applet and desktop icon lookup.
COSMIC startup provisions
`/home/cosmic` with guest UID and GID 1001. The data-enabled image is
`boot-data.efi`. Hat Rack’s CLI is included in the base guest payload.
The optional HATOS COSMIC Store probe is based on System76 COSMIC Store
Epoch 1.0.15, modified for signed offline Hat Rack catalogs. Build it with
Podman and stage it in the persistent COSMIC guest:

```sh
bash scripts/build-cosmic-store.sh
HATOS_COSMIC_ROOT="$payload" HATOS_X86_RUST_DATA=1 \
    HATOS_COSMIC_STORE_BIN=build/x86-cosmic/store/hatos-cosmic-store-probe \
    just build-x86-cosmic
```

Set up a trusted catalog for the COSMIC user before launching
**HATOS COSMIC Store**. The VM test verified install, open, upgrade and removal
against a signed fixture. Interactive search and navigation remain under
qualification in [#356](https://github.com/OpenHATOS/hatos/issues/356).

The image stages the Files applet that COSMIC Session starts at login. It also
bundles COSMIC Files, Terminal, Text Editor, and Player with their desktop
entries. The Player payload includes the GStreamer scanner and plugins for
WebM with VP8 and Vorbis, WAV, text subtitle parsing and rendering, deinterlacing, and
pitch-preserving speed changes. The VM desktop entry invokes the Player setup
script through `/bin/sh`. The script selects Iced’s OpenGL renderer and makes
GStreamer scan plugins in-process. A native VM
probe displayed VP8 frames using Mesa llvmpipe. Guest audio output and
Player controls are tracked in [#355](https://github.com/OpenHATOS/hatos/issues/355). The x86 kernel detects the QEMU
VirtIO sound PCI transport, reads its stream count, and queries PCM stream 0
through the control queue during boot. QEMU reports a playback stream with one
or two channels. When the stream supports 48 kHz stereo signed 16-bit PCM,
the probe sets those parameters, prepares the stream, and releases it. Verify
that sequence and PCM transmission with
`HATOS_X86_SMOKE_VIRTIO_SOUND=1 just smoke-x86-rust-uefi`. The smoke test
sets `hatos.virtio-sound-probe=1`, which sends eight periods of a 750 Hz
test tone followed by two periods of silence to drain the host audio buffer.
It validates the stereo samples in the host-side
`virtio-sound.wav` recording after QEMU exits.

On supported VirtIO, HD Audio and USB Audio Class 1.0 devices (the last one is
preferred when attached, see the x86-64 USB audio note above), devtmpfs exposes `/dev/hatos-pcm` as a
write-only device available to unprivileged processes. It accepts interleaved stereo
signed 16-bit little-endian PCM at 48 kHz. One open file description owns the
stream at a time. Writes can return short counts and wait for one period of
transfer. The final close pads any partial period with silence, drains the
output, and releases the stream. Verify unprivileged write access, exclusive
open, and reopen with `HATOS_X86_SMOKE_PCM_USERSPACE=1 just smoke-x86-rust-uefi`.
The smoke test compares the full recording with the waveform sent from
userspace.

`just smoke-x86-rust-hda` selects the hardware kernel and QEMU `intel-hda`
with `hda-duplex` instead. It checks a four-period burst, silence while the
writer spins for two seconds without a syscall, and the whole 750 Hz waveform
(96 periods, 2.048 seconds) in `hda.wav`. The pause splits a stereo frame.
The long tone wraps the DMA ring. Use
`HATOS_X86_SMOKE_EFI_OUT="$PWD/build/hda.efi" just smoke-x86-rust-hda`
to keep the same EFI for a [mini PC microphone check](x86-mini-pc.md#native-hd-audio).
The driver polls the stream on syscalls and timer ticks. If a writer goes
quiet for 250 ms, the next poll stops DMA before the ring replays stale audio.
Long kernel operations can delay this check. The driver supports
one direct converter-to-pin route at a time, not mixers or recording. USB audio
is a separate driver (see the x86-64 USB audio note in the Bluetooth, USB and
camera list).

The COSMIC container builds and packages `hatospcmsink`. On a VM
with a supported audio device, GStreamer discovers the sink and converts
decoded audio to the kernel format. Use the same COSMIC image and start
QEMU with a recording or host playback backend:

```sh
python3 scripts/hatos-x86-rust-desktop.py --cosmic --audio wav
python3 scripts/hatos-x86-rust-desktop.py --cosmic --audio pipewire
```

The WAV backend writes `virtio-sound.wav` in the printed VM artifact
directory. The PipeWire backend uses the host’s default playback device.
The audio device is optional. The sink reports a failed open when the
device is absent, allowing GStreamer to try other sinks. A signed-in
Player session decoded a VP8/Vorbis sample and recorded its audio in QEMU.
Player window responsiveness and reopen behavior are tracked in
[#355](https://github.com/OpenHATOS/hatos/issues/355) and
[#376](https://github.com/OpenHATOS/hatos/issues/376).
The image uses a solid background when the Alpine payload omits the default
wallpaper.

The panel loads the packaged Wayland server library at runtime. The VM
image includes Mesa’s software DRI drivers for EGL clients. To reproduce the editor
test, rebuild with `HATOS_COSMIC_EDITOR_PROOF=1` alongside
`HATOS_COSMIC_ROOT`, then launch the rebuilt image. In that test image,
the authenticated session opens an empty
`/home/cosmic/hatos-cosmic-proof.txt` in COSMIC Text Editor. Enter the text
`Saved with COSMIC Text Editor on HATOS.`, press Enter, and save with
Ctrl+S. The verifier reads the file as the logged-in user and reports an
exact byte match in the VM serial log. The launcher prints the artifact
directory containing that log. The x86-64 KVM test authenticated as UID 1001,
opened the newly created file, and saved 40 bytes, including the final
newline. The guest verifier reported an exact match.

The COSMIC kernel profile allows up to 128 process slots and 1,024 queued tasks
for the compositor, desktop services, and their worker threads. A burst of
process launches can still exhaust the available image allocations.
Guest changes are stored in RAM for this test. Read-only shared file
mappings used by fonts and keyboard layouts return snapshots of RAM files.
Unix sockets report their local address to D-Bus for descriptor-passing
negotiation. Abstract Unix stream sockets let COSMIC applets connect to
the compositor through their Wayland listeners. Priority-inheritance futex locking reports an unsupported
operation so musl callers can fall back to ordinary mutexes. The x86 kernel
supports `FUTEX_REQUEUE` and `FUTEX_CMP_REQUEUE` within a process. The UEFI
smoke test verifies that a waiter moves to the destination futex and wakes there.
Repeated `clock_gettime` calls yield periodically so another guest task can run.
The same smoke test verifies this with a sibling thread. On x86, the ELF
auxiliary vector exposes real and effective user and group IDs. It sets
`AT_SECURE` when either pair differs. The smoke test covers both launch modes.
For GDBus authentication, Unix socket sends accept `SCM_CREDENTIALS` for the
caller’s own process and IDs. Receivers obtain the peer identity from
`SO_PEERCRED`. Receiving per-message credentials with `SO_PASSCRED` is
currently unsupported. The COSMIC init mounts procfs if it is absent.
The x86 kernel resolves read-only opens of `/proc/<pid>/root` and
`/proc/self/root` for live processes in the caller's mount namespace. Root can
open these handles. For other callers, the target’s real, effective, and
saved user and group IDs must match the caller’s filesystem credentials.
Relative paths opened from the directory handle still use the caller’s
filesystem permissions. The UEFI smoke covers a valid directory handle,
a missing process, and denial across users. The image stages the Alpine
desktop portal, COSMIC backend, and their D-Bus activation files. COSMIC
Player opened a VP8/Vorbis WebM through the native file chooser and played it
in the authenticated VM session. The VM also played a Matroska clip with an
embedded SubRip track and displayed the subtitle through GStreamer’s Pango
renderer.
The document portal requires a FUSE mount, and PipeWire-based portal
features require a PipeWire service. Both are unavailable in this VM.
The kernel
accepts the `MAP_NORESERVE` hint. The desktop profile reserves a 128 MiB
virtual window for shared mappings, including audio and graphics buffers. XWayland is
unavailable. The panel and some desktop services may fail during
initialization. Keep the COSMIC VM separate from physical hardware and the
ordinary HATOS boot targets.

#### COSMIC VM qualification

The persistent VM test used the HATOS Rust x86-64 kernel and PID 1 built at
`0b22d8d`, the Alpine COSMIC 1.0.15-r0 packages, and the HATOS COSMIC Store
probe built from System76 COSMIC Store 1.0.15. The same EFI image and ext4
disk were used before and after reboot. QEMU q35 ran with KVM, one vCPU,
and 49,152 MiB of configured RAM. With Terminal and Store open after reboot,
the QEMU process used 10,915,392 KiB RSS and 10,905,089 KiB PSS.

- The ordinary COSMIC user launched Terminal and ran a shell command.
- Files opened a text document in COSMIC Edit. Edit saved a two-line,
  60-byte fixture. The bytes matched the expected file at shutdown, and
  Terminal read both lines after reboot.
- Player opened a local Matroska file through the COSMIC file chooser,
  rendered VP8 video and embedded text subtitles, and decoded Vorbis audio.
  Pause held a video frame, resume advanced it, and seeking displayed the
  new segment. The finalized QEMU WAV contained 32 seconds of stereo PCM
  at 48 kHz. With QEMU’s PipeWire backend, both channels carried non-silent
  samples and had active links to the host’s HDMI playback device.
- The Store installed and launched a signed offline Hat Rack package,
  upgraded it from 1.0.0 to 2.0.0, and removed it after reboot. The on-disk
  active generation confirmed the upgrade, its persistence, and removal.

The qualification record includes the EFI hash and the remaining app checks.
See [the combined VM test in #357](https://github.com/OpenHATOS/hatos/issues/357#issuecomment-7593988772).


### Socket options, advisory calls and blocking receive (contracts K10, K13, K14)

- `readahead(2)` returns `0` for a regular file, `EBADF` for a descriptor that is not open,
  and `EINVAL` for a pipe. It prefetches nothing.
- `membarrier(2)`: `QUERY` returns the mask `0x1f`. `GLOBAL` succeeds. The expedited commands
  return `EPERM` until the process registers for them. Registration is kept per process, a fork
  inherits it, and an exec clears it. Expedited commands execute a full fence after
  `parallel::rendezvous()` has parked the sibling threads, so the fence orders them.
- AF_UNIX sockets accept `SO_PASSCRED` (K13). Credential records are not delivered on receive.
- A receive on a connected AF_UNIX stream socket with no data waits for the peer (K14), through
  `read`, `recv` and `recvmsg`. `O_NONBLOCK` and `MSG_DONTWAIT` return `EAGAIN` at once. Pipes
  keep their behaviour.
- Checked by `tests/x86-k10-advisory.rs`, `tests/x86-k13-socket-options.rs` and
  `tests/x86-k14-blocking-receive.rs` (contracts `k10`, `k13`, `k14`). The `k4` fixture
  (SCM_RIGHTS between processes) depends on K14. The pure rules are in
  `kernel/crates/kernel-core/src/advisory.rs` and `abi.rs`, with unit tests run by `just check-kernel`.

### Per-CPU kernel stack (issue #590)

- Each CPU's kernel stack is 64 KiB (`KernelStack` in `user.rs`, one per `Local` in `parallel.rs`).
  The stack shares its `Local` block with that CPU's GDT and TSS, so an overflow writes into them.
- With the earlier 32 KiB stack, the installed system's `cosmic-probe` reset the machine during its
  `nproc` `execve`. The exec path reached about 23 KiB of kernel stack before it loaded the
  interpreter, which left 9296 bytes above the stack bottom at that point. The overflow corrupted
  GDT entry 4, the user code descriptor, so the next `IRETQ` faulted and the reset followed.
- `MAX_CPUS` is 64, so the per-CPU stacks take 4 MiB of kernel BSS in total.
- Tested: `just smoke-x86-installer` passes all five cases (wrong, cancel, install, installed,
  alternate) in QEMU after this change. The installed case prints `HATOS COSMIC nproc=4`.
- Limit: no guard page sits below each stack. A deeper call chain can still overflow into the
  descriptor tables. Stack depth is not measured or enforced at run time.

### Per-thread GS base (contract K15)

- `arch_prctl(ARCH_SET_GS)` (`0x1001`) sets the calling thread's GS base. `arch_prctl(ARCH_GET_GS)`
  (`0x1004`) writes the base to the user word named by the second argument. A base at or above
  `TASK_SIZE_MAX` (`0x7ffffffff000`) returns `EPERM` and leaves the base unchanged, as Linux does.
  An unwritable output word returns `EFAULT`. `ARCH_GET_FS` (`0x1003`) and the other codes still
  return `EINVAL`, and `ARCH_SET_FS` is unchanged.
- Kernel code runs with `IA32_GS_BASE` (`0xC0000101`) holding the thread's user GS base.
  `IA32_KERNEL_GS_BASE` (`0xC0000102`) holds the per-CPU `Local` pointer. Only the `swapgs` pairs
  read it: `syscall_stack!` in `user.rs`, and `finish` on the application processors in
  `parallel.rs`. Timer and exception entries do not swap, so they keep the same convention.
  [ADR 0007](../docs/adr/0007-per-thread-gs-base-on-x86-64.md) records the decision.
- The dispatcher saves the base in `Context` (`save_context`) and restores it (`restore_context`),
  as it does the FS base. A fork and a thread creation copy it. Exec resets it to 0 (`exec_child`).
  An application processor receives it in `Transfer` (`post`), and `park` writes it before the
  `iretq`. A signal frame carries selectors only, and `rt_sigreturn` does not load a base, so
  delivery cannot change it.
- `CR4.FSGSBASE` is cleared on every CPU (`gs_base::forbid_user_writes`, called from `init_local`),
  so user code changes the base only through `arch_prctl`. The clear is not tested by itself.
- Code: `kernel/crates/hatos-kernel/src/x86_64/gs_base.rs` (MSR access and the two codes) and
  `kernel/crates/kernel-core/src/thread_base.rs` (the codes and the `TASK_SIZE_MAX` rule). The pure
  rule has unit tests, run by `just check-kernel`.
- Checked by `tests/x86-k15-gs-base.rs` (contract `k15`) in `just smoke-x86-rust-uefi`. It checks ten
  things: a new process has base 0; set, get and `%gs:0`/`%gs:8` access agree; `EPERM` at and above the
  limit, with the base unchanged; the highest base below the limit is accepted; `EFAULT` for an
  unwritable output word; three threads keep their own bases across `sched_yield`, busy loops and
  direct `%gs` accesses, and a new thread starts with its creator's base; four threads spin in pure
  userspace (no syscalls) and bracket `%gs:0`/`%gs:8` and `%fs:0` accesses with `cpuid` Local APIC
  ID reads (`cpu_before != 0 && cpu_after == cpu_before`) to prove AP execution without BSP
  fallback (#473); a fork inherits the base and a change in the child stays there; exec clears the
  base; a SIGINT handler in a fork child sees the base, and the base is unchanged after
  `rt_sigreturn`.
- Root cause of the earlier AP-mutation mystery (#473):
  - Two interactions masked a wrong GS or FS base written in `parallel::park()`: (1) `ap_fault`
    (`parallel.rs`) transparently returns any `#PF`/`#GP` on an AP to the BSP so the BSP retries
    the faulting instruction with its own (correct) `restore_context` MSRs, so an unmapped AP base
    like `0` still returned the thread's buffer after silently bouncing to the BSP; and (2) the
    original `check_threads` loop called `sched_yield` and `ARCH_GET_GS` every ~0.05 ms, which
    triggered `parallel::rendezvous()` (parking APs) far faster than the timer tick that runs
    `parallel::launch()`.
  - With the syscall-free `cpuid`-bracketed `check_ap_handoff` test in `k15`, temporary mutations
    of `parallel::park()` to `gs_base::write(0)`, `write_msr(IA32_FS_BASE, 0)`, and
    `gs_base::write(data.gs.wrapping_add(8))` are all caught by `k15` (`FAIL`), while the unmodified
    kernel passes cleanly.
- Known limits:
  - Physical x86 hardware has not been tested yet for `k15` (verified in 4-vCPU QEMU).
  - `kill(2)` delivers the control signals HATOS supports (plus SIGSEGV from K26). Global init
    (PID 1) follows Linux `SIGNAL_UNKILLABLE` rules: handled signals are delivered, `SIG_DFL` and
    `SIGKILL` are silently ignored (returning `0` when permitted), and unprivileged senders get
    `EPERM` (#573). The K15 signal check runs in a fork child with SIGINT so the child can take
    the default disposition. SIGUSR1 is one of the control signals from K18 on, so `kill(2)` no
    longer returns `EOPNOTSUPP` for it
    ([signal wait and delivery](#signal-wait-and-delivery-to-processes-and-threads-contract-k18)).

### Signal wait and delivery to processes and threads (contract K18)

- `kernel/crates/kernel-core/src/sigmask.rs` holds the pure rules, with unit tests run by
  `just check-kernel`: the bit of each signal in a set, the `sigprocmask` change (`apply_how`;
  SIGKILL and SIGSTOP are never blocked), the mask a signal frame restores (`restore_mask`),
  which pending signals may end a wait (`deliverable`) or are dropped because they are ignored and
  not blocked (`discardable`), and PID 1 (`SIGNAL_UNKILLABLE`) send/termination rules
  (`init_ignores_send`, `default_terminates`, #573).
- `kernel/crates/hatos-kernel/src/x86_64/user.rs` holds the state and the calls. `CONTROL_SIGNALS`
  lists the signals that `kill`, `tkill` and `tgkill` deliver: SIGHUP, SIGINT, SIGABRT, SIGUSR1,
  SIGUSR2, SIGTERM and SIGRTMIN. Each has its own disposition in `SIGNALS`, and its `rt_sigaction`
  handler needs `SA_RESTORER`, as the other control signals already did. `tkill` and `tgkill` use
  the same path as `kill`, and a thread id that does not belong to the target process gives `ESRCH`.
- `rt_sigsuspend` (`sigsuspend`, syscall 130) keeps the thread's mask in `SIGNALS.suspended_mask`
  and installs the set it reads. It waits with the readiness pattern of `readiness_wait`: while
  nothing is ready, the thread gives the processor to a runnable sibling, sets `READINESS_RESTART`
  and re-executes the call when it runs again. `launch` does not lend a thread with
  `readiness_restart` set to an application processor, so a waiting thread stays with the
  dispatcher. `suspend_wake` drops the ignored signals that are not blocked, then reports whether a
  signal, a due alarm or a child notice can be taken.
- `enter_handler` (`signal.rs`) records `frame_mask()` in the frame and in `uc_sigmask`, which is
  the saved mask while a wait is in progress. The handler runs with the wait's mask, plus the
  signal's own blocked bit unless `SA_NODEFER` is set. Once the frame is written, the saved mask is
  cleared. `rt_sigreturn` then restores the mask from before the call, and the interrupted call
  returns `EINTR`, which the frame holds in `rax`.
- A fork child and a new thread start with no saved mask.
- Checked by `tests/x86-k18-sigsuspend.rs` (contract `k18`) in `just smoke-x86-rust-uefi`. A signal
  that the parent sends to a child waiting in `rt_sigsuspend` is blocked in the child until that
  wait, so the outcome does not depend on whether the signal lands before or during the wait. The
  fixture checks ten things: a wait in a fork child that a SIGUSR1 ends, with the handler's mask and the mask after
  `EINTR`; a blocked SIGUSR2 that stays pending until it is unblocked; an ignored SIGUSR2 that does
  not end a wait, followed by SIGUSR1 that does; a signal already pending when the wait starts; a
  running process that takes SIGUSR1 at its next system call; SIGTERM with no handler ending a
  waiting child, which `wait4` reports; the `EINVAL` and `EFAULT` refusals; `ESRCH` from `kill`,
  `tkill` and `tgkill` for a missing target; `tgkill` to a worker thread that waits in
  `rt_sigsuspend`, which runs the handler in that thread and returns `EINTR`; and PID 1 signal
  delivery (`#573`: handled self-signals via `tgkill`/`kill`, handled signals from a root child,
  silent ignore of `SIG_DFL`/`SIGKILL`, `EPERM` from an unprivileged child, and blocked `SIG_DFL`
  staying pending until a handler is installed and unblocked).
  `HATOS_X86_SMOKE_CONTRACT=k18` runs this fixture alone.
- Mutation checks, run by hand against the k18 fixture and then reverted (`user.rs` was restored
  byte for byte): dropping the discard of ignored signals fails 1 of the 9 checks (the ignored-signal
  check); recording the temporary mask in the frame fails 3 (the wait and mask check, the pending-
  when-the-wait-starts check and the tgkill check); a `rt_sigsuspend` that returns `EINTR` without
  waiting fails 4 (the wait check, the ignored-signal check, the SIGTERM check and the tgkill check).
- Follow-up improvements (`#478`, `#587`):
  - Nested signal delivery is supported (signal masking via `delivery_mask` governs handler
    re-entrancy), so calling `rt_sigsuspend` from inside a handler delivers an unblocked nested
    signal and returns `EINTR`.
  - Ignored unblocked signals are discarded at send time (`sigmask::send_ignored`) and before
    waking any blocking wait (`nanosleep`, `clock_nanosleep`, `futex`, `poll`/`epoll`, blocking
    `read`, `pause`, `rt_sigsuspend`), so they never cause spurious `EINTR`.
  - Signals delivered from `kill` report `SI_USER` (0) and signals from `tkill`/`tgkill` report
    `SI_TKILL` (-6) with the sender's `si_pid` and `si_uid`.
  - `rt_sigpending` (127), `rt_sigtimedwait` (128), and `pause` (34, `#587`) are implemented and
    covered by `tests/x86-k18-sigsuspend.rs` and `tests/x86-k29-itimer.rs`.
- Known limits:
  - Signals outside `CONTROL_SIGNALS` (and SIGSEGV/SIGKILL/SIGSTOP) still return `EOPNOTSUPP`
    from `kill`.
  - Only the x86-64 Rust kernel has this. The Linux fallback kernel does not run the fixture.

### Positional vectored write (contract K19)

`pwritev2` (x86-64 328) is in `kernel/crates/hatos-kernel/src/x86_64/user.rs`. It gathers the
iovecs with the same checks as `writev` and writes them with `fs::pwrite` at the offset, or with
`writev` when the position is -1. The argument rules (any nonzero flag returns EOPNOTSUPP; a
negative position other than -1 returns EINVAL) are pure functions in
`kernel/crates/kernel-core/src/vectored.rs`, with unit tests. Only `pos_l` is used, as on Linux
x86-64. The fixture is `tests/x86-k19-pwritev2.rs`, registered as contract `k19` in
`scripts/smoke-x86-rust-uefi.py`. `pwritev` (296), `preadv` (295) and `preadv2` (327) are not
routed on this path. Clause and limits: [K19](../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k19-pwritev2-328-writes-a-vector-at-an-offset-or-at-the-file-position-when-the-offset-is--1).

### Fork refusal and unreaped exits (contract K20)

`fork` (57), `clone` (56) and `execve` (59) log each refusal as `kind=process` (see the refused-request
log above). The fix for issue #481 is in `user.rs`: `slot_refusal` counts live process groups
against `PROCESS_SLOTS` only, and `EXITED_CHILDREN` is a `Vec` of unreaped exits, one 440-byte
`ChildExit` each, which an exit always appends to. Before the fix the exits were subtracted from the
slots, so a few unreaped exits refused a fork that the live processes did not. The fixture is
`tests/x86-k20-fork-zombies.rs`, registered as contract `k20` in `scripts/smoke-x86-rust-uefi.py`.
Clause, measurement and limits: [K20](../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k20-a-fork-is-refused-only-when-the-live-process-or-task-limit-is-reached).

### Process state, waiting, device and procfs paths (contracts K21 to K23)

These contracts cover the calls and paths that Firefox reaches after K20. Clauses:
[K21](../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k21-thread-names-umask-priority-resource-usage-and-clock-resolution),
[K22](../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k22-waitid-reports-exited-children-in-siginfo_t-epoll_pwait-takes-a-sigmask),
[K23](../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k23-devrandom-devurandom-procfs-entries-firefox-reads-and-fchown).

- Fixtures: `tests/x86-k21-process-state.rs`, `tests/x86-k22-wait-epoll.rs` and
  `tests/x86-k23-device-paths.rs`, registered as `k21`, `k22` and `k23` in
  `scripts/smoke-x86-rust-uefi.py`. `HATOS_X86_SMOKE_CONTRACT=k21` (or `k22`, `k23`) boots one.
  The plain `just smoke-x86-rust-uefi` boots each of them.
- Pure logic is in `kernel-core` with unit tests, run by `just check-kernel`: `task_name.rs` (names
  and `PR_SET_VMA` argument checks), `resource.rs` (umask, `RUSAGE_*`, priority `which`), `jobctl.rs`
  (waitid selectors and options) and `procfs.rs` (`/proc/self/comm` text).
- Glue is in `x86_64/user.rs` (per-task `Identity` fields `umask` and `nice`, the `prctl`, `umask`,
  `getrusage`, `getpriority`, `setpriority`, `clock_getres`, `waitid` and `epoll_pwait` arms),
  `x86_64/clock.rs` (`clock_getres`), `x86_64/fs.rs` (procfs entries, `/dev/random` and
  `/dev/urandom` as `File::Random` on devtmpfs, `fchown`) and `x86_64/procself.rs` (text of
  `/proc/self/comm` and `/sys/crypto/fips_enabled`).
- The `epoll_pwait` and signal checks of K22 run in a forked child so their signal-mask changes
  and `SIGKILL` termination tests do not run in PID 1 (which ignores `SIG_DFL` and `SIGKILL`).
- Limits: `umask` and `nice` are per task, copied on fork and clone, and are not shared by threads
  of one process. `getrusage` is zero-filled. `WSTOPPED` and `WCONTINUED` never report. Futex
  operations are reported in the Firefox measurement (research R14). `fchownat` (260) is routed in
  K28, below.

### Interpreter lookup beside the program (contract K24)

A program whose `PT_INTERP` file is missing in the guest runs with the interpreter beside it.
This is for relocated packages such as Firefox, whose binary is unmodified and names
`/lib/ld-musl-x86_64.so.1` (ADR 0008). Clause:
[K24](../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k24-a-missing-pt_interp-is-looked-up-beside-the-program).

- The absolute `PT_INTERP` path is tried first and wins when it exists. Only `ENOENT` starts the
  search. The search tries `<program dir>/<basename>`, then `<program dir>/../lib/<basename>`, and
  accepts a regular file only (a final symbolic link is not followed).
- This is the one deliberate difference from Linux for `execve` (K24). Linux refuses the same
  program with `ENOENT`.
- Pure candidate logic is in `kernel/crates/kernel-core/src/interp_search.rs` (host unit tests, run
  by `just check-kernel`). The kernel uses it in `load_interpreter` and `beside_program` in
  `kernel/crates/hatos-kernel/src/x86_64/user.rs`, and `interpreter_candidate` in
  `kernel/crates/hatos-kernel/src/x86_64/fs.rs`.
- Fixture: `tests/x86-k24-interp-fallback.rs`, registered as `k24` in
  `scripts/smoke-x86-rust-uefi.py`. The harness compiles the helper programs in
  `tests/x86-k24-interp-helpers.rs` once per role (`--cfg k24_program`, `k24_loader`,
  `k24_poison`), links them with `ld` (no C runtime, exact `PT_INTERP`) and adds them to the
  initramfs. The helpers need `ld` (GNU binutils) as well as `rustc`.
  `HATOS_X86_SMOKE_CONTRACT=k24 python3 scripts/smoke-x86-rust-uefi.py` boots it alone.
  The plain `just smoke-x86-rust-uefi` boots it with the other fixtures.
- The Linux fallback kernel does not run this fixture.

### Socket buffers and descriptor passing (contract K25)

Firefox's IPC channels (Chromium's `ipc_channel_posix`) are AF_UNIX socket pairs that read their
buffer sizes and send descriptors over them. Two measured refusals broke them
(`docs/firefox.md`, T061). Clause:
[K25](../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k25-socket-buffer-options-and-descriptors-that-are-sock_seqpacket-or-sock_dgram-sockets).

- `getsockopt` and `setsockopt` for `SO_SNDBUF` and `SO_RCVBUF` on AF_UNIX sockets store and return
  the Linux value (`kernel_core::socket_buffer`): the request is capped at `212992`, doubled, and
  not below `4608`. A new socket reports `212992`. The stored size lives in the socket
  (`Buffers` in `kernel/crates/hatos-kernel/src/x86_64/fs.rs`).
- `sendmsg` with `SCM_RIGHTS` passes a descriptor of a `SOCK_SEQPACKET` or `SOCK_DGRAM` AF_UNIX
  socket (`files_for_rights`). A packet whose rights would reach its receiver is refused with
  `ETOOMANYREFS`, as a stream is (`queued_rights_reach` follows datagram queues too).
- Fixture: `tests/x86-k25-ipc-sockets.rs`, registered as `k25` in `scripts/smoke-x86-rust-uefi.py`.
  `HATOS_X86_SMOKE_CONTRACT=k25 python3 scripts/smoke-x86-rust-uefi.py` boots it alone. The plain
  `just smoke-x86-rust-uefi` boots it with the other fixtures.
- Limits: other descriptor kinds still return `EOPNOTSUPP` from `sendmsg`. `SO_SNDBUFFORCE` and
  `SO_RCVBUFFORCE` are not implemented. The `recvmsg` lines with `MSG_CMSG_CLOEXEC` that looked like
  refusals in the first measured runs were logger artifacts; the K8 check now compares thread ids
  (see the refused-request log above).
- Result: the Firefox run after this change (`...112759Z`) logs no socket-buffer or descriptor refusal.
  The page is still not finished loading: its script is not requested ([#493](https://github.com/OpenHATOS/hatos/issues/493)).

### Signal death records and other processes' procfs files (contracts K26, K27)

Clauses: [K26](../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k26-a-process-that-ends-by-a-signal-it-does-not-handle-writes-one-failure-record) and
[K27](../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k27-procpid-of-other-live-processes-is-read-only-and-readable-by-any-process).
Before this change a failure record was written only for a fault, so a process that a `kill`
ended left no record, and a guest script could not find another process's pid through `/proc`.

**Failure record for a signal death (K26).** The pure part is `kernel-core/src/fault.rs`:
`Signal` now names the signals that `kill` and the kernel's timers deliver, `Signal::from_number`
maps a Linux number to one, and `Cause::Killed` is the cause `killed`. The line is the one a fault
writes, with `address=-`. The kernel calls `signal::log_signal_death` from `deliver_pending`, at the
point where `deliver_signal` returns the signal that ends the process. Handled signals, ignored
signals and normal exits do not reach that point, so they write nothing.

- `kill` accepts SIGSEGV (`user.rs`, `kill_task`). It is kept out of `CONTROL_SIGNALS`, because a
  fault's handler lives in the process table, so `delivered_action` reads that table for it and
  `reset_handler` resets it with `SA_RESETHAND`.
- The fixture `tests/x86-k26-signal-failure-record.rs` (contract `k26`) kills four children with
  their default actions and expects the records SIGSEGV, SIGKILL, SIGABRT and SIGTERM in that
  order. Three other children (exit 0, a handled SIGUSR1, an ignored SIGTERM) must leave no record.
  SIGHUP, SIGINT, SIGUSR1, SIGUSR2, SIGALRM and SIGRTMIN take the same path but are not checked
  separately.
- Existing fixtures that end children by a signal now write records. Their expected lists in
  `scripts/smoke-x86-rust-uefi.py` name those records (see the fixture table there).

**Other processes' procfs files (K27).** `kernel-core/src/procfs.rs` holds the text:
`cmdline_bytes` (each argument with a NUL, cut at `CMDLINE_LIMIT` = 4096 bytes), `pid_of_name`
(a canonical positive pid as a directory name), `numbered_file` (`/<pid>/stat`, `status` or
`cmdline`), and `Facts.state`, which `stat` and `status` now take from the facts.

- `user.rs` keeps the argument vector of each live process in `COMMAND_LINES`, keyed by process id.
  Boot sets pid 1 to `/init`, `exec` replaces the entry with the new argv, `fork` and `vfork` copy
  the parent's entry (the copy reserves its memory first and refuses the fork with `ENOMEM`), and
  the process's end removes it. `live_process_ids` and `process_view` read the active thread, a
  vfork parent that waits, and the queued threads. An exited child is not among them.
- `procself.rs` generates the files. The caller's own `stat` and `status` come from the same facts
  as `/proc/self`. Another process's `stat` and `status` have state `S`, zero virtual size and
  zero open-descriptor count. Its `cmdline` is the stored argv.
- `fs.rs` (`refresh_process_directories`) makes `/proc/<pid>` directories match the live processes,
  with the three files each, and removes the directories of ended processes. `open` and `stat` call
  it for an absolute `/proc` path, so `getdents` on `/proc` and a lookup both see the live set. The
  pid directories are ordinary nodes of the proc volume, as `/proc/self/task` already was.
- The fixture `tests/x86-k27-proc-other.rs` (contract `k27`) execs `/exec-child` with the
  arguments `-contentproc -childID 7`, waits until its `cmdline` shows them, and checks the bytes
  of `cmdline`, the fields of `stat`, and the `Name`, `Pid` and `PPid` lines of `status`. A child
  with uid 1000 reads those files, and `/proc` lists both processes. After the fixture SIGKILLs the
  child and reaps it, its files are gone. Its SIGKILL record is the one K26 expects, so the K27
  row in the fixture table lists the one record.

Limits: see K26 and K27 in the contract for the full list. The short version: a zombie is not
listed, `cmdline` does not follow a rewritten argv, the `kill` sender is not recorded, and the
pid directories refresh only for absolute paths. The Firefox run has not been repeated with these
changes, so the content-process pid is not yet read through this path in a real browser run
([#517](https://github.com/OpenHATOS/hatos/issues/517)).

Checks: `HATOS_X86_SMOKE_CONTRACT=k26 python3 scripts/smoke-x86-rust-uefi.py` and the same with
`k27`. The plain `just smoke-x86-rust-uefi` runs every fixture. The host tests
(`signal_death_tests`, `other_process_tests`) run in `just check-kernel`.

### File operations, clock and process calls (contract K28)

Clause: [K28](../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k28-file-operations-clock-and-process-calls-firefox-makes).

- Pure logic in `kernel-core`, with unit tests (`just check-kernel`): `fallocate.rs` (the
  `fallocate` checks in Linux's order, the largest file, the allocation range), `ioprio.rs` (the
  `which` values and their defaults), `ptracer.rs` (the `PR_SET_PTRACER` pid rule), `timeofday.rs`
  (the `timeval` from a clock reading, and the zero timezone), and `cred::fchownat_flags` (the
  `AT_SYMLINK_NOFOLLOW` and `AT_EMPTY_PATH` flags).
- Kernel side, in `x86_64/fs.rs`, `x86_64/volume.rs`, `x86_64/memfd.rs`, and `x86_64/user.rs`:
  `fs::fallocate` routes to `Ext4Fs::fallocate` (#540) on ext4 volumes — allocating unwritten
  extents for mode 0 and `FALLOC_FL_KEEP_SIZE` (failing with `ENOSPC` without changing size or
  blocks when free space is insufficient) and zeroing partial edge blocks while freeing full
  interior blocks for `FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE` — and grows or zeroes in place
  on `MemFs` and memfds; `fs::chown`
  takes the directory descriptor of `fchownat`; `gettimeofday`, `ioprio_set` (251, `#541`), `ioprio_get`
  (252, `#541`) and `fchownat` are dispatch functions in `user.rs`; `clone(SIGCHLD, stack)` calls `fork_child`
  with the child's stack. Each task stores its raw 16-bit I/O priority (copied on fork/clone, cleared
  on exec), `ioprio_set` enforces class/level validation and `CAP_SYS_ADMIN`/`CAP_SYS_NICE` checks, and
  `ioprio_get` returns the raw value for `IOPRIO_WHO_PROCESS` or the best effective priority among
  matching live tasks for `IOPRIO_WHO_PGRP` and `IOPRIO_WHO_USER`.
- Fixtures: `tests/x86-k28-fileops.rs` (contract `k28`) runs on the NVMe data volume, so the
  harness attaches it (`DATA_CONTRACTS` in `scripts/smoke-x86-rust-uefi.py`). It mounts devtmpfs on
  `/dev` for the cross-mount `EXDEV` check. `tests/x86-k28-process.rs` (contract `k28-process`) checks
  the clock, `ioprio_set`/`ioprio_get` (#541), `PR_SET_PTRACER`, `PR_CAPBSET_READ` (#542) and the fork through `clone`.
- Checks: `HATOS_X86_SMOKE_CONTRACT=k28 python3 scripts/smoke-x86-rust-uefi.py` and the same with
  `k28-process`. The plain `just smoke-x86-rust-uefi` runs every fixture.
- Limits: `ZERO_RANGE` and other unimplemented `fallocate` modes return `EOPNOTSUPP` (memory files
  and memfds still grow/zero in place without block accounting, and splitting an unwritten ext4
  extent during a later partial write may still need a free metadata block for an extent-tree leaf
  on a full volume); stored I/O priorities are not yet used by
  a block I/O scheduler; `PR_SET_PTRACER` checks the pid only. `futex` (202) is open.

### Capabilities (`capget` and `capset`, 2026-12-20, [#600](https://github.com/OpenHATOS/hatos/issues/600))

`capget` (125) and `capset` (126) are implemented for the x86-64 kernel. `capget` accepts header
versions 1, 2 and 3, reports the effective and permitted sets that the credentials hold (the inheritable
set reads as zero), answers a probe with no data buffer, and for an unknown version writes version 3 into
the header and returns `EINVAL`. `capset` can only drop: the new permitted set must be inside the old
one, the new effective set inside the new permitted set, and the inheritable set empty; anything else
is `EPERM`. Another pid is `ESRCH`. The first version of this change reported empty sets for every
process, which disagreed with the `CAP_SYS_ADMIN` check in `mount`; it was corrected the same day.
The header rules are in `kernel/crates/kernel-core/src/caps.rs` with unit tests; the handler is
`process_capabilities` in `x86_64/user.rs`. `prctl(PR_CAPBSET_READ)` (option 23, [#542](https://github.com/OpenHATOS/hatos/issues/542))
is implemented in `kernel-core/src/cred.rs` (`capbset_read`) and `process_prctl`: it returns `1` for
valid capability numbers `0..=40` (`CAP_LAST_CAP`) and `EINVAL` for invalid or negative values,
covered by unit tests and `tests/x86-k28-process.rs`. Before `#600`, glycin (the image loader in gdk-pixbuf 2.44)
failed with `Couldn't get Linux caps: Function not implemented` and Firefox aborted in GTK on the mini
PC. Verified on the mini PC (2026-12-20): the `Couldn't get Linux caps` error no longer appears. There is no QEMU fixture for `capget`/`capset`. Limit: no inheritable, ambient
or droppable bounding sets (`PR_CAPBSET_DROP` is not implemented), so a program cannot raise a capability or drop from the bounding set.

### User namespaces, stage 1 (ADR 0011, [#605](https://github.com/OpenHATOS/hatos/issues/605))

Implemented 2026-12-20, the first stage of [ADR 0011](adr/0011-kernel-namespaces-for-the-glycin-bwrap-sandbox-on-x86-64.md), which is still `proposed`:

- `unshare(CLONE_NEWUSER)` (272) and `clone(CLONE_NEWUSER|SIGCHLD)` put the task, or the child, in a new user namespace, owned by the effective uid of the creator. `CLONE_NEWNS` is stage 2, below. The other `CLONE_NEW*` flags are `ENOSYS`, and an unknown flag is `EINVAL`.
- **Entering a namespace never changes the credentials.** Every global check (`is_privileged`, for example in `mount`) reads the same bits as before, so a namespace gives no power over the global mount tree or devices. A namespace-scoped check asks `userns::Table::holds_in`, which is true only inside the namespace that owns the resource. The scoped operations are the mount calls of stage 2, below.
- Reclaim and limits: a namespace that no live task is in (and that is not the parent of one) is freed when the next one is made, with no hook at exit. At most 64 namespaces, 16 per effective uid and 32 deep. A task that nests without end gets `ENOSPC` after 16.
- Rules for writing a map (`Table::write_map`, `write_setgroups`) are implemented and unit-tested in `kernel/crates/kernel-core/src/userns.rs`: one extent, written once, and without a capability only the writer's own id with count 1 and `setgroups deny` first for a gid map.
- Fixture: `tests/x86-k30-userns.rs`, run with `HATOS_X86_SMOKE_CONTRACT=k30 python3 scripts/smoke-x86-rust-uefi.py`. It passed in QEMU. As a negative control, a kernel that granted the global capabilities on `unshare` failed the two "global mount is still `EPERM`" checks.
- **Maps (added after the first merge):** `/proc/self/{uid_map,gid_map,setgroups}` and `/proc/<pid>/…` exist, read as text and take one-line writes even though the proc mount is read-only. The files are mode 0666 and `userns_file_write` decides: the writer must be in the target namespace or its parent, and either hold `CAP_SETUID`/`CAP_SETGID` or be the namespace's owner mapping only its own id with count 1 (a gid map needs `setgroups deny` first). A map is written once. Fixture k30 checks the refusals, the read-back, and a parent writing its child's map as `bwrap` does. The map is stored but `getuid` and file ownership do not translate through it yet.
- Capabilities inside a namespace are a separate pair of sets in the task (`namespace_caps`). Entering a user namespace fills them, `capget` and `capset` act on them there, and an `exec` clears them unless the uid map makes the caller root inside, as on Linux. A `capset` inside a namespace also drops the same global capabilities and never adds one.
- A set-group-ID program gets no group inside a user namespace, because the caller can mount its own files over the ones the program reads. No fixture covers this rule yet.
- `unshare` refuses a caller with more than one thread (`EINVAL`). `getuid` and file ownership do not translate through a map.

### Mount namespaces, stage 2 (ADR 0011, [#605](https://github.com/OpenHATOS/hatos/issues/605))

- `unshare` and `clone` (plus `SIGCHLD`) with `CLONE_NEWNS`, with or without `CLONE_NEWUSER`, give the task, or the child, a copy of the mount tree. `CLONE_NEWUSER` alone does not: the caller keeps sharing the tree it was in. One tree is active, and a process switch swaps it with the descriptors and the working directory (`x86_64/mount_ns.rs`). A new mount namespace needs `CAP_SYS_ADMIN` globally or in the user namespace that will own it.
- **Who may change a tree:** a task that holds `CAP_SYS_ADMIN` globally, or that holds it inside the user namespace that owns the tree. The initial tree is owned by the initial user namespace, so a user namespace still gives no power over it.
- **Locked mounts:** a tree copied into another user namespace cannot have its inherited mounts moved or unmounted one by one (`EINVAL`), nor their `ro`, `nosuid`, `nodev`, `noexec` or `noatime` cleared (`EPERM`), and a plain bind that would show what an inherited mount hides is `EINVAL`. This is Linux's `MNT_LOCKED` rule, in `kernel-core/src/mount.rs`, with unit tests.
- `mount` (165) takes a new filesystem with those five flags, `MS_BIND` with `MS_REC`, `MS_REMOUNT` (always for one mount), `MS_MOVE`, and `MS_PRIVATE`, `MS_SLAVE` or `MS_UNBINDABLE`, which change nothing because no mount event leaves its tree. `MS_SHARED` is `EINVAL`. Outside the initial namespace a new mount may stack on a mount root. In the initial one it is `EBUSY`. A mount on `/` does not change the root of the caller, as on Linux: `pivot_root` does that.
- A task without global privilege may mount `tmpfs` (at most 16 MiB, owned by the caller), `proc`, and `devpts` (an empty instance with no `ptmx`). `devtmpfs` and `sysfs` are `EPERM`.
- A file that is opened on a `noexec` mount cannot be mapped executable (`mmap` is `EPERM`) or made so later (`mprotect` is `EACCES`).
- A task that leaves the uid that is root inside its user namespace loses its capabilities there, by the rule of `capabilities(7)`.
- `umount2` (166) with `MNT_DETACH`, `MNT_FORCE` (no effect) and `UMOUNT_NOFOLLOW`, `pivot_root` (155) with any `put_old` at or below the new root, and `fchdir` (81).
- `/proc/self/mountinfo` shows the caller's tree, and each open gets its own snapshot. `/proc/self/ns/user` and `/proc/self/ns/mnt` can be read with `readlink` to compare namespaces. They are plain files, and `setns` does not exist.
- The volume of an unmounted filesystem is synced before being dropped when no tree, no open file
  and no file mapping uses it (`#616`). If that final sync fails, the volume stays in the volume
  table (logging the error once per distinct errno) and is retried on subsequent `reap_mounts`
  calls and periodic sync ticks rather than being silently dropped; backends that recover are
  removed when `sync` succeeds, while the current ext4 backend latches `write_error`/journal
  failures for the rest of the boot (fail-stop), so a failed ext4 volume retains its volume-table
  slot until reboot. Each address space also retains the inode of every mapped file across
  `unlink`, `close`, and `fork` until unmapped or the process exits (`#616`), and `umount2`
  validates mount locks, root, and busy references before syncing so eligibility refusals never
  trigger writeback (an eligible unmount still syncs and can return a sync error while leaving the
  mount attached). The x86-64 images
  do not unmount `/data` at shutdown: PID 1 runs its storage teardown only after a switch to a
  `hatos.root=` root, which they do not make.
- Limits: 64 mount namespaces, 1024 mounts in a tree (a recursive bind needs room for a second copy of the whole tree) and 256 filesystems at once, of which a task without global privilege can use 192. These bound the number of private tmpfs mounts, not their memory per user.
- Differences from Linux: a directory descriptor from another namespace resolves only if this tree has the same mount, else `ENOENT`. An open file records no mount, so `fchmod`, `fchown` and `futimens` on a file opened for reading are `EROFS` if any mount of its filesystem in this namespace is read-only. A normal `umount2` is `EBUSY` for an open file only on the last mount of the filesystem. `/proc/<pid>/root` of a process in another mount namespace is `EACCES`. `chroot` does not exist.
- Fixture: `tests/x86-k31-mountns.rs`, run with `HATOS_X86_SMOKE_CONTRACT=k31 python3 scripts/smoke-x86-rust-uefi.py`. It makes the calls `bwrap` makes, in its order, and checks the refusals above.
- **Not done:** `bwrap` itself does not run yet. It also needs `O_PATH`, `readlink` of `/proc/self/fd/N`, a loopback set-up through netlink, and the pid, ipc, uts, net and cgroup flags (stage 3) and `seccomp` (stage 4). Firefox still shows no window.

### Interval timers (contract K29)

Clause: [K29](../specs/001-firefox-on-hatos/contracts/kernel-abi.md#k29-interval-timers-setitimer-getitimer-and-alarm-for-itimer_real).

- Pure logic in `kernel-core/src/itimer.rs` (`RealItimer`): arm, rearm, disarm, the old value,
  the interval reload, the catch-up after missed periods, and the `alarm` rounding. The unit tests
  run in `just check-kernel`. The `EINVAL` names for the unsupported timers are in
  `kernel-core/src/gap_log.rs` (`option_name`), with their own tests.
- Kernel side, in `x86_64/user.rs`: `getitimer_call`, `setitimer_call` and `alarm_call` are the
  dispatch functions for 36, 38 and 37. The timer lives in a fixed-size `PROCESS_ITIMERS` table
  keyed by `tgid` (`#586`, no heap allocation on arm), so threads of one process share a single
  `ITIMER_REAL` that survives individual thread exit and `execve`, while `fork` and `vfork`
  children start disarmed and last-thread exit clears the slot. `sigaction` and `SA_RESETHAND`
  also synchronize `SIGALRM` disposition across sibling threads, and `futex` waits wake on a due
  `SIGALRM`. A `SIGALRM` that is delivered, discarded or read through a signalfd calls
  `take_alarm`, which moves a periodic timer to its next expiry.
- Fixture: `tests/x86-k29-itimer.rs` (contract `k29`) expects one failure record for SIGALRM, from
  the child whose SIGALRM has its default action.
- Check: `HATOS_X86_SMOKE_CONTRACT=k29 python3 scripts/smoke-x86-rust-uefi.py`. The plain
  `just smoke-x86-rust-uefi` runs every fixture.
- Limits: `ITIMER_VIRTUAL` and `ITIMER_PROF` are `EINVAL`. `pause` (34) is implemented (`#587`)
  and `ITIMER_REAL` is per process (`#586`), both checked by `k29`. `execve` keeps the timer, as
  Linux does (see K29).

### Process, task and descriptor limits (T053)

The limits are compile-time constants. The `x86-cosmic-memory` feature (the COSMIC throwaway and
installed images) implies `x86-desktop-memory`, so the cosmic column applies there.

| Limit | Where | no memory feature | `x86-desktop-memory` | `x86-cosmic-memory` |
|---|---|---|---|---|
| `PROCESS_SLOTS`: live process groups (K20) | `user.rs` | 32 | 64 | 128 |
| `RUNNABLE_LIMIT`: runnable tasks, threads included | `user.rs` | 64 | 256 | 1024 |
| `FD_LIMIT`: open descriptors per process | `fs.rs` | 128 | 128 | 512 |

Raised on 2026-12-20 for the mini PC ([#597](https://github.com/OpenHATOS/hatos/issues/597)):
with a logged-in COSMIC session on its 12 CPUs, a new process returned `EAGAIN` (a probe
from a shell that was already running reported `failed to execute command 'tr': Resource
temporarily unavailable (os error 11)`), so each SSH remote command crashed `brush` at
startup. At the greeter, with no session, the same command worked. The counts at the moment of
refusal were not read from the device, because its refusal log goes to the serial console only
(`hatos.syscall-log=1`). Both limits were raised, from 64 and 512. Whether that is enough is
verified on the device (see [docs/x86-mini-pc.md](x86-mini-pc.md)).

What each one costs, and what it counts:

- `PROCESS_SLOTS` counts live process groups in the runnable queue and the active process. It
  does not count exited children (K20). Before K20 it also held the exited children, one
  `Option<ChildExit>` of 440 bytes per slot, in a static array of `PROCESS_SLOTS` entries. Now
  an exited child that its parent has not waited for is one 440-byte `ChildExit` on the kernel
  heap, and it takes no live slot. An exit does not fail for lack of a slot.
- `RUNNABLE_LIMIT` costs one `Task` per entry in the runnable queue. A `Task` is 5,952 bytes
  (measured with `-Zprint-type-sizes` on the x86-uefi build; the type does not depend on the memory
  features), so the cosmic limit of 512 is about 3 MB of heap when it is full. A raised limit costs 5,952 bytes per task.
- `FD_LIMIT` is per process. Its cost is not measured here.

Measured (K20, issue #481, Firefox headless probe, `x86-cosmic-memory`; runs
`...k20-before-20261216T075619Z` and `...k20-after-20261216T080306Z`, see
[research.md R14](../specs/001-firefox-on-hatos/research.md#re-measurement-after-the-k20-fix-481)):

- The refused fork was `process-slots`, not a runnable, vfork or memory limit. At the first refusal
  the runnable queue held 118 of 512 tasks, 19 live process groups were counted against
  `PROCESS_SLOTS` (64), and 45 unreaped exits were subtracted from it. The old limit was 64 − 45 = 19.
  The limit was not raised, because the exits were the cause. The fix is the accounting, not a
  bigger number.
- Unreaped exits are kept in a heap list so a parent can still reap them. A fork is refused with
  `EAGAIN` (reason `exited-limit`) once 4,096 are waiting (`EXITED_LIMIT`, about 1.8 MiB), so a
  parent that forks and never waits cannot grow the kernel heap without bound. The bound is not yet
  covered by a fixture.
- The frame pool was 6 % used at the refusal (106,003 of 1,751,602 frames), so frames were not
  the limit.
- `FD_LIMIT` (`EMFILE`) and `RUNNABLE_LIMIT` (`EAGAIN` from the runnable queue) were not refused
  in either run. The after-run refused no fork at all.

Status: the process-slot cause is fixed by K20. T053 stays open until a run shows a descriptor
limit or the runnable limit being hit. `EMFILE` from `open` and the other descriptor calls is not
logged by K8, so that check needs a logging change.

## Linux fallback inputs and generated outputs

The Linux fallback build entry point is [scripts/build-qemu.sh](../scripts/build-qemu.sh),
invoked by `just build-linux` (or `HATOS_KERNEL=linux just build`). It performs these steps:

1. Build the guest workspace crates, Brush, and uutils coreutils for ARM64 musl.
   The host collector (`hatos-logd`) builds separately. No C compiler or sysroot is needed for the guest.
2. Reference the cross-built `hatos-init` directly as `/init` in the shared guest manifest.
3. Generate the production ext4 root manifest, the full test initramfs, and
   the minimal boot initramfs.
4. Copy the maintained kernel fragment and append the minimal archive path.
5. Resolve that fragment through Linux's `allnoconfig` mechanism.
6. Build the uncompressed ARM64 `Image` and the upstream Pi 3 B DTB.
7. Generate QEMU-only DTBs. Both route the SD card through SDHOST and
   the display variant describes QEMU's initialized framebuffer.

| Host path | Meaning |
| --- | --- |
| `linux/` | Pinned upstream Linux source submodule |
| `config/qemu-pi3.config` | Maintained configuration input |
| `target/aarch64-unknown-linux-musl/release/` | Cross-built Rust executables |
| `build/linux-qemu/rootfs.list` | Production ext4 root manifest |
| `build/linux-qemu/initramfs-test.cpio` | Full external test initramfs |
| `build/linux-qemu/initramfs-boot.cpio` | Minimal embedded boot initramfs |
| `build/linux-qemu/seed.config` | Generated fragment with absolute initramfs path |
| `build/linux-qemu/.config` | Fully resolved Linux configuration |
| `build/linux-qemu/arch/arm64/boot/Image` | Bootable uncompressed kernel with initramfs |
| `build/linux-qemu/arch/arm64/boot/dts/broadcom/bcm2837-rpi-3-b.dtb` | Upstream board DTB |
| `build/qemu-pi3.dtb` | Generated Linux QEMU DTB with SDHOST as `mmc0` |
| `build/qemu-pi3-display.dtb` | Linux QEMU SDHOST DTB plus framebuffer description |

The Raspberry Pi Linux build commands use `O=build/linux-qemu` with an absolute path. Source
files and generated objects remain separate. There is no post-boot installation
step and no guest package database.

The Linux fallback enables MBR, BCM2835 SDHOST with DMA, VFAT, ext4
with JBD2, and swap in the kernel. The generated QEMU DTBs disable the
secondary SDHCI controller and set `/aliases/mmc0` to
`/soc/mmc@7e202000`, which uses GPIO 48–53 in SDHOST mode. The build
checks `build/qemu-pi3.dtb` and `build/qemu-pi3-display.dtb` with
`python3 scripts/check-qemu-dtb.py` from the repository root. The checker opens
each DTB once and passes its descriptor to `fdtget` for each property read.
The upstream board blob is kept for physical boot.

Run `just smoke-linux-sd` to attach a disposable HATOS image to a Linux
QEMU guest. The guest's `/bin/check-mmc-driver` resolves the platform
controller behind `mmcblk0` and verifies its device-tree alias. Linux
reports the card's block device as `removable 0` because it creates and
removes the block device when the card appears and disappears. The
smoke then checks FAT32, both ext4 volumes, and swap from the initramfs.

## Changing configuration

Edit [config/qemu-pi3.config](../config/qemu-pi3.config), then run `just build-linux`.
Do not edit only the generated `.config`: the next build regenerates it from
the maintained fragment. Kconfig may disable a requested symbol if its
prerequisites are missing. Always inspect the resolved config after adding a
feature, for example:

```sh
rg '^CONFIG_(SHMEM|TMPFS|THERMAL|BCM2835_THERMAL|UNIX|EPOLL)=' build/linux-qemu/.config
```

The current kernel enables the BCM2835-family ARM64 platform, four CPUs,
PL011 serial diagnostics, virtual consoles, simplefb, USB DWC2/HID/evdev for keyboard and tablet,
Unix-domain sockets, epoll and related event interfaces, tickless idle,
high-resolution timers, thermal monitoring,
procfs/sysfs/devtmpfs, and full shared-memory/tmpfs support.

IPv4 TCP/UDP (`CONFIG_INET`), USB networking (`USB_USBNET`, `USB_NET_CDCETHER`,
`USB_NET_RNDIS_HOST`), Unix98 PTYs, and BCM2835 hardware randomness are enabled
for [networking and SSH](networking-ssh.md). Block storage, loadable modules,
and unrelated platforms remain omitted. The BCM2835 watchdog driver provides the
board poweroff path used by `hatosctl poweroff`.

Full `CONFIG_SHMEM=y` and `CONFIG_TMPFS=y` matter: the minimal fallback with
shared memory disabled can provide a tmpfs-named filesystem without the bounded
capacity needed by the runtime-filesystem gauge. See [telemetry](telemetry.md).

## Display description

[prepare-display.py](../scripts/prepare-display.py) copies the upstream DTB and
adds `/framebuffer@3c100000` with `compatible = simple-framebuffer`:

| Property | Value |
| --- | --- |
| Physical base | `0x3c100000` |
| Reserved frame size | `0x180000` bytes |
| Dimensions | 1024×768 |
| Format | `r5g6b5` |
| Stride | 2048 bytes |

This matches QEMU's framebuffer offset into its reserved VideoCore RAM. The GUI
recipe also sets QEMU's framebuffer dimensions to 1024×768. Linux's `simplefb`
and framebuffer console recognize the device; the compositor later switches
the console to graphics mode and writes pixels directly.

This is a QEMU-specific contract, not a physical-board firmware recipe. If the
display dimensions, reserved RAM, or pixel format change, update the DTB
preparation, QEMU options, compositor, client, and smoke test together.

## Packaging applications

The initramfs manifest includes directories and device nodes as well as files.
A packaged program uses a line such as:

```text
file /bin/hatos-ui $root/target/aarch64-unknown-linux-musl/release/hatos-ui 755 0 0
```

`$root` is expanded by the build script. The final fields are mode, UID, and
GID. The build does not need root privileges to describe these guest attributes.
The seed includes `CONFIG_INITRAMFS_SOURCE` with the manifest's absolute path.
Linux embeds the file contents in the kernel, so a userspace change requires a
new `Image`, even if kernel source did not change.

Forwarding-enabled QEMU launches supply TLS credentials through a separate,
private initramfs. See [journal forwarding](services.md#forward-the-journal-to-kudzu)
for setup and [creating crates](creating-crates.md) for a packaging example.

## Working with the Linux submodule

The parent repository stores a Git submodule pointer to upstream Linux v7.3.7.
It is normal for `linux/` to be at a detached release-tag commit. Check it with:

```sh
git submodule status
git -C linux describe --tags --exact-match
git -C linux status --short
```

Keep the source clean for ordinary HATOS work. For an intentional kernel update,
select a reviewed upstream revision, rebuild and test both guest paths, update
the documentation, and commit the new gitlink in the parent repository. Fetching
an upstream tag alone does not update that parent gitlink.

## Default Rust kernel build (`kernel/`)

The default AArch64 Linux-ABI Rust kernel lives in a separate Cargo workspace
under `kernel/` (`kernel-core`, `hatos-kernel`, `hatos-uartboot`), leaving
`linux/` untouched as an optional fallback. Its current tested capabilities
include:
- **Headless HATOS (Milestone 1 — QEMU & physical Raspberry Pi 3 B):** ARM64
  Linux `Image` boot, `EL3`/`EL2` → `EL1` transition, higher-half `TTBR1_EL1`
  MMU + `TTBR0_EL1` 3-level 4 KiB page tables, 4 KiB bitmap frame allocator +
  16 MiB kernel heap, `VBAR_EL1` exception vectors, 100 Hz ARM Generic Timer
  IRQs, BCM2835 HW RNG, BCM2835 PM Watchdog reboot, 4-core SMP spin-table
  bring-up, PL011 TX/RX UART interrupts, `FDT_NOP`-safe DTB discovery (including
  external `/chosen/linux,initrd-*`), static ELF64 loading with Cortex-A53
  VIPT-safe I-cache sync (`dc cvau` + `ic ialluis`), `.ex_table`-protected
  `uaccess`, preemptive SMP scheduling with eager `fork()`/`execve()`/NEON
  preservation, VFS (`/` CPIO rootfs, 64 MiB `/run` tmpfs, `/proc`, `/sys`,
  `/dev`, `/dev/pts` stub), pipes, and `AF_UNIX` sockets.
- **Per-process resource accounting, `nice`, scheduling policy, and `prlimit64`
  ([#87](https://github.com/OpenHATOS/hatos/issues/87)):**
  The scheduler accounts EL0 user and EL1 kernel CPU time per thread, folding
  terminated subthreads into their thread-group leader and reaped zombies into
  the parent's child counters; `times`, `getrusage` (`RUSAGE_SELF`,
  `RUSAGE_CHILDREN`, `RUSAGE_THREAD`), and `clock_gettime`
  (`CLOCK_PROCESS_CPUTIME_ID`, `CLOCK_THREAD_CPUTIME_ID`) report them.
  `getpriority` / `setpriority` (`PRIO_PROCESS`, `PRIO_PGRP`, `PRIO_USER`) enforce
  POSIX ownership / `CAP_SYS_NICE` checks and scale per-task scheduler time
  slices (`1..=8` 10 ms ticks across `nice` `-20..=19`). `sched_getscheduler`,
  `sched_setscheduler`, `sched_getparam`, `sched_setparam`,
  `sched_get_priority_min`/`max`, and `sched_rr_get_interval` support
  `SCHED_OTHER`, `SCHED_BATCH`, and `SCHED_IDLE` (priority `0`), and return
  `-EPERM` for `SCHED_FIFO`/`SCHED_RR`. `prlimit64` stores per-process limits
  and enforces `RLIMIT_NOFILE`, `RLIMIT_STACK`, `RLIMIT_AS`, `RLIMIT_CPU`
  (`SIGXCPU`/`SIGKILL`), and `RLIMIT_FSIZE` (`SIGXFSZ`/`EFBIG`). The main-thread
  stack commits 64 KiB on `execve` and grows lazily on fault up to `RLIMIT_STACK`
  (8 MiB default) with a 64 KiB guard gap and `SIGSEGV` on overflow
  ([#146](https://github.com/OpenHATOS/hatos/issues/146)); `mmap` accepts
  `MAP_STACK`/`MAP_GROWSDOWN` on private mappings and rejects
  `MAP_SHARED | MAP_GROWSDOWN` with `-EINVAL`. `mprotect` and `mremap` clean
  D-cache to PoU and invalidate I-cache for resident executable pages, and
  `SCTLR_EL1.UCT`/`UCI` are enabled so EL0 `CTR_EL0` / `DC CVAU` / `IC IVAU`
  (`__clear_cache`) work without trapping ([#142](https://github.com/OpenHATOS/hatos/issues/142);
  verified in QEMU, Pi 3 B hardware bench smoke pending).
- **Hard links, FIFOs, `truncate`, `fchdir`, and `fstatfs`
  ([#81](https://github.com/OpenHATOS/hatos/issues/81)):**
  `linkat` (with `AT_SYMLINK_FOLLOW` and `-EPERM` on directories/FAT32),
  `mknodat` (`S_IFIFO` named pipes on tmpfs/ext2/ext4 with POSIX
  `O_RDONLY`/`O_WRONLY`/`O_NONBLOCK` open rendezvous), `truncate`, `fchdir`,
  and `fstatfs` are implemented.
- **Interval timers, POSIX timers, and `clock_getres`
  ([#86](https://github.com/OpenHATOS/hatos/issues/86)):**
  `getitimer` / `setitimer` (`ITIMER_REAL` -> `SIGALRM`, `ITIMER_VIRTUAL` ->
  `SIGVTALRM`, `ITIMER_PROF` -> `SIGPROF`, preserved across `execve`), POSIX
  timers (`timer_create`/`settime`/`gettime`/`getoverrun`/`delete` for
  `CLOCK_REALTIME`/`CLOCK_MONOTONIC` with `SIGEV_SIGNAL`/`NONE`/`THREAD_ID` and
  overrun counts, cleared on `execve`), and `clock_getres` are implemented.

- **Bare-metal Pi 3 B VideoCore Mailbox, Copper Ethernet, HTTP Netboot, TLS Syslog & Native SSH:**
  VideoCore Property Mailbox (`0x3f00_b880`: factory MAC, live SoC die
  temperature in `/sys/class/thermal/thermal_zone0/temp`, USB HCD power),
  Synopsys DWC2 USB 2.0 Internal-DMA host + LAN9514 hub enumerator
  (`0x3f98_0000`), SMSC9514 (`0424:ec00`) USB Ethernet driver, in-kernel
  `smoltcp` IPv4/DHCPv4/ICMP/TCP/UDP stack (4-socket listen backlog + loopback
  fallback) backing Linux `AF_INET` sockets, `SO_ERROR`/`SO_RCVTIMEO`/
  `SO_SNDTIMEO`, `SIOC*` ioctls, `/proc/net/ip`, `/proc/net/route`, `/sys/class/net/{lo,eth0}`,
  and HTTP/1.0 initramfs netboot (`hatos.net_initrd=IP:PORT/PATH`, ~11 MiB/s),
  plus `CLONE_THREAD` pthreads, `futex`, `CLOCK_SETTIME`/`CLOCK_REALTIME`,
  `epoll_*`, `eventfd2`, Unix98 PTYs (`/dev/ptmx`, `/dev/pts/*`, 36-byte kernel
  `termios`, `winsize`, `TIOCSCTTY`, `/proc/self/stat`), symlink resolution,
  `waitid`, `uname`, `pselect6` ([#83](https://github.com/kerryhatcher/hatos/issues/83),
  implementing `select`/`pselect` over the same `vfs::poll_file` readiness
  helper as `ppoll`, with `FD_SETSIZE` bitsets, `poll_select_finish` remaining
  timeout writeback, and atomic temporary signal masks whose `saved_sigmask` is
  restored via the signal frame and `rt_sigreturn` on `EINTR` or directly on
  non-signal exits), AArch64 user signal delivery with the [Linux frame](#aarch64-signal-frame-140) (`rt_sigaction`/
  `rt_sigprocmask`/`rt_sigreturn` trampoline), and queued POSIX signal syscalls
  (`rt_sigsuspend`, `rt_sigpending`, `rt_sigtimedwait`, `rt_sigqueueinfo`,
  `rt_tgsigqueueinfo`, plus FIFO real-time `SIGRTMIN..=SIGRTMAX` queueing with
  `siginfo_t` payload, [#80](https://github.com/OpenHATOS/hatos/issues/80)).
  Edge-triggered `epoll` watches record readiness activity on successful reads,
  writes, socket accepts, and `eventfd` writes even when readiness remains
  asserted, so repeated `eventfd` wakeups and a `SIGCHLD` handler waking an
  async child waiter deliver each notification; `just smoke-rust-epoll-et`
  verifies this with two child exits. Signal delivery and `rt_sigreturn` are
  stateless on both AArch64 and x86-64 (matching Linux,
  [#46](https://github.com/OpenHATOS/hatos/issues/46)): handlers that leave
  through `siglongjmp` at any number of distinct stack addresses do not exhaust
  a bounded per-task frame table (`just smoke-rust-siglongjmp` and contract K2
  verify 80 distinct `siglongjmp` frames followed by normal `rt_sigreturn`).
  Verified on physical Pi 3 B with
  DHCP lease, ICMP ping, UDP/TCP probes, mutual-TLS RFC 5424/5425 syslog
  forwarding to Kudzu's `hatos-logd`, green `multi-user.target` &
  `console.target`, and full OpenSSH (`hatos-sshd` + `brush` + `coreutils`,
  PTYs, pipelines, 3 concurrent sessions, auth rejection, outbound TCP/UDP).

  AArch64 `rt_sigreturn` validates that the frame pointer is non-null, 16-byte
  aligned, and bounded inside user space (`validate_frame_pointer`), and
  restricts restored state to EL0t and user addresses (`validate_user_context`);
  misaligned or forged frames end the task with `SIGSEGV` (`just
  smoke-rust-siglongjmp`). MemFs rename validates directory
  types, empty replacement directories, and descendant moves before mutation.
  These checks have host unit coverage; guest-level regression testing is pending.
  `renameat2` supports `RENAME_NOREPLACE` and rejects other flags. FAT32 and
  ext2 `rename` validate directory cycles (`EINVAL`), type mismatches
  (`EISDIR`/`ENOTDIR`), and replacement preflight before mutating; MemFs
  enforces `ENAMETOOLONG`, bounded inodes (`MAX_MEMFS_INODES = 65_536`), and
  fallible metadata string/vector allocation (`ENOMEM`). Tmpfs file
  growth reports `ENOSPC` on allocation failure. Unix stream ancillary queues
  retain at most 256 descriptors in each direction (returning `EAGAIN` on
  transient saturation so blocking/nonblocking `sendmsg` behaves normally,
  `ENOBUFS` for oversized sends, `ELOOP` on self-referential stream passing, and
  draining unread queued descriptors when an endpoint closes); PTYs are limited to 64 pairs
  and canonical input lines to 4096 bytes (excess input is discarded), with fallible
  ring allocation returning `ENOMEM`. `openat`, `dup`/`dup3`/`F_DUPFD*`, `pipe2`,
  `socket`/`socketpair`, and `SCM_RIGHTS` receive (`recvmsg`, setting `MSG_CTRUNC`
  on truncation) all enforce `RLIMIT_NOFILE`. `pselect6` enforces
  `0 <= nfds <= FD_SETSIZE` (1024, matching `RLIMIT_NOFILE`) and returns `EINVAL`
  above 1024. Upstream Linux instead clamps `nfds` to the process's open
  descriptor table (`max_fds`). No current HATOS file object emits `POLLPRI`
  for `exceptfds` (a descriptor closed concurrently after prevalidation may still
  report `POLLNVAL` in `exceptfds`, matching Linux), waits wake on the 100 Hz
  scheduler tick (~10 ms tick
  granularity; ~1 ms sleep chunk), and POSIX job-control stop/continue signals
  (`SIGSTOP`, `SIGTSTP`, `SIGTTIN`, `SIGTTOU`, `SIGCONT`) stop and resume
  thread groups with `SIGCHLD`/`SA_NOCLDSTOP`, `wait4`/`waitid`
  (`WUNTRACED`/`WSTOPPED`, `WCONTINUED`, `WNOWAIT`), unmaskable
  `SIGKILL`/`SIGSTOP`, and `SIGHUP`+`SIGCONT` for orphaned stopped process
  groups ([#78](https://github.com/OpenHATOS/hatos/issues/78)). Hardware RNG exhaustion makes nonblocking `getrandom` and exec fail with `EAGAIN`;
  blocking `getrandom` retries with paced waits interrupted by unmasked signals that are not ignored; `GRND_INSECURE` is accepted with the same hardware RNG behavior. Netboot retries deferred Ethernet
  initialization within its DHCP deadline. PID 1 waits up to two seconds for hardware entropy before halting. After the wait
  succeeds and before PID 1 is spawned, the kernel retries deferred network initialization
  and makes one Wi-Fi attachment attempt. If Wi-Fi attachment fails, it logs the failure
  once and leaves Wi-Fi unattached for that boot; periodic polling does not retry either
  initialization. Downloaded netboot archives
  must contain an executable regular `/init` that passes static `AArch64`
  ELF64 verification (`prepare_verified_boot_archive`) in the final extracted
  filesystem, including symlink-parent effects; invalid archives and archives
  exceeding the 64 MiB extracted file-data limit fall back locally. Successful
  validation reuses that filesystem and removes the temporary file-data limit.
  Download extraction rejects entry errors; local initramfs extraction retains
  its tolerant handling of optional entries (HTTP netboot remains unauthenticated
  and opt-in). These changes
  have host unit coverage for shared validation logic, with guest verification pending.

- **GUI & Wayland Compositor (Milestone 2A — QEMU & physical Raspberry Pi 3 B HDMI):**
  Linear `1024×768` 16-bit RGB565 `/dev/fb0` framebuffer allocated via VideoCore
  Property Mailbox (`0x48003..0x48009`, `0x40001`, `0x40008`), exposed via
  `mmap(MAP_SHARED)` with `MapFlags::NOCACHE` (`MAIR` Attr2 Normal
  Non-Cacheable) and `FBIOGET_VSCREENINFO`/`FBIOGET_FSCREENINFO`, plus
  `AF_UNIX` `sendmsg`/`recvmsg` `SCM_RIGHTS` FD passing (`MSG_CMSG_CLOEXEC`,
  `MSG_DONTWAIT`), `SO_PEERCRED` peer PID credentials, `EpollInstance::has_ready`
  for `ppoll()` over `epoll` FDs, `HATOS_EXTRA_CMDLINE` key override merging,
  and a 192 MiB kernel heap. Verified rendering the unmodified Slint 6-app
  `hatos-compositor` + `hatos-ui` launcher on both QEMU `-M raspi3b` (1.06 s
  from kernel entry to `APP FOCUS: launcher`) and physical Raspberry Pi 3 B HDMI
  (captured through the Flint capture card and C920 webcam alongside active
  OpenSSH).

- **USB HID Keyboard/Mouse, DWC2 Split Transactions & Hub Hotplug (Milestone 2B — QEMU & physical Pi 3 B):**
  Synopsys DWC2 Start-Split/Complete-Split (`HCSPLT` `SPLTENA | COMPSPLT`,
  `HFNUM` microframe 0–3 periodic split scheduling, `NYET` retry loop,
  64-byte-aligned split packet DMA buffer), periodic 250 ms LAN9514 downstream
  hub hotplug re-enumeration (ports 2–5, leaving port 1 SMSC9514 Ethernet
  untouched), HID Boot Protocol configuration (`SET_PROTOCOL(0)`, `SET_IDLE(0)`),
  10 ms Interrupt IN polling, and `kernel-core::hid` decoding of 8-byte Boot
  Keyboard, 3/4-byte Boot Mouse, and generic non-boot HID/gamepad reports into
  isolated 256-event Linux 24-byte `evdev` `input_event` queues at
  `/dev/input/event0` (`"HATOS USB Keyboard"`), `/dev/input/event1`
  (`"HATOS USB Pointer"`), and `/dev/input/event2` (`"HATOS USB Gamepad"`) plus
  `/sys/class/input/event*/device/name`, so generic HID traffic cannot displace
  buffered boot keyboard events during initramfs recovery or normal evdev use.
  Verified in QEMU (`-device usb-kbd`, `just smoke-rust-hid`) and on physical
  Raspberry Pi 3 B using the ESP32-S3 virtual HID injector (`1209:0001` on
  LAN9514 hub port 4, surviving repeated CH340 resets via hotplug) + Flint HDMI
  captures (`just smoke-pi3-hid`): mouse homing/clicks on Console and System
  Monitor, `TYPE uname -sr` output in Console, and `KEY gui` (Super) returning
  to the launcher.

- **Memory Management, 1.2 GHz Boost & Watchdog Reboot (Phase 1 Polish):**
  Atomic per-frame Copy-on-Write (`CoW`) reference counting in `mm/mod.rs` +
  `VmSpace::clone_cow` (with full parent CoW/PTE permission rollback on
  failure), `clone` propagating `CLONE_PARENT_SETTID`/`CLONE_CHILD_SETTID`
  write failures (`EFAULT`) before publishing the child task, & SMP-safe EL0/EL1 `uaccess` CoW write fault resolution,
  full `exit_group` sibling-thread teardown (threads killed by a group exit end
  as single threads, checked under the scheduler lock, so a group-killed
  sibling cannot replace the published status; races with a still-running
  leader, `clone` and `exec` remain, see #39) and
  `TaskState::Dead` subthread reaping (eliminating the ~320 MiB zombie/thread memory leak — `MemFree` now
  holds flat at ~720.5 MiB across repeated SSH suites and reclaims 64+ MiB on
  `compositor.service` restart), VideoCore Mailbox ARM clock boost
  (`600 → 1200 MHz`) + virtual GPIO expander (`EXPGPIO_ACT_LED` lighting the Pi's
  green ACT LED), and `hatosctl reboot` (`RB_AUTOBOOT` → BCM2835 watchdog) +
  `deploy-pi3.py --ssh-reboot` with automatic active-chainloader detection. All
  6 Slint launcher apps (Console, System Monitor, Notes, Uptime Clock, Files,
  About HATOS) verified on physical Pi 3 B HDMI.

- **3.5 mm Analog Audio, GPIO & DMA Engine (Phase 2 — QEMU & physical Raspberry Pi 3 B):**
  BCM2835 GPIO pin-mux/pull/level driver (`drivers/gpio.rs`, `0x3f20_0000`),
  BCM2835 scatter-gather DMA controller (`drivers/dma.rs`, `0x3f00_7000`,
  `TAG_GET_DMA_CHANNELS` channel selection), and 48 kHz 16-bit signed LE stereo
  PWM0/PWM1 analog audio driver (`drivers/audio.rs`, `0x3f20_c000` + `CM_PWM`
  `PLLD 500 MHz / 5 = 100 MHz`, `PWM_RNG = 2083` → `48,007.7 Hz`, GPIO40/41
  `Alt0`, 8-buffer circular DMA ring paced by `DREQ 5` with automatic post-play
  silence reclamation). Exposed to userspace as `/dev/audio` (blocking real-time
  paced writes on Pi 3 B; nonblocking software sink in QEMU) and `/proc/audio`
  live register diagnostics. Verified in QEMU (`just smoke-rust-audio`) and on
  physical Raspberry Pi 3 B 3.5 mm powered speakers through the Logitech C920
  webcam microphone (`just smoke-pi3-audio`: `+17 dB` RMS rise at exact
  `1000 Hz`, returning cleanly to baseline silence after stream end).

- **Expanded Persistent MicroSD Storage (Phase 3 — QEMU & physical Raspberry Pi 3 B):**
  BCM2835 SDHOST block driver (`drivers/sdhost.rs`, `0x3f20_2000`, explicitly
  muxing GPIO48–53 to `Alt0` `SD0_*` so Arasan SDHCI `0x3f30_0000` remains free
  for onboard Wi-Fi SDIO; SD 2.0+ SDHC/SDXC & SDSC init, 4-bit wide bus, 25 MHz
  clock derived from `CLOCK_CORE`, ACT LED blink on I/O) paired with a pure-Rust
  zero-`unsafe` MBR + FAT32 + VFAT Long File Name read/write engine
  (`kernel-core/src/fat32.rs`, maintaining mirrored FAT1/FAT2 and FSInfo free
  counts). Mounted at `/data` (with `/proc/storage` diagnostics): automatically
  mounts a dedicated second FAT32 partition if present, or safely scopes inside
  `part1:/DATA` when only the boot partition exists. The mount rejects a DATA
  chain overlapping the boot root, and directory walks reject chains overlapping
  the boot root or an ancestor. Other cross-linked files and directories on a
  corrupt volume are not a general filesystem integrity check. Verified across two full QEMU boots + `fsck.vfat -n` clean
  (`just smoke-rust-storage`) and on the physical Pi 3 B's 3,781 MiB SDHC card
  across a real BCM2835 watchdog reboot (`just smoke-pi3-storage`).

- **Onboard Wi-Fi (Phase 4 — physical Raspberry Pi 3 B CYW43438 SDIO + `wlan0`):**
  Arasan SDHCI SDIO host controller (`drivers/sdio.rs`, `0x3f30_0000`,
  `EXPGPIO_WL_ON = 129` power-on, GPIO34–39 `Alt3` `SD1_*`, 4-bit 25 MHz,
  `CMD5`/`CMD3`/`CMD7`/`CMD52`/`CMD53`) and CYW43438 `FullMAC` driver
  (`drivers/cyw43.rs`, backplane windowing, 512 KiB SOCSRAM Bank 3 wake,
  firmware + NVRAM footer + `clmload` CLM blob download from
  `/lib/firmware/brcm/`, `I_HMB_FRAME_IND`-gated SDPCM/CDC/BDC framing, active
  2.4 GHz `escan`, `bsscfg:sup_wpa` internal WPA2-PSK supplicant via `/dev/wifi`,
  and `/proc/wifi` status) wired into a dual-interface `smoltcp` IPv4 + DHCPv4
  stack (`net/mod.rs`: `wlan0` alongside `eth0`, mirroring `0.0.0.0` TCP listen
  backlogs onto both interfaces so `hatos-sshd` accepts connections on both
  Ethernet and Wi-Fi; exposed at `/sys/class/net/wlan0` and `/proc/net/ip`).
  Verified on physical Pi 3 B silicon (`just smoke-pi3-wifi`): chip `0xa9a6`,
  factory MAC `b8:27:eb:5a:0a:7b`, firmware `7.45.98.118`, 6 live 2.4 GHz APs
  discovered via `escan`, WPA2-PSK 4-way handshake (`psk_keyed=true`), DHCPv4
  lease (`wlan0=192.168.1.141/24`), 5/5 ICMP ping (`1.9–2.9 ms` min RTT), and
  full OpenSSH session directly over `wlan0` concurrently with `eth0`, `/data`,
  `/dev/audio`, USB HID, and Wayland GUI.

- **40-pin GPIO, I2C, SPI, Thermal Scaling, & HDMI Audio:**
  - `drivers/thermal.rs` + `kernel-core/src/thermal.rs` poll SoC temperature
    every 2 s with `75/80/85 °C` (`3 °C` hysteresis) step-down scaling and
    report status at `/proc/thermal`.
  - Userspace header peripherals are exposed at `/dev/gpiochip0` (chip/line info
    ioctls plus `in`/`out`/`pull` commands guarding UART `14..=15` and internal
    SoC pins `>= 28`), `/dev/i2c-1` (BCM2837 BSC1 `0x3f80_4000`, `I2C_SLAVE`),
    and `/dev/spidev0.0` (BCM2837 SPI0 `0x3f20_4000`, `SPI_IOC_*`), with
    diagnostics at `/proc/{gpio,i2c,spi}`.
  - `drivers/hdmi_audio.rs` exposes VCHIQ `"AUDS"` digital HDMI PCM output at
    `/dev/audio-hdmi` and reports readiness in `/proc/audio` (degrading cleanly
    on QEMU where VideoCore VCHIQ is absent; physical Pi 3 B HDMI `"AUDS"`,
    real I2C/SPI devices, and `>75 °C` thermal throttling await hardware tests).
- **Bluetooth HCI, USB MSC/UAC1/Non-Boot HID, V3D/QPU, & CSI Camera:**
  - `drivers/bt_hci.rs` drives AUX Mini-UART1 (`0x3f21_5000`, `GPIO 30..=33`
    `Alt5`, leaving PL011 console on GPIO 14–15 untouched) for `/dev/hci0` and
    `/proc/bluetooth`.
  - `drivers/usb_storage.rs`, `drivers/usb_audio.rs`, and `drivers/hid.rs`
    (`kernel-core/src/usb_class.rs`) add BBB/SCSI mass storage (`/dev/sda`,
    `/proc/usb`), UAC1 USB audio (`/dev/audio-usb` + `/proc/audio`), and
    non-boot HID report-descriptor decoding.
  - Isochronous scheduling for UAC1 streaming (issue #390, T066) is pure logic in
    the same `kernel-core/src/usb_class.rs`, with host unit tests run by
    `just check-kernel`: the service interval from bInterval (`2^(bInterval-1)`
    in 1 ms frames at full speed, or 125 µs microframes at high speed), the
    samples per packet for a rate (an exact fractional accumulator, so the
    44100 Hz full-speed pattern is nine 44-sample packets then one 45), the bytes
    per packet for channels and subslot size, the wMaxPacketSize check with
    `IsoError::ExceedsMaxPacket`, and the choice of an AudioStreaming alternate
    setting for a requested rate and format. The x86 xHCI driver calls these
    (see the x86-64 section below). The DWC2 path still picks the first
    isochronous OUT alternate without matching the format, and it sends PCM with
    bulk transfers (issue #538; the shared transport, T069, is not done). The
    C-Media device (`0d8c:0014`) is UAC 1.0 with the descriptors recorded on #390,
    and its configuration is not yet captured in a test fixture, so the tests in
    this file use synthetic bytes from the UAC1 layout.
  - x86-64 xHCI isochronous OUT (issue #390, T068 to T071), in
    `kernel-core/src/xhci_iso.rs` (host tests under `just check-kernel`) and
    `hatos-kernel/src/x86_64/{xhci,usb_audio}.rs`. The pure part covers the endpoint
    context Interval field (issue #537: a full-speed isochronous endpoint counts
    frames, so its field is `bInterval + 2`; full- and low-speed interrupt keep the
    `floor(log2(8 × bInterval))` rule; high and super speed use `bInterval − 1`,
    checked against Linux `xhci-mem.c`), the isochronous OUT endpoint context
    (EP type 1, CErr 0), the isochronous TRB (type 5, Frame ID in bits 20 to 30,
    IOC, cycle), frame scheduling from MFINDEX with a restart when the controller
    runs past the schedule, the in-flight ring model with Link TRB handling, and
    the completion codes and xHCI recovery commands (#550). Missed service (23) and
    ring overrun (15) trigger endpoint recovery (`Reset Endpoint`, falling back to
    `Stop Endpoint` on Context State Error when an isochronous endpoint stayed Running,
    then `Set TR Dequeue Pointer` to the producer's next slot and cycle state, followed
    by resetting the frame schedule), verified by host injected-error unit tests in
    `kernel-core/src/xhci_iso.rs`. Transaction error (4), underrun (14) and isoch
    buffer overrun (31) count as lost packets and the stream continues. Other codes
    (or a failed recovery command) end the stream. The driver configures an
    isochronous OUT endpoint on full-speed devices only, choosing the 48 kHz stereo
    S16LE alternate with `select_uac1_alt` after SET_CONFIGURATION, and sends 48 kHz
    SET_CUR as a best effort (ignored if the device refuses it). Packets come from
    `/dev/hatos-pcm`, one per service interval, and are paced by the controller
    through the ring; the playback writer pumps the xHCI event ring directly via
    `xhci::pump_events` (#552) rather than calling the PS/2 input path, buffering any
    completed HID reports in `kernel_core::xhci_iso::HidReportQueue` until the input
    driver polls them. A USB device takes precedence over HD Audio and VirtIO sound
    when attached. The smoke for this path is `just smoke-x86-rust-usb-audio`
    (QEMU `usb-audio`, full-speed UAC1), which checks the timing and sign pattern of
    `usb-audio.wav` and that no packet was lost. Its amplitude is read from the
    recording and must be between 0.7 and 1.0 of full scale, because QEMU applies
    a playback volume. It is verified in QEMU only. The mini PC front jack has not
    been driven by this code yet.
  - `drivers/v3d.rs` (`kernel-core/src/v3d.rs`) enables QPUs via
    `TAG_ENABLE_QPU` (`0x0003_0012`) before probing `0x3fc0_0000` (`/dev/v3d`,
    `/proc/v3d`), and `drivers/camera.rs` probes `ril.camera` over `VCHIQ`
    (`/dev/camera0`, `/proc/camera`). Note: live silicon checks for BT HCI,
    physical USB MSC/UAC1 devices, V3D shaders, and a CSI camera module await
    hardware bench testing; QEMU verifies host unit tests and clean degradation.
- **A/B update nodes (#93, track K):** three root-only nodes support the
  update tooling. `/dev/watchdog` takes over a BCM2837 watchdog that the boot
  selector left running: at init the kernel re-arms it to a finite
  confirmation window (`hatos.confirm_window=SECS`, default 120, at most 600)
  and feeds it from the CPU 0 timer tick, shortening the last feed so the
  hardware never outlives the window. A stopped watchdog is left alone. Reading
  `/dev/watchdog` returns `armed=<0|1> remaining_ms=<N>\n`; any write
  extends the window (`-EIO` once it ended); writing exactly `V` or `V\n`
  disarms it (the confirm path). `/dev/mmcblk0p2` and `p3` may be opened for
  writing by euid 0 only while they are not the running slot (derived from
  `hatos.root=LABEL=hatos-root-<a|b>`, so an unknown slot also refuses) and not
  claimed by a mount, swap area, or other writer (`-EBUSY`); the open holds the
  partition claim, so a mount fails while a writer is open. `p1`, `p4` and
  `/dev/mmcblk0` are never writable (`-EACCES`). Writes are bounded to the
  partition (`-ENOSPC`, nothing written, for a write that crosses the end),
  `write(2)` of a large buffer on these nodes is split internally and completes
  in full or fails (ordinary files still get at most 64 KiB per `write`, the cause
  of the `dd` short-write finding in #93), and `fsync` flushes SDHOST. `/dev/hatos-bootenv` (32 KiB) maps bytes
  `0..16384` to the card offset `0x20000` and `16384..32768` to `0x80000`
  for read and write, and exists only when both copies lie below the first
  partition; nothing else on the raw card is writable. The decision logic is in
  `kernel-core/src/update.rs` (host-tested). `hatos.wdt_sim=1` tracks the
  window in software without touching the hardware registers; it exists for the
  QEMU smoke test because QEMU's emulated watchdog resets at once instead of
  counting down. Real watchdog counting, expiry resets and takeover from the
  selector are not yet verified on hardware.
- **SDHOST block devices:** `/dev/mmcblk0` and the valid MBR partition
  nodes `/dev/mmcblk0p1` through `p4` expose bounded, root-only reads and
  seeking. `/proc/partitions` reports sizes in KiB.
  `/sys/class/block/mmcblk0*` provides the device number, sector count,
  and partition index used for label discovery. A card with the
  FAT/Unix/swap/Unix partition order and the `hatos-root` ext4 label
  bypasses legacy `/data` auto-mounting. The kernel also skips it when
  the command line supplies `hatos.root=`, so the SD-root userspace can
  mount the selected data volume even with a different partition order.
  Unreadable, overlapping, or out-of-range partition tables also bypass
  auto-mounting.
- **SDHOST completion:** Disk and partition reads share a clean-sector
  cache of up to 8,192 sectors. Writes pass through to the controller
  before updating the cache. Data commands check the card's R1 status
  and use a single 500 ms deadline through transfer completion. A
  successful sector write requires a ready card in Transfer state.
  The Rust kernel exposes raw device reads and allows its ext4 recovery
  driver to write within the claimed partition.

- **Read-only ext4 on Rust:** The kernel accepts HATOS ext4 volumes on
  `/dev/mmcblk0p1` through `p4` with the supported feature masks. The
  partition stays claimed until its last mount and open reference are gone.
  The reader checks primary superblocks, group descriptors, inodes, external
  extent blocks, and directory blocks when the volume uses
  `metadata_csum`. It shares the superblock parser and CRC-32C routines
  with `hatos-fsprobe`. Files can use extent trees or legacy block maps.
  Sparse holes and uninitialized extents read as zero. Directory lookup
  checks search permission, and opening and executing files checks the
  corresponding access bits. An `O_PATH` descriptor supports metadata and
  path resolution. Reading file data or directory entries through it returns
  `EBADF`. Directory walks reject repeated physical blocks and are limited
  to 65,536 blocks. Opening a directory materializes at most 4 MiB of
  directory entries and names before returning `EFBIG`.
  Run `just smoke-rust-ext4-ro` to verify
  the mounted image in QEMU. That smoke also boots PID 1 from the read-only SD
  root and checks the console after storage failure and failed root preflight.
  The smoke writes a checksum-v3 journal with `debugfs` and checks that PID 1
  reads the replayed generation marker after root handoff from the minimal SD
  boot archive. Ext4 bind mounts support directories.

- **SD boot archive:** Both kernel build scripts produce
  `initramfs-boot.list` and `initramfs-boot.cpio` in their kernel build
  directories. The generator selects the directory from the kernel choice.
  The archive packages PID 1, the label-aware mounter, console and shell
  tools, recovery units, and available Broadcom firmware. The full-system
  marker, graphical binaries, network services, and SSH keys stay in the
  full archive. The Rust SD smokes supply the boot archive as an external
  initrd with the slim kernel. Existing default kernel images still embed
  the full initramfs. Both kernel build directories also receive an ext4
  `rootfs.list` for the SD image. It installs the full guest under
  `/usr/bin`, links `/bin` and `/sbin/init`, and leaves the data-backed
  directories empty for the fstab service.

- **Ext4 journal recovery on Rust:** A read-only mount can refresh a dirty
  volume on writable media. Recovery scans the 4 KiB internal JBD2 log for
  committed transactions, collects revokes, then replays and flushes the home
  blocks. It supports plain v2 journal records and checksum v3. Replaying the
  internal journal requires the volume UUID to match, and descriptor tags must
  use the 32-bit HATOS format. Primary superblock replay preserves the reserved
  bytes around it and the volume geometry. It writes only the two superblock
  sectors. A replay error preserves the journal
  for another recovery attempt. A read-only device
  requires `ro,norecovery` to mount a dirty volume without replay. A pending
  orphan list is reclaimed before the recovery flag is cleared, including on a
  read-only mount backed by writable media. The smoke tests orphan reclamation
  on the SD root before PID 1 switches roots. Orphans using deeper extent
  trees or legacy indirect block maps require Linux recovery.

- **JBD2 write engine:** Kernel-core can initialize an empty journal with
  checksum v3 and assemble transactions of up to 256 metadata blocks,
  constrained by log capacity. Each operation reserves its block credits before
  editing. A failed or abandoned step restores its previous metadata images.
  Reads through the writer see the running transaction and then any deferred
  commit. A filesystem caller can request a commit when a reservation would
  exceed the bound or the transaction reaches its age limit (five seconds by
  default). The engine flushes ordered data, publishes the journal start,
  writes the descriptor and metadata blocks, then writes and flushes the
  commit. Checkpointing flushes the home blocks before retiring the journal.
  Deferred checkpointing retains the newest durable transaction. A commit
  or checkpoint I/O failure disables further writes through that instance.
  Kernel-core fixtures verify both Rust and e2fsprogs replay of Rust-written
  transactions, and every sector cut through a single-block commit.

- **Writable ext4 in kernel-core:** The HATOS profile can create files,
  directories, and symlinks, write or extend files, rename and remove entries,
  truncate files, and change modes and timestamps. Allocation updates checksummed group descriptors, bitmaps, inodes, and
  directory entries in one journal step. Its extent writer handles sparse and
  unwritten extents and grows trees to depth one. The core sync and unmount
  paths commit changes and clear the recovery flag on clean unmount. Truncate
  and removal reclaim space in bounded transactions using the legacy ext4
  orphan chain. Unlinked open inodes survive until the last release. Host
  tests check finished images with e2fsprogs and recover namespace changes
  after interrupted commits. On the Rust kernel, `storage.service` uses these
  operations on the SD data partition and binds its directories to `/home`,
  `/var`, `/usr/local`, and `/etc/local`. Guest `fsync`, `fdatasync`,
  `syncfs`, and `sync` flush the backing journal. The idle loop commits aged
  transactions, and shutdown unmounts the persistent paths. The SD root
  remains read-only. The journal recovery feature marks live writable mounts.
  Keeping the ext4 validation flag lets Linux recognize the volume as checked
  when it replays after a Rust hard stop.
  An ordered file or symlink data write failure disables
  further mutations and is reported by sync. The Linux fallback mounts the
  FAT32 partition from this image. Allocation bitmap checksums use the
  volume CRC32C seed. Group descriptor checksums also include the group
  number.

  The journal interchange smoke can hold the latest committed p4
  transaction in the log for replay by Linux. This requires both disposable
  QEMU command-line flags. A read-only remount and clean unmount checkpoint
  the transaction before releasing the filesystem. The image builder refuses
  these flags in FAT boot configuration.

- **Rust swap:** The fstab service can activate one SD partition with a valid
  4 KiB swap v1 header. The kernel checks the declared area against the
  partition bounds and reserves the header and bad pages. Anonymous mmap and
  heap growth use demand-zero pages. Under pressure, the kernel walks live
  address spaces and evicts private frames. It invalidates the user mapping
  across CPUs before writing a page. Data and executable faults restore the
  image into a new frame. Fork preserves swapped references, and mremap
  transfers them to the destination. Swapoff stops new evictions while it
  brings data back and reports `ENOMEM` if there is insufficient RAM.
  `/proc/swaps`, `/proc/meminfo`, and `/proc/vmstat` report active capacity
  and use. Reclaim is synchronous and uses a rotating scan. The clean page
  cache still has no producer.

- **Rust kernel VFS:** `kernel-core/src/mount.rs` walks path components across
  mounts and symlinks. The booted kernel uses it for `/`, `/run`, `/proc`,
  `/sys`, `/dev`, `/dev/pts`, and the legacy `/data` mount when SDHOST finds
  one. Tasks and directory descriptors carry a mount ID and vnode.
  In-memory vnode identities survive renames, so relative lookup and
  `getcwd` use the directory's current location. Exec and Wi-Fi firmware
  loading also use the walker. The synthetic handlers live in `vfs/proc.rs`,
  `vfs/sys.rs`, and `vfs/dev.rs`. Legacy FAT32 and ext2 keep their existing
  path-based file handles. `mount` supports procfs, sysfs, devtmpfs, devpts,
  tmpfs with `size=` and `mode=`, ordinary and recursive binds, moves, and
  per-mount remounts. Read-only mounts refuse writes. `MS_NOEXEC` blocks
  executable loading. Other recognized restriction bits appear in the mount
  tables. `umount2` returns `EBUSY` for a mounted descendant or an open
  reference. Lazy detach removes the mount from lookup immediately, and an
  open file or working directory keeps the backend alive.

- **Root pivot:** `mount`, `umount2`, and `pivot_root` require
  `CAP_SYS_ADMIN`. The Rust kernel supports `pivot_root(".", ".")` when the
  caller is at the root of an attached mount. It moves tasks referring to
  the old namespace root to the new one, then the caller can detach the old
  root with `umount2(".", MNT_DETACH)`. `chroot` and other unimplemented syscalls
  return `-ENOSYS` without per-call UART logging.
  `/proc/self/mountinfo`, `/proc/<own pid>/mountinfo`, and `/proc/mounts`
  expose the live topology. `readlink /proc/<pid>/root` reports the task's
  root. The QEMU mount smoke exercises the switch using tmpfs, and the ext4
  smoke exercises it with a read-only SD root.

- **POSIX Credentials, `ext2` Persistence, & OOM / Page Cache:**
  - `kernel-core/src/cred.rs` adds `Credentials`, Linux capabilities,
    supplementary group lists (`NGROUPS_MAX = 64`, preserved across
    `fork`/`execve`), DAC checks (including supplementary groups and
    `fsuid`/`fsgid`), and `setuid`/`setgid`/`setreuid`/`setregid`/
    `setresuid`/`setresgid`/`setfsuid`/`setfsgid`/`getgroups`/`setgroups`
    enforcement (plus signal isolation in `sched/mod.rs` and `CAP_SYS_BOOT` on
    `reboot`).
  - `kernel-core/src/ext2.rs` adds read/write `ext2` over `BlockDevice` (with
    automatic MBR `0x83` detection in `drivers/sdhost.rs` and FAT32 fallback).
    The legacy writer refuses journaled volumes, including clean journals,
    incompat features other than `filetype`, and read-only compatibility
    features other than `sparse_super` and `large_file`. The SD probe logs
    the first unsupported feature and tries FAT32. Before changing an HTree
    indexed ext2 directory, the legacy writer validates its directory blocks,
    plans entry placement, checks free blocks and inodes, and allocates any
    required resources before clearing the index flag to preserve the entries
    as a linear directory. Capacity failures (`EFBIG` and `ENOSPC`, including
    partial indirect-block allocation paths) leave HTree index flags, link
    counts, bitmaps, and directory contents intact, while in-place `rename`
    replacements reuse the destination entry without allocating new directory
    blocks. Conversion changes lookup performance; Linux `e2fsck -D` can
    rebuild the index.
    Indexed directories with invalid directory records or holes, or sizes
    exceeding the ext2 32-bit directory block limit, still reject entry changes
    with `EROFS`. The legacy ext2 writer maps direct plus single-, double-, and
    triple-indirect blocks for both files and directories (including `i_size_high`
    for `large_file` regular files, up to `i32::MAX` bytes when `large_file` is
    absent), allocating indirect chains bottom-up with rollback on error and
    freeing empty indirect subtrees on truncation and deletion. This record
    check is not a full filesystem repair pass.
    Cross-parent directory renames validate both parents and the moved (and any
    replaced empty) directory, check `EXT2_LINK_MAX` (`EMLINK`) when adding a
    new subdirectory link, update the moved directory's `..` entry and old/new
    parent link counts, and roll back intermediate namespace updates on error.
  - `kernel-core/src/oom.rs` and `mm/mod.rs` provide the LRU page cache,
    OOM candidate selection on frame exhaustion, and `/proc/vmstat`.

- **VideoCore IV Hardware H.264 Video Decoding & HDMI Overlay (Phase 5 — physical Raspberry Pi 3 B):**
  Bare-metal `VCHIQ` transport (`drivers/vchiq.rs`, `0x3f00_b840`, `BELL0`/`BELL2`
  doorbells, `TAG_VCHIQ_INIT = 0x0004_8010` over a 2 MiB `TTBR1_EL1` `Attr2`
  `Normal-NC` hardware-coherent block allocated via `mm::alloc_coherent_2m()`,
  65-slot TX/RX ring with immediate slot recycling, and contiguous
  `PAGELIST_WRITE` `BULK_TX` transfers). Invalid RX slot, length, or producer
  metadata stops processing at the offending message until the metadata is
  corrected; no malformed slot is recycled. Service opens are serialized and
  the camera probe closes its temporary service. Paired with an `MMAL` client
  (`drivers/mmal.rs`, `"mmal"` VCHIQ service v16.1, `ril.video_decode` +
  `ril.video_render` connected via zero-copy `MMAL_ENCODING_OPAQUE` (`OPQV`)
  tunnel and fullscreen letterboxed `MMAL_PARAMETER_DISPLAYREGION` HDMI layer
  above `/dev/fb0`). Exposed to userspace as `/dev/video0`, `/proc/vchiq`, and
  `/proc/video`, with automatic HDMI overlay teardown on `close()` restoring the
  Slint Wayland launcher. Userspace `hatosctl play --video <src> [--audio <src>]
  [--fps N] [--seconds N]` (`crates/hatosctl/src/play.rs`) streams local files or
  HTTP sources with Annex-B H.264 access-unit pacing synchronized to `/dev/audio`
  (expanded to a 16-buffer / ~160 ms DMA ring). Verified on QEMU `-M raspi3b`
  clean degradation (`just smoke-rust-video`) and on the physical Pi 3 B with
  1080p @ 30 fps H.264 High Profile Crab Rave + 48 kHz stereo audio (`just
  smoke-pi3-video`: Flint HDMI captures confirmed animated 1920×1080 decoding
  and pixel-identical launcher restoration `diff=0.0000`, C920 microphone
  confirmed `+23.1 dB` musical audio at `127 Hz` dominant / `zcr=0.0269`,
  `errors=0`). Note: BCM2837 VideoCore IV's H.264 hardware decoder ceiling is
  1080p High Profile Level 4.1 (`1920×1080`); feeding 4K Level 5.1 (`3840×2160`)
  is skipped by firmware without rendering frames (audio continues and the
  session closes cleanly without errors).

For agent-assisted checks of the physical bench (photographing the Pi and
XIAO LEDs, capturing HDMI through the Flint, and listening to the Pi's audio
jack), see the [hardware bench skill](../.agents/skills/hatos-hardware-bench/SKILL.md).
The bench scripts have been tested on Kudzu only.

The [HID injector skill](../.agents/skills/hatos-hid-injector/SKILL.md) and
[firmware README](../tools/esp32s3-hid-injector/README.md) cover the ESP32-S3 that types
and moves the mouse on the Pi. The Rust kernel enumerates it behind the LAN9514
hub using DWC2 split transactions and re-enumerates it automatically after each
CH340 reset (`just smoke-pi3-hid`).

Material limits of the current Rust kernel compared to Linux:
- Hardware bring-up on physical silicon has been exercised end-to-end for HDMI
  `/dev/fb0`, DWC2 USB HID + LAN9514, Ethernet, CYW43438 Wi-Fi, 3.5 mm PWM audio,
  SDHOST FAT32, and MMAL 1080p H.264 decode; physical Bluetooth HCI, USB mass
  storage/audio drives, V3D 3D shaders, I2C/SPI slaves, HDMI `"AUDS"` audio, and
  CSI camera modules are implemented with host unit tests and clean QEMU
  degradation, awaiting physical Pi 3 B bench runs.
- Kernel POSIX credentials (`setuid`/`setgid`/`setresuid`/`setresgid`), DAC
  permission checks, `ext2` (`0x83` partition) persistence alongside FAT32,
  Copy-on-Write `fork()`, `mremap` (`MREMAP_MAYMOVE` / `MREMAP_FIXED`), and
  `/proc/vmstat` OOM/page-cache/swap tracking are active; default service units in
  `config/units/` still spawn as `UID = 0`.
- `VmSpace` stores per-page metadata in the fallible ordered
  `kernel_core::pagemap::PageMap` (`try_reserve` / `try_insert_within_capacity`
  / `try_insert_range`) instead of `BTreeMap`, returning `-ENOMEM` on kernel
  heap exhaustion rather than panicking. All physical frame allocations inside
  `PageTable` and `VmSpace` use non-reclaiming `mm::try_alloc_zeroed_frame`,
  while page-cache/swap/OOM reclaim runs outside `VmSpace` locks (in user
  demand/CoW fault handling, `fork`, `mremap`, `exec`, and device `mmap`) to
  preserve `SCHEDULER -> VmSpace` lock ordering ([#50](https://github.com/OpenHATOS/hatos/issues/50)).
- A moving `mremap` reserves page metadata slots and page tables for resident
  destination leaves before staging any mapping. Growth pages are demand-zero.
  Threads sharing an address space can observe staging, and writes through a
  copied resident leaf modify the same frame until the move completes.
- Milestone 1 + Milestone 2A (GUI `/dev/fb0` + Wayland `SCM_RIGHTS` + Slint
  launcher) + Milestone 2B (DWC2 split transactions + hub hotplug + USB HID
  keyboard/mouse `evdev`) + copper Ethernet (SMSC9514 on Pi 3 B, USB CDC-ECM
  on QEMU `-device usb-net`) + HTTP netboot + mutual-TLS syslog + full OpenSSH
  (including large non-PTY binary stdin/stdout pipes, `graphical.target`,
  `compositor.service`, `multi-user.target`, `sshd.service`) are verified on a
  physical Raspberry Pi 3 Model B Rev 1.2 (HDMI verified via Flint capture card,
  HID verified via ESP32-S3 injector) and on QEMU `-M raspi3b`.

```sh
just check-kernel           # fmt, clippy (host + aarch64-unknown-none-softfloat), host tests, docs
just build-rust-kernel      # build userspace initramfs, compile standalone DTB, build Rust Image
just build-rust-kernel-slim # fast ~326 KiB kernel-only Image (uses external DTB or HTTP netboot initrd;
                            # netboot needs HATOS_ALLOW_INSECURE_NETBOOT=1, see below)
just build-uartboot         # build 4 KiB AArch64 UART chainloader (hatos-uartboot)
just boot-rust-kernel      # boot the existing Rust SD image in headless QEMU
just smoke-rust-enosys       # verify 1000x unimplemented syscall ENOSYS + zero UART spam
just smoke-rust-kernel      # run smoke-rust-enosys + Milestone 1 PID 1, shell, 4 CPUs, and hatosctl
just smoke-rust-mounts      # verify mount operations and pivot in a disposable QEMU guest
just smoke-rust-update-nodes # verify /dev/watchdog, slot writes and /dev/hatos-bootenv in QEMU
just smoke-rust-ext4-ro     # mount, read and execute from a HATOS ext4 image in QEMU
just smoke-rust-sd          # verify Rust ext4 data persistence in QEMU
just smoke-rust-ssh         # verify full OpenSSH, PTYs, 128 KiB stdin pipe, and TCP/UDP in QEMU
just smoke-rust-gui         # verify graphical.target (/dev/fb0, Wayland, Iced launcher) in QEMU
just smoke-rust-hid         # verify DWC2 USB HID keyboard -> evdev -> compositor navigation in QEMU
just smoke-rust-audio       # verify /dev/audio and /proc/audio in QEMU
just smoke-rust-storage     # SD block devices, legacy FAT32/ext2, and HATOS card recognition in QEMU
just smoke-rust-video       # verify VCHIQ/MMAL clean degradation in QEMU
just smoke-uartboot         # verify hatos-uartboot + slim kernel + external initrd in QEMU
just install-pi3-sd         # stage standalone kernel8.img + initramfs.cpio + config.txt + cmdline.txt in build/pi3-sd/
just deploy-pi3             # power-cycle Pi 3 B, upload slim kernel over UART, boot to hatos>
just smoke-pi3              # deploy-pi3 + live Milestone 1 and 80-byte serial burst check
just smoke-pi3-ssh          # run full OpenSSH/PTY/pipeline/concurrency suite against live Pi 3 B
just smoke-pi3-gui          # verify graphical.target + Iced launcher on Pi 3 B HDMI via Flint capture
just smoke-pi3-hid          # verify ESP32-S3 USB HID keyboard/mouse + hotplug on Pi 3 B via Flint HDMI
just smoke-pi3-audio        # verify 3.5 mm PWM+DMA analog audio on Pi 3 B via C920 microphone
just smoke-pi3-storage      # verify persistent microSD /data storage across a real Pi 3 B reboot
just smoke-pi3-wifi         # verify CYW43438 Wi-Fi scan, WPA2-PSK, DHCPv4, ping, and SSH over wlan0
just smoke-pi3-video        # verify 1080p MMAL hardware H.264 decode + 48 kHz audio on Pi 3 B (Flint + C920)
just ssh-pi3                # open an interactive OpenSSH session on the live Pi 3 B
```

[scripts/build-rust-kernel.sh](../scripts/build-rust-kernel.sh) packs the guest
userspace binaries into the full test archive `build/rust-kernel/initramfs.cpio` via
[scripts/pack-initramfs.py](../scripts/pack-initramfs.py), compiles
`kernel/dts/qemu-raspi3b.dts` with `dtc` (requiring no Linux checkout), and
writes `build/rust-kernel/Image` with the embedded `initramfs-boot.cpio`. It
also writes `build/rust-kernel/rootfs.list` for the SD image builder. Set
`HATOS_JOURNAL_TLS_DIR=<dir>` to install
`/etc/hatos/syslog/{ca.pem,client.pem,client.key}` in the SD root and test archive,
`HATOS_RUST_KERNEL_HEADLESS=1` to omit the GUI binaries (`hatos-compositor`,
`hatos-ui`) for faster UART initrd uploads (~4.8 MiB vs ~13 MiB), and
`HATOS_EXTRA_CMDLINE="..."` when building `Image-slim` to append kernel
arguments (such as `hatos.clock_unix=<epoch> hatos.journal_forward=<IP>:6514`)
to `/proc/cmdline`. Requires the `aarch64-unknown-none-softfloat` Rust target
(`kernel/rust-toolchain.toml`).

## Insecure HTTP netboot is opt-in (`HATOS_ALLOW_INSECURE_NETBOOT`)

The `hatos.net_initrd=IP:PORT/PATH` HTTP/1.0 initramfs download has no authentication or
integrity check, and the downloaded archive becomes PID 1's filesystem. The kernel therefore
ignores `hatos.net_initrd` (logging `netboot: ignored ...`) unless it was built with
`HATOS_ALLOW_INSECURE_NETBOOT=1`:

```sh
HATOS_ALLOW_INSECURE_NETBOOT=1 just build-rust-kernel-slim   # trusted provisioning LAN only
```

Default builds never netboot. There is no signature or pinned-hash verification yet (no SHA-256
dependency is vendored); use the flag only on a trusted provisioning network. HTTP headers
are limited to 16 KiB and the body to 128 MiB. An invalid CPIO archive falls back to
the local initramfs; these limits do not authenticate its contents.

## Physical Pi deployment (UART chainloader workflow)

For rapid bare-metal iteration on a physical Raspberry Pi 3 B without swapping
the SD card:

1. Copy the official Pi 3 B boot firmware (`bootcode.bin`, `start.elf`,
   `fixup.dat`, `bcm2710-rpi-3-b.dtb`, `overlays/disable-bt.dtbo`),
   `build/rust-kernel/uartboot.img` as `kernel8.img`, and
   `build/rust-kernel/initramfs.cpio` onto a FAT32 SD card once.
2. Set `config.txt` to enable 64-bit boot, PL011 on GPIO14/15, and external
   initrd loading:
   ```ini
   arm_64bit=1
   kernel=kernel8.img
   initramfs initramfs.cpio 0x08000000
   enable_uart=1
   dtoverlay=disable-bt
   uart_2ndstage=1
   ```
3. Run `just deploy-pi3` or `just smoke-pi3` over the
   [XIAO RP2040 UART bridge](../tools/xiao-uart-bridge/README.md) to stream a
   fresh `Image-slim` (~160 KiB) at `921600` baud with CRC32 verification and
   boot straight into HATOS (pass `--initrd build/rust-kernel/initramfs.cpio`
   to `scripts/deploy-pi3.py` whenever userspace also changes).

Physical HDMI framebuffer rendering (`just smoke-pi3-gui`), full OpenSSH
(`just smoke-pi3-ssh`), and USB HID keyboard/mouse input via DWC2 split
transactions and LAN9514 hotplug (`just smoke-pi3-hid`) are all verified on the
physical Raspberry Pi 3 B bench. For standalone self-booting SD cards without the
UART chainloader attached, run `just install-pi3-sd` (or pass
`boot_dir=/mnt/boot`) to stage `kernel8.img` (`Image-slim`), `initramfs.cpio`,
`config.txt`, and `cmdline.txt` alongside the Raspberry Pi firmware files.

Related: [troubleshooting](troubleshooting.md) · [GUI and Wayland](gui-wayland.md)

Rust-kernel ELF loading rejects PT_LOAD ranges outside the 39-bit user address
space and limits the sum of page-aligned segment sizes to 128 MiB per image.
Overlapping segment pages count toward this limit more than once.
Currently, the Rust kernel runs static AArch64 ELF64 binaries only (`PT_INTERP`
is ignored) and supports `mmap` for anonymous memory (honoring address hints,
page-aligned `MAP_FIXED`, `MAP_FIXED_NOREPLACE`, and `USER_VA_LIMIT`, with
`/proc/self/maps` and `/proc/<pid>/maps` exposed for the owner), `/dev/fb0`,
and regular-file `MAP_PRIVATE` snapshots (MemFs, ext4, and FAT32/ext2 via
stable open-time file handles — MemFs and ext4 retain open inodes across unlink,
while legacy FAT32/ext2 deferred unlink remains tracked under
[#27](https://github.com/kerryhatcher/hatos/issues/27); staging frames outside
`vm.lock()` with D-cache clean / I-cache invalidation for `PROT_EXEC`,
zero-padding partial trailing pages, delivering synchronous `SIGBUS` with
`BUS_ADRERR` and faulting `si_addr` on whole pages strictly past EOF via any
registered unblocked handler or default termination, refusing `mremap` growth
on file-backed snapshots with `ENOMEM`, and rejecting non-mappable descriptors
such as `eventfd`/`epoll` with `ENODEV`, `O_WRONLY` with `EACCES`, overflowing
`off_t` spans with `EOVERFLOW`, and unknown `MAP_SHARED_VALIDATE` flags with
`EOPNOTSUPP`; `MAP_SHARED` on regular files still returns `ENOSYS`, tracked in
[#141](https://github.com/OpenHATOS/hatos/issues/141)). Dynamic musl
userspace is planned in
[Plan D4](superpowers/plans/2026-12-06-rust-kernel-dynamic-userspace.md)
([#72](https://github.com/kerryhatcher/hatos/issues/72),
[#95](https://github.com/kerryhatcher/hatos/issues/95)).
ELF loading builds a separate address space and publishes it only after the
entire image has loaded; the destination must initially have no mapped pages.
Write-only user mapping requests are normalized to read-write; mappings without
read or write permission deny EL0 data access. Shared owned frames remain
hardware read-only until copy-on-write resolves a writable fault, and replacement
uses break-before-make. Anonymous range allocation and remap staging roll back
on allocation failure. TID bookkeeping writes require a logically writable mapping.
Empty intermediate user page tables are reclaimed after TLB invalidation.

The UART chainloader is a development loader for physically trusted setups. It
accepts commands from anyone with access to UART0 and provides no authentication
or signature verification; CRC32 detects accidental upload corruption only. Do
not install it on deployed or untrusted devices. Uploads are limited to the
validated RAM ranges below 0x3c000000 and cannot overwrite the relocated loader.

The camera probe retires its local VCHIQ service registration on close,
quarantines closing or timed-out local ports until peer `MSG_CLOSE`
acknowledgement (waiting briefly on close), and skips busy/closing ports when
allocating local VCHIQ port numbers across wraparound.

# Performance and responsiveness

[Wiki home](README.md) · [Testing](testing.md) · [GUI and Wayland](gui-wayland.md)

## Current implementation

HATOS runs ARM64 software on an x86-64 Fedora host using QEMU TCG. It does not
have cross-architecture KVM acceleration, a GPU renderer, or hardware scanout
composition. The software pipeline therefore avoids unnecessary pixels, copies,
system calls, and wakeups.

The previous multi-app POC rendered through a full-screen RGB565 → RGBA → RGB565
round trip, repeatedly allocated/cloned frame-sized buffers, wrote the full
framebuffer for pointer movement, polled every few milliseconds, and let hidden
apps continue to render and sample. Those choices made an otherwise simple
launcher expensive under emulation.

The optimized path uses:

- Iced rasterizes into a reusable color buffer and converts only damaged pixels
  to RGB565. The compositor presents native RGB565 without another conversion.
- Iced layer damage propagated through `wl_surface.damage_buffer`.
- Contiguous row-span shared-buffer transfers to avoid one syscall per scanline.
- Reused compositor cache storage and a coherent mapping of the fixed framebuffer.
- Small old/new cursor rectangles instead of full-frame copies for mouse motion.
- Toplevel activation to pause hidden client rendering and sampling.
- Socket/device polling that sleeps until input or the next required timer.
- Tickless kernel idle and high-resolution timers.
- Optimization level 3 for the UI, compositor, and software renderer.

Processes are retained, not killed or SIGSTOPed when hidden. Notes and other
state survive switching. Uptime Clock reads the actual guest uptime when it
resumes. A hidden app is not a background-service scheduler; implement actual
services separately from visibility-dependent UI timers.

## Pixel and memory contracts

The fixed display is 1024×768. Native `wl_shm` buffers use RGB565 with a 2048-byte
stride and 1,572,864 bytes per buffer. The compositor retains a same-size cache
per client. First presentation and a fullscreen focus switch may touch the full
frame. Ordinary updates use clipped damage regions.

A narrow change transfers its contiguous row span through the shared file,
including valid unchanged columns, to reduce syscall overhead. Display writes
still cover only the damaged columns. The framebuffer mapping is specific to
the built-in fixed-size QEMU simplefb device and is retained with its device
handle. It is not a generic hot-pluggable display abstraction.

XRGB8888 and ARGB8888 clients still use the compatibility conversion path.
Supporting those formats does not mean arbitrary desktop Wayland clients are
supported. See [the protocol contract](gui-wayland.md).

## Reproduce the workload

```sh
just bench-ui
```

This builds and runs the same workload as `just smoke-launcher`, then leaves
all six app processes open with the launcher visible. It samples the QEMU
process's host CPU time over three idle seconds and measures repeated cached
Notes/launcher focus transitions. It saves `build/launcher-performance.json`.
The benchmark stops only its own QEMU, leaving an independent interactive GUI
untouched. Do not run another launcher test against the same artifact names at
that time.

To compare named reports with already-built artifacts:

```sh
python3 scripts/smoke-launcher.py --benchmark --report build/performance-after.json
```

The kernel image and userspace embedded in it must match the source revision
you intend to measure. Rebuild first when changing code. Generated reports are
ignored by Git; preserve reports externally if comparing revisions.

## Recorded comparison

A three-second idle sample on the Fedora workstation used for this change,
with all six apps open and the launcher visible, measured:

| Build | QEMU host CPU, one-core percentage |
| --- | --- |
| Original multi-app POC | 97.33% |
| Optimized RGB565/damage/event-driven build with tickless idle | 16.33% |

That is about 83% less idle emulator CPU in this workload. The final cached
focus test reported a 6.05 ms median and 6.57 ms maximum with 5 ms diagnostic
sampling. The original focus test used 50 ms sampling, so those focus timings
are deliberately not presented as a precise before/after latency comparison.
The CPU-time sampling method remained the same. Reports are generated under
`build/`; measurements are not a universal performance budget.

## Iced migration measurements

Measured on 2026-12-04 on Kudzu with QEMU's Raspberry Pi 3 B machine and the
Linux fallback. Cold start uses the median of three boots and ends at the first
launcher focus marker. The idle CPU and cached focus figures come from separate,
sequential runs of the same benchmark with all six apps open. The Slint run used
the saved pre-migration ARM64 image. Binary size is for the ARM64 musl executable
after stripping symbols with `aarch64-linux-gnu-strip`.

| Measurement | Slint | Iced |
| --- | ---: | ---: |
| Stripped `hatos-ui` executable | 6,558,560 B | 9,197,416 B |
| Launcher cold start, median of three boots | 2,842.72 ms | 1,645.70 ms |
| Idle QEMU host CPU over three seconds | 25.00% | 25.00% |
| Cached Notes and launcher focus, median of eight transitions | 5.97 ms | 6.08 ms |
| Cached Notes and launcher focus, slowest of eight transitions | 6.46 ms | 22.07 ms |

`just ui-compare` passed the saved pixel and latency bounds for all seven roles.
The cold-start result measures QEMU and guest startup together. Both idle
samples measure the whole QEMU process.

## Measurement limits

`idle_host_cpu_percent` is combined user/system CPU time of the entire QEMU
process, divided by host elapsed time. 100% means one host CPU core; multiple
TCG threads can exceed 100%. This is not the guest CPU gauge and not the whole
workstation's CPU load.

Focus timings end at a compositor focus diagnostic. They measure control-plane
latency, not input-to-visible-pixel latency. The smoke helper polls diagnostics
at 5 ms in benchmark mode, so small differences at or below that interval are
not meaningful.
GTK presentation, pointer feel, and animation smoothness still need an interactive
check with `just gui`.

Measurements depend on host load, QEMU version, and workload. They are comparison
evidence for this POC, not a universal frame-rate guarantee.

## Latency in OpenObserve

Development guests send key-to-pixel and app-switch latency spans to OpenObserve
on Kudzu; see [telemetry](telemetry.md#opentelemetry-export-to-kudzu). Open
`http://127.0.0.1:5080` (credentials in `~/.config/hatos-openobserve/credentials.env`),
choose Traces, and filter by `service_host_name` to separate QEMU and Pi instances.
On QEMU (`just gui`) the first measured key-to-pixel median is about 29 ms and the
Super app switch about 11 ms (worklog 2026-12-04); the Pi 3 B has not been measured yet.
Spans use columns such as `service_host_name`; the `HATOS latency` dashboard filters
by instance. Idle QEMU cost of exporting was a few percent of one host core (worklog).
Set `HATOS_OTEL=off` to launch without telemetry.

## Regression checks

`just check` includes clipping/overflow tests and framebuffer tests for partial
writes, cursor restoration, and display-edge clipping. `just smoke-launcher`
checks focus, scrolling, separate processes, and retained Notes text using actual
QEMU input and captured framebuffer pixels. `just smoke-wayland` checks native
presentation and all four active-app telemetry values.

For future changes, measure before optimizing. Avoid reintroducing unconditional
full-screen invalidation, per-pixel color conversion, unchanged launcher model
rebuilds, or hidden-app rendering. Do not trade correctness of buffer ownership
or damage bounds for a faster benchmark.

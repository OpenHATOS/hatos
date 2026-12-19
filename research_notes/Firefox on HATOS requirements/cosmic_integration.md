# Firefox under cosmic-comp on HATOS: COSMIC, Wayland, graphics, audio and desktop integration

Scope note: the HATOS facts below come from the local worktree
`/home/kwhatcher/.herdr/worktrees/hatos/x86-64-installable-desktop` (branch `x86-sigaction-defaults`, 2026-12-15) and from GitHub issues. Repository paths are cited as `HATOS: <path>`. Firefox facts come from the current `mozilla-firefox/firefox` `main` branch (checked 2026-12-15) and from Alpine aports (Firefox 162.0, released 2026-12-08). The COSMIC payload is Alpine-based (`alpine:3.25.0`), so the Alpine `firefox` package is the most likely binary to ship.

## 1. Wayland protocols: what Firefox binds, and what cosmic-comp 1.0.15 offers

### Takeaway
Firefox needs only `wl_shm`, `wl_compositor` and `wl_subcompositor` (plus `xdg_wm_base` and `wl_seat` through GTK). Every protocol on the requested list is also present in cosmic-comp 1.0.15. Staying on the pinned 1.0.15 (#433) costs Firefox nothing; 1.12 adds only protocols that Firefox does not bind.

### Cited Findings
- Firefox's registry handler binds these globals: `wl_shm`, `wl_data_device_manager` (version capped at 3), `gtk_primary_selection_device_manager`, `zwp_primary_selection_device_manager_v1`, `zwp_idle_inhibit_manager_v1`, `zwp_relative_pointer_manager_v1`, `zwp_pointer_constraints_v1`, `wl_compositor`, `wl_subcompositor`, `wp_viewporter`, `zwp_linux_dmabuf_v1`, `xdg_session_manager_v1`, `xdg_activation_v1`, `org_kde_kwin_appmenu_manager`, `wl_seat`, `wp_fractional_scale_manager_v1`, `zwp_pointer_gestures_v1`, `wp_color_manager_v1`, `wp_color_representation_manager_v1`, `xdg_wm_base`, `wl_output` and `wl_fixes` — [nsWaylandDisplay.cpp, lines ~865–990](https://github.com/mozilla-firefox/firefox/blob/main/widget/gtk/nsWaylandDisplay.cpp)
- Hard requirements: after the registry roundtrip, Firefox runs `MOZ_RELEASE_ASSERT` on `wl_shm` ("We're missing shm interface!"), `wl_compositor` and `wl_subcompositor`. A missing `wp_viewporter` or `wp_fractional_scale_manager_v1` gives only an `NS_WARNING` — [nsWaylandDisplay.cpp, ~line 1450](https://github.com/mozilla-firefox/firefox/blob/main/widget/gtk/nsWaylandDisplay.cpp)
- Firefox turns many compositor protocol errors into `MOZ_CRASH_UNSAFE_PRINTF("... Compositor error: ...")`. It has special handling for `wp_viewport`, `wl_surface.frame`, `wp_color_manager_v1` "Invalid output" and `xdg_surface` buffer errors — [nsWaylandDisplay.cpp, lines ~1150–1410](https://github.com/mozilla-firefox/firefox/blob/main/widget/gtk/nsWaylandDisplay.cpp)
- `zwp_linux_dmabuf_v1` is bound only if the version is at least the modifier version (3). Firefox asks for default feedback (v4) when the compositor offers it — [nsWaylandDisplay.cpp](https://github.com/mozilla-firefox/firefox/blob/main/widget/gtk/nsWaylandDisplay.cpp)
- cosmic-comp `epoch-1.0.15` `State::new` creates these protocol states: Compositor, DataDevice, Dmabuf, FractionalScaleManager, KeyboardShortcutsInhibit, Presentation, PrimarySelection, Shm, CursorShapeManager, Viewporter, KdeDecoration, XdgDecoration, SessionLockManager, PointerConstraints, PointerGestures, TabletManager, SecurityContext, InputMethodManager, TextInputManager, VirtualKeyboardManager, AlphaModifier, SinglePixelBuffer, Fixes (`wl_fixes`), IdleInhibitManager, IdleNotifier, ExtDataControl, WlrDataControl, WlrLayerShell, XdgShell, XdgActivation, XdgForeign, ToplevelInfo and ToplevelManagement. It also creates the COSMIC workspace, output-management and image-capture states, plus XWaylandShell and XWaylandKeyboardGrab — [cosmic-comp epoch-1.0.15 src/state.rs](https://github.com/pop-os/cosmic-comp/blob/epoch-1.0.15/src/state.rs)
- cosmic-comp `master` (the 1.12 line) adds BackgroundEffect, KeyboardLayout, SessionLockLayer and XdgDialog protocol states compared with 1.0.15. None of these is a protocol that Firefox binds — diff of [1.0.15 state.rs](https://github.com/pop-os/cosmic-comp/blob/epoch-1.0.15/src/state.rs) vs [master state.rs](https://github.com/pop-os/cosmic-comp/blob/master/src/state.rs)
- HATOS pins cosmic-comp 1.0.15, libinput 1.31.3, Mesa 26.1.6 and LLVM 22.1. A fresh build pulled cosmic-comp 1.12.0 and libinput 1.32.0, which stopped with `Failed to initialize libinput backend` before the greeter — [HATOS #433](https://github.com/OpenHATOS/hatos/issues/433); HATOS: `docs/kernel-build.md` ("The payload is not reproducible")
- XWayland is unavailable in the HATOS COSMIC VM — HATOS: `docs/kernel-build.md` (portal/COSMIC VM section, ~line 597)

### Inferences
- Mapping the requested list to cosmic-comp 1.0.15: xdg-shell yes; linux-dmabuf yes (only if the KMS backend creates a dmabuf global for the render device, see section 2); wp_viewporter yes; fractional-scale yes; xdg-activation yes; primary-selection yes; data-device yes; text-input yes (not needed); pointer-constraints yes; idle-inhibit yes; xdg-decoration yes. With xdg-decoration, Firefox can use either client-side decorations (its default tab-strip titlebar) or server-side decorations.
- `wp_color_manager_v1` and `wp_color_representation_manager_v1` are absent from the cosmic-comp 1.0.15 state list. Firefox then skips HDR and color management, which is harmless.
- `zwp_relative_pointer_manager_v1` does not appear in `state.rs`. It may be registered elsewhere through Smithay delegates; see Gaps. Relative pointer matters only for Pointer Lock in web games.
- Firefox must run as a native Wayland client (Alpine builds `cairo-gtk3-wayland`, see section 2). Without XWayland, it cannot fall back to X11. Set `MOZ_ENABLE_WAYLAND=1`, or rely on GTK picking Wayland from `WAYLAND_DISPLAY`. Do not set `GDK_BACKEND=x11`.
- Risk: because protocol errors become `MOZ_CRASH`, a compositor bug in rarely used paths (subsurfaces, viewporter, frame callbacks) will crash Firefox outright. HATOS kernel bugs, such as the eventfd/epoll wakeup bug fixed for #351, also showed up first as stalls in Wayland and Tokio clients. Firefox's main and compositor threads use similar event loops.

### Gaps
- I did not confirm where (or whether) cosmic-comp 1.0.15 registers `zwp_relative_pointer_manager_v1`. It is not in `src/state.rs`; check `src/wayland/handlers/`.
- I did not check whether cosmic-comp 1.0.15 advertises `xdg_session_manager_v1` (session restore). It is not in the state list, so it is probably absent. The effect is minor.
- I did not check the GTK3 version in Alpine 3.25 or whether it uses `wp_cursor_shape_v1`. Without it, cursors are client-drawn through the XCursor theme, and the payload has only `hicolor-icon-theme`, not a cursor theme.

## 2. Rendering path: llvmpipe, dumb buffers, wl_shm vs dmabuf, software WebRender

### Takeaway
On HATOS, Firefox's GfxInfo will see Mesa "llvmpipe" (HATOS sets `LIBGL_ALWAYS_SOFTWARE=1`) and will block hardware WebRender, selecting Software WebRender (SWGL) automatically. Frames are composited on the CPU and handed to cosmic-comp as `wl_shm` buffers. cosmic-comp then copies them through its own llvmpipe renderer, and the HATOS kernel copies each flip into GOP video memory. That is three full-frame CPU passes at 1920x1080. HATOS has no measured numbers for this path.

### Cited Findings
- HATOS hardware display: with `hatos.firmware-display=1` and no VirtIO GPU, the DRM card presents on the firmware GOP framebuffer. The kernel reports the VirtIO GPU PCI identity so that Mesa uses the same software renderer and dumb buffers as in the VM. "There is no native GPU driver." — HATOS: `docs/x86-mini-pc.md` ("COSMIC on the HATOS Rust kernel")
- Each flip copies the visible rows into write-combined video memory: 8,294,400 bytes at 1920x1080. The hardware build reserves 128 MiB for DMA. The status table lists "software rendering and whole-frame copies, no GPU acceleration" — HATOS: `docs/x86-mini-pc.md` ("Display modes and frame copy cost", status table)
- The experimental `/dev/dri/card0` supports up to eight buffers and eight framebuffers per open file, a 64 MiB graphics aperture per process, and linear XRGB8888/ARGB8888 only. It reports dumb buffers with preferred depth 24 and shadow-copy presentation. PRIME exports the RAM backing as a DMA-BUF that can be mapped by the CPU. Hardware vblank, atomic KMS and GPU-to-GPU sharing are pending — HATOS: `docs/kernel-build.md` (VirtIO GPU smoke section, ~lines 202–231)
- The HATOS COSMIC session exports `LP_NUM_THREADS=1`, `RAYON_NUM_THREADS=1`, `ICED_BACKEND=tiny-skia` and `LIBGL_ALWAYS_SOFTWARE=1` — HATOS: `config/cosmic-vm/session.sh`
- The payload installs `mesa-dri-gallium` and `mesa-egl` — HATOS: `config/cosmic-vm/Containerfile`
- cosmic-comp keeps a `software_renderer: Option<GlowRenderer>` ("Mesa llvmpipe renderer, if supported and there are no render nodes"). It creates that renderer from an EGL device with `EGL_MESA_device_software` and logs "Failed to find a suitable gpu, using software rendering". Its dmabuf import path needs a matching GPU device and `create_image_from_dmabuf` — [cosmic-comp epoch-1.0.15 src/backend/kms/mod.rs](https://github.com/pop-os/cosmic-comp/blob/epoch-1.0.15/src/backend/kms/mod.rs)
- Firefox GfxInfo treats a GL renderer string containing "llvmpipe" (also "softpipe" and "software rasterizer") as `MesaLLVMPipe` and sets `mIsAccelerated = false`. The comment says this runs first because software rasterization may be forced with `LIBGL_ALWAYS_SOFTWARE` — [GfxInfo.cpp ~lines 428–450](https://github.com/mozilla-firefox/firefox/blob/main/widget/gtk/GfxInfo.cpp)
- The blocklist blocks `FEATURE_WEBRENDER` for `DriverVendor::SoftwareMesaAll` with `FEATURE_FAILURE_SOFTWARE_GL`: "All Mesa software drivers, they should get Software WebRender instead." — [GfxInfo.cpp ~line 1030](https://github.com/mozilla-firefox/firefox/blob/main/widget/gtk/GfxInfo.cpp)
- GfxInfo reads `PCI_VENDOR_ID`, `PCI_DEVICE_ID` and `DRM_RENDERDEVICE` from its glxtest probe process. It warns "No GPUs detected via PCI" if none are found — [GfxInfo.cpp ~lines 277–560](https://github.com/mozilla-firefox/firefox/blob/main/widget/gtk/GfxInfo.cpp). GfxInfo starts a separate test process (`FireGLXTestProcess`, `FireTestProcess`) and reads its output through a pipe — [GfxInfo.h](https://github.com/mozilla-firefox/firefox/blob/main/widget/gtk/GfxInfo.h)
- Pref defaults: `gfx.webrender.software` = false (forces SWGL when true), `gfx.webrender.software.opengl` = false on desktop (SWGL composites through GL when true), `gfx.webrender.all` = false, `widget.dmabuf.enabled` = true (`mirror: once`), and `media.hardware-video-decoding.enabled` = true — [StaticPrefList.yaml](https://github.com/mozilla-firefox/firefox/blob/main/modules/libpref/init/StaticPrefList.yaml)
- Alpine builds Firefox 162.0 with `--enable-default-toolkit=cairo-gtk3-wayland`. Its runtime depends on `so:libEGL.so.1`, `so:libGL.so.1`, `pciutils-libs` and `ffmpeg-libavcodec` — [Alpine aports firefox APKBUILD](https://gitlab.alpinelinux.org/alpine/aports/-/blob/master/community/firefox/APKBUILD), [mozconfig](https://gitlab.alpinelinux.org/alpine/aports/-/blob/master/community/firefox/mozconfig)
- Performance evidence is anecdotal; I found no current benchmarks. In Mozilla bug 1714069, when Firefox stopped detecting llvmpipe as software, it ran hardware WebRender on llvmpipe and used much more CPU than SWGL. The software-WebRender test bug reported scrolling "quite good at 1080p or below", with pauses during initial rasterization and heavy content changes. Bug 1668339 reports bad WebRender performance with few cores when the CPU is busy. Bug 1621376 is the open SWGL performance meta-bug — [bug 1714069](https://bugzilla.mozilla.org/show_bug.cgi?id=1714069), [bug 1548395](https://bugzilla.mozilla.org/show_bug.cgi?id=1548395), [bug 1668339](https://bugzilla.mozilla.org/show_bug.cgi?id=1668339), [bug 1621376](https://bugzilla.mozilla.org/show_bug.cgi?id=1621376)
- HATOS SMP: the mini PC session sees 12 CPUs. However, "the new scheduler can run sibling threads concurrently, but still serializes separate processes" — HATOS: `docs/x86-mini-pc.md` (SMP section and "Blockers in the x86 kernel")

### Inferences
- Recommended configuration: keep the defaults and let GfxInfo choose SWGL. Optionally set `gfx.webrender.software=true` so the choice does not depend on the glxtest probe. Set `widget.dmabuf.enabled=false` (or the env var `MOZ_DISABLE_DMABUF`, unverified) and `media.hardware-video-decoding.enabled=false`, because HATOS has no render node and no VA-API. `MOZ_WEBRENDER` is a legacy env var and is not needed. Do not pass `LP_NUM_THREADS=1` to Firefox if WebGL performance matters, because WebGL runs on llvmpipe. Keep it if CPU contention with cosmic-comp is the bigger concern.
- Firefox will use `wl_shm` for window buffers. HATOS exposes only `card0` (no `renderD*`), so Firefox's dmabuf/GBM path has no render device. It should disable itself, but a half-working dmabuf path is a crash risk: the compositor may advertise `zwp_linux_dmabuf_v1` while Firefox cannot allocate. Disabling dmabuf explicitly is the safer option.
- The glxtest probe must succeed. It forks a process that opens EGL/GL and reads PCI identity, so on HATOS it will see the fake VirtIO GPU identity (vendor 0x1af4) and the llvmpipe renderer. If the probe fails or times out, Firefox falls back to basic or software paths. This is a likely first-run failure point; test it with `about:support`.
- Cost per frame: SWGL rasterizes into a 1920x1080x4 = 8.3 MB buffer. cosmic-comp (llvmpipe GlowRenderer) uploads and composites that `wl_shm` buffer. The HATOS kernel then copies 8.3 MB into write-combined GOP memory per flip. On a Ryzen 5 5600U this should allow interactive browsing (scrolling static pages), but full-screen video and animations at 60 fps are unlikely. Because HATOS "serializes separate processes", Firefox's content, GPU/compositor and parent processes plus cosmic-comp cannot truly run in parallel. That may hurt more than the raw copy cost, and only measurement on the mini PC can show it. This is an inference, not a measurement.
- Firefox's main-process compositor and SWGL worker threads are threads, which HATOS can run concurrently. Content processes are separate processes, which it serializes.

### Gaps
- No numbers exist for SWGL at 1920x1080 on a Ryzen 5 5600U, or for the end-to-end HATOS path (SWGL → wl_shm → llvmpipe compositor → GOP copy). HATOS docs give the GOP copy size but not a time in this section.
- I did not verify that Firefox's glxtest runs correctly on HATOS. It needs `fork` plus EGL init in the child, and sysfs/PCI reads.
- I did not confirm whether cosmic-comp 1.0.15 advertises `zwp_linux_dmabuf_v1` when running only the software renderer on the HATOS card. The answer decides whether Firefox even attempts dmabuf.

## 3. D-Bus session bus and xdg-desktop-portal / xdg-desktop-portal-cosmic

### Takeaway
HATOS already runs a per-login D-Bus session bus (`dbus-run-session`) and ships `xdg-desktop-portal` with `xdg-desktop-portal-cosmic`. The COSMIC backend implements FileChooser and Settings. A non-Flatpak Firefox uses its GTK file chooser by default anyway, and uses the portal only for Settings (dark mode). The document portal (FUSE) is unavailable on HATOS, and portal startup has caused at least one desktop-start failure.

### Cited Findings
- The session starts with `exec /usr/bin/dbus-run-session -- /bin/sh /usr/bin/hatos-cosmic-session-body`, with `XDG_CURRENT_DESKTOP=COSMIC`, `XDG_SESSION_TYPE=wayland` and `XDG_RUNTIME_DIR=/run/user/1001` — HATOS: `config/cosmic-vm/session.sh`
- The payload installs `dbus`, `xdg-desktop-portal`, `xdg-desktop-portal-cosmic`, `libnotify` and `shared-mime-info` — HATOS: `config/cosmic-vm/Containerfile`
- "The image stages the Alpine desktop portal, COSMIC backend, and their D-Bus activation files. COSMIC Player opened a VP8/Vorbis WebM through the native file chooser ... The document portal requires a FUSE mount, and PipeWire-based portal features require a PipeWire service. Both are unavailable in this VM." — HATOS: `docs/kernel-build.md` (~lines 588–595)
- One native COSMIC boot halted after a document-portal startup failure: GLib could not create its gdbus thread (resource temporarily unavailable), followed by x86 exception vector 13 in kernel mode — [HATOS #351 comment](https://github.com/OpenHATOS/hatos/issues/351)
- xdg-desktop-portal-cosmic 1.0.15 implements `Access`, `FileChooser`, `Screenshot`, `Settings` and `ScreenCast` (`UseIn=COSMIC`). `master` adds `RemoteDesktop` — [cosmic.portal @ epoch-1.0.15](https://github.com/pop-os/xdg-desktop-portal-cosmic/blob/epoch-1.0.15/data/cosmic.portal), [cosmic.portal @ master](https://github.com/pop-os/xdg-desktop-portal-cosmic/blob/master/data/cosmic.portal)
- Firefox portal prefs: `widget.use-xdg-desktop-portal.file-picker` = 2, where "2: auto (true for flatpak or GTK_USE_PORTAL=1, false otherwise)". `widget.use-xdg-desktop-portal.open-uri` = 2 with the same auto rule. `widget.use-xdg-desktop-portal.settings` = 2 ("auto"). `widget.gtk.settings-portal-timeout-ms` = 3000: if the settings portal reply is late, "the only potential issue is that we use a light instead of dark interface". `widget.use-xdg-desktop-portal.location` = 2 — [StaticPrefList.yaml](https://github.com/mozilla-firefox/firefox/blob/main/modules/libpref/init/StaticPrefList.yaml)
- Alpine builds Firefox with `--enable-dbus` and disables desktop notifications at build time (`export MOZ_NOSPAM=1`, commented "disable desktop notifications") — [Alpine mozconfig](https://gitlab.alpinelinux.org/alpine/aports/-/blob/master/community/firefox/mozconfig), [APKBUILD](https://gitlab.alpinelinux.org/alpine/aports/-/blob/master/community/firefox/APKBUILD)
- `org.freedesktop.Notifications.Notify` works in a HATOS COSMIC session: it returned an ID and the toast rendered — [HATOS #351](https://github.com/OpenHATOS/hatos/issues/351)
- The HATOS session bus config adds policy only for `org.freedesktop.login1`, which root owns — HATOS: `config/cosmic-vm/session-bus.conf`

### Inferences
- File dialogs: by default Firefox will open the GTK3 `GtkFileChooserDialog` in-process, not the COSMIC portal dialog. That needs GTK3's GSettings schemas (`org.gtk.Settings.FileChooser`) compiled in `/usr/share/glib-2.0/schemas`. A missing schema makes GLib abort, which is a common failure in minimal images. The alternative is to set `GTK_USE_PORTAL=1` or `widget.use-xdg-desktop-portal.file-picker=1`, which uses the COSMIC FileChooser already proven by COSMIC Player. For a host (non-sandboxed) app, the portal returns real paths, so the missing document portal (FUSE) should not block it. This is inferred from the HATOS Player result and was not tested with Firefox.
- Dark mode: the Settings portal (`org.freedesktop.appearance color-scheme`) is implemented by the COSMIC backend, so `widget.use-xdg-desktop-portal.settings` = auto should work. If the portal is slow to start (D-Bus activation on HATOS), Firefox falls back to light after 3 s, which is harmless.
- OpenURI (opening downloaded files and `mailto:`) is not in the COSMIC backend list. It is handled by the xdg-desktop-portal frontend itself, and Firefox uses it only in Flatpak or with `GTK_USE_PORTAL=1`. Otherwise Firefox uses GIO/`xdg-open` and the MIME database (`shared-mime-info` is present). Whether `xdg-utils` is present is not checked.
- Notifications: the Alpine build disables desktop notifications (`MOZ_NOSPAM`), so web notifications will not reach the COSMIC notification daemon. If they are wanted, this would need a HATOS-built Firefox.
- Camera, screen sharing (WebRTC) and the portal ScreenCast need PipeWire, which HATOS does not have. Alpine builds with `--with-system-pipewire`, so `libpipewire` is a link dependency even though the daemon is absent.
- Risk: the portal frontend, document portal and settings daemon are GLib programs that start threads. HATOS has had thread-creation (`EAGAIN`) and kernel-fault failures here (#351). Firefox start-up may block or slow down while D-Bus activates portals.

### Gaps
- I did not verify the Firefox and GTK3 behavior when `xdg-desktop-portal` is running but `xdg-document-portal` fails, for a non-Flatpak app using the FileChooser portal.
- Whether the Alpine 3.25 payload includes compiled GTK3 GSettings schemas is not checked: GTK3 is not currently in `alpine-files.list`, as far as this note checked.
- The Applications D-Bus registration failure (#351) and the disappearing panel button on the mini PC (#434) are about the COSMIC panel and App Library, not Firefox's own D-Bus use. Their root cause is open.

## 4. Audio: cubeb backends vs HATOS `/dev/hatos-pcm`

### Takeaway
HATOS does not expose ALSA, PulseAudio or PipeWire. Its only audio interface is a HATOS-specific write-only character device, `/dev/hatos-pcm` (S16LE, 48 kHz, stereo), consumed by a custom GStreamer sink. Alpine's Firefox has cubeb backends for PulseAudio (Rust), sndio and ALSA (via `libasound`), so none of them can open HATOS audio without new glue. The cheapest options are an alsa-lib external (ioplug) plugin that writes to `/dev/hatos-pcm`, or a small sndio/pulse-protocol server. Firefox would run silently otherwise.

### Cited Findings
- The HATOS Rust hardware image probes PCI HD Audio controllers and exposes "the same `/dev/hatos-pcm` endpoint as VirtIO sound". The driver supports direct stereo output routes and AMD HDMI. The front headphone jack is a separate C-Media USB device, not HD Audio. Native playback on the mini PC is unverified; QEMU recorded the exact waveform — HATOS: `docs/x86-mini-pc.md` ("Native HD Audio"); [HATOS #390](https://github.com/OpenHATOS/hatos/issues/390)
- The status table says: "HD Audio: Native PCM verified in QEMU only. The USB speaker path was tested on Linux, not the Rust kernel." — HATOS: `docs/x86-mini-pc.md`
- The HATOS GStreamer sink `hatos-pcm` opens `/dev/hatos-pcm` `O_WRONLY` and accepts only `audio/x-raw, format=S16LE, layout=interleaved, rate=48000, channels=2` — HATOS: `config/cosmic-vm/gst-hatos-pcm.c`
- The guest needs `alsa-utils` and `alsa-lib`, which are "not in the COSMIC payload yet". The ALSA test (`aplay -l`, `hw:0,3`) ran on the **Linux fallback** kernel, not the Rust kernel — HATOS: `docs/x86-mini-pc.md` ("Sound on the Linux fallback"); [HATOS #390](https://github.com/OpenHATOS/hatos/issues/390)
- QEMU on the host can use a PipeWire audio backend for the guest (`--audio pipewire`), but that is host-side, not a guest PipeWire service — HATOS: `docs/kernel-build.md` (~lines 536–540, 620)
- Alpine's mozconfig enables `--enable-alsa`, `--enable-pulseaudio` and `--enable-sndio`, and builds with `alsa-lib-dev`, `pulseaudio-dev`, `sndio-dev` and `pipewire-dev` — [Alpine mozconfig](https://gitlab.alpinelinux.org/alpine/aports/-/blob/master/community/firefox/mozconfig), [APKBUILD](https://gitlab.alpinelinux.org/alpine/aports/-/blob/master/community/firefox/APKBUILD)
- In Firefox's build system, ALSA is opt-in (`option("--enable-alsa", env="MOZ_ALSA")`), and `cubeb_alsa.c` is compiled only if `MOZ_ALSA`. Pulse uses the Rust backend (`USE_PULSE_RUST`) — [toolkit/moz.configure](https://github.com/mozilla-firefox/firefox/blob/main/toolkit/moz.configure), [media/libcubeb/src/moz.build](https://github.com/mozilla-firefox/firefox/blob/main/media/libcubeb/src/moz.build)
- cubeb tries backends in this order: the user-selected one, then `pulse_rust_init`, `pulse_init`, `jack_init`, `sndio_init`, `alsa_init`, ... — [cubeb.c](https://github.com/mozilla-firefox/firefox/blob/main/media/libcubeb/src/cubeb.c)

### Inferences
- With Alpine Firefox on HATOS, the Pulse backend fails (no server), sndio fails (no `sndiod`), and ALSA fails, because no `/dev/snd/*` exists and no ALSA config redirects. Media then plays without sound, or audio-clock-driven playback may stall.
- Integration options, cheapest first:
  1. **An ALSA ioplug plugin** (`libasound_module_pcm_hatos.so` plus an `/etc/asound.conf` `pcm.!default { type hatos }`). It writes S16LE/48 kHz/stereo to `/dev/hatos-pcm`, mirroring the existing GStreamer sink. It needs `alsa-lib` in the payload (already planned in #390). cubeb's ALSA backend uses `poll` descriptors and `snd_pcm_delay`/avail, so the plugin must report a realistic delay and pollable fds. `/dev/hatos-pcm` must therefore support `poll` and a way to query queued frames. Whether it does is unknown.
  2. **A Pulse-protocol or PipeWire daemon with a hatos-pcm sink.** PipeWire with `pipewire-pulse` would also serve WebRTC and portals, but it is a large dependency and needs many kernel interfaces (memfd and eventfd, already present; `SCM_RIGHTS`; realtime scheduling, optional).
  3. **The kernel exposes an ALSA-compatible `/dev/snd/pcmC0D0p` + `controlC0` ioctl interface.** This is the most general option but also the largest kernel task.
- Because Firefox outputs float32 at device rate, cubeb or alsa-lib `plug` must convert to S16LE/48 kHz. alsa-lib's `plug` plugin does this, which favors option 1.
- On the mini PC, even a working path has no audible sink yet: HDMI has no ELD sink on the bench, and the USB C-Media jack is not driven by the Rust kernel (#390).

### Gaps
- I did not check whether `/dev/hatos-pcm` supports `poll()`, non-blocking writes or a delay/position query. These decide whether an ALSA ioplug can give cubeb accurate latency for A/V sync.
- I found no existing HATOS ALSA plugin, sndio server or PipeWire packaging plan.

## 5. Desktop entry, icon, launching from the COSMIC App Library, xdg-activation

### Takeaway
Firefox ships `firefox.desktop` (app ID `firefox`) and hicolor icons. The App Library would list it as soon as it is in `/usr/share/applications`. App Library launch with xdg-activation tokens and dismissal of the grid now works in QEMU after the FUTEX_REQUEUE and eventfd fixes. On the mini PC, the panel's Applications button still disappears on click (#434), so launching from the panel is a known open risk.

### Cited Findings
- In QEMU, App Library selection requested an xdg activation token and the compositor returned it. After the eventfd/epoll fix, Super+A opened App Library, search narrowed to COSMIC Files, and the launch completed: token round trip, fork/exec, and a Wayland window `com.system76.CosmicFiles`. A later comment verified that the overlay dismissed after Enter and that App Library reopened with Super+A. This used a kernel change implementing `FUTEX_REQUEUE`/`FUTEX_CMP_REQUEUE`; the earlier clipboard shutdown hang "traced to musl requeue calls returning ENOSYS" — [HATOS #351](https://github.com/OpenHATOS/hatos/issues/351)
- #351 also records "the normal Applications D-Bus registration failure" as separate from the token issue. App Library 1.0.15 search and group filtering at one revision did not narrow the grid — [HATOS #351](https://github.com/OpenHATOS/hatos/issues/351)
- On the mini PC (Rust kernel, NVMe install, 2026-12-14 build), clicking Applications in the panel opened no launcher, and the button vanished for good. Pointer clicks on the clock work. The cause (applet crash or lost D-Bus name) is not verified — [HATOS #434](https://github.com/OpenHATOS/hatos/issues/434)
- Firefox binds `xdg_activation_v1`, and cosmic-comp 1.0.15 creates `XdgActivationState` — [nsWaylandDisplay.cpp](https://github.com/mozilla-firefox/firefox/blob/main/widget/gtk/nsWaylandDisplay.cpp); [cosmic-comp state.rs](https://github.com/pop-os/cosmic-comp/blob/epoch-1.0.15/src/state.rs)
- Alpine sets `MOZ_APP_REMOTINGNAME=firefox`, so the Wayland app ID / WM class is `firefox` — [APKBUILD](https://gitlab.alpinelinux.org/alpine/aports/-/blob/master/community/firefox/APKBUILD)
- The payload has `hicolor-icon-theme` and `shared-mime-info` — HATOS: `config/cosmic-vm/Containerfile`

### Inferences
- Requirements: install `/usr/share/applications/firefox.desktop` (from the Alpine package) and the hicolor `firefox` icons. The COSMIC dock and App Library match running windows to the desktop file by app ID, so the `firefox` app ID must match `StartupWMClass`/the desktop file name.
- Launch flow: App Library gets an activation token and execs `firefox %u` with `XDG_ACTIVATION_TOKEN`. Firefox (GTK3) consumes the token to focus its first window. A second launch while Firefox runs goes through Firefox's remote protocol, which on Linux uses D-Bus (`org.mozilla.firefox.*`) when built with `--enable-dbus`, or a Unix socket. So D-Bus name ownership on the session bus must work for "open a new window" to reach the existing instance. That is the same kind of D-Bus registration that is flaky for the Applications applet (#351, #434).
- Firefox start-up is much heavier than COSMIC Files: a parent process plus several content, socket and utility processes. Because HATOS serializes separate processes and limits each process to a 768 MiB address space (#408, covered by other researchers), the first window may take a long time to appear. Launchers may time out or mis-handle startup notification.

### Gaps
- I did not check the Alpine `firefox.desktop` contents (Exec line, `StartupWMClass`, actions) in 162.0.
- Whether the cosmic-app-library→Firefox token handoff works for a GTK3 (not Iced) client was not tested.
- The root cause of #434 (mini PC) is unknown.

## 6. Clipboard, fonts and scaling, input

### Takeaway
Clipboard (`wl_data_device_manager`, primary selection) and fractional scaling are provided by cosmic-comp 1.0.15. The clipboard shutdown hang on HATOS was fixed by FUTEX_REQUEUE. Fonts are the weak spot: the payload has only `font-dejavu`, so web pages will lack sans/serif and CJK/emoji coverage. Keyboard and pointer via libinput already work; IME is not needed.

### Cited Findings
- cosmic-comp 1.0.15 creates DataDevice, PrimarySelection, ExtDataControl, WlrDataControl, FractionalScaleManager, Viewporter and CursorShapeManager states — [cosmic-comp state.rs](https://github.com/pop-os/cosmic-comp/blob/epoch-1.0.15/src/state.rs)
- Firefox binds `wl_data_device_manager` (≤v3), both primary-selection protocols, `wp_viewporter` and `wp_fractional_scale_manager_v1`, and warns but continues if the last two are missing — [nsWaylandDisplay.cpp](https://github.com/mozilla-firefox/firefox/blob/main/widget/gtk/nsWaylandDisplay.cpp)
- A HATOS clipboard shutdown hang traced to musl requeue calls returning ENOSYS. It was fixed by implementing FUTEX_REQUEUE/FUTEX_CMP_REQUEUE — [HATOS #351 comment](https://github.com/OpenHATOS/hatos/issues/351)
- Fonts in the payload: only `font-dejavu` — HATOS: `config/cosmic-vm/Containerfile`
- Keyboard and mouse: COSMIC on the HATOS Rust kernel uses USB HID boot devices on xHCI. Typing into COSMIC Terminal and Text Editor works. Short synthetic Shift transitions sometimes lost capitalization. External hubs are not supported — HATOS: `docs/x86-mini-pc.md`
- Firefox binds `zwp_pointer_gestures_v1` and `wl_seat`. cosmic-comp provides PointerGestures and TabletManager — [nsWaylandDisplay.cpp](https://github.com/mozilla-firefox/firefox/blob/main/widget/gtk/nsWaylandDisplay.cpp); [cosmic-comp state.rs](https://github.com/pop-os/cosmic-comp/blob/epoch-1.0.15/src/state.rs)
- The mini PC display runs at 1920x1080 (boot-time GOP mode selection) — HATOS: `docs/x86-mini-pc.md`

### Inferences
- Clipboard: copy and paste between Firefox and COSMIC apps should work on the protocol level. Wayland clipboard transfers use pipes. The pipe and poll edge cases that broke Tokio wakeups (#351) are worth a targeted test: copy a large selection from Firefox and paste it into COSMIC Text Editor, and the reverse.
- Fonts: add at least `font-noto` (or `font-liberation` for metric-compatible Arial, Times New Roman and Courier), `font-noto-emoji`, and optionally `font-noto-cjk`. A `fontconfig` cache must be built in the image (`fc-cache`). With only DejaVu, sites render but with wrong metrics and missing glyphs (tofu).
- Scaling: at 1920x1080 the COSMIC default is likely 1x. If HATOS sets a fractional scale, Firefox uses `wp_fractional_scale_v1` + `wp_viewporter` and renders at the fractional size. In software, rendering at 1.25x or 1.5x increases SWGL and copy cost by about the square of the scale. Recommend 1x (or integer scale) on this hardware.
- Cursor: GTK3 draws its own cursor from the XCursor theme. With no cursor theme in the payload (only `hicolor-icon-theme`), GTK may show a fallback or invisible cursor over Firefox. Add `adwaita-icon-theme` (GTK3's expected theme), which also supplies GTK3 symbolic icons.
- Input: IME, text-input and virtual keyboard are not required. Pointer constraints and relative pointer matter only for Pointer Lock and games.

### Gaps
- I did not verify which cursor and icon themes COSMIC 1.0.15 itself uses on HATOS, or whether a cursor theme is already copied via `alpine-files.list`.
- No HATOS test exists of clipboard transfer between a GTK3 client and a COSMIC client.

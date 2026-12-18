# Feature Specification: Firefox on HATOS

**Feature Branch**: `001-firefox-on-hatos`

**Created**: 2026-12-15

**Status**: Draft

**Input**: User description: "Firefox on HATOS. Build and run from HATOS."

**Background research**: [Firefox on HATOS: requirements](https://github.com/OpenHATOS/hatos/wiki/Firefox-on-HATOS) (wiki, audited 2026-12-15). Nothing in that research has been run on HATOS; it is a source-level prediction. This specification states what must be true for users. The research says what is likely to stand in the way.

## Clarifications

### Session 2026-12-15

- Q: When does this feature count as delivered: once Firefox installs and runs well on HATOS, or only once Firefox can also be built on HATOS? → A: Two increments. Increment 1 (run and install) is delivered when Stories 1, 2, 3 and 5 pass. Increment 2 (build on HATOS) is Story 4, tracked in the same spec.
- Q: Which Firefox may HATOS publish for users to install: the Firefox-branded build that Alpine Linux distributes, or only an unbranded build under a HATOS name? → A: Publish Alpine's Firefox-branded binary, unmodified, under the Firefox name, with its origin recorded. The maintainer accepts responsibility for the trademark reading.
- Q: How quickly must a new Firefox security release reach HATOS users, now that Firefox is a separate package? → A: Within 14 days of Alpine publishing the update, by a documented manual procedure. No automation is required.
- Q: For the first increment, how must a user be able to install Firefox: from a graphical app store, or is a terminal command enough? → A: A terminal command is enough. After install, Firefox must appear in the desktop launcher and start from there. Graphical install from the app store follows later (#356) and is not part of this feature's delivery.
- Q: Where must the first increment pass before it counts as delivered: on the physical mini PC, or in the QEMU emulator? → A: On the physical mini PC, for every success criterion of the first increment, including audio, downloads and profile durability. The emulator is used for automated checks but does not stand in for the mini PC.

## User Scenarios & Testing *(mandatory)*

**Delivery increments**: Increment 1 is Stories 1, 2, 3 and 5 and is delivered on its own. Increment 2 is Story 4. Increment 1 does not wait for Increment 2.

### User Story 1 - Open Firefox and load a web page (Priority: P1)

A person signed in to the HATOS desktop on the x86-64 mini PC starts Firefox, sees a browser window, types a web address and reads the page.

**Why this priority**: Without this, nothing else in the feature has value. It is also the first point at which predictions from the research are replaced by observed behaviour.

**Independent Test**: Boot HATOS on the mini PC, sign in, start Firefox, load a public HTTPS page and a local test page, and confirm that the content is displayed and that scrolling and following a link work.

**Acceptance Scenarios**:

1. **Given** a signed-in HATOS desktop session with a working network connection, **When** the user starts Firefox, **Then** a Firefox window appears and accepts keyboard and pointer input.
2. **Given** an open Firefox window, **When** the user enters the address of a public HTTPS site, **Then** the page is displayed with readable text and images, and the connection is shown as secure.
3. **Given** a displayed page, **When** the user scrolls, follows a link and goes back, **Then** each action completes and the earlier page is shown again.
4. **Given** Firefox is running, **When** the user closes its last window, **Then** Firefox exits and the rest of the desktop keeps working.

---

### User Story 2 - A browser fault does not take down the system (Priority: P1)

A page or a browser defect makes Firefox, or one of its tabs, fail. The person loses at most that tab or that browser session. The desktop, other applications and unsaved work elsewhere are unaffected.

**Why this priority**: A browser handles untrusted and unpredictable content all day, so failures are normal events. The research found that today such a failure would freeze the whole machine. A browser that can halt the operating system is not usable and cannot be debugged. This story has the same priority as Story 1 because Story 1 cannot be delivered safely without it.

**Independent Test**: With another application open and holding unsaved text, force a Firefox tab to fail and then force the whole browser to fail. Confirm each time that the desktop and the other application keep running and the text is intact.

**Acceptance Scenarios**:

1. **Given** Firefox is running with several tabs, **When** one tab fails, **Then** only that tab shows a failure notice and the other tabs stay usable.
2. **Given** Firefox is running beside another open application, **When** the whole browser fails, **Then** Firefox closes, the desktop and the other application keep running, and Firefox can be started again.
3. **Given** a page that uses more memory than the browser may have, **When** the limit is reached, **Then** the page or the browser stops with a message, and the system stays responsive.
4. **Given** a browser failure has occurred, **When** a maintainer inspects the system log, **Then** the log names the failed process and the kind of failure.

---

### User Story 3 - Browse day to day (Priority: P2)

A person uses Firefox as their ordinary browser on HATOS: several tabs, modern sites, downloads and uploads, readable text in common languages, sound, and settings that are still there after a restart.

**Why this priority**: Story 1 proves that Firefox starts. This story makes it worth using. It is separate because each part can be delivered and tested on its own once the browser starts.

**Independent Test**: Run a fixed checklist of everyday tasks on the mini PC, restart the machine, and confirm that the profile is intact.

**Acceptance Scenarios**:

1. **Given** Firefox is running, **When** the user opens ten tabs on different sites and switches among them, **Then** every tab stays usable.
2. **Given** a page with a file download link, **When** the user downloads the file and chooses where to save it, **Then** the file appears in the chosen folder with the correct content.
3. **Given** a page with a file upload control, **When** the user picks a file from their home folder, **Then** the page receives that file.
4. **Given** pages in Latin and non-Latin scripts and pages with emoji, **When** they are displayed, **Then** the text shows the correct characters with no placeholder boxes.
5. **Given** a page that plays audio or video with sound, **When** the user starts playback, **Then** sound is heard from the machine's audio output.
6. **Given** the user has bookmarks, history and a changed setting, **When** they restart the machine and start Firefox, **Then** all three are still present.
7. **Given** Firefox is installed, **When** the user opens the desktop's application launcher, **Then** Firefox is listed there and starts from it.
8. **Given** a site that relies on interactive scripts, **When** the user interacts with it, **Then** it responds as it does in Firefox on a mainstream desktop system, apart from documented limits.

---

### User Story 4 - Build Firefox on HATOS (Priority: P3, Increment 2)

A developer working on a HATOS machine obtains the Firefox source, builds it on that machine with the documented steps, and runs the browser that the build produced.

**Why this priority**: This is the second half of the request ("build and run from HATOS") and the proof that HATOS can host a very large software build without help from another operating system. It comes last because it depends on everything a running Firefox needs, plus a full build toolchain and far more memory, storage and process capacity than running the browser does.

**Independent Test**: On a HATOS machine with the build prerequisites installed from HATOS, follow the documented steps from a clean source tree to a finished browser, start that browser, and load a page.

**Acceptance Scenarios**:

1. **Given** a HATOS machine that meets the documented hardware minimum, **When** the developer follows the documented steps from a clean source tree, **Then** the build finishes and produces a runnable Firefox without any step being done on another operating system.
2. **Given** a browser produced by that build, **When** the developer starts it, **Then** it passes the Story 1 acceptance scenarios.
3. **Given** a finished build, **When** the developer changes one source file and builds again, **Then** the rebuild finishes in a small fraction of the full build time.
4. **Given** a build step fails, **When** the developer reads the output, **Then** it identifies the failing step, and the system remains usable.
5. **Given** the build is running, **When** the developer uses the desktop for light tasks, **Then** the desktop stays responsive.

---

### User Story 5 - Install Firefox as an optional app, outside the base system (Priority: P2, Increment 1)

A person installs Firefox on a running HATOS system as an optional application. It is not part of the atomic base image. Installing, updating or removing it does not change the base, and updating the base does not remove it. A maintainer who builds the Firefox package twice gets the same result, and the package records where Firefox came from and under which licences it is shipped.

**Why this priority**: A browser that works once on one bench machine is not a product feature, and a large third-party application does not belong in a base image that is updated as one unit. This story is needed to ship, but it can follow a first working browser.

**Independent Test**: On a system with a read-only base, install Firefox, use it, update the base system, confirm Firefox and its profile are still there, then remove Firefox and confirm the base is unchanged. Separately, build the package twice and compare.

**Acceptance Scenarios**:

1. **Given** a HATOS system without Firefox, **When** the user installs Firefox with the system's application installer from a terminal, **Then** Firefox appears in the desktop launcher without a restart of the session, starts from there, and no file in the base image has changed.
2. **Given** Firefox is installed, **When** the base system is updated to a new release and restarted, **Then** Firefox and the user's profile are still present and Firefox starts.
3. **Given** Firefox is installed, **When** the user removes it, **Then** it no longer appears in the launcher, its files are gone, the base is unchanged, and the user's profile is kept unless the user asks to delete it.
4. **Given** a newer Firefox package, **When** the user updates and the new version fails to start, **Then** the user can return to the previous version.
5. **Given** one HATOS revision, **When** the Firefox package is built twice, **Then** both packages have the same Firefox version and the same contents.
6. **Given** a Firefox package, **When** a maintainer looks up its origin, **Then** the package and the documentation name the upstream project, the exact version, every HATOS change, and the licences.
7. **Given** a newer Firefox security release published by Alpine, **When** a maintainer follows the documented manual update procedure, **Then** a new package is produced and published within 14 days of Alpine's release, without a new base image, and the Story 1 and Story 2 checks pass on it.

---

### Edge Cases

- The network is down, or name lookup fails, when Firefox starts or while a page loads: Firefox shows its normal error page and stays usable.
- The system clock is wrong: secure sites show a certificate date error, not a hang or a failure.
- A site is reachable only over a network protocol HATOS does not support (for example IPv6-only): Firefox reports that the site cannot be reached.
- Firefox is started a second time while it is already running: a new window opens in the existing session, or a clear message is shown; the profile is not damaged.
- The machine loses power while Firefox is open: on the next start the profile opens, and session restore is offered.
- The disk fills during a download or during an on-device build: the operation fails with a message and existing data is intact.
- A user opens Firefox's diagnostics page: it shows that the content sandbox is not active, matching the documentation.
- A page asks for a feature HATOS does not provide yet (hardware video decoding, camera, microphone, protected media): the page is told the feature is unavailable; nothing fails.
- The desktop is at the limit of how many programs it can run when Firefox starts: Firefox fails to start with a message, and the desktop keeps working.
- The display runs at a non-integer scale or a very high resolution: the window is drawn correctly, if slowly.
- An on-device build is interrupted (power loss, user cancels): it can be resumed or restarted cleanly.

## Requirements *(mandatory)*

### Functional Requirements

**Running Firefox**

- **FR-001**: HATOS MUST be able to start Firefox, in its current extended-support release line, from a signed-in desktop session on the x86-64 mini PC, as a native client of the HATOS desktop with no compatibility display layer.
- **FR-002**: Firefox on HATOS MUST load and display pages over HTTPS, validate site certificates against a current set of trusted roots, and resolve names using the network settings HATOS received.
- **FR-003**: Firefox on HATOS MUST run JavaScript and WebAssembly content. If either runs in a reduced-speed mode, that MUST be a documented limitation, not a silent one.
- **FR-004**: Firefox on HATOS MUST support multiple tabs and windows, with page content isolated from the browser's own interface so that one page failing does not close the others.
- **FR-005**: Firefox MUST keep the user's profile (bookmarks, history, settings, saved sessions, cache) in the user's persistent home storage and MUST protect it from being opened by two browser instances at once.
- **FR-006**: Users MUST be able to save downloads to, and choose uploads from, their home storage through a file chooser.
- **FR-007**: Firefox MUST render text in the scripts covered by the fonts HATOS ships, and HATOS MUST ship fonts that cover Latin, common non-Latin scripts and emoji.
- **FR-008**: Firefox MUST play audio through the HATOS audio output. On the mini PC the outputs and their acceptance are set by FR-026b.
- **FR-009**: After installation, Firefox MUST appear in the desktop's application launcher with its name and icon and MUST start from there. It MUST also be startable from a terminal. After removal it MUST no longer appear.
- **FR-009a**: Installing, updating, rolling back and removing Firefox MUST be possible from a terminal with the system's application installer. Doing so from a graphical app store is out of scope for this feature and is tracked separately (#356).
- **FR-010**: Clipboard copy and paste MUST work between Firefox and other desktop applications.

**System behaviour under failure**

- **FR-011**: A failure inside any Firefox process (invalid memory access, illegal instruction, deliberate abort, stack exhaustion, memory exhaustion) MUST end at most that process. It MUST NOT halt, freeze or restart the operating system or other applications.
- **FR-012**: HATOS MUST record each such failure in the system log with the process identity and the kind of failure.
- **FR-013**: When Firefox asks for more memory, processes or open files than HATOS allows, HATOS MUST refuse the request in the way Firefox expects, so that Firefox can report the problem or degrade.
- **FR-014**: Requests from Firefox for system facilities that HATOS does not provide MUST fail in a defined way that is visible in a diagnostic log, so that gaps can be listed from a single run.

**Security**

- **FR-015**: The first delivery of this feature MAY run Firefox without its web-content sandbox. Firefox MUST detect that the sandbox is unavailable and start without it, with no manual workaround by the user. Making the sandbox work is follow-up work outside this feature.
- **FR-016**: The missing sandbox MUST be stated in the user documentation as a security limitation, with advice not to use this Firefox for sensitive accounts or untrusted sites until it is resolved. It MUST be visible in Firefox's own diagnostics and MUST be recorded as a `limitation` issue that links the follow-up work.
- **FR-017**: When Alpine Linux publishes a new security release of the packaged Firefox line, HATOS MUST publish an updated Firefox package within 14 days. Publication is independent of HATOS system releases. The update MUST follow a documented manual procedure that a maintainer can complete without a new base image; automation is not required.
- **FR-017a**: The installed Firefox version and the date of its package MUST be visible to the user, and the documentation MUST state that updates follow Alpine's releases, which can trail Mozilla's.
- **FR-018**: Work on this feature MUST be defensive only. It MUST NOT include exploit development or attack testing against the browser or the system.

**Building Firefox on HATOS** (Increment 2)

- **FR-019**: A developer MUST be able to build Firefox from source on a HATOS machine, start to finish, with every build tool running on HATOS.
- **FR-020**: Every build prerequisite MUST be obtainable on HATOS through a documented, repeatable method.
- **FR-021**: The on-device build MUST produce a browser that starts, loads a page and contains a failure as the prebuilt one does (the Story 1 and Story 2 checks). Re-running the everyday-use checklist on the self-built browser is not required for delivery.
- **FR-022**: The documentation MUST state the minimum memory, storage and time for an on-device build, measured on the mini PC.
- **FR-023**: A failed or interrupted on-device build MUST leave the system usable and MUST be restartable.

**Packaging, provenance and documentation**

- **FR-024**: Firefox MUST be delivered as an optional application that is installed outside the atomic base image. The base image MUST NOT contain Firefox, and installing, updating or removing Firefox MUST NOT change the base image.
- **FR-024a**: Firefox MUST bring every supporting file it needs that the base does not promise to provide, so that a base update cannot break it without the installer detecting the incompatibility.
- **FR-024b**: An installed Firefox and its user profile MUST survive a base system update. A Firefox update MUST be reversible to the previous installed version.
- **FR-024c**: The Firefox package build MUST be reproducible: the same HATOS revision MUST give the same package contents.
- **FR-025**: The published Firefox package MUST contain the Firefox-branded binary that Alpine Linux distributes, byte-for-byte unmodified, under the Firefox name. The package MUST record its origin: the distributor, the exact package version and its checksum. HATOS settings MUST be applied only through configuration files beside the binary, never by altering it.
- **FR-025a**: Any Firefox that HATOS builds itself or changes at the source or build-setting level (including the on-device build in Increment 2) MUST NOT use the Firefox name or branding. It MUST follow the project's rules for modified upstream code: a distinct HATOS name, a list of every change, and upstream licence and copyright notices.
- **FR-026**: Licences for Firefox and every supporting library shipped with it MUST be recorded in the package and in the project's licence records.
- **FR-026a**: Networking and persistent storage MUST work on the mini PC under the default HATOS kernel to the extent Firefox needs them, because delivery is measured there.
- **FR-026b**: Firefox sound MUST be audible on the mini PC through the front headphone jack (USB audio). *Amended 2026-12-18 (maintainer): HDMI audio is out of scope for Increment 1, because T019 measured no HDMI sink without a display driver; it is tracked in [#560](https://github.com/OpenHATOS/hatos/issues/560).* Original text, 2026-12-15: audible through both outputs, the front jack and HDMI, with the user able to tell which is in use and to choose.
- **FR-027**: The documentation MUST describe what was tested and where (emulator or mini PC), state every known limitation, and keep them apart from planned capabilities.
- **FR-028**: An automated check MUST start Firefox in the emulated HATOS desktop, load a local test page and confirm that it was displayed. A second automated check MUST confirm that a forced browser failure leaves the system running.

### Key Entities

- **Firefox build**: One specific Firefox, identified by upstream version, origin (prebuilt or built on HATOS), the HATOS changes applied, and a checksum.
- **Firefox package**: The installable unit that carries a Firefox build and its supporting file set, with a version, a checksum and a signature, kept outside the base image.
- **Supporting file set**: The libraries, fonts, certificates, settings and desktop entries Firefox needs at run time, each with a version and a licence.
- **Browser profile**: One user's bookmarks, history, settings, sessions and cache, stored in that user's home.
- **Failure record**: A log entry for a browser process failure: time, process, kind of failure.
- **Gap list**: The system facilities Firefox requested that HATOS did not provide in a given run; the measured replacement for the research predictions.
- **Limitation record**: A documented, issue-tracked statement of something Firefox on HATOS does not do yet.
- **Build environment**: The tools and resources needed to build Firefox on HATOS, with measured minimums.

## Success Criteria *(mandatory)*

### Measurable Outcomes

Every criterion is measured on the physical x86-64 mini PC running the default HATOS kernel. A pass in the emulator does not count towards delivery. Increment 1 is delivered when every criterion except SC-007 is met. Increment 2 is delivered when SC-007 is met and the self-built browser also meets SC-001 and SC-002.

- **SC-001**: On the mini PC, a user goes from selecting Firefox in the launcher to reading a loaded public web page in under 60 seconds on a first start and under 20 seconds on later starts.
- **SC-002**: In 20 of 20 forced browser failures (10 single-tab, 10 whole-browser), the desktop and one other open application keep running with no data loss outside Firefox.
- **SC-003**: A user completes a fixed 15-task everyday checklist (search, read an article, sign in to a site, watch a short video with sound, download a file, upload a file, bookmark a page, restore a session, and so on) with at least 13 tasks succeeding and every failed task matching a documented limitation. The tasks for sound output, downloading a file and restoring a session MUST be among those that succeed, and sound MUST be heard from the front jack and from HDMI.
- **SC-004**: A two-hour browsing session with up to ten tabs open completes with no system halt, and at the end of the session the desktop still answers a click in another application within 5 seconds.
- **SC-005**: Scrolling a text-heavy page stays readable, with visible updates at least ten times per second on the mini PC; the measured figure is recorded as a baseline.
- **SC-006**: Bookmarks, history and settings survive 10 of 10 restarts, including 3 after an unclean power-off.
- **SC-007**: A developer builds Firefox on the mini PC from a clean source tree to a browser that loads a page, using only the documented steps, in under 24 hours of unattended time. The measured time, peak memory and storage are published.
- **SC-008**: Two package builds from one HATOS revision are identical, and in 5 of 5 trials Firefox and its profile are intact after a base system update, with the base image unchanged by installing and removing Firefox.
- **SC-009**: Every limitation found during validation has a tracking issue and a line in the user documentation before the feature is called delivered; no undocumented limitation is found in a final review.
- **SC-010**: For every Firefox security update that Alpine publishes during the validation period, the updated HATOS package is published within 14 days, and a maintainer completes the documented update procedure in under two hours.

## Assumptions

- **Firefox is installed outside the atomic base image** (maintainer, 2026-12-15). It is an optional application, not part of the system release. By the same reasoning the tools for building Firefox on HATOS are also kept out of the base image; the maintainer stated this for Firefox only, so the extension to the build tools is an inference.
- **"Build and run from HATOS" is read literally**: Firefox is both compiled and run on a machine running HATOS. The request is met in two increments: a prebuilt Firefox that installs and runs (Increment 1), then building Firefox on HATOS (Increment 2). The request as a whole is complete only after Increment 2.
- **Target is the x86-64 mini PC with the default Rust kernel and the COSMIC desktop payload.** The Raspberry Pi 3 B (1 GiB of memory) and the custom compositor session are out of scope. The Linux-kernel fallback is not a deliverable, but it may be used as a control when a fault is being diagnosed.
- **The extended-support release line is the target**, because it changes least often. At the time of writing that is Firefox ESR 153.
- **Delivery is measured on the mini PC** (maintainer, 2026-12-15). Hardware support that Firefox relies on there, including sound output (#390), networking and a persistent data volume, is therefore a dependency of Increment 1, not a follow-up. The emulator remains the place for automated regression checks (FR-028).
- **Rendering is by the CPU.** HATOS has no graphics driver for the mini PC, so smooth full-screen video is not expected and is not a success criterion.
- **Features with no HATOS support are documented limitations, not requirements**: hardware video decoding, camera and microphone capture, protected-media playback, printing, IPv6, and accessibility-tool integration.
- **The research is treated as prediction.** The first working run will produce a measured gap list, and that list replaces the research where they differ. Requirements here are written so they stay valid either way.
- **Dependencies on existing work.** This feature depends on capabilities already tracked: a larger per-process address space (#408), shared file mappings and a page cache (#409), missing file and timestamp operations (#410), name-resolver and certificate setup in the payload (#411), on-device Rust toolchain (#412), a reproducible desktop payload (#433), the optional-application installer (Hat Rack). The graphical app store integration (#356) is not a dependency; this feature itself delivers the launcher entry for the installed Firefox, application-launcher reliability (#351, #434), audio output on the mini PC (#390), and delivery of process faults as signals (#139 and #140 describe this for AArch64; x86-64 has no issue yet). The content sandbox is out of scope for this feature (decided 2026-12-15); it is follow-up work that depends on #326, #324 and #104.
- **Linux compatibility takes priority over minimal C and C++ in this feature** (maintainer, 2026-12-15). HATOS holds both intentions and they compete here. The aim is that stock Linux Firefox and its stock build tools work on HATOS unchanged. Reducing the C and C++ they bring is a future, separate effort.
- **The on-device build needs a C and C++ toolchain on HATOS**, which no current issue covers. Under the assumption above it is the stock Linux toolchain; the plan decides how it is delivered.
- **Significant design decisions made while planning this feature will be recorded as ADRs** and linked from the plan, as the constitution requires.
- **Naming and branding** (maintainer, 2026-12-15). HATOS publishes Alpine's unmodified, Firefox-branded binary under the Firefox name, and the maintainer accepts responsibility for that reading of Mozilla's trademark terms. Builds that HATOS makes or modifies are unbranded and carry a HATOS name.

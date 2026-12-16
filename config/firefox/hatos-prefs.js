// HATOS defaults for the Firefox package (specs/001-firefox-on-hatos, task T058, research R7).
//
// Shipped as browser/defaults/preferences/hatos.js in the Firefox application directory, beside
// the distribution's vendor.js. The build copies this file there (scripts/build-firefox-package.sh).
// Firefox reads it at start; a user's own about:config value still wins over a default.
//
// Each name was checked against the Firefox binary in the package (ESR 153.8.0): the name is a
// string in libxul.so. The launcher also sets MOZ_CRASHREPORTER_DISABLE=1 for every start
// (config/firefox/launcher.rs), so no crash report is sent from the package.
//
// Remove a default when the gap it works around closes. The reason says which gap.

// Software rendering only. Buffer sharing with the GPU needs a GPU driver HATOS does not have
// yet. Limitation: no hardware acceleration (docs/firefox.md, Limits).
pref("widget.dmabuf.enabled", false);

// No hardware video decoder on HATOS. Video decodes in software (docs/firefox.md, Limits).
pref("media.hardware-video-decoding.enabled", false);

// File open and save go through the desktop portal, so uploads and downloads use the session's
// file chooser (FR-006, task T081).
pref("widget.use-xdg-desktop-portal.file-picker", 1);

// WebAssembly does not reserve the large sparse memory range until the per-process address
// space is in place (kernel contract K3, issue #408). Until then it uses the smaller reservation.
pref("javascript.options.wasm_disable_huge_memory", true);

// HTTP/3 needs sendmmsg and recvmmsg, which HATOS does not provide yet (research R7).
// HTTP/1.1 and HTTP/2 remain available.
pref("network.http.http3.enable", false);

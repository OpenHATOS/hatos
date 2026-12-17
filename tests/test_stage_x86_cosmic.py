"""Check the COSMIC image manifest with a minimal Alpine payload."""
import importlib.util
from io import StringIO
from itertools import product
from pathlib import Path
from shutil import copytree
import sys
import tempfile
import tomllib
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "stage_x86_cosmic", ROOT / "scripts/stage-x86-cosmic.py",
)
STAGER = importlib.util.module_from_spec(SPEC)
with patch.object(sys, "path", [str(ROOT / "scripts"), *sys.path]):
    SPEC.loader.exec_module(STAGER)


class CosmicManifestTests(unittest.TestCase):
    def test_desktop_resources_and_optional_components(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            config = root / "config/cosmic-vm"
            copytree(ROOT / "config/cosmic-vm", config)
            license_file = root / "config/licenses/hatos-cosmic-store.txt"
            license_file.parent.mkdir()
            license_file.touch()
            (license_file.parent / "hatos-cosmic-notifications.txt").touch()
            store_binary = root / "hatos-cosmic-store-probe"
            store_binary.touch()
            stage = root / "build/x86-cosmic/stage.test"
            stage.mkdir(mode=0o700, parents=True)
            base = root / "build/x86-linux/stage/guest.list"
            base.parent.mkdir(parents=True)
            base.write_text(
                "file /bin/hatos-net /fixture/net 755 0 0\n"
                "file /etc/hatos/units/network.service /fixture/network.service 644 0 0\n"
                "file /bin/hatos-obsd /fixture/obsd 755 0 0\n"
                "file /etc/hatos/units/obsd.service /fixture/obsd.service 644 0 0\n"
            )
            for obj in ("Scrt1.o", "crti.o", "crtn.o"):
                (stage / obj).touch()
            (stage / "init").touch()
            (stage / "verify-editor").touch()
            (stage / "session-service").touch()
            alpine = root / "alpine"
            for line in (config / "alpine-files.list").read_text().splitlines():
                if line and not line.startswith("#"):
                    _, relative, _ = line.split()
                    path = alpine / relative
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.touch()
            (alpine / "usr/bin/cosmic-panel-button").symlink_to("/usr/bin/cosmic-applets")
            (alpine / "usr/bin/cosmic-applet-status-area").symlink_to("/usr/bin/cosmic-applets")
            files = {
                "etc/ssl/certs/ca-certificates.crt": "fixture bundle",
                "usr/share/cosmic/theme/v1/name": "example",
                "usr/share/cosmic/com.system76.CosmicSettings.Shortcuts/v1/system_actions":
                    '(LockScreen: "loginctl lock-session",)',
                "usr/sbin/unix_chkpwd": "test password verifier",

                "usr/bin/hatos-cosmic-notifications": "adapted daemon",
                "usr/libexec/hatos-cosmic-notifications-launcher": "launcher",
                "usr/share/X11/locale/compose.dir": "en_US.UTF-8/Compose en_US.UTF-8\n",
                "usr/share/X11/locale/en_US.UTF-8/Compose": "# fixture compose rules\n",
                "usr/share/icons/hicolor/index.theme": "[Icon Theme]\n",
                "usr/share/icons/example/index.theme": "[Icon Theme]\n",
                "usr/share/applications/com.system76.CosmicSettings.desktop":
                    "[Desktop Entry]\nExec=cosmic-settings display\n",
                "usr/share/applications/com.system76.CosmicFiles.desktop":
                    "[Desktop Entry]\nExec=cosmic-files %U\n",
                "usr/share/applications/com.system76.CosmicPlayer.desktop":
                    "[Desktop Entry]\nExec=cosmic-player %U\n",
                "usr/share/applications/com.system76.CosmicTerm.desktop":
                    "[Desktop Entry]\nExec=cosmic-term\n",
                "usr/share/applications/com.system76.CosmicMissing.desktop":
                    "[Desktop Entry]\nExec=cosmic-missing\n",
                "usr/lib/pop-launcher/plugins/desktop_entries/plugin.ron": "example",
                "usr/share/dbus-1/system.conf": "<user>messagebus</user>",
            }
            for relative, contents in files.items():
                path = alpine / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(contents)

            background = "usr/share/cosmic/com.system76.CosmicBackground/v1/all"
            wallpaper = "usr/share/backgrounds/cosmic/orion_nebula_nasa_heic0601a.jpg"
            default = alpine / background
            default.parent.mkdir(parents=True)
            default.write_text(f'(source: Path("/{wallpaper}"))')
            for proof, store, profile in product(
                (False, True), (False, True), (None, "--persistent-data", "--installed"),
            ):
                with self.subTest(proof=proof, store=store, profile=profile):
                    if proof:
                        (alpine / wallpaper).parent.mkdir(parents=True, exist_ok=True)
                        (alpine / wallpaper).touch()
                    args = ["stage-x86-cosmic.py", str(alpine), str(stage)]
                    if profile:
                        args.append(profile)
                    if proof:
                        args.append("--editor-proof")
                    if store:
                        args.extend(("--store-binary", str(store_binary)))
                    with (
                        patch.object(STAGER, "ROOT", root),
                        patch("sys.argv", args),
                        patch("sys.stdin", StringIO("test fixture password\n")),
                    ):
                        STAGER.main()
                    entries = {
                        line.split()[1] for line in (stage / "guest.list").read_text().splitlines()
                    }
                    self.assertIn("/usr/share/cosmic/theme/v1/name", entries)
                    manifest = (stage / "guest.list").read_text()
                    self.assertIn('"obsd.service"', (config / "cosmic-probe.target").read_text())
                    self.check_toolchain(manifest, entries, profile)
                    self.assertIn("/usr/bin/hatos-cosmic-session-service", entries)
                    self.assertIn("/etc/pam.d/cosmic-greeter", entries)
                    self.assertIn(f"file /etc/shadow {stage}/shadow 640 0 42", manifest)
                    self.assertIn(f"file /usr/sbin/unix_chkpwd {alpine}/usr/sbin/unix_chkpwd 2755 0 42", manifest)
                    self.assertIn('/bin/sh /usr/bin/hatos-cosmic-lock', (stage / "system_actions").read_text())

                    source = default if proof else config / "background.ron"
                    self.assertIn(f"file /{background} {source}", (stage / "guest.list").read_text())
                    self.assertEqual(f"/{wallpaper}" in entries, proof)
                    self.assertIn("/usr/share/icons/example/index.theme", entries)
                    self.assertIn("/usr/share/icons/hicolor/index.theme", entries)
                    self.assertIn("/usr/share/X11/locale/compose.dir", entries)
                    self.assertIn("/usr/share/X11/locale/en_US.UTF-8/Compose", entries)
                    self.assertIn("/usr/bin/pop-launcher", entries)
                    self.assertIn("/usr/lib/pop-launcher/plugins/desktop_entries/plugin.ron", entries)
                    self.assertIn("/usr/bin/cosmic-panel-button", entries)
                    self.assertIn("/usr/bin/cosmic-files-applet", entries)
                    self.assertIn("/usr/bin/cosmic-files", entries)
                    self.assertIn("/usr/bin/git", entries)
                    self.assertIn("/usr/bin/notify-send", entries)
                    self.assertIn("/usr/bin/hatos-cosmic-notifications", entries)
                    self.assertIn("/usr/share/licenses/hatos-cosmic-notifications/LICENSE", entries)
                    self.assertIn(
                        f"file /usr/bin/cosmic-notifications {alpine}/usr/libexec/"
                        "hatos-cosmic-notifications-launcher",
                        (stage / "guest.list").read_text(),
                    )
                    self.assertIn("/usr/lib/libnotify.so.4", entries)
                    self.assertIn("/usr/bin/cosmic-term", entries)
                    self.assertIn("/usr/bin/cosmic-player", entries)
                    self.assertIn("/usr/bin/hatos-cosmic-player", entries)
                    player_entry = stage / "com.system76.CosmicPlayer.desktop"
                    self.assertIn(
                        "Exec=/bin/sh /usr/bin/hatos-cosmic-player %U\n",
                        player_entry.read_text(),
                    )
                    for component in (
                        "/usr/share/mime/globs2",
                        "/usr/share/mime/magic",
                        "/usr/share/mime/mime.cache",
                        "/usr/share/applications/cosmic-mimeapps.list",
                        "/usr/libexec/xdg-desktop-portal",
                        "/usr/libexec/xdg-desktop-portal-cosmic",
                        "/usr/libexec/xdg-permission-store",
                        "/usr/libexec/xdg-document-portal",
                        "/usr/share/xdg-desktop-portal/cosmic-portals.conf",
                        "/usr/share/xdg-desktop-portal/portals/cosmic.portal",
                        "/usr/share/dbus-1/services/org.freedesktop.portal.Desktop.service",
                        "/usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.cosmic.service",
                    ):
                        self.assertIn(component, entries)
                    self.assertIn("/usr/libexec/gstreamer-1.0/gst-plugin-scanner", entries)
                    for plugin in ("audiofx", "deinterlace", "matroska", "pango", "subparse", "vpx"):
                        self.assertIn(f"/usr/lib/gstreamer-1.0/libgst{plugin}.so", entries)
                    for application in ("CosmicFiles", "CosmicPlayer", "CosmicTerm"):
                        self.assertIn(
                            f"/usr/share/applications/com.system76.{application}.desktop", entries,
                        )
                    self.assertIn("/usr/bin/cosmic-applet-status-area", entries)
                    self.assertIn(
                        "/usr/share/dbus-1/services/com.system76.CosmicStatusNotifierWatcher.service",
                        entries,
                    )
                    self.assertIn("/usr/share/applications/com.system76.CosmicSettings.desktop", entries)
                    self.assertNotIn("/usr/share/applications/com.system76.CosmicMissing.desktop", entries)
                    self.assertEqual("/usr/bin/hatos-verify-cosmic-editor" in entries, proof)
                    for entry in (
                        "/usr/bin/hatos-cosmic-store-probe",
                        "/usr/share/applications/org.hatos.CosmicStore.desktop",
                        "/usr/share/licenses/hatos-cosmic-store-probe/LICENSE",
                    ):
                        self.assertEqual(entry in entries, store)

    def test_event_drainer_check(self):
        with tempfile.TemporaryDirectory() as work:
            target = Path(work) / "cosmic-probe.target"
            target.write_text('requires = ["cosmic-probe.service", "obsd.service"]\n')
            entries = {
                "/bin/hatos-obsd": "file /bin/hatos-obsd /x 755 0 0",
                "/etc/hatos/units/obsd.service": "file /etc/hatos/units/obsd.service /x 644 0 0",
                "/etc/hatos/units/cosmic-probe.target":
                    f"file /etc/hatos/units/cosmic-probe.target {target} 644 0 0",
            }
            STAGER.check_event_drainer(entries)
            target.write_text('requires = ["cosmic-probe.service"]\n')
            with self.assertRaisesRegex(ValueError, "does not require obsd"):
                STAGER.check_event_drainer(entries)
            del entries["/bin/hatos-obsd"]
            with self.assertRaisesRegex(ValueError, "lacks /bin/hatos-obsd"):
                STAGER.check_event_drainer(entries)

    def check_toolchain(self, manifest, entries, profile):
        for path in (
            "/.cargo/config.toml", "/etc/ssl/certs/ca-certificates.crt",
            "/usr/lib/Scrt1.o", "/usr/lib/crti.o", "/usr/lib/crtn.o",
            "/usr/lib/libc.so", "/usr/lib/libgcc_s.so",
        ):
            self.assertEqual(path in entries, bool(profile), path)
        if profile:
            self.assertIn("slink /usr/lib/libc.so ../../lib/ld-musl-x86_64.so.1 ", manifest)
            self.assertIn("slink /usr/lib/libgcc_s.so libgcc_s.so.1 ", manifest)
            self.assertIn("slink /etc/resolv.conf ../run/hatos/resolv.conf ", manifest)

    def test_musl_config(self):
        config = tomllib.loads((ROOT / "config/cosmic-vm/cargo-config.toml").read_text())
        target = "x86_64-unknown-linux-musl"
        self.assertEqual(config["target"][target], {"linker": "rust-lld"})
        args = config["alias"]["musl-dynamic"]
        self.assertEqual(args[:4], ["rustc", "--target", target, "--"])
        self.assertIn("-Ctarget-feature=-crt-static", args)
        self.assertIn("-Clink-arg=--dynamic-linker=/lib/ld-musl-x86_64.so.1", args)

import importlib.util
import io
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
sys.path.insert(0, str(SCRIPTS))
import hatos_launch


def load_script(name):
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class SdLaunchTests(unittest.TestCase):
    def test_launch_refuses_a_different_sd_generation(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            directory = root / "rust-kernel"
            directory.mkdir()
            token = "1" * 32
            (directory / "generation").write_text(token + "\n")
            card = root / "card.img"
            with patch.object(hatos_launch, "BUILD", root):
                with patch.object(hatos_launch.subprocess, "check_output",
                                  return_value=f"generation={token}\n") as probe:
                    self.assertEqual(hatos_launch.checked_generation("rust", card), token)
                    self.assertEqual(probe.call_args.args[0][-4:], ("probe", "--image", str(card), "--p1-only"))
                with patch.object(hatos_launch.subprocess, "check_output",
                                  return_value="generation=" + "2" * 32 + "\n"):
                    with self.assertRaisesRegex(RuntimeError, "Run just sd-image-rust"):
                        hatos_launch.checked_generation("rust", card)

    def test_nested_build_uses_the_same_checkout_lock(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(hatos_launch, "BUILD", Path(tmp)):
            with patch.dict(os.environ):
                os.environ.pop(hatos_launch.LOCK_VAR, None)
                with hatos_launch.build_lock(True) as fd:
                    os.environ[hatos_launch.LOCK_VAR] = str(fd)
                    with hatos_launch.build_lock(True) as nested:
                        self.assertEqual(nested, fd)
                    with patch.object(hatos_launch, "BUILD", Path(tmp) / "other"):
                        with self.assertRaises((OSError, ValueError)):
                            with hatos_launch.build_lock(True):
                                self.fail("accepted a lock descriptor from a different checkout")

    def test_qemu_boots_the_card_with_its_generation(self):
        command = hatos_launch.qemu_command("rust", Path("/a,b.img"), "id", 7123, True, None)
        self.assertEqual(command[command.index("-drive") + 1], "if=sd,format=raw,file=/a,,b.img")
        self.assertIn("hatos.root=LABEL=hatos-root", command[command.index("-append") + 1])
        self.assertIn("hatos.generation=id", command[command.index("-append") + 1])
        self.assertIn("console=tty1", command[command.index("-append") + 1].split())
        self.assertEqual(command[command.index("-serial") + 1], "vc")
        self.assertNotIn("-initrd", command)

    def test_qemu_direct_otel_selects_receiver_without_gateway_credentials(self):
        receiver = "https://receiver.example.test/otlp"
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {
            "XDG_CONFIG_HOME": tmp, "HATOS_OTEL": "on", "HATOS_OTEL_ENDPOINT": receiver,
        }):
            command = hatos_launch.qemu_command("rust", Path("/card.img"), "id", 7123, False, None)
        boot_args = command[command.index("-append") + 1].split()
        self.assertIn("console=ttyAMA0,115200", boot_args)
        self.assertEqual([arg for arg in boot_args if arg.startswith("hatos.otel=")],
                         [f"hatos.otel={receiver}"])
        self.assertTrue(any(arg.startswith("hatos.clock_unix=") for arg in boot_args))

    def test_checkpoint_deferral_is_only_added_to_headless_rust_fixtures(self):
        from hatos_launch import BUILD, qemu_command

        fixture = BUILD / "fixtures/test-defer/card.img"
        pidfile = fixture.with_suffix(".pid")
        cmd = qemu_command("rust", fixture, "a" * 32, 2222, False, pidfile,
                           defer_checkpoint=True)
        self.assertIn("hatos.disposable_vm=1 hatos.ext4.defer_checkpoint=1", cmd[cmd.index("-append") + 1])
        for kernel, image, graphical in [
            ("linux", fixture, False), ("rust", BUILD / "hatos-sd.img", False),
            ("rust", fixture, True),
        ]:
            with self.assertRaisesRegex(ValueError, "headless Rust QEMU fixture"):
                qemu_command(kernel, image, "a" * 32, 2222, graphical, pidfile,
                             defer_checkpoint=True)

    def test_qmp_query_skips_events(self):
        replies = io.BytesIO(b'{"event":"RESET"}\n{"return":{"running":true}}\n')

        class Monitor:
            def write(self, _):
                pass

            def readline(self):
                return replies.readline()

        self.assertEqual(hatos_launch.qmp_request(Monitor(), "query-status"), {"running": True})

    def test_gui_stop_reads_the_old_vm_ssh_port(self):
        gui = load_script("restart-gui")
        old_vm = [b"qemu-system-aarch64", b"-netdev", b"user,id=net0,hostfwd=tcp:127.0.0.1:3317-10.0.2.15:22"]
        self.assertEqual(gui.forwarded_ssh_port(old_vm), 3317)
        self.assertIsNone(gui.forwarded_ssh_port([b"qemu-system-aarch64"]))

    def test_pi_sd_variant_does_not_override_the_embedded_archive(self):
        pi = load_script("install-pi3-sd")
        with tempfile.TemporaryDirectory() as tmp, patch.object(pi, "ROOT", Path(tmp)):
            rust = Path(tmp) / "build/rust-kernel"
            rust.mkdir(parents=True)
            for name in ("Image", "uartboot.img", "hatos-boot.img", "Image-slim", "initramfs.cpio"):
                (rust / name).write_text(name)
            for variant, kernel in (
                ("sdroot", "Image"),
                ("uartboot", "uartboot.img"),
                ("hatos-boot", "hatos-boot.img"),
            ):
                boot = Path(tmp) / variant
                token = "1" * 32 if variant != "hatos-boot" else None
                pi.stage_sd_boot(boot, variant=variant, generation=token)
                self.assertEqual((boot / "kernel8.img").read_text(), kernel)
                self.assertNotIn("initramfs", (boot / "config.txt").read_text())
                cmdline = (boot / "cmdline.txt").read_text()
                self.assertEqual("hatos.root=LABEL=hatos-root" in cmdline, variant == "sdroot")
                if variant == "sdroot":
                    self.assertIn(f"hatos.generation={token}", cmdline)
                else:
                    self.assertNotIn("hatos.generation=", cmdline)
            boot = Path(tmp) / "standalone"
            pi.stage_sd_boot(boot)
            self.assertIn("initramfs initramfs.cpio followkernel", (boot / "config.txt").read_text())


class PiLayoutTests(unittest.TestCase):
    def test_layout_defaults_to_single_and_rejects_unknown_names(self):
        with patch.dict(os.environ):
            os.environ.pop("HATOS_PI_LAYOUT", None)
            self.assertEqual(hatos_launch.pi_layout(), "single")
            os.environ["HATOS_PI_LAYOUT"] = "ab1"
            self.assertEqual(hatos_launch.pi_layout(), "ab1")
            os.environ["HATOS_PI_LAYOUT"] = "ab2"
            with self.assertRaisesRegex(ValueError, "single or ab1"):
                hatos_launch.pi_layout()

    def test_update_key_comes_from_the_override_or_the_default_path(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(hatos_launch, "BUILD", Path(tmp)):
            with patch.dict(os.environ):
                os.environ.pop("HATOS_UPDATE_KEY", None)
                self.assertIsNone(hatos_launch.update_key())
                default = Path(tmp) / "update-keys/update.pub"
                default.parent.mkdir()
                default.write_text("key")
                self.assertEqual(hatos_launch.update_key(), default)
                chosen = Path(tmp) / "other.pub"
                chosen.write_text("key")
                os.environ["HATOS_UPDATE_KEY"] = str(chosen)
                self.assertEqual(hatos_launch.update_key(), chosen)
                os.environ["HATOS_UPDATE_KEY"] = str(Path(tmp) / "missing.pub")
                with self.assertRaises(FileNotFoundError):
                    hatos_launch.update_key()

    def build_ab1(self, tmp, extra_env):
        """Run build_image for a Pi ab1 card with every external command recorded."""
        root = Path(tmp)
        firmware = root / "firmware"
        for name in hatos_launch.PI_FIRMWARE:
            (firmware / name).parent.mkdir(parents=True, exist_ok=True)
            (firmware / name).write_text(name)
        kernel = root / "rust-kernel"
        kernel.mkdir()
        (kernel / "generation").write_text("1" * 32 + "\n")
        env = {"HATOS_PI_BOOT_DIR": str(firmware), "HATOS_PI_LAYOUT": "ab1", **extra_env}
        commands = []
        with patch.dict(os.environ, env), patch.object(hatos_launch, "BUILD", root), \
                patch.object(hatos_launch, "run_build", lambda command, fd, env=None: commands.append(command)):
            os.environ.pop("HATOS_UPDATE_KEY", None) if "HATOS_UPDATE_KEY" not in extra_env else None
            hatos_launch.build_image("rust", root / "card.img", 3, pi=True)
        return commands

    def test_ab1_image_uses_hatos_boot_and_the_slot_kernel(self):
        with tempfile.TemporaryDirectory() as tmp:
            key = Path(tmp) / "trusted.pub"
            key.write_text("key")
            commands = self.build_ab1(tmp, {"HATOS_UPDATE_KEY": str(key)})
        self.assertIn(("just", "build-boot"), commands)
        stage = next(c for c in commands if "scripts/install-pi3-sd.py" in c)
        self.assertEqual(stage[stage.index("--variant") + 1], "hatos-boot")
        build = next(c for c in commands if "build" in c and "--image" in c)
        self.assertEqual(build[build.index("--layout") + 1], "ab1")
        self.assertTrue(build[build.index("--slot-kernel") + 1].endswith("rust-kernel/Image"))
        self.assertEqual(build[build.index("--update-key") + 1], str(key))
        boot = [build[i + 1].split("=")[0] for i, word in enumerate(build) if word == "--boot"]
        self.assertIn("kernel8.img", boot)
        self.assertIn("config.txt", boot)
        self.assertIn("generation", boot)
        self.assertNotIn("cmdline.txt", boot)
        self.assertNotIn("Image", boot)

    def test_ab1_refuses_the_uartboot_chainloader(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaisesRegex(ValueError, "HATOS_PI_KERNEL8"):
                self.build_ab1(tmp, {"HATOS_PI_KERNEL8": "uartboot"})

    def test_single_layout_keeps_its_boot_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            commands = self.build_ab1(tmp, {"HATOS_PI_LAYOUT": "single"})
        build = next(c for c in commands if "build" in c and "--image" in c)
        self.assertNotIn("--layout", build)
        self.assertIn("cmdline.txt", " ".join(build))
        self.assertNotIn(("just", "build-boot"), commands)


if __name__ == "__main__":
    unittest.main()

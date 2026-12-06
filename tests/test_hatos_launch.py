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
        self.assertEqual(command[command.index("-serial") + 1], "vc")
        self.assertNotIn("-initrd", command)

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


if __name__ == "__main__":
    unittest.main()

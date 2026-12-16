"""The COSMIC data VM can opt into a user-mode NIC without port forwards."""
import importlib.util
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location(
    "desktop", ROOT / "scripts/hatos-x86-rust-desktop.py",
)
DESKTOP = importlib.util.module_from_spec(SPEC)
with patch.object(sys, "path", [str(ROOT / "scripts"), *sys.path]):
    SPEC.loader.exec_module(DESKTOP)


class CosmicNetworkTests(unittest.TestCase):
    def test_user_network_is_opt_in(self):
        for enabled in (False, True):
            with self.subTest(enabled=enabled), tempfile.TemporaryDirectory() as work:
                scratch = Path(work)
                kernel = scratch / "boot.efi"
                kernel.touch()
                with (
                    patch.object(DESKTOP, "firmware_images", return_value=(kernel, kernel)),
                    patch.object(DESKTOP.subprocess, "run"),
                    patch.object(DESKTOP.subprocess, "Popen") as launch,
                ):
                    DESKTOP.boot(scratch, scratch, False, kernel=kernel, cosmic=True,
                                 data_disk=scratch / "data.ext4", network=enabled)
                argv = launch.call_args.args[0]
                if enabled:
                    self.assertIn("user,id=net0", argv)
                    self.assertIn("virtio-net-pci,disable-legacy=on,netdev=net0", argv)
                    self.assertNotIn("-nic", argv)
                else:
                    self.assertEqual(argv[argv.index("-nic") + 1], "none")
                    self.assertNotIn("-netdev", argv)

    def test_requires_cosmic_data_guest(self):
        for args in ([], ["--cosmic"], ["--data-disk", "data.ext4"]):
            with (
                self.subTest(args=args),
                patch.object(sys, "argv", ["desktop", "--network", *args]),
                patch.object(sys, "stderr"),
                self.assertRaises(SystemExit) as error,
            ):
                DESKTOP.main()
            self.assertEqual(error.exception.code, 2)

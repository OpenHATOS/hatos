import os
from pathlib import Path
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "scripts/check-mmc-driver.sh"


class CheckMmcDriver(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        root = Path(self.tmp.name)
        self.sysfs = root / "sys"
        self.dt = root / "devicetree"
        self.alias = "/soc/mmc@7e202000"
        self.controller = self.sysfs / "devices/platform/soc/3f202000.mmc"
        card = self.controller / "mmc_host/mmc0/mmc0:7048"
        card.mkdir(parents=True)
        block = self.sysfs / "block/mmcblk0"
        block.mkdir(parents=True)
        (block / "device").symlink_to(card)
        (block / "removable").write_text("0\n")
        (card / "subsystem").symlink_to(self.sysfs / "bus/mmc")
        (card / "driver").symlink_to(self.sysfs / "bus/mmc/drivers/mmcblk")
        (self.controller / "subsystem").symlink_to(self.sysfs / "bus/platform")
        (self.controller / "driver").symlink_to(self.sysfs / "bus/platform/drivers/sdhost-bcm2835")
        node = self.dt / self.alias.lstrip("/")
        node.mkdir(parents=True)
        (self.controller / "of_node").symlink_to(node)
        (self.dt / "aliases").mkdir()
        (self.dt / "aliases/mmc0").write_bytes(self.alias.encode() + b"\0")

    def run_checker(self):
        env = {**os.environ, "SYSFS": str(self.sysfs), "DT": str(self.dt)}
        return subprocess.run(["bash", SCRIPT], env=env, capture_output=True, text=True)

    def test_card_driver_is_skipped(self):
        result = self.run_checker()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"driver sdhost-bcm2835 of_node {self.alias} mmc0 {self.alias}", result.stdout)
        self.assertIn("removable 0", result.stdout)

    def test_alias_mismatch_fails(self):
        (self.dt / "aliases/mmc0").write_bytes(b"/soc/mmc@7e300000\0")
        result = self.run_checker()
        self.assertEqual(result.returncode, 1)
        self.assertIn("disagrees with mmc0 alias", result.stderr)

    def test_no_platform_controller_fails(self):
        (self.controller / "subsystem").unlink()
        result = self.run_checker()
        self.assertEqual(result.returncode, 1)
        self.assertIn("no platform controller", result.stderr)

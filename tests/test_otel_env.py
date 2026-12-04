"""scripts/otel-env.sh prints the kernel arguments that enable telemetry."""

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "otel-env.sh"
DEFAULT_UART = "/dev/serial/by-id/usb-HATOS_XIAO_RP2040_UART_Bridge_HATOS-UART0-if00"


def run(*args: str, installed: bool = True, **env: str) -> subprocess.CompletedProcess[str]:
    with tempfile.TemporaryDirectory() as home:
        if installed:
            credentials = Path(home, ".config", "hatos-openobserve")
            credentials.mkdir(parents=True)
            (credentials / "credentials.env").write_text("ZO_ROOT_USER_EMAIL=a\nZO_ROOT_USER_PASSWORD=b\n")
        clean = {k: v for k, v in os.environ.items() if not k.startswith(("HATOS_", "XDG_"))}
        clean.update(HOME=home, **env)
        return subprocess.run(["bash", str(SCRIPT), *args], env=clean, capture_output=True, text=True, check=False)


class OtelEnv(unittest.TestCase):
    def test_prints_nothing_without_credentials(self) -> None:
        result = run("pi3", DEFAULT_UART, installed=False)
        self.assertEqual((result.returncode, result.stdout), (0, ""))

    def test_prints_nothing_when_disabled(self) -> None:
        result = run("pi3", DEFAULT_UART, HATOS_OTEL="off")
        self.assertEqual((result.returncode, result.stdout), (0, ""))

    def test_pi3_names_the_instance_after_the_uart_bridge(self) -> None:
        out = run("pi3", DEFAULT_UART).stdout
        for part in ("hatos.otel=192.168.1.199:4318", "hatos.board=pi3", "hatos.instance=pi3-uart0", "hatos.kernel=rust"):
            self.assertIn(part, out.split())
        self.assertRegex(out, r"hatos\.clock_unix=\d{10}\b")

    def test_qemu_names_the_instance_after_the_ssh_port(self) -> None:
        out = run("qemu", "2223").stdout.split()
        self.assertIn("hatos.instance=qemu-2223", out)
        self.assertIn("hatos.otel=10.0.2.2:4318", out)
        self.assertIn("hatos.board=qemu", out)

    def test_qemu_defaults_to_ssh_port_2222(self) -> None:
        self.assertIn("hatos.instance=qemu-2222", run("qemu").stdout.split())

    def test_sd_staged_pi_is_pi3_sd(self) -> None:
        self.assertIn("hatos.instance=pi3-sd", run("pi3", "sd").stdout.split())

    def test_instance_override(self) -> None:
        self.assertIn("hatos.instance=pi3-b", run("pi3", DEFAULT_UART, HATOS_INSTANCE="pi3-b").stdout.split())

    def test_invalid_instance_exits_2(self) -> None:
        for bad in ("Bad_Name", "", "a" * 33):
            if bad == "":
                continue  # empty means unset
            result = run("pi3", DEFAULT_UART, HATOS_INSTANCE=bad)
            self.assertEqual((result.returncode, result.stdout), (2, ""), bad)
            self.assertIn("HATOS_INSTANCE", result.stderr)

    def test_kernel_selection(self) -> None:
        self.assertIn("hatos.kernel=linux", run("qemu", HATOS_KERNEL="linux").stdout.split())

    def test_unknown_board_exits_2(self) -> None:
        self.assertEqual(run("vax").returncode, 2)

    def test_output_is_a_single_line_of_known_keys(self) -> None:
        out = run("qemu").stdout
        self.assertEqual(out.count("\n"), 1)
        self.assertTrue(all(re.fullmatch(r"hatos\.(otel|instance|clock_unix|board|kernel)=\S+", w) for w in out.split()))


if __name__ == "__main__":
    unittest.main()

#!/usr/bin/env python3
"""Verify that a Linux QEMU DTB routes the removable card to SDHOST."""
import argparse
from pathlib import Path
import subprocess


def check_dtb(path: Path) -> None:
    sdhost = "/soc/mmc@7e202000"
    sdhci = "/soc/mmc@7e300000"
    pins = "/soc/gpio@7e200000/sdhost-gpio48"
    with path.open("rb") as dtb:
        # fdtget receives a fixed-form descriptor path instead of a CLI-supplied path.
        fd = dtb.fileno()
        source = f"/proc/self/fd/{fd}"

        def get(kind: str, node: str, property_name: str) -> str:
            return subprocess.check_output(
                ["fdtget", "-t", kind, "--", source, node, property_name],
                text=True,
                pass_fds=(fd,),
            ).strip()

        alias = get("s", "/aliases", "mmc0")
        pinctrl = get("x", sdhost, "pinctrl-0")
        phandle = get("x", pins, "phandle")
        numbers = get("u", pins, "brcm,pins")
        function = get("u", pins, "brcm,function")
        properties = subprocess.check_output(
            ["fdtget", "-p", "--", source, sdhost], text=True, pass_fds=(fd,)
        ).splitlines()
        removable = "non-removable" not in properties
        print(f"{path}: mmc0={alias} GPIOs={numbers} function={function} removable={removable}")
        if (
            get("s", sdhost, "status") != "okay"
            or get("s", sdhci, "status") != "disabled"
            or alias != sdhost
            or pinctrl != phandle
            or numbers != "48 49 50 51 52 53"
            or function != "4"
            or not removable
        ):
            raise SystemExit(f"{path}: expected one enabled removable SDHOST controller on GPIO 48–53")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dtbs", nargs="+", type=Path)
    for dtb in parser.parse_args().dtbs:
        check_dtb(dtb)


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Verify that a Linux QEMU DTB routes the removable card to SDHOST."""
import argparse
from pathlib import Path
import subprocess


def check_dtb(path: Path) -> None:
    def get(*args: str) -> str:
        return subprocess.check_output(["fdtget", *args], text=True).strip()

    sdhost = "/soc/mmc@7e202000"
    sdhci = "/soc/mmc@7e300000"
    pins = "/soc/gpio@7e200000/sdhost-gpio48"
    alias = get("-t", "s", str(path), "/aliases", "mmc0")
    pinctrl = get("-t", "x", str(path), sdhost, "pinctrl-0")
    phandle = get("-t", "x", str(path), pins, "phandle")
    numbers = get("-t", "u", str(path), pins, "brcm,pins")
    function = get("-t", "u", str(path), pins, "brcm,function")
    removable = "non-removable" not in get("-p", str(path), sdhost).splitlines()
    print(f"{path}: mmc0={alias} GPIOs={numbers} function={function} removable={removable}")
    if (
        get("-t", "s", str(path), sdhost, "status") != "okay"
        or get("-t", "s", str(path), sdhci, "status") != "disabled"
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

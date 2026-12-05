#!/usr/bin/env python3
"""Prepare QEMU-only SD controller and framebuffer DTBs for upstream Linux."""
import shutil
import subprocess
from pathlib import Path

base = Path('build/linux-qemu/arch/arm64/boot/dts/broadcom/bcm2837-rpi-3-b.dtb')
qemu = Path('build/qemu-pi3.dtb')
shutil.copyfile(base, qemu)
subprocess.run(['fdtput', '-t', 's', qemu, '/soc/mmc@7e300000', 'status', 'disabled'], check=True)
subprocess.run(['fdtput', '-t', 's', qemu, '/aliases', 'mmc0', '/soc/mmc@7e202000'], check=True)

out = Path('build/qemu-pi3-display.dtb')
shutil.copyfile(qemu, out)
node = '/framebuffer@3c100000'
def put(*args):
    subprocess.run(['fdtput', *args], check=True)
put('-c', str(out), node)
for key, value in [('compatible', 'simple-framebuffer'), ('format', 'r5g6b5'), ('status', 'okay')]:
    put('-t', 's', str(out), node, key, value)
# Root uses one address cell and one size cell. QEMU reserves the upper 64 MiB
# for VideoCore RAM and initializes its framebuffer 1 MiB into that region.
for key, values in [('reg', ['3c100000', '180000']), ('width', ['400']), ('height', ['300']), ('stride', ['800'])]:
    put('-t', 'x', str(out), node, key, *values)

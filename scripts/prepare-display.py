#!/usr/bin/env python3
"""Describe QEMU's initialized BCM2835 framebuffer to upstream Linux."""
import shutil
import subprocess
from pathlib import Path

base = Path('build/linux-qemu/arch/arm64/boot/dts/broadcom/bcm2837-rpi-3-b.dtb')
out = Path('build/qemu-pi3-display.dtb')
shutil.copyfile(base, out)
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

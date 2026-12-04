"""Trace one flickering LED across a directory of burst frames (f%04d.png).

Finds the LED as the strongest saturated-colour pixels (green by default),
tracks it per frame, and reports on/off run lengths in frames (30 fps).
"""
import glob
import sys

import numpy as np
from PIL import Image

if len(sys.argv) < 2:
    sys.exit("usage: led_trace.py <frame-dir> [green|red|blue]")
colour = sys.argv[2] if len(sys.argv) > 2 else "green"
ch = {"red": 0, "green": 1, "blue": 2}[colour]


def score(a):  # how much the chosen channel dominates the other two
    others = [i for i in range(3) if i != ch]
    return a[..., ch] - (a[..., others[0]] + a[..., others[1]]) / 2


files = sorted(glob.glob(f"{sys.argv[1]}/f*.png"))
if not files:
    sys.exit("no frames found")
imgs = (np.asarray(Image.open(f).convert("RGB")).astype(float) for f in files)

# Locate the LED from every 5th frame: median position of bright, saturated pixels.
pts = []
for i, f in enumerate(files[::5]):
    a = np.asarray(Image.open(f).convert("RGB")).astype(float)
    m = (a[..., ch] > 100) & (score(a) > 30)
    ys, xs = np.nonzero(m)
    pts += list(zip(xs, ys))
if not pts:
    sys.exit(f"no {colour} LED pixels found; widen the crop or raise exposure")
cx, cy = np.median(np.array(pts), axis=0).astype(int)
print(f"{colour} LED located at crop x={cx} y={cy} ({len(pts)} hits)")

vals = []
for a in imgs:
    win = a[max(cy - 10, 0):cy + 11, max(cx - 10, 0):cx + 11]
    vals.append(score(win).max())
v = np.array(vals)
on = v > (v.min() + v.max()) / 2
runs, cur, n = [], on[0], 1
for x in on[1:]:
    if x == cur:
        n += 1
    else:
        runs.append((cur, n))
        cur, n = x, 1
runs.append((cur, n))
off = [n for c, n in runs if not c]
onr = [n for c, n in runs if c]
print(f"frames={len(v)} lit={on.mean():.0%} dropouts={len(off)} on_runs={len(onr)}")
if off:
    print(f"off-run frames: median={np.median(off):.0f} max={max(off)}")
if onr:
    print(f"on-run frames:  median={np.median(onr):.0f} max={max(onr)}")
print("contrast (max-min of LED score):", round(float(v.max() - v.min())))

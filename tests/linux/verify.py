#!/usr/bin/env python3
"""Check a capture of pattern.py pixel by pixel against the monitor layout.

  verify.py IMAGE.png LAYOUT.json INFO.json LEFT TOP RIGHT BOTTOM [STEP]

LAYOUT.json is `monitors.py json` (stage rectangles, device pixels per stage
pixel); INFO.json is what pattern.py wrote (which pattern index each connector
shows). LEFT..BOTTOM is the stage rectangle the capture should show. The
expected image uses the highest density among the monitors the rectangle
touches, lower-density monitors scaled up nearest-neighbour, which is GNOME's
own rule for screenshots across monitors. Prints one line: PASS or FAIL, the
size, how many pixels were checked (every STEP-th row and column, default 1)
and how many differed. Exit status 0 on PASS.
"""
import json, math, sys, os
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from decode import Img

img, lay, info = Img(sys.argv[1]), json.load(open(sys.argv[2])), json.load(open(sys.argv[3]))
L, T, R, B = (int(v) for v in sys.argv[4:8])
step = int(sys.argv[8]) if len(sys.argv) > 8 else 1
index = {m["connector"]: m["index"] for m in info}
hit = [m for m in lay if m["x"] < R and m["x"] + m["w"] > L and m["y"] < B and m["y"] + m["h"] > T]
k = max([1.0] + [m["dev"] for m in hit])
ew, eh = round((R - L) * k), round((B - T) * k)
problems = []
if (img.w, img.h) != (ew, eh):
    problems.append(f"size {img.w}x{img.h}, expected {ew}x{eh}")
checked = bad = 0
first = None
for dy in range(0, min(img.h, eh), step):
    sy = T + (dy + 0.5) / k
    for dx in range(0, min(img.w, ew), step):
        sx = L + (dx + 0.5) / k
        m = next((m for m in hit if m["x"] <= sx < m["x"] + m["w"] and m["y"] <= sy < m["y"] + m["h"]), None)
        checked += 1
        got = img.decode(dx, dy)
        if m is None:
            ok = img.rgb(dx, dy) == (0, 0, 0)
            want = "black"
        else:
            want = (index[m["connector"]], math.floor((sx - m["x"]) * m["dev"]), math.floor((sy - m["y"]) * m["dev"]))
            ok = got == want
        if not ok:
            bad += 1
            if first is None:
                first = f"first at ({dx},{dy}): got m{got[0]}({got[1]},{got[2]}) want {want}"
if bad:
    problems.append(f"{bad} pixel(s) differ; {first}")
names = "+".join(f'{m["connector"]}@{m["scale"]:g}' for m in hit)
print(("PASS" if not problems else "FAIL") + f" {img.w}x{img.h} on {names}, {checked} px checked" + ("" if not problems else " - " + "; ".join(problems)))
sys.exit(0 if not problems else 1)

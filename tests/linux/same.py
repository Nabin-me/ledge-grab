#!/usr/bin/env python3
"""same.py A.png B.png: PASS if both images have the same size and RGB pixels."""
import sys, os
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from decode import Img

a, b = Img(sys.argv[1]), Img(sys.argv[2])
if (a.w, a.h) != (b.w, b.h):
    print(f"FAIL size {a.w}x{a.h} vs {b.w}x{b.h}"); sys.exit(1)
diff = sum(1 for y in range(a.h) for x in range(a.w) if a.rgb(x, y) != b.rgb(x, y))
print(("PASS" if diff == 0 else "FAIL") + f" {a.w}x{a.h}, {diff} px differ"); sys.exit(1 if diff else 0)

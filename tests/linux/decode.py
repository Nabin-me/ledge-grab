#!/usr/bin/env python3
"""Read pattern.py pixels back out of a screenshot.

  decode.py IMAGE.png               size and the decoded corners and centre
  decode.py IMAGE.png X Y           decode one pixel of the image

Each decoded pixel prints as m<monitor>(x,y): the monitor index and the device
pixel on that monitor the screenshot pixel shows. "?" means it isn't pattern.
"""
import sys, zlib, struct


def load_png(path):
    data = open(path, "rb").read()
    assert data[:8] == b"\x89PNG\r\n\x1a\n", "not a PNG"
    pos, idat, w = 8, b"", 0
    while pos < len(data):
        n, = struct.unpack(">I", data[pos:pos + 4]); kind = data[pos + 4:pos + 8]
        chunk = data[pos + 8:pos + 8 + n]; pos += 12 + n
        if kind == b"IHDR":
            w, h, depth, ctype = struct.unpack(">IIBB", chunk[:10])
            assert depth == 8 and ctype in (2, 6), f"unsupported PNG type {ctype}/{depth}"
            bpp = 3 if ctype == 2 else 4
        elif kind == b"IDAT":
            idat += chunk
    raw = zlib.decompress(idat)
    stride = w * bpp
    px = bytearray(h * stride)
    prev = bytearray(stride)
    for y in range(h):
        f = raw[y * (stride + 1)]
        line = bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        for i in range(stride):
            a = line[i - bpp] if i >= bpp else 0
            b = prev[i]
            c = prev[i - bpp] if i >= bpp else 0
            if f == 1: line[i] = (line[i] + a) & 255
            elif f == 2: line[i] = (line[i] + b) & 255
            elif f == 3: line[i] = (line[i] + (a + b) // 2) & 255
            elif f == 4:
                p = a + b - c; pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[i] = (line[i] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        px[y * stride:(y + 1) * stride] = line
        prev = line
    return w, h, bpp, px


class Img:
    def __init__(self, path):
        self.w, self.h, self.bpp, self.px = load_png(path)

    def rgb(self, x, y):
        i = (y * self.w + x) * self.bpp
        return self.px[i], self.px[i + 1], self.px[i + 2]

    def decode(self, x, y):
        r, g, b = self.rgb(x, y)
        return b >> 6, ((b >> 3) & 7) << 8 | r, (b & 7) << 8 | g


def fmt(d):
    return f"m{d[0]}({d[1]},{d[2]})"


if __name__ == "__main__":
    im = Img(sys.argv[1])
    if len(sys.argv) == 4:
        print(fmt(im.decode(int(sys.argv[2]), int(sys.argv[3]))))
    else:
        print(f"{im.w}x{im.h}")
        for name, (x, y) in [("top-left", (0, 0)), ("top-right", (im.w - 1, 0)), ("centre", (im.w // 2, im.h // 2)),
                             ("bottom-left", (0, im.h - 1)), ("bottom-right", (im.w - 1, im.h - 1))]:
            print(f"  {name:12} {fmt(im.decode(x, y))}")

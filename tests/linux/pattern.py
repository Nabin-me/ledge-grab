#!/usr/bin/env python3
"""Fill every monitor with a coordinate-encoded test pattern: pattern.py INFO.json

Each device pixel (x, y) of monitor m (index in INFO) is drawn as
    R = x & 255,  G = y & 255,  B = m << 6 | (x >> 8) << 3 | (y >> 8)
so any pixel of a screenshot says which monitor and which device pixel it came
from. decode.py reads it back. INFO.json records each monitor's connector,
logical geometry and scale as GTK sees them.
"""
import json, sys
import gi
gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
from gi.repository import Gtk, Gdk, GLib

info_path = sys.argv[1]


def pattern(m, w, h):
    row = bytearray(w * 4)
    data = bytearray()
    for y in range(h):
        for x in range(w):
            i = x * 4
            row[i] = (m << 6) | ((x >> 8) << 3) | (y >> 8)  # B
            row[i + 1] = y & 255                             # G
            row[i + 2] = x & 255                             # R
            row[i + 3] = 255
        data += row
    return data


def go(app):
    mons = Gdk.Display.get_default().get_monitors()
    info = []
    for m in range(mons.get_n_items()):
        mon = mons.get_item(m)
        g = mon.get_geometry()
        scale = mon.get_scale() if hasattr(mon, "get_scale") else mon.get_scale_factor()
        dw, dh = round(g.width * scale), round(g.height * scale)
        info.append({"index": m, "connector": mon.get_connector(), "x": g.x, "y": g.y,
                     "w": g.width, "h": g.height, "scale": scale, "dw": dw, "dh": dh})
        tex = Gdk.MemoryTexture.new(dw, dh, Gdk.MemoryFormat.B8G8R8A8, GLib.Bytes.new(bytes(pattern(m, dw, dh))), dw * 4)
        w = Gtk.ApplicationWindow(application=app, title=f"Pattern {m}")
        w.set_decorated(False)
        pic = Gtk.Picture.new_for_paintable(tex)
        pic.set_content_fit(Gtk.ContentFit.FILL)
        pic.set_can_shrink(True)
        w.set_child(pic)
        w.fullscreen_on_monitor(mon)
        w.present()
    with open(info_path, "w") as f:
        json.dump(info, f, indent=1)
    print("pattern up on", len(info), "monitors", flush=True)


app = Gtk.Application(application_id="org.ledgegrab.Pattern")
app.connect("activate", go)
app.run([])

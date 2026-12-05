#!/usr/bin/env python3
"""Read or set the GNOME monitor layout through org.gnome.Mutter.DisplayConfig.

  monitors.py show
      prints one line per logical monitor: connector x y w h scale primary
  monitors.py json
      prints each monitor's stage rectangle (x y w h), device pixels per stage
      pixel ("dev") and connector, as JSON
  monitors.py apply CONNECTOR:X:Y:SCALE[:primary] ...
      e.g. monitors.py apply Meta-1:0:0:2 Meta-0:960:140:1:primary

Positions are in the layout's own units: logical pixels in logical mode
(fractional scaling on), physical pixels otherwise. Uses each monitor's current mode.
"""
import sys
import gi
gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

bus = Gio.bus_get_sync(Gio.BusType.SESSION)


def call(method, args=None, reply=None):
    return bus.call_sync("org.gnome.Mutter.DisplayConfig", "/org/gnome/Mutter/DisplayConfig",
                         "org.gnome.Mutter.DisplayConfig", method, args,
                         GLib.VariantType(reply) if reply else None, 0, 5000, None).unpack()


def state():
    serial, monitors, logical, props = call("GetCurrentState")
    return serial, monitors, logical, props


def show():
    _, _, logical, props = state()
    mode = {1: "logical", 2: "physical"}.get(props.get("layout-mode"), "?")
    print(f"layout-mode {mode}")
    for x, y, scale, _t, primary, mons, _p in logical:
        for (conn, _v, _pr, _s) in mons:
            print(conn, x, y, scale, "primary" if primary else "")


def stage():
    _, monitors, logical, props = state()
    is_logical = props.get("layout-mode") == 1
    size = {}
    for (conn, _v, _p, _s), modes, _props in monitors:
        for mid, w, h, _r, _ps, _scales, mprops in modes:
            if mprops.get("is-current"):
                size[conn] = (w, h)
    out = []
    for x, y, scale, transform, primary, mons, _p in logical:
        conn = mons[0][0]
        w, h = size[conn]
        if transform % 2:
            w, h = h, w
        dev = scale if is_logical else 1.0
        out.append({"connector": conn, "x": x, "y": y, "w": round(w / dev), "h": round(h / dev),
                    "dev": dev, "scale": scale, "primary": bool(primary)})
    return out


def apply(specs):
    serial, monitors, _, props = state()
    current = {}
    for (conn, _v, _p, _s), modes, _props in monitors:
        for mid, w, h, _r, _ps, scales, mprops in modes:
            if mprops.get("is-current"):
                current[conn] = (mid, scales)
    out = []
    for spec in specs:
        parts = spec.split(":")
        conn, x, y, scale = parts[0], int(parts[1]), int(parts[2]), float(parts[3])
        primary = len(parts) > 4 and parts[4] == "primary"
        mid, scales = current[conn]
        if not any(abs(scale - s) < 0.01 for s in scales):
            sys.exit(f"{conn}: scale {scale} not offered; offered {sorted(set(round(s, 2) for s in scales))}")
        scale = min(scales, key=lambda s: abs(s - scale))
        out.append((x, y, scale, 0, primary, [(conn, mid, {})]))
    cfg = GLib.Variant("(uua(iiduba(ssa{sv}))a{sv})", (serial, 1, out, {}))
    call("ApplyMonitorsConfig", cfg)
    show()


if __name__ == "__main__":
    if sys.argv[1:2] == ["show"]:
        show()
    elif sys.argv[1:2] == ["json"]:
        import json
        print(json.dumps(stage()))
    elif sys.argv[1:2] == ["apply"]:
        apply(sys.argv[2:])
    else:
        sys.exit(__doc__)

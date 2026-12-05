//! Capture on GNOME, one image per monitor at that monitor's own pixel density.
//!
//! Coordinates here are the compositor's "stage" coordinates: device pixels on
//! X11 and on Wayland without fractional scaling, logical pixels on Wayland with
//! it (`scale-monitor-framebuffer`). Each `Mon` holds its stage rectangle and its
//! capture in device pixels, so a monitor at scale 2 in logical mode has an image
//! twice its stage size.
//!
//! X11 reads the root window. Wayland asks the Ledge Grab Shell extension (no
//! prompt). Without the extension it falls back to one Screenshot portal image
//! of the whole desktop cut up along the layout Mutter reports, and since only
//! the shell knows where the pointer is, "this monitor" becomes the primary one.
use super::{capture_lifecycle::{Scratch, read_and_remove}, portal};
use crate::frame::Frame;
use crate::geom::RECT;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

pub fn wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

#[derive(Clone)]
pub struct Mon {
    pub connector: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub scale: f64,
    pub img: Frame,
}

impl Mon {
    fn rect(&self) -> RECT {
        RECT { left: self.x, top: self.y, right: self.x + self.w, bottom: self.y + self.h }
    }
}

pub struct Shot {
    pub mons: Vec<Mon>,
    /// Index of the monitor under the pointer (the primary one if unknown).
    pub current: usize,
}

impl Shot {
    pub fn current(&self) -> Frame {
        self.mons[self.current].img.clone()
    }

    /// The stage rectangle `r` as an image. Following GNOME's own screenshot UI,
    /// the result uses the highest pixel density among the monitors it touches;
    /// lower-density monitors are scaled up (nearest neighbour) to match. Parts
    /// of `r` outside every monitor stay black.
    pub fn region(&self, r: RECT) -> Option<Frame> {
        let hit: Vec<&Mon> = self.mons.iter().filter(|m| intersect(m.rect(), r).is_some()).collect();
        if hit.is_empty() {
            return None;
        }
        // Device pixels per stage pixel: 1 everywhere unless stage pixels are logical.
        let k = hit.iter().map(|m| m.img.w as f64 / m.w as f64).fold(1.0, f64::max);
        let (ow, oh) = (((r.right - r.left) as f64 * k).round() as i32, ((r.bottom - r.top) as f64 * k).round() as i32);
        let mut out = Frame::new(ow, oh);
        for px in out.px.chunks_exact_mut(4) {
            px[3] = 255;
        }
        for m in hit {
            let i = intersect(m.rect(), r).expect("hit");
            // Device pixels per stage pixel on this monitor's image.
            let (mx, my) = (m.img.w as f64 / m.w as f64, m.img.h as f64 / m.h as f64);
            let (dx0, dy0) = (((i.left - r.left) as f64 * k).round() as i32, ((i.top - r.top) as f64 * k).round() as i32);
            let (dx1, dy1) = (((i.right - r.left) as f64 * k).round() as i32, ((i.bottom - r.top) as f64 * k).round() as i32);
            for dy in dy0..dy1.min(oh) {
                let sy = (((r.top as f64 + (dy as f64 + 0.5) / k) - m.y as f64) * my).floor() as i32;
                let sy = sy.clamp(0, m.img.h - 1);
                for dx in dx0..dx1.min(ow) {
                    let sx = (((r.left as f64 + (dx as f64 + 0.5) / k) - m.x as f64) * mx).floor() as i32;
                    let sx = sx.clamp(0, m.img.w - 1);
                    let s = ((sy * m.img.w + sx) * 4) as usize;
                    let d = ((dy * ow + dx) * 4) as usize;
                    out.px[d..d + 4].copy_from_slice(&m.img.px[s..s + 4]);
                }
            }
        }
        Some(out)
    }
}

pub fn intersect(a: RECT, b: RECT) -> Option<RECT> {
    let r = RECT { left: a.left.max(b.left), top: a.top.max(b.top), right: a.right.min(b.right), bottom: a.bottom.min(b.bottom) };
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

/// Capture every monitor; `done` runs on the main loop.
pub fn screen(done: impl FnOnce(Result<Shot, String>) + 'static) {
    if wayland() {
        shell(Box::new(done));
    } else {
        done(x11());
    }
}

type Done = Box<dyn FnOnce(Result<Shot, String>)>;

// ── X11 ─────────────────────────────────────────────────────────────────────

fn x11() -> Result<Shot, String> {
    use x11rb::connection::Connection;
    use x11rb::protocol::randr::ConnectionExt as _;
    use x11rb::protocol::xproto::{ConnectionExt, ImageFormat};
    let (conn, n) = x11rb::connect(None).map_err(|e| format!("X11 connect: {e}"))?;
    let root = conn.setup().roots[n].root;
    let (rw, rh) = (conn.setup().roots[n].width_in_pixels, conn.setup().roots[n].height_in_pixels);
    // X11 has one scale for the whole screen.
    let scale = gtk4::gdk::Display::default()
        .and_then(|d| d.monitors().item(0))
        .and_then(|m| m.downcast::<gtk4::gdk::Monitor>().ok())
        .map(|m| m.scale_factor() as f64)
        .unwrap_or(1.0);
    let mut rects: Vec<(String, i32, i32, i32, i32, bool)> = Vec::new();
    if let Ok(reply) = conn.randr_get_monitors(root, true).map_err(|e| e.to_string()).and_then(|c| c.reply().map_err(|e| e.to_string())) {
        for m in reply.monitors {
            let name = conn.get_atom_name(m.name).ok().and_then(|c| c.reply().ok()).map(|a| String::from_utf8_lossy(&a.name).into_owned()).unwrap_or_default();
            rects.push((name, m.x as i32, m.y as i32, m.width as i32, m.height as i32, m.primary));
        }
    }
    if rects.is_empty() {
        rects.push((String::new(), 0, 0, rw as i32, rh as i32, true));
    }
    let pointer = conn.query_pointer(root).ok().and_then(|c| c.reply().ok()).map(|p| (p.root_x as i32, p.root_y as i32));
    let mut mons = Vec::new();
    for (connector, x, y, w, h, _) in &rects {
        let img = conn
            .get_image(ImageFormat::Z_PIXMAP, root, *x as i16, *y as i16, *w as u16, *h as u16, !0)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| format!("X11 GetImage: {e}"))?;
        if img.depth < 24 || img.data.len() < *w as usize * *h as usize * 4 {
            return Err(format!("unsupported X11 depth {}", img.depth));
        }
        let mut f = Frame { w: *w, h: *h, px: img.data };
        f.px.truncate(*w as usize * *h as usize * 4);
        for px in f.px.chunks_exact_mut(4) {
            px[3] = 255; // BGRX -> opaque BGRA
        }
        mons.push(Mon { connector: connector.clone(), x: *x, y: *y, w: *w, h: *h, scale, img: f });
    }
    let primary = rects.iter().position(|r| r.5).unwrap_or(0);
    let current = pointer
        .and_then(|(px, py)| rects.iter().position(|r| px >= r.1 && px < r.1 + r.3 && py >= r.2 && py < r.2 + r.4))
        .unwrap_or(primary);
    Ok(Shot { mons, current })
}

// ── Wayland: the Ledge Grab Shell extension ─────────────────────────────────

fn bus() -> Result<gio::DBusConnection, String> {
    gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).map_err(|e| format!("session bus: {e}"))
}

fn ext_call(method: &str, args: glib::Variant, reply: &str, done: impl FnOnce(Option<glib::Variant>) + 'static) {
    let conn = match bus() {
        Ok(c) => c,
        Err(_) => return done(None),
    };
    conn.call(
        Some("org.gnome.Shell"),
        "/org/ledgegrab/Shell",
        "org.ledgegrab.Shell",
        method,
        Some(&args),
        Some(glib::VariantTy::new(reply).expect("type")),
        gio::DBusCallFlags::NONE,
        10_000,
        gio::Cancellable::NONE,
        move |r| done(r.ok()),
    );
}

struct Layout {
    mons: Vec<(String, i32, i32, i32, i32, f64)>,
    current: usize,
}

fn gdk_connectors() -> Vec<String> {
    let Some(d) = gtk4::gdk::Display::default() else { return vec![] };
    let list = d.monitors();
    (0..list.n_items())
        .filter_map(|i| list.item(i)?.downcast::<gtk4::gdk::Monitor>().ok())
        .filter_map(|m| m.connector().map(|c| c.to_string()))
        .collect()
}

fn shell(done: Done) {
    let conns = gdk_connectors();
    if conns.is_empty() {
        return portal_fallback(done);
    }
    ext_call("Layout", (conns.clone(),).to_variant(), "(a(iiiid)i)", move |v| {
        let layout = v.and_then(|v| {
            let (rects, current): (Vec<(i32, i32, i32, i32, f64)>, i32) = v.get()?;
            if rects.len() != conns.len()
                || rects.iter().any(|r| r.2 <= 0 || r.3 <= 0 || !r.4.is_finite() || r.4 <= 0.0)
            {
                return None;
            }
            let mons = conns.iter().zip(rects).map(|(c, (x, y, w, h, s))| (c.clone(), x, y, w, h, s)).collect();
            Some(Layout { mons, current: current.max(0) as usize })
        });
        match layout {
            Some(l) => shoot_each(l, done),
            None => {
                crate::note("shell extension has no layout; using the portal and the primary monitor");
                portal_fallback(done)
            }
        }
    });
}

/// One ScreenshotArea per monitor, so each comes back at its own density.
fn shoot_each(l: Layout, done: Done) {
    let scratch = match Scratch::new(&glib::user_runtime_dir()) {
        Ok(dir) => dir,
        Err(e) => return done(Err(format!("Could not create a private capture directory: {e}"))),
    };
    let out: Rc<RefCell<Vec<Option<Frame>>>> = Rc::new(RefCell::new(vec![None; l.mons.len()]));
    let l = Rc::new(l);
    fn step(i: usize, l: Rc<Layout>, out: Rc<RefCell<Vec<Option<Frame>>>>, scratch: Scratch, done: Done) {
        if i == l.mons.len() {
            drop(scratch);
            let imgs = out.borrow_mut().drain(..).collect::<Option<Vec<_>>>();
            let Some(imgs) = imgs else { return done(Err("monitor screenshot failed".into())) };
            let mons = l
                .mons
                .iter()
                .zip(imgs)
                .map(|((c, x, y, w, h, s), img)| Mon { connector: c.clone(), x: *x, y: *y, w: *w, h: *h, scale: *s, img })
                .collect();
            return done(Ok(Shot { mons, current: l.current.min(l.mons.len() - 1) }));
        }
        let (_, x, y, w, h, _) = l.mons[i].clone();
        let path = scratch.png(i);
        let Some(p) = path.to_str() else {
            drop(scratch);
            return done(Err("Capture directory path is not UTF-8".into()));
        };
        ext_call("ScreenshotArea", (p, x, y, w, h).to_variant(), "(b)", move |v| {
            if v.and_then(|v| v.child_value(0).get::<bool>()) != Some(true) {
                drop(scratch);
                return done(Err("monitor screenshot refused".into()));
            }
            match load_path_and_remove(&path) {
                Ok(f) => {
                    out.borrow_mut()[i] = Some(f);
                    step(i + 1, l, out, scratch, done)
                }
                Err(e) => {
                    drop(scratch);
                    done(Err(e))
                }
            }
        });
    }
    step(0, l, out, scratch, done);
}

// ── Wayland without the extension ───────────────────────────────────────────

fn portal_fallback(done: Done) {
    let layout = display_config();
    let conn = match bus() {
        Ok(conn) => conn,
        Err(e) => return done(Err(e)),
    };
    portal::capture(&conn, Box::new(move |r| {
        let whole = match r.and_then(|uri| load_and_remove(&uri)) {
            Ok(f) => f,
            Err(e) => return done(Err(e)),
        };
        let Some((mons, primary)) = layout.filter(|l| !l.0.is_empty()) else {
            // No layout at all: one monitor spanning the image.
            let m = Mon { connector: String::new(), x: 0, y: 0, w: whole.w, h: whole.h, scale: 1.0, img: whole };
            return done(Ok(Shot { mons: vec![m], current: 0 }));
        };
        let (sx, sy) = (mons.iter().map(|m| m.1).min().unwrap_or(0), mons.iter().map(|m| m.2).min().unwrap_or(0));
        let sw = mons.iter().map(|m| m.1 + m.3).max().unwrap_or(1) - sx;
        let k = whole.w as f64 / sw.max(1) as f64;
        let out = mons
            .into_iter()
            .map(|(c, x, y, w, h, s)| {
                let r = RECT {
                    left: ((x - sx) as f64 * k).round() as i32,
                    top: ((y - sy) as f64 * k).round() as i32,
                    right: ((x - sx + w) as f64 * k).round() as i32,
                    bottom: ((y - sy + h) as f64 * k).round() as i32,
                };
                Mon { connector: c, x, y, w, h, scale: s, img: whole.crop(r) }
            })
            .collect();
        done(Ok(Shot { mons: out, current: primary }))
    }));
}

/// The monitor layout from org.gnome.Mutter.DisplayConfig, in stage coordinates.
fn display_config() -> Option<(Vec<(String, i32, i32, i32, i32, f64)>, usize)> {
    let conn = bus().ok()?;
    let v = conn
        .call_sync(
            Some("org.gnome.Mutter.DisplayConfig"),
            "/org/gnome/Mutter/DisplayConfig",
            "org.gnome.Mutter.DisplayConfig",
            "GetCurrentState",
            None,
            None,
            gio::DBusCallFlags::NONE,
            3000,
            gio::Cancellable::NONE,
        )
        .ok()?;
    // (u a((ssss)a(siiddada{sv})a{sv}) a(iiduba(ssss)a{sv}) a{sv})
    let monitors = v.child_value(1);
    let logical_v = v.child_value(2);
    let props = glib::VariantDict::new(Some(&v.child_value(3)));
    let logical = props.lookup::<u32>("layout-mode").ok().flatten() == Some(1);
    let mut size = std::collections::HashMap::new();
    for i in 0..monitors.n_children() {
        let m = monitors.child_value(i);
        let conn: String = m.child_value(0).child_value(0).get()?;
        let modes = m.child_value(1);
        for j in 0..modes.n_children() {
            let mode = modes.child_value(j);
            let mp = glib::VariantDict::new(Some(&mode.child_value(6)));
            if mp.lookup::<bool>("is-current").ok().flatten() == Some(true) {
                size.insert(conn.clone(), (mode.child_value(1).get::<i32>()?, mode.child_value(2).get::<i32>()?));
            }
        }
    }
    let mut out = Vec::new();
    let mut primary = 0;
    for i in 0..logical_v.n_children() {
        let l = logical_v.child_value(i);
        let (x, y): (i32, i32) = (l.child_value(0).get()?, l.child_value(1).get()?);
        let scale: f64 = l.child_value(2).get()?;
        let transform: u32 = l.child_value(3).get()?;
        let is_primary: bool = l.child_value(4).get()?;
        let conn: String = l.child_value(5).child_value(0).child_value(0).get()?;
        let (mut w, mut h) = *size.get(&conn)?;
        if transform % 2 == 1 {
            std::mem::swap(&mut w, &mut h);
        }
        if logical {
            w = (w as f64 / scale).round() as i32;
            h = (h as f64 / scale).round() as i32;
        }
        if is_primary {
            primary = out.len();
        }
        out.push((conn, x, y, w, h, scale));
    }
    Some((out, primary))
}

fn load_and_remove(uri: &str) -> Result<Frame, String> {
    let path = gio::File::for_uri(uri).path().ok_or("portal file is not local")?;
    load_path_and_remove(&path)
}

fn load_path_and_remove(path: &std::path::Path) -> Result<Frame, String> {
    // The portal saved a copy in the user's Pictures; this capture is ours to file.
    let bytes = read_and_remove(path).map_err(|e| format!("read screenshot: {e}"))?;
    crate::store::decode_png(&bytes).ok_or_else(|| "screenshot is not a PNG".into())
}

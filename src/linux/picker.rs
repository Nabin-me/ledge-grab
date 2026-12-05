//! Region picker: one window per monitor, each showing that monitor's frozen
//! capture. The selection lives in stage coordinates, so a drag can start on
//! any monitor and cross seams in any direction. Release to keep it; Esc or a
//! click without a drag cancels.
use super::capture::{intersect, Shot};
use crate::frame::Frame;
use crate::geom::RECT;
use gtk4 as gtk;
use gtk::prelude::*;
use gtk::{gdk, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

type Sel = Rc<Cell<Option<(f64, f64, f64, f64)>>>;

pub fn pick(app: Option<&gtk::Application>, shot: Shot, done: impl FnOnce(Option<Frame>) + 'static) {
    let shot = Rc::new(shot);
    let sel: Sel = Rc::new(Cell::new(None));
    let done: Rc<RefCell<Option<Box<dyn FnOnce(Option<Frame>)>>>> = Rc::new(RefCell::new(Some(Box::new(done))));
    let windows: Rc<RefCell<Vec<(gtk::Window, gtk::DrawingArea)>>> = Default::default();

    let finish = {
        let (windows, done) = (windows.clone(), done.clone());
        Rc::new(move |cut: Option<Frame>| {
            let open: Vec<_> = windows.borrow_mut().drain(..).collect();
            for (w, _) in open {
                w.close();
            }
            if let Some(d) = done.borrow_mut().take() {
                d(cut);
            }
        })
    };
    let redraw = {
        let windows = windows.clone();
        Rc::new(move || {
            for (_, a) in windows.borrow().iter() {
                a.queue_draw();
            }
        })
    };

    // Pair each GDK monitor with its capture by connector; with one of each,
    // they belong together whatever their names.
    let gmons: Vec<gdk::Monitor> = gdk::Display::default()
        .map(|d| {
            let l = d.monitors();
            (0..l.n_items()).filter_map(|i| l.item(i)?.downcast::<gdk::Monitor>().ok()).collect()
        })
        .unwrap_or_default();
    let mut pairs: Vec<(Option<gdk::Monitor>, usize)> = Vec::new();
    for (i, m) in shot.mons.iter().enumerate() {
        let g = gmons.iter().find(|g| g.connector().is_some_and(|c| c == m.connector.as_str())).cloned();
        let g = g.or_else(|| (gmons.len() == 1 && shot.mons.len() == 1).then(|| gmons[0].clone()));
        pairs.push((g, i));
    }

    for (gmon, i) in pairs {
        let m = &shot.mons[i];
        let win = gtk::Window::builder().title("Ledge Grab region").decorated(false).build();
        if let Some(a) = app {
            win.set_application(Some(a));
        }
        let area = gtk::DrawingArea::new();
        win.set_child(Some(&area));
        let surf = cairo_from_frame(&m.img);
        let rect = (m.x as f64, m.y as f64, m.w as f64, m.h as f64);

        let s2 = sel.clone();
        area.set_draw_func(move |_, cr, w, h| {
            let (w, h) = (w as f64, h as f64);
            if let Some(surf) = &surf {
                cr.save().ok();
                cr.scale(w / surf.width() as f64, h / surf.height() as f64);
                let _ = cr.set_source_surface(surf, 0.0, 0.0);
                cr.source().set_filter(gtk::cairo::Filter::Good);
                let _ = cr.paint();
                cr.restore().ok();
            }
            // Dim everything outside the selection.
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.35);
            cr.set_fill_rule(gtk::cairo::FillRule::EvenOdd);
            cr.rectangle(0.0, 0.0, w, h);
            let (kx, ky) = (w / rect.2, h / rect.3);
            let mut edge = None;
            if let Some((x0, y0, x1, y1)) = s2.get() {
                let (l, t) = ((x0.min(x1) - rect.0) * kx, (y0.min(y1) - rect.1) * ky);
                let (r, b) = ((x0.max(x1) - rect.0) * kx, (y0.max(y1) - rect.1) * ky);
                cr.rectangle(l, t, r - l, b - t);
                edge = Some((l, t, r, b));
            }
            let _ = cr.fill();
            if let Some((l, t, r, b)) = edge {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.95);
                cr.set_line_width(1.5);
                cr.rectangle(l + 0.75, t + 0.75, r - l - 1.5, b - t - 1.5);
                let _ = cr.stroke();
            }
        });

        // Window point -> stage point. Pointer positions outside the window
        // (a drag that crossed onto another monitor) extend the same mapping,
        // which is how the compositor reports them.
        let to_stage = {
            let a = area.clone();
            move |x: f64, y: f64| {
                let (w, h) = (a.width().max(1) as f64, a.height().max(1) as f64);
                (rect.0 + x * rect.2 / w, rect.1 + y * rect.3 / h)
            }
        };

        let drag = gtk::GestureDrag::new();
        let (s3, r3, ts) = (sel.clone(), redraw.clone(), to_stage.clone());
        drag.connect_drag_begin(move |_, x, y| {
            let (sx, sy) = ts(x, y);
            s3.set(Some((sx, sy, sx, sy)));
            r3();
        });
        let (s4, r4, ts) = (sel.clone(), redraw.clone(), to_stage.clone());
        drag.connect_drag_update(move |g, dx, dy| {
            if let Some((x, y)) = g.start_point() {
                let (a, b) = ts(x, y);
                let (c, d) = ts(x + dx, y + dy);
                s4.set(Some((a, b, c, d)));
                r4();
            }
        });
        let (s5, sh, fin) = (sel.clone(), shot.clone(), finish.clone());
        drag.connect_drag_end(move |_, _, _| {
            let Some((x0, y0, x1, y1)) = s5.get() else { return fin(None) };
            let r = RECT {
                left: x0.min(x1).round() as i32,
                top: y0.min(y1).round() as i32,
                right: x0.max(x1).round() as i32,
                bottom: y0.max(y1).round() as i32,
            };
            if r.right - r.left < 4 || r.bottom - r.top < 4 {
                return fin(None);
            }
            // Keep only the part that lies on some monitor.
            let mut b: Option<RECT> = None;
            for m in &sh.mons {
                if let Some(i) = intersect(RECT { left: m.x, top: m.y, right: m.x + m.w, bottom: m.y + m.h }, r) {
                    b = Some(match b {
                        None => i,
                        Some(o) => RECT { left: o.left.min(i.left), top: o.top.min(i.top), right: o.right.max(i.right), bottom: o.bottom.max(i.bottom) },
                    });
                }
            }
            let cut = b.and_then(|b| sh.region(b));
            if let Some(c) = &cut {
                crate::note(&format!("region {}x{} stage at {},{} -> {}x{}", r.right - r.left, r.bottom - r.top, r.left, r.top, c.w, c.h));
            }
            fin(cut);
        });
        area.add_controller(drag);

        let keys = gtk::EventControllerKey::new();
        let fin = finish.clone();
        keys.connect_key_pressed(move |_, k, _, _| {
            if k == gdk::Key::Escape {
                fin(None);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        win.add_controller(keys);
        // Closed some other way (Alt+F4): cancel, so the app isn't left waiting.
        let fin = finish.clone();
        win.connect_close_request(move |_| {
            let fin = fin.clone();
            glib::idle_add_local_once(move || fin(None));
            glib::Propagation::Proceed
        });
        win.set_cursor_from_name(Some("crosshair"));
        match &gmon {
            Some(g) => win.fullscreen_on_monitor(g),
            None => win.fullscreen(),
        }
        win.present();
        windows.borrow_mut().push((win, area));
    }
    crate::note(&format!("region picker open on {} monitor(s)", windows.borrow().len()));
    if windows.borrow().is_empty() {
        finish(None);
    }
}

fn cairo_from_frame(f: &Frame) -> Option<gtk::cairo::ImageSurface> {
    let mut surf = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, f.w, f.h).ok()?;
    let stride = surf.stride() as usize;
    {
        let mut data = surf.data().ok()?;
        let n = (f.w * 4) as usize;
        for y in 0..f.h as usize {
            data[y * stride..y * stride + n].copy_from_slice(&f.px[y * n..(y + 1) * n]);
        }
    }
    Some(surf)
}

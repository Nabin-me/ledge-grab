//! The notch: a click-through window that draws, and an invisible one that feels the mouse.
use crate::anim::{Anim, Curve};
use crate::capture::{Frame, Monitor, cursor, monitors};
use crate::gfx::*;
use crate::overlay::Mode;
use crate::pointer_timing::{CLOSE_MS, Dwell, OPEN_MS, PANEL_CLOSE_MS, Wake, in_hover_zone};
use crate::store::{Filter, Kind, PdfOrder, Store};
use crate::{App, T_DWELL, T_FLASH, T_LEAVE, WM_DRAG_OUT, testing};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use crate::win::search_edit::SearchEdit;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Result, w};
use windows_numerics::Matrix3x2;

const WIN_W: f32 = 760.0;
const EAR: f32 = 14.0;
pub const TILE: (f32, f32) = (132.0, 84.0);
const GAP: f32 = 10.0;
const PAD: f32 = 16.0;
const COLS: usize = 4;
const ROWS: usize = 3;
const BAR: f32 = 52.0;
const SEARCH_TOP: f32 = 40.0;
const SETTINGS_ROW: f32 = 33.0;
const SETTINGS_W: f32 = 400.0;
const SETTINGS_H: f32 = PAD * 2.0 + 13.0 * SETTINGS_ROW + 40.0;
// A full search shelf is the tallest non-Settings view.
const SHELF_CANVAS_H: f32 = PAD + ROWS as f32 * (TILE.1 + GAP) + BAR + SEARCH_TOP;

fn island_ear(view_scale: f32) -> f32 {
    EAR * view_scale
}

fn settings_fit(work: RECT, scale: f32) -> f32 {
    // Round the physical panel out, never past the integer work-area edge.
    let w = (work.right - work.left).max(1) as f32;
    let h = (work.bottom - work.top).max(1) as f32;
    1.0f32.min(w / ((SETTINGS_W + EAR * 2.0) * scale)).min(h / (SETTINGS_H * scale))
}

fn settings_work_area(mon: Monitor) -> RECT {
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetMonitorInfoW(HMONITOR(mon.handle as *mut _), &mut mi).as_bool() } {
        mi.rcWork
    } else {
        mon.rect
    }
}

fn canvas_height(work: RECT, scale: f32) -> f32 {
    SHELF_CANVAS_H.max(SETTINGS_H * settings_fit(work, scale))
}
const DESK_SHIFT: f32 = 480.0;
const THUMB_CACHE_LIMIT: usize = 48;
const THUMB_WARM_LIMIT: usize = 24;
const THUMB_FRAME_SLICE: Duration = Duration::from_micros(2_500);

mod glyph {
    pub const ADD: u16 = 0xE710;
    pub const DOWN: u16 = 0xE70D;
    pub const UP: u16 = 0xE70E;
    pub const COPY: u16 = 0xE8C8;
    pub const PIN: u16 = 0xE718;
    pub const UNPIN: u16 = 0xE77A;
    pub const TRASH: u16 = 0xE74D;
    pub const NEXT: u16 = 0xE72A;
    pub const BACK: u16 = 0xE72B;
    pub const CHECK: u16 = 0xE73E;
    pub const PINNED: u16 = 0xE841;
    pub const GEAR: u16 = 0xE713;
    pub const FOLDER: u16 = 0xE8B7;
    pub const CLOSE: u16 = 0xE711;
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum View {
    Rest,
    Peek,
    Shelf,
    Menu,
    Settings,
    /// A new shot, shown for a moment.
    Flash(i64),
    Count(i64),
    Done,
    /// Recording a clip.
    Rec,
    PdfScroll,
    PdfSaved(i64, Option<(&'static str, &'static str)>),
    /// A titled message with a next step; also used for Scroll to PDF errors.
    PdfError(&'static str, &'static str),
    /// Sequential Copy in progress, in place of the resting ledge.
    Queue,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Btn {
    Capture,
    Open,
    Close,
    Copy,
    Pin,
    Delete,
    More,
    Merge,
    Backdrop,
    Float,
    Gif,
    Queue,
    QueueNext,
    QueueStop,
    Stack,
    Unstack,
    Go(Mode),
    Stop,
    StopRec,
    StopPdf,
    OpenPdf(i64),
    DismissPdfError,
    Filter(usize),
    BackToApps,
    Settings,
    Quit,
    Key(usize),
    Folder,
    Step(usize, i64),
    History,
    Login,
    SaveOnly,
    PdfOrder(PdfOrder),
    HideShot,
    OpenFolder,
    Search,
    IndexToggle,
    IndexExisting,
    PresetRules,
    ReloadRules,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hit {
    Tile(i64),
    /// The ID of the newest item identifies the folder, not an actionable capture.
    AppFolder(i64),
    Check(i64),
    B(Btn),
}


struct Spot {
    hit: Hit,
    r: R,
}

struct Drag {
    ids: Vec<i64>,
    grab: (f32, f32),
    at: (f32, f32),
}

#[derive(Clone, Copy, PartialEq)]
enum Drop {
    Onto(i64),
    Before(Option<i64>),
}

pub struct Notch {
    pub win: HWND,
    pub sensor: HWND,
    surf: Surface,
    pub mon: Monitor,
    pub s: f32,
    settings_work: RECT,
    pub view: View,
    prev: Option<View>,
    swap: Instant,
    w: Anim,
    h: Anim,
    rad: Anim,
    shift: f32,
    hover: Option<Hit>,
    press: Option<(Hit, f32, f32)>,
    drag: Option<Drag>,
    pub sel: Vec<i64>,
    more: bool,
    scroll: Anim,
    apps_scroll: f32,
    just_opened_app: bool,
    lift: HashMap<i64, Anim>,
    thumbs: HashMap<i64, ID2D1Bitmap1>,
    thumb_order: VecDeque<i64>,
    missing_thumbs: HashSet<i64>,
    was_animating: bool,
    copied: Option<(i64, Instant)>,
    captured: Option<(i64, Instant)>,
    failed: Option<Instant>,
    /// Hotkey row waiting for keys.
    pub recording: Option<usize>,
    pub modal: bool,
    /// When the clip being recorded began.
    pub rec: Option<Instant>,
    hidden: bool,
    dirty: bool,
    /// A background job is running.
    pub working: bool,
    tracking: bool,
    open_dwell: Dwell,
    close_grace: Dwell,
    /// Last mouse position, island-local.
    mouse: (f32, f32),
    born: Instant,
    /// Last Sequential Copy state shown.
    queue_ui: Option<crate::QueueView>,
    search: Option<SearchEdit>,
    search_query: String,
    search_cursor: Option<i64>,
    search_failed: bool,
}

fn groups(st: &Store, v: View) -> Vec<Vec<i64>> {
    match v {
        View::Shelf => st.shelf(),
        _ => st.recent(),
    }
}

fn group_of(st: &Store, v: View, id: i64) -> Vec<i64> {
    groups(st, v).into_iter().find(|g| g.contains(&id)).unwrap_or(vec![id])
}

/// Cut to a width, with an ellipsis.
fn search_index(hits: &[Vec<i64>], id: i64) -> Option<usize> {
    hits.iter().position(|hit| hit.first() == Some(&id))
}

fn step_search(hits: &[Vec<i64>], active: Option<i64>, down: bool) -> Option<i64> {
    let last = hits.len().checked_sub(1)?;
    let i = active.and_then(|id| search_index(hits, id));
    let next = match (i, down) {
        (Some(i), true) => (i + 1).min(last),
        (Some(i), false) => i.saturating_sub(1),
        (None, true) => 0,
        (None, false) => last,
    };
    hits[next].first().copied()
}

fn search_scroll(index: usize, scroll: f32) -> f32 {
    let row = index / COLS;
    let stride = TILE.1 + GAP;
    scroll.clamp(row.saturating_sub(ROWS - 1) as f32 * stride, row as f32 * stride)
}

fn fitted(g: &Gfx, s: &str, size: f32, w: f32) -> String {
    if g.measure(s, size, 500) <= w {
        return s.into();
    }
    let mut t: String = s.into();
    while !t.is_empty() && g.measure(&format!("{t}…"), size, 500) > w {
        t.pop();
    }
    t.trim_end().to_string() + "…"
}

fn clock(s: i64) -> String {
    format!("{}:{:02}", s / 60, s % 60)
}

/// Shelf filters worth offering.
fn filters(st: &Store) -> Vec<(usize, &'static str)> {
    let mut v = vec![(0, "All")];
    if st.has(|i| matches!(i.kind, Kind::Clip | Kind::Gif)) || st.filter == Filter::Clips {
        v.push((1, "Clips"));
    }
    if st.has(|i| !i.hidden) || st.filter == Filter::Apps {
        v.push((2, "App folders"));
    }
    if st.has(|i| i.hidden) || st.filter == Filter::Hidden {
        v.push((3, "Hidden"));
    }
    v
}

fn folder_name(app: &str) -> &str {
    let app = app.trim();
    if app.is_empty() { "Other (no source)" } else { app }
}

fn draw_folder_icon(c: &Canvas, x: f32, y: f32) {
    c.fill(R::new(x + 1.0, y + 7.0, 51.0, 31.0), 6.0, 0x35383e, 1.0);
    c.fill(R::new(x + 1.0, y + 2.0, 20.0, 15.0), 5.0, 0x35383e, 1.0);
    c.fill(R::new(x + 2.0, y + 10.0, 49.0, 12.0), 4.0, 0xd0d2d5, 0.9);
    let front = R::new(x, y + 13.0, 53.0, 27.0);
    c.fill(front, 5.5, 0x2c2e33, 1.0);
    c.stroke(front.grow(-0.5), 5.0, 1.0, 0x797b80, 0.68);
}

pub fn size(g: &Gfx, st: &Store, v: View) -> (f32, f32, f32) {
    let n = match v {
        View::Peek | View::Shelf => groups(st, v).len(),
        _ => 0,
    };
    match v {
        View::Rest => (210.0, 9.0, 6.0),
        View::Peek => {
            let k = n.min(3) as f32;
            let tiles = k * TILE.0 + (k - 1.0).max(0.0) * GAP;
            if n == 0 {
                (PAD * 2.0 + 36.0 * 4.0 + 8.0 * 3.0, 60.0, 22.0)
            } else {
                (PAD * 2.0 + tiles + 46.0, 116.0, 26.0)
            }
        }
        View::Shelf => {
            let rows = n.div_ceil(COLS).clamp(1, ROWS) as f32;
            let w = PAD * 2.0 + COLS as f32 * TILE.0 + (COLS - 1) as f32 * GAP;
            (w, PAD + rows * (TILE.1 + GAP) + BAR, 28.0)
        }
        View::Menu => (424.0, PAD * 2.0 + 8.0 * 38.0 + 4.0, 28.0),
        View::Settings => (SETTINGS_W, SETTINGS_H, 28.0),
        View::Rec => (118.0, 36.0, 16.0),
        View::PdfScroll | View::PdfSaved(_, None) => (232.0, 40.0, 18.0),
        View::PdfSaved(_, Some(..)) => (430.0, 78.0, 18.0),
        View::PdfError(..) => (420.0, 76.0, 18.0),
        View::Queue => (330.0, 48.0, 18.0),
        View::Flash(_) => (TILE.0 + PAD * 2.0, 116.0, 26.0),
        View::Count(_) | View::Done => {
            let _ = g;
            (84.0, 48.0, 20.0)
        }
    }
}

pub fn key_name(k: (u32, u32)) -> String {
    let mut s = String::new();
    for (m, n) in [(MOD_WIN, "Win"), (MOD_CONTROL, "Ctrl"), (MOD_ALT, "Alt"), (MOD_SHIFT, "Shift")] {
        if k.0 & m.0 != 0 {
            s += n;
            s += " ";
        }
    }
    let vk = VIRTUAL_KEY(k.1 as u16);
    let name = match k.1 {
        0 => "None".into(),
        c @ (0x30..=0x39 | 0x41..=0x5A) => (c as u8 as char).to_string(),
        c @ 0x70..=0x87 => format!("F{}", c - 0x6F),
        _ => match vk {
            VK_SNAPSHOT => "PrtSc".into(),
            VK_SPACE => "Space".into(),
            VK_INSERT => "Ins".into(),
            VK_PAUSE => "Pause".into(),
            VK_HOME => "Home".into(),
            VK_END => "End".into(),
            VK_PRIOR => "PgUp".into(),
            VK_NEXT => "PgDn".into(),
            _ => {
                let mut b = [0u16; 32];
                unsafe {
                    let sc = MapVirtualKeyW(k.1, MAPVK_VK_TO_VSC);
                    let n = GetKeyNameTextW((sc << 16) as i32, &mut b);
                    String::from_utf16_lossy(&b[..n as usize])
                }
            }
        },
    };
    s + &name
}

impl Notch {
    pub fn new(g: &Gfx, inst: HINSTANCE) -> Result<Notch> {
        let mon = monitors()[0];
        unsafe {
            let class = w!("LedgeGrabNotch");
            RegisterClassW(&WNDCLASSW {
                style: CS_DBLCLKS,
                lpfnWndProc: Some(crate::wndproc),
                hInstance: inst,
                lpszClassName: class,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            });
            let make = |ex, title| {
                CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | ex,
                    class,
                    title,
                    WS_POPUP,
                    0,
                    0,
                    10,
                    10,
                    None,
                    None,
                    Some(inst),
                    None,
                )
            };
            let win = make(WS_EX_TRANSPARENT | WS_EX_LAYERED, w!("Ledge Grab"))?;
            let sensor = make(WINDOW_EX_STYLE(0), w!("Ledge Grab sensor"))?;
            if !testing() {
                let _ = SetWindowDisplayAffinity(win, WDA_EXCLUDEFROMCAPTURE);
            }
            let s = mon.dpi as f32 / 96.0;
            let settings_work = settings_work_area(mon);
            let surf = g.surface(win, (WIN_W * s) as i32, (canvas_height(settings_work, s) * s).ceil() as i32)?;
            Ok(Notch {
                win,
                sensor,
                surf,
                mon,
                s,
                settings_work,
                view: View::Rest,
                prev: None,
                swap: Instant::now(),
                w: Anim::new(210.0),
                h: Anim::new(0.0),
                rad: Anim::new(6.0),
                shift: 0.0,
                hover: None,
                press: None,
                drag: None,
                sel: Vec::new(),
                more: false,
                scroll: Anim::new(0.0),
                apps_scroll: 0.0,
                just_opened_app: false,
                lift: HashMap::new(),
                    thumbs: HashMap::new(),
                thumb_order: VecDeque::new(),
                missing_thumbs: HashSet::new(),
                was_animating: false,
                copied: None,
                captured: None,
                failed: None,
                recording: None,
                modal: false,
                rec: None,
                hidden: false,
                dirty: true,
                working: false,
                tracking: false,
                open_dwell: Dwell::default(),
                close_grace: Dwell::default(),
                mouse: (0.0, 0.0),
                born: Instant::now(),
                queue_ui: None,
                search: None,
                search_query: String::new(),
                search_cursor: None,
                search_failed: false,
            })
        }
    }

    pub fn start(&mut self) {
        self.h.go(9.0, 0.5, Curve::Emphasized);
        unsafe {
            let _ = ShowWindow(self.win, SW_SHOWNOACTIVATE);
            let _ = ShowWindow(self.sensor, SW_SHOWNOACTIVATE);
        }
        self.place();
    }

    fn view_scale(&self, view: View) -> f32 {
        if view == View::Settings { settings_fit(self.settings_work, self.s) } else { 1.0 }
    }

    fn top_px(&self) -> i32 {
        if self.view == View::Settings { self.settings_work.top } else { self.mon.rect.top }
    }

    fn center_px(&self) -> i32 {
        let center = (self.mon.rect.left + self.mon.rect.right) / 2 + (self.shift * self.s) as i32;
        if self.view != View::Settings {
            return center;
        }
        let work = self.settings_work;
        let k = self.view_scale(self.view);
        let half = (((SETTINGS_W * 0.5 * k + island_ear(k)) * self.s).ceil() as i32)
            .min((work.right - work.left).max(0) / 2);
        center.clamp(work.left + half, work.right.max(work.left) - half)
    }

    /// Screen rectangle of the island at its current target size.
    pub fn island_px(&self) -> RECT {
        let (w, h) = (self.w.to * self.s, self.h.to * self.s);
        let l = self.center_px() - (w / 2.0) as i32;
        let top = self.top_px();
        let bottom = top + h.ceil() as i32;
        let bottom = if self.view == View::Settings { bottom.min(self.settings_work.bottom) } else { bottom };
        RECT { left: l, top, right: l + w as i32, bottom }
    }

    /// Where a new shot lands, in screen pixels.
    pub fn landing(&self) -> RECT {
        let (w, h) = (TILE.0 * self.s, TILE.1 * self.s);
        let l = self.center_px() - (w / 2.0) as i32;
        let t = self.mon.rect.top + (PAD * self.s) as i32;
        RECT { left: l, top: t, right: l + w as i32, bottom: t + h as i32 }
    }

    fn place(&mut self) {
        let r = self.island_px();
        let ww = (WIN_W * self.s) as i32;
        unsafe {
            let _ = SetWindowPos(
                self.win,
                Some(HWND_TOPMOST),
                self.center_px() - ww / 2,
                self.top_px(),
                ww,
                (canvas_height(self.settings_work, self.s) * self.s).ceil() as i32,
                SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.sensor,
                Some(HWND_TOPMOST),
                r.left,
                r.top,
                r.right - r.left,
                (r.bottom - r.top).max(4),
                SWP_NOACTIVATE,
            );
        }
        if let Some(edit) = &mut self.search {
            edit.place(r, self.mon.dpi, PAD, !self.hidden);
        }
        self.dirty = true;
    }

    /// Monitor layout, DPI, or Personal Desk changed.
    pub fn adapt(&mut self, _g: &Gfx, desk: bool) {
        let Some(mon) = monitors().first().copied() else { return };
        let shift = if desk { DESK_SHIFT } else { 0.0 };
        let work = settings_work_area(mon);
        let moved = mon.rect != self.mon.rect || mon.dpi != self.mon.dpi || work != self.settings_work;
        if moved {
            let old_height = (canvas_height(self.settings_work, self.s) * self.s).ceil() as i32;
            let old_scale = self.s;
            self.mon = mon;
            self.settings_work = work;
            self.s = mon.dpi as f32 / 96.0;
            let height = (canvas_height(work, self.s) * self.s).ceil() as i32;
            if height != old_height || self.s != old_scale {
                let _ = self.surf.resize((WIN_W * self.s) as i32, height);
            }
            if self.view == View::Settings {
                let k = self.view_scale(self.view);
                self.w.jump(SETTINGS_W * k);
                self.h.jump(SETTINGS_H * k);
                self.rad.jump(28.0 * k);
                self.press = None;
                self.set_hover(None);
            }
        }
        if moved || shift != self.shift {
            self.cancel_open();
            self.cancel_close();
            self.shift = shift;
            self.place();
            self.sync_auto_close();
        }
    }

    pub fn hide(&mut self, on: bool) {
        if self.hidden != on {
            self.hidden = on;
            self.cancel_open();
            self.cancel_close();
            unsafe {
                for h in [self.win, self.sensor] {
                    let _ = ShowWindow(h, if on { SW_HIDE } else { SW_SHOWNOACTIVATE });
                }
            }
            self.place();
            self.sync_auto_close();
        }
    }

    /// Keep above other topmost windows.
    pub fn raise(&self) {
        unsafe {
            for h in [self.win, self.sensor] {
                let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    pub fn show(&mut self, g: &Gfx, st: &Store, v: View) {
        let v = match v {
            View::Rest if self.rec.is_some() => View::Rec,
            View::Rest if self.queue_ui.is_some() => View::Queue,
            View::Queue if self.queue_ui.is_none() => View::Rest,
            v => v,
        };
        if v != View::Shelf {
            self.close_search(st);
        }
        let (w, h, r) = size(g, st, v);
        let k = self.view_scale(v);
        let (w, mut h, r) = (w * k, h * k, r * k);
        if self.search.is_some() && v == View::Shelf {
            h += SEARCH_TOP;
        }
        let same = std::mem::discriminant(&v) == std::mem::discriminant(&self.view)
            && !matches!(v, View::Flash(_) | View::Count(_));
        if !same {
            self.cancel_open();
            self.cancel_close();
            self.prev = Some(self.view);
            self.swap = Instant::now();
            self.more = false;
            if matches!(v, View::Rest | View::Rec | View::Queue) {
                self.sel.clear();
                self.scroll.jump(0.0);
                self.recording = None;
            }
        }
        self.view = v;
        let grow = w * h >= self.w.to * self.h.to;
        if matches!(v, View::Flash(_)) {
            self.w.go(w, 0.50, Curve::Spring);
            self.h.go(h, 0.50, Curve::Spring);
            self.rad.go(r, 0.42, Curve::Emphasized);
        } else {
            let (d, c) = if grow { (0.52, Curve::Emphasized) } else { (0.40, Curve::Standard) };
            self.w.go(w, d, c);
            self.h.go(h, d, c);
            self.rad.go(r, d, c);
        }
        self.set_hover(None);
        self.clamp_scroll(st);
        crate::set_notch_hook(self.expanded());
        self.place();
        self.sync_auto_close();
    }

    pub fn close_search(&mut self, st: &Store) -> bool {
        if let Some(edit) = self.search.take() {
            edit.close();
            st.clear_search();
            self.search_query.clear();
            self.search_cursor = None;
            self.search_failed = false;
            return true;
        }
        false
    }

    fn open_search(&mut self, app: &mut App) {
        if self.view != View::Shelf || !app.store.search_enabled {
            return;
        }
        if self.search.is_none() {
            match SearchEdit::new(self.sensor, app.store.filter == Filter::Hidden, self.mon.dpi) {
                Ok(edit) => self.search = Some(edit),
                Err(_) => {
                    self.fail();
                    return;
                }
            }
            if app.store.filter != Filter::Hidden {
                app.store.filter = Filter::All;
            }
            self.sel.clear();
            self.more = false;
            self.scroll.jump(0.0);
            self.show(&app.g, &app.store, View::Shelf);
        }
        if let Some(edit) = &self.search {
            edit.focus();
        }
        self.sync_auto_close();
    }

    fn search_focused(&self) -> bool {
        self.search.as_ref().is_some_and(|edit| unsafe {
            GetForegroundWindow() == edit.host && GetFocus() == edit.edit
        })
    }

    pub fn search_key(&self, msg: &MSG) -> bool {
        let Some(edit) = self.search.as_ref().filter(|s| s.edit == msg.hwnd) else { return false };
        if !self.search_focused() || edit.ime_active() {
            return false;
        }
        unsafe {
            let down = |key: VIRTUAL_KEY| GetKeyState(key.0 as i32) < 0;
            if down(VK_MENU) || down(VK_LWIN) || down(VK_RWIN) {
                return false; // Includes AltGr.
            }
            let key = VIRTUAL_KEY(msg.wParam.0 as u16);
            if down(VK_CONTROL) {
                match key {
                    VK_A | VK_F => edit.select_all(),
                    VK_BACK if !down(VK_SHIFT) => edit.delete_previous_word(),
                    _ => return false,
                }
                // Don't translate Ctrl+Backspace into a second native DEL.
                return true;
            }
            if down(VK_SHIFT) {
                return false;
            }
            let action = match key {
                VK_ESCAPE => 3,
                VK_UP => 4,
                VK_DOWN => 5,
                VK_RETURN => 6,
                _ => return false, // The normal EDIT handles Left/Right and text.
            };
            // Holding Esc clears only once; holding Return never reopens a shot.
            if matches!(action, 3 | 6) && msg.lParam.0 & (1 << 30) != 0 {
                return true;
            }
            PostMessageW(Some(self.sensor), crate::WM_SEARCH_EDIT, WPARAM(action), LPARAM(edit.host.0 as isize)).is_ok()
        }
    }

    fn update_search_query(&mut self, app: &App, query: String) {
        if self.search_query == query {
            return;
        }
        self.search_query = query;
        self.search_cursor = None;
        self.sel.clear();
        self.more = false;
        self.scroll.jump(0.0);
        if self.search_query.is_empty() {
            app.store.clear_search();
            self.search_failed = false;
            self.refresh(&app.g, &app.store);
        } else {
            self.refresh_search(app);
        }
    }

    fn close_search_to_shelf(&mut self, app: &App) {
        self.close_search(&app.store);
        self.sel.clear();
        self.scroll.jump(0.0);
        self.show(&app.g, &app.store, View::Shelf);
    }

    pub fn search_message(&mut self, app: &mut App, action: usize, host: HWND) {
        let Some(edit) = self.search.as_ref().filter(|s| s.host == host) else { return };
        match action {
            0 => self.update_search_query(app, edit.query()),
            1 => self.close_search_to_shelf(app), // Explicit close of the native search window.
            3..=6 if self.search_focused() && !edit.ime_active() => {
                let query = edit.query();
                if action == 3 {
                    if query.is_empty() {
                        self.close_search_to_shelf(app);
                    } else {
                        edit.clear();
                        self.update_search_query(app, String::new());
                    }
                    return;
                }
                self.update_search_query(app, query);
                if self.search_query.trim().is_empty() || self.search_failed {
                    return;
                }
                let hits = app.store.shelf();
                if action == 6 {
                    // Never open a replacement occupying the old slot. Recheck
                    // current order/scope, the stable ID, and the path at use.
                    let path = self.search_cursor.filter(|id| search_index(&hits, *id).is_some())
                        .and_then(|id| app.store.get(id)).map(|item| &item.path);
                    if let Some(path) = path.filter(|p| p.is_file()) {
                        crate::clip::open_file(path);
                    } else {
                        self.search_cursor = None;
                        self.dirty = true;
                    }
                } else {
                    self.search_cursor = step_search(&hits, self.search_cursor, action == 5);
                    self.reveal_search_cursor(&hits);
                    self.dirty = true;
                }
            }
            _ => self.sync_auto_close(),
        }
    }

    fn reveal_search_cursor(&mut self, hits: &[Vec<i64>]) {
        let Some(i) = self.search_cursor.and_then(|id| search_index(hits, id)) else {
            self.search_cursor = None;
            return;
        };
        let target = search_scroll(i, self.scroll.to);
        if target != self.scroll.to {
            self.scroll.jump(target);
        }
    }

    pub fn refresh_search(&mut self, app: &App) {
        if self.search.is_some() && !self.search_query.is_empty() {
            self.search_failed = app.store.search_shelf(&self.search_query).is_err();
            let hits = app.store.shelf();
            self.sel.retain(|id| hits.iter().any(|g| g.contains(id)));
            self.refresh(&app.g, &app.store);
        }
    }

    pub fn refresh(&mut self, g: &Gfx, st: &Store) {
        self.sel.retain(|i| st.get(*i).is_some());
        self.thumbs.retain(|i, _| st.get(*i).is_some());
        self.thumb_order.retain(|i| self.thumbs.contains_key(i));
        self.missing_thumbs.retain(|i| st.get(*i).is_some());
        self.lift.retain(|i, _| st.get(*i).is_some());
        if self.search_cursor.is_some() {
            self.reveal_search_cursor(&st.shelf());
        }
        self.show(g, st, self.view);
    }

    pub fn flash(&mut self, g: &Gfx, st: &Store, id: i64) {
        self.captured = Some((id, Instant::now()));
        if st.get(id).is_some_and(|i| i.hidden) {
            // No thumbnail upload or Flash view in save-only mode. The rim
            // pulse is still useful confirmation that a capture was taken.
            if !self.expanded() {
                self.show(g, st, View::Rest);
            } else if self.view == View::Shelf && st.filter == Filter::Hidden {
                self.refresh(g, st);
            }
            self.dirty = true;
            return;
        }
        match self.view {
            View::Rest | View::Flash(_) | View::Count(_) | View::Done | View::Rec => {
                self.show(g, st, View::Flash(id));
                unsafe {
                    SetTimer(Some(self.sensor), T_FLASH, 1500, None);
                }
            }
            _ => self.refresh(g, st),
        }
    }

    pub fn pdf_error(&mut self, g: &Gfx, st: &Store, title: &'static str, hint: &'static str) {
        crate::note(&format!("Scroll PDF: {title} | {hint}"));
        self.hide(false);
        self.show(g, st, View::PdfError(title, hint));
    }

    pub fn pdf_saved(&mut self, g: &Gfx, st: &Store, id: i64, partial: Option<(&'static str, &'static str)>) {
        self.hide(false);
        self.show(g, st, View::PdfSaved(id, partial));
        if partial.is_none() {
            unsafe { SetTimer(Some(self.sensor), T_FLASH, 5000, None); }
        }
    }

    /// Something didn't work and the user should know what and what to do.
    pub fn notice(&mut self, g: &Gfx, st: &Store, title: &'static str, hint: &'static str) {
        crate::note(&format!("Notice: {title} | {hint}"));
        self.hide(false);
        self.show(g, st, View::PdfError(title, hint));
    }

    /// Report a clipboard write: a check when it worked, the reason when it didn't.
    pub fn copied_or_not(&mut self, g: &Gfx, st: &Store, r: crate::clip::Set) {
        match r {
            crate::clip::Set::Ok => self.done(g, st),
            r => self.copy_failed(g, st, r),
        }
    }

    pub fn copy_failed(&mut self, g: &Gfx, st: &Store, r: crate::clip::Set) {
        match r {
            crate::clip::Set::Ok => {}
            crate::clip::Set::Busy => self.notice(g, st, "Not copied",
                "Clipboard busy or file missing. The clipboard keeps what it had; try again."),
            crate::clip::Set::Cleared => self.notice(g, st, "Not copied",
                "The image couldn't be placed and the clipboard is now empty. Try again."),
        }
    }

    /// Follow Sequential Copy starting, advancing, stalling or ending.
    pub fn sync_queue(&mut self, g: &Gfx, st: &Store) {
        let now = crate::queue_view();
        if now == self.queue_ui {
            return;
        }
        let was = std::mem::replace(&mut self.queue_ui, now);
        match (was.is_some(), now.is_some(), self.view) {
            (false, true, View::Rest) => self.show(g, st, View::Rest),
            (true, false, View::Queue) => self.show(g, st, View::Rest),
            _ => self.dirty = true,
        }
    }

    pub fn done(&mut self, g: &Gfx, st: &Store) {
        self.show(g, st, View::Done);
        unsafe {
            SetTimer(Some(self.sensor), T_FLASH, 900, None);
        }
    }

    pub fn expanded(&self) -> bool {
        matches!(self.view, View::Peek | View::Shelf | View::Menu | View::Settings)
    }

    pub fn mark_copied(&mut self, id: i64) {
        self.copied = Some((id, Instant::now()));
        self.dirty = true;
    }

    /// Something didn't work: one red blink, no words.
    pub fn fail(&mut self) {
        self.failed = Some(Instant::now());
        self.dirty = true;
    }

    pub fn repaint(&mut self) {
        self.dirty = true;
    }

    /// Keep the last viewport warm so repeated short visits don't re-decode it.
    pub fn trim(&mut self, st: &Store) {
        let mut keep: HashSet<i64> = self.thumb_order.iter().rev().take(THUMB_WARM_LIMIT).copied().collect();
        keep.extend(st.recent().iter().take(3).map(|g| g[0]));
        self.thumbs.retain(|i, _| keep.contains(i));
        self.thumb_order.retain(|i| keep.contains(i));
    }

    fn touch_thumb(&mut self, id: i64) {
        self.thumb_order.retain(|&i| i != id);
        self.thumb_order.push_back(id);
    }

    fn max_scroll(&self, st: &Store) -> f32 {
        let rows = st.shelf().len().div_ceil(COLS);
        rows.saturating_sub(ROWS) as f32 * (TILE.1 + GAP)
    }

    fn clamp_scroll(&mut self, st: &Store) {
        let m = self.max_scroll(st);
        if self.scroll.to > m {
            self.scroll.go(m, 0.3, Curve::Emphasized);
        }
    }

    // ── Layout ─────────────────────────────────────────────────────────────

    fn tile_rects(&self, st: &Store, v: View, now: Instant) -> Vec<(i64, R)> {
        match v {
            View::Peek => st.recent().into_iter().take(3).enumerate()
                .map(|(i, group)| (group[0], R::new(PAD + i as f32 * (TILE.0 + GAP), PAD, TILE.0, TILE.1)))
                .collect(),
            View::Shelf => {
                let scroll = self.scroll.get(now);
                let first_row = ((scroll / (TILE.1 + GAP)).floor() as usize).saturating_sub(1);
                st.shelf().into_iter().enumerate().skip(first_row * COLS).take((ROWS + 3) * COLS)
                    .map(|(i, group)| (group[0], R::new(
                        PAD + (i % COLS) as f32 * (TILE.0 + GAP),
                        PAD + self.search_top() + (i / COLS) as f32 * (TILE.1 + GAP) - scroll,
                        TILE.0, TILE.1)))
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    fn search_top(&self) -> f32 {
        if self.search.is_some() { SEARCH_TOP } else { 0.0 }
    }

    fn shelf_clip(&self, h: f32, w: f32) -> R {
        let top = 8.0 + self.search_top();
        R::new(0.0, top, w, (h - BAR - top).max(0.0))
    }

    fn actions(&self, g: &Gfx, st: &Store) -> Vec<(Btn, &'static str, f32)> {
        let items: Vec<_> = self.sel.iter().filter_map(|i| st.get(*i)).collect();
        let all = |k: Kind| !items.is_empty() && items.iter().all(|i| i.kind == k);
        let many = items.len() > 1;
        let mut v = Vec::new();
        if all(Kind::Shot) {
            v.push((Btn::Merge, if many { "Merge as PDF" } else { "Convert to PDF" }));
            v.push((Btn::Backdrop, "Background"));
            v.push((Btn::Float, "Float"));
        }
        if all(Kind::Clip) {
            v.push((Btn::Gif, "GIF"));
        }
        if many && all(Kind::Shot) {
            v.push((Btn::Queue, "Sequential Copy"));
        }
        let stacks: Vec<i64> = items.iter().map(|i| i.stack).collect();
        let one = !stacks.is_empty() && stacks[0] != 0 && stacks.iter().all(|s| *s == stacks[0]);
        if many && !one {
            v.push((Btn::Stack, "Stack"));
        } else if stacks.iter().any(|s| *s != 0) {
            v.push((Btn::Unstack, "Unstack"));
        }
        v.into_iter().map(|(b, t)| (b, t, g.measure(t, 13.0, 500) + 24.0)).collect()
    }

    fn menu(app_interval: bool, rec: bool) -> Vec<(Btn, &'static str)> {
        let mut v: Vec<(Btn, &'static str)> = [
            (Mode::Region, "Region"),
            (Mode::Screen, "Screen"),
            (Mode::Window, "Window"),
            (Mode::All, "All screens"),
            (Mode::Last, "Last region"),
            (Mode::Scroll, "Scrolling"),
            (Mode::ScrollPdf, "Scroll to PDF"),
            (Mode::Delay, "Delay"),
        ]
        .map(|(m, t)| (Btn::Go(m), t))
        .to_vec();
        v.push(if app_interval { (Btn::Stop, "Stop") } else { (Btn::Go(Mode::Interval), "Interval") });
        v.push(if rec { (Btn::StopRec, "Stop clip") } else { (Btn::Go(Mode::Clip), "Clip") });
        v.push((Btn::Go(Mode::Float), "Float"));
        v.push((Btn::Go(Mode::Text), "Copy text"));
        v.push((Btn::Go(Mode::Color), "Pick color"));
        v.push((Btn::Settings, "Settings"));
        v.push((Btn::Quit, "Quit"));
        v
    }

    fn spots(&self, app: &App, view: View, now: Instant) -> Vec<Spot> {
        let (g, st) = (&app.g, &app.store);
        let (w, h, _) = size(g, st, view);
        let mut v: Vec<Spot> = Vec::new();
        let b = |v: &mut Vec<Spot>, btn, r| v.push(Spot { hit: Hit::B(btn), r });
        match view {
            View::Peek => {
                let buttons = [Btn::Capture, Btn::Open, Btn::OpenFolder, Btn::Settings];
                if st.recent().is_empty() {
                    for (n, k) in buttons.into_iter().enumerate() {
                        b(&mut v, k, R::new(PAD + n as f32 * 44.0, 12.0, 36.0, 36.0));
                    }
                } else {
                    let x = w - PAD - 36.0;
                    for (n, k) in buttons.into_iter().enumerate() {
                        b(&mut v, k, R::new(x, 13.0 + n as f32 * 24.0, 36.0, 22.0));
                    }
                }
                for (id, r) in self.tile_rects(st, view, now) {
                    v.push(Spot { hit: Hit::Tile(id), r });
                }
            }
            View::Shelf => {
                let y = h - 44.0;
                b(&mut v, Btn::Close, R::new(w - PAD - 36.0, y, 36.0, 32.0));
                if self.more && !self.sel.is_empty() {
                    b(&mut v, Btn::More, R::new(PAD, y, 36.0, 32.0));
                    let mut x = PAD + 44.0;
                    for (k, _, tw) in self.actions(g, st) {
                        b(&mut v, k, R::new(x, y, tw, 32.0));
                        x += tw + 5.0;
                    }
                } else {
                    b(&mut v, Btn::Capture, R::new(w - PAD - 78.0, y, 36.0, 32.0));
                    b(&mut v, Btn::Settings, R::new(w - PAD - 120.0, y, 36.0, 32.0));
                    if st.search_enabled {
                        b(&mut v, Btn::Search, R::new(w - PAD - 162.0, y, 36.0, 32.0));
                    }
                    let mut x = PAD;
                    if !self.sel.is_empty() {
                        for k in [Btn::Copy, Btn::Pin, Btn::HideShot, Btn::Delete, Btn::More] {
                            if k == Btn::HideShot && !self.sel.iter().any(|id| st.get(*id).is_some_and(|i| i.kind == Kind::Shot)) {
                                continue;
                            }
                            let width = if k == Btn::HideShot { 58.0 } else { 36.0 };
                            b(&mut v, k, R::new(x, y, width, 32.0));
                            x += width + 6.0;
                        }
                    } else if matches!(st.filter, Filter::App(_)) {
                        b(&mut v, Btn::BackToApps, R::new(x, y, 36.0, 32.0));
                    } else {
                        let f = filters(st);
                        if f.len() > 1 {
                            for (k, t) in f {
                                let tw = g.measure(t, 13.0, 500) + 24.0;
                                b(&mut v, Btn::Filter(k), R::new(x, y, tw, 32.0));
                                x += tw + 5.0;
                            }
                        }
                    }
                }
                let apps = st.filter == Filter::Apps;
                let clip = self.shelf_clip(h, w);
                for (id, r) in self.tile_rects(st, view, now) {
                    if r.y + r.h > clip.y && r.y < clip.y + clip.h {
                        if apps {
                            v.push(Spot { hit: Hit::AppFolder(id), r });
                        } else {
                            v.push(Spot { hit: Hit::Check(id), r: R::new(r.x + r.w - 30.0, r.y, 30.0, 30.0) });
                            v.push(Spot { hit: Hit::Tile(id), r });
                        }
                    }
                }
            }
            View::Menu => {
                let cw = (w - PAD * 2.0 - 8.0) / 2.0;
                for (n, (k, _)) in Self::menu(app.interval.is_some(), app.rec.is_some()).into_iter().enumerate() {
                    let (col, row) = (n / 8, n % 8);
                    b(&mut v, k, R::new(PAD + col as f32 * (cw + 8.0), PAD + row as f32 * 38.0, cw, 36.0));
                }
            }
            View::Settings => {
                let right = w - PAD;
                let row = |n: usize| PAD + n as f32 * SETTINGS_ROW + 2.0;
                for n in 0..4 {
                    b(&mut v, Btn::Key(n), R::new(right - 150.0, row(n), 150.0, 30.0));
                }
                b(&mut v, Btn::Folder, R::new(right - 150.0, row(4), 150.0, 30.0));
                for n in 0..3 {
                    b(&mut v, Btn::Step(n, -1), R::new(right - 150.0, row(5 + n), 36.0, 30.0));
                    b(&mut v, Btn::Step(n, 1), R::new(right - 36.0, row(5 + n), 36.0, 30.0));
                }
                b(&mut v, Btn::History, R::new(right - 48.0, row(8), 48.0, 30.0));
                b(&mut v, Btn::Login, R::new(right - 48.0, row(9), 48.0, 30.0));
                b(&mut v, Btn::SaveOnly, R::new(right - 48.0, row(10), 48.0, 30.0));
                b(&mut v, Btn::PdfOrder(PdfOrder::OldestFirst), R::new(right - 178.0, row(11), 86.0, 30.0));
                b(&mut v, Btn::PdfOrder(PdfOrder::NewestFirst), R::new(right - 86.0, row(11), 86.0, 30.0));
                b(&mut v, Btn::IndexToggle, R::new(right - 48.0, row(12), 48.0, 30.0));
                if st.search_enabled {
                    b(&mut v, Btn::IndexExisting, R::new(right - 190.0, row(12), 134.0, 30.0));
                }
                let fy = h - PAD - 32.0;
                b(&mut v, Btn::Close, R::new(PAD, fy, 36.0, 32.0));
                b(&mut v, Btn::PresetRules, R::new(PAD + 43.0, fy, 120.0, 32.0));
                b(&mut v, Btn::ReloadRules, R::new(PAD + 171.0, fy, 100.0, 32.0));
                b(&mut v, Btn::Quit, R::new(right - 68.0, fy, 68.0, 32.0));
            }
            View::Rec => b(&mut v, Btn::StopRec, R::new(0.0, 0.0, w, h)),
            View::PdfScroll => b(&mut v, Btn::StopPdf, R::new(8.0, 4.0, w - 16.0, h - 8.0)),
            View::PdfSaved(id, None) => b(&mut v, Btn::OpenPdf(id), R::new(8.0, 4.0, w - 16.0, h - 8.0)),
            View::PdfSaved(id, Some(..)) => {
                b(&mut v, Btn::OpenPdf(id), R::new(w - 94.0, 14.0, 56.0, 26.0));
                b(&mut v, Btn::DismissPdfError, R::new(w - 30.0, 12.0, 22.0, 24.0));
            }
            View::PdfError(..) => b(&mut v, Btn::DismissPdfError, R::new(0.0, 0.0, w, h)),
            View::Queue => {
                b(&mut v, Btn::QueueStop, R::new(w - 40.0, 8.0, 32.0, 32.0));
                b(&mut v, Btn::QueueNext, R::new(w - 104.0, 8.0, 58.0, 32.0));
            }
            _ => {}
        }
        v
    }

    fn hit(&self, app: &App, x: f32, y: f32) -> Option<Hit> {
        let k = self.view_scale(self.view);
        self.spots(app, self.view, Instant::now()).into_iter().find(|s| s.r.has(x / k, y / k)).map(|s| s.hit)
    }

    fn drop_at(&self, st: &Store) -> Option<Drop> {
        let d = self.drag.as_ref()?;
        if self.view == View::Shelf && (st.filter == Filter::Apps || self.search.is_some()) {
            return None;
        }
        let (x, y) = self.mouse;
        let rects = self.tile_rects(st, self.view, Instant::now());
        let groups = groups(st, self.view);
        for (n, (id, r)) in rects.iter().enumerate() {
            if r.grow(GAP / 2.0).has(x, y) {
                if d.ids.contains(id) {
                    return None;
                }
                let k = (x - r.x) / r.w;
                if (0.25..0.75).contains(&k) {
                    return Some(Drop::Onto(*id));
                }
                let at = if k < 0.5 { n } else { n + 1 };
                return Some(Drop::Before(groups.get(at).map(|g| g[0])));
            }
        }
        None
    }

    // ── Drawing ────────────────────────────────────────────────────────────

    fn animating(&self, now: Instant) -> bool {
        self.w.busy(now)
            || self.h.busy(now)
            || self.rad.busy(now)
            || self.scroll.busy(now)
            || self.lift.values().any(|a| a.busy(now))
    }

    pub fn busy(&self, now: Instant) -> bool {
        !self.hidden
            && (self.dirty
                || self.animating(now)
                || self.was_animating
                || self.prev.is_some()
                || self.copied.is_some()
                || self.captured.is_some()
                || self.failed.is_some()
                || self.working
                || (now - self.swap).as_secs_f32() < 0.5)
    }

    pub fn draw_at(&mut self, app: &App, now: Instant) -> Result<()> {
        self.dirty = false;
        // Repaint once at rest as well, so the last submitted pixels snap to
        // the actual animation endpoint rather than the previous vsync sample.
        self.was_animating = self.animating(now);
        self.working = app.jobs > 0;
        let t = (now - self.swap).as_secs_f32();
        let (out, inn) = (t / 0.2, (t - 0.07) / 0.4);
        if out >= 1.0 {
            self.prev = None;
        }
        if self.copied.is_some_and(|c| (now - c.1).as_secs_f32() > 0.9) {
            self.copied = None;
        }
        if self.captured.is_some_and(|c| (now - c.1).as_secs_f32() > 1.45) {
            self.captured = None;
        }
        let (w, h, r) = (self.w.get(now).max(0.0), self.h.get(now).max(0.0), self.rad.get(now).max(0.0));
        let fail = self.failed.map(|f| (now - f).as_secs_f32() / 0.9).filter(|t| *t < 1.0);
        if fail.is_none() {
            self.failed = None;
        }
        let cap_t = self.captured.map(|(_, at)| (now - at).as_secs_f32());
        // Render cached tiles immediately. Stagger cold thumbnail decodes across
        // frames; a large shelf/scroll shouldn't run every decode in one frame.
        let mut need: Vec<i64> = match self.view {
            View::Flash(id) => vec![id],
            View::Queue => self.queue_ui.and_then(|q| q.current).into_iter().collect(),
            View::Shelf if app.store.filter == Filter::Apps => Vec::new(),
            v => self
                .tile_rects(&app.store, v, now)
                .into_iter()
                .filter(|(_, r)| r.y < SHELF_CANVAS_H && r.y + r.h > 0.0)
                .map(|t| t.0)
                .collect(),
        };
        if let Some(drag_id) = self.drag.as_ref().and_then(|d| d.ids.first()).copied().filter(|id| !need.contains(id)) {
            need.insert(0, drag_id);
        }
        let (view, prev, s) = (self.view, self.prev, self.s);
        let mut fresh: Vec<(i64, Frame)> = Vec::new();
        let decode_start = Instant::now();
        let mut attempted = 0;
        for id in need {
            if self.thumbs.contains_key(&id) {
                self.touch_thumb(id);
            } else if !self.missing_thumbs.contains(&id) {
                if attempted > 0 && (attempted >= 2 || decode_start.elapsed() >= THUMB_FRAME_SLICE) {
                    self.dirty = true;
                    continue;
                }
                attempted += 1;
                if let Some(f) = app.store.thumb(id) {
                    fresh.push((id, f));
                } else {
                    // A bad row must not turn an idle notch into a retry loop.
                    self.missing_thumbs.insert(id);
                }
            }
        }
        let mut loaded = Vec::new();
        let this: *const Notch = self;
        let res = self.surf.frame(&app.g, true, |c| {
            for (id, f) in &fresh {
                if let Ok(b) = c.upload(f) {
                    loaded.push((*id, b));
                }
            }
            // SAFETY: drawing only reads the notch; the surface borrow is the only other use.
            let me = unsafe { &*this };
            let base = Matrix3x2 { M11: s, M12: 0.0, M21: 0.0, M22: s, M31: 0.0, M32: 0.0 };
            c.transform(&base);
            let island = R::new((WIN_W - w) / 2.0, 0.0, w, h);
            if h > 0.5 {
                let ear = island_ear(me.view_scale(view));
                c.island(island, r, ear);
                if let Some(ct) = cap_t.filter(|&ct| ct < 0.72) {
                    let p = ct / 0.72;
                    let pulse = (1.0 - p).powi(2);
                    c.island_rim(island, r, ear, 1.8, BLUE, 0.75 * pulse);
                    c.island_rim(island, r, ear, 0.9, INK, 0.45 * pulse);
                }
            }
            c.clip(island, || {
                let fade_bounds = R::new(-EAR, 0.0, WIN_W + 2.0 * EAR, SETTINGS_H);
                let shifted = |v: View| {
                    let (tw, _, _) = size(&app.g, &app.store, v);
                    let k = me.view_scale(v);
                    Matrix3x2 { M11: s * k, M22: s * k, M31: (WIN_W - tw * k) / 2.0 * s, ..base }
                };
                if let (Some(p), true) = (prev, out < 1.0) {
                    let k = Curve::Standard.at(out);
                    c.transform(&shifted(p));
                    c.fade(fade_bounds, 1.0 - k, |c| me.content(c, app, p, now, &loaded, false));
                }
                if inn > 0.0 {
                    let k = Curve::Emphasized.at(inn);
                    c.transform(&shifted(view));
                    c.fade(fade_bounds, k, |c| me.content(c, app, view, now, &loaded, true));
                }
                c.transform(&base);
                if let Some(ct) = cap_t.filter(|&ct| ct < 0.58) {
                    let p = ct / 0.58;
                    let k = Curve::Emphasized.at(p);
                    let fade = (1.0 - p).powi(2);
                    let bw = (20.0 + (island.w - 48.0).max(16.0) * k).min(island.w - 24.0);
                    c.fill(R::new(island.cx() - bw / 2.0, island.y + island.h - 4.5, bw, 2.5), 1.25, BLUE, 0.85 * fade);
                    c.fill(R::new(island.cx() - bw * 0.3, island.y + island.h - 4.5, bw * 0.6, 2.5), 1.25, INK, 0.65 * fade);
                }
                if me.working {
                    let t = (now - me.born).as_secs_f32() * 0.9 % 1.0;
                    let k = (t * std::f32::consts::PI).sin();
                    let x = island.x + 16.0 + (island.w - 32.0 - 34.0) * Curve::Standard.at(t);
                    c.fill(R::new(x, island.y + island.h - 4.0, 34.0, 2.0), 1.0, INK, 0.8 * k);
                }
                if let Some(t) = fail {
                    let k = (t * std::f32::consts::PI * 2.0).sin().abs();
                    c.fill(R::new(island.cx() - 24.0, island.y + island.h - 5.0, 48.0, 3.0), 1.5, RED, k);
                }
            });
        });
        for (id, _) in &fresh {
            if !loaded.iter().any(|(uploaded, _)| uploaded == id) {
                self.missing_thumbs.insert(*id);
            }
        }
        for (id, bitmap) in loaded {
            self.thumbs.insert(id, bitmap);
            self.touch_thumb(id);
        }
        while self.thumbs.len() > THUMB_CACHE_LIMIT {
            let Some(id) = self.thumb_order.pop_front() else { break };
            self.thumbs.remove(&id);
        }
        res
    }

    fn content(&self, c: &Canvas, app: &App, v: View, now: Instant, extra: &[(i64, ID2D1Bitmap1)], live: bool) {
        let (w, h, _) = size(&app.g, &app.store, v);
        let hover = |b: Btn| live && self.hover == Some(Hit::B(b));
        let down = |b: Btn| live && matches!(self.press, Some((Hit::B(x), ..)) if x == b);
        let spots = self.spots(app, v, now);
        let at = |b: Btn| spots.iter().find(|s| s.hit == Hit::B(b)).map(|s| s.r);
        let round = |b: Btn, glyph: u16, hex: u32| {
            if let Some(r) = at(b) {
                let r2 = if down(b) { r.scale(0.94) } else { r };
                c.fill(r2, r2.h / 2.0, if hover(b) { PILL_HOVER } else { PILL }, 1.0);
                let sz = (r2.h * 0.48).clamp(12.5, 15.0);
                c.icon(glyph, r2, sz, hex, 1.0);
            }
        };
        let pill = |b: Btn, text: &str, hex: u32| {
            if let Some(r) = at(b) {
                let r2 = if down(b) { r.scale(0.97) } else { r };
                c.fill(r2, r2.h / 2.0, if hover(b) { PILL_HOVER } else { PILL }, 1.0);
                c.text(text, r2, 13.0, hex, 1.0, Align::Center);
            }
        };
        match v {
            View::Rest => {
                if app.interval.is_some() {
                    c.circle(w / 2.0, h / 2.0, 2.2, RED, 1.0);
                }
                if app.store.settings.save_only {
                    c.circle(w - 20.0, h / 2.0, 2.0, DIM, 0.92);
                }
                // One dot per screenshot on the shelf, newest first; brighter is
                // more recent. Hidden and save-only shots don't count.
                let (dots, more) = shelf_dots(&app.store, crate::store::now_ms());
                let mut x = 15.0;
                for age in &dots {
                    let (hex, a) = match age {
                        Age::Fresh => (INK, 1.0),
                        Age::Today => (DIM, 0.95),
                        Age::Older => (DIM, 0.5),
                    };
                    c.circle(x, h / 2.0, 1.7, hex, a);
                    x += 6.0;
                }
                if more {
                    c.text_w("+", R::new(x - 3.0, -1.0, 10.0, h + 2.0), 8.0, 600, DIM, 0.9, Align::Left);
                }
            }
            View::Rec => {
                let s = self.rec.map_or(0, |t| (now - t).as_secs() as i64);
                let r = R::new(16.0, h / 2.0 - 6.0, 12.0, 12.0);
                if hover(Btn::StopRec) {
                    c.fill(r, 2.5, RED, 1.0);
                } else {
                    let t = self.rec.map_or(0.0, |t| (now - t).as_secs_f32());
                    c.circle(r.cx(), r.cy(), 5.0, RED, 0.65 + 0.35 * (t * std::f32::consts::PI).cos().abs());
                }
                c.text_w(&clock(s), R::new(0.0, 0.0, w - 18.0, h), 14.0, 600, INK, 1.0, Align::Right);
            }
            View::PdfScroll => {
                let label = if app.scroll_pdf_stopping() { "Saving PDF…" } else { "Scroll to PDF   ·   Stop & Save" };
                pill(Btn::StopPdf, label, INK);
            }
            View::PdfSaved(id, None) => {
                pill(Btn::OpenPdf(id), "PDF saved   ·   Open", INK);
            }
            View::PdfSaved(id, Some((title, hint))) => {
                c.circle(19.0, 23.0, 4.0, 0xf5a524, 1.0);
                c.text_w(title, R::new(31.0, 10.0, w - 130.0, 24.0), 14.0, 650, INK, 1.0, Align::Left);
                c.text_wrap(hint, R::new(18.0, 35.0, w - 36.0, h - 42.0), 12.0, DIM, 1.0, Align::Left);
                pill(Btn::OpenPdf(id), "Open", INK);
                c.text("×", R::new(w - 27.0, 12.0, 21.0, 22.0), 15.0, DIM, 1.0, Align::Center);
            }
            View::PdfError(title, hint) => {
                c.circle(19.0, 23.0, 4.0, RED, 1.0);
                c.text_w(title, R::new(31.0, 10.0, w - 62.0, 24.0), 14.0, 650, INK, 1.0, Align::Left);
                c.text_wrap(hint, R::new(18.0, 35.0, w - 36.0, h - 42.0), 12.0, DIM, 1.0, Align::Left);
                c.text("×", R::new(w - 27.0, 8.0, 21.0, 22.0), 15.0, DIM, 1.0, Align::Center);
            }
            View::Queue => {
                let Some(q) = self.queue_ui else { return };
                let thumb = R::new(10.0, 7.0, 54.0, 34.0);
                c.fill(thumb, 6.0, CARD, 1.0);
                if let Some(b) = q.current.and_then(|id| self.bitmap(id, extra)) {
                    if q.stall != Some(crate::paste_queue::Stall::Missing) {
                        c.image_round(b, thumb, 6.0, 1.0);
                    }
                }
                c.stroke(thumb.grow(-0.5), 5.5, 1.0, INK, 0.12);
                let (title, hint) = queue_text(&q);
                let tx = thumb.x + thumb.w + 10.0;
                let tw = at(Btn::QueueNext).map_or(w - tx, |r| r.x - tx - 6.0);
                let color = if q.stall.is_some() { RED } else { INK };
                c.text_w(&fitted(&app.g, &title, 13.0, tw), R::new(tx, 6.0, tw, 20.0), 13.0, 600, color, 1.0, Align::Left);
                c.text(&fitted(&app.g, hint, 11.0, tw), R::new(tx, 25.0, tw, 16.0), 11.0, DIM, 1.0, Align::Left);
                let next = match q.stall {
                    Some(crate::paste_queue::Stall::Missing) => "Skip",
                    Some(crate::paste_queue::Stall::Busy) => "Retry",
                    _ => "Next",
                };
                pill(Btn::QueueNext, next, INK);
                round(Btn::QueueStop, glyph::CLOSE, INK);
            }
            View::Flash(id) => {
                let dy = match self.captured {
                    Some((cid, at)) if cid == id => {
                        let k = Curve::Spring.at(((now - at).as_secs_f32() / 0.46).min(1.0));
                        -8.0 * (1.0 - k)
                    }
                    _ => 0.0,
                };
                self.tile(c, app, id, R::new(PAD, PAD + dy, TILE.0, TILE.1), now, extra, false, 1.0);
            }
            View::Count(n) => {
                c.text_w(&n.to_string(), R::new(0.0, 0.0, w, h), 22.0, 600, INK, 1.0, Align::Center);
            }
            View::Done => c.icon(glyph::CHECK, R::new(0.0, 0.0, w, h), 18.0, INK, 1.0),
            View::Peek => {
                for (id, r) in self.tile_rects(&app.store, v, now) {
                    self.tile(c, app, id, r, now, extra, false, 1.0);
                }
                round(Btn::Capture, glyph::ADD, INK);
                round(Btn::Open, glyph::DOWN, INK);
                round(Btn::OpenFolder, glyph::FOLDER, INK);
                if let (true, Some(r)) = (app.store.settings.save_only, at(Btn::OpenFolder)) {
                    c.circle(r.x + r.w - 5.5, r.y + 5.5, 2.0, GREEN, 0.95);
                }
                round(Btn::Settings, glyph::GEAR, INK);
                self.drag_layer(c, app, v, now, extra, live);
            }
            View::Shelf => {
                let clip = self.shelf_clip(h, w);
                c.clip(clip, || {
                    let app_folders = app.store.filter == Filter::Apps;
                    let rects = self.tile_rects(&app.store, v, now);
                    if app_folders {
                        let folders = app.store.shelf();
                        for (id, r) in rects {
                            if r.y + r.h > clip.y && r.y < clip.y + clip.h {
                                if let Some(folder) = folders.iter().find(|f| f[0] == id) {
                                    self.app_folder(c, app, (id, folder.len()), r, live);
                                }
                            }
                        }
                    } else {
                        if rects.is_empty() {
                            let label = if self.search_failed { "Search unavailable" }
                            else if self.search.is_some() && !self.search_query.trim().is_empty() {
                                "No matching screenshots"
                            } else {
                                match app.store.filter {
                                    Filter::App(_) => "No visible captures in this folder",
                                    Filter::Hidden => "No hidden screenshots",
                                    Filter::Clips => "No clips yet",
                                    _ => "No visible captures yet",
                                }
                            };
                            c.text(label, clip, 14.0, DIM, 1.0, Align::Center);
                        }
                        for (id, r) in rects {
                            if r.y + r.h > clip.y - 8.0 && r.y < clip.y + clip.h {
                                self.tile(c, app, id, r, now, extra, true, 1.0);
                            }
                        }
                    }
                });
                let m = self.max_scroll(&app.store);
                if m > 0.0 && live {
                    let track = clip.h - 24.0;
                    let th = track * clip.h / (clip.h + m);
                    let y = clip.y + 12.0 + (track - th) * (self.scroll.get(now) / m);
                    c.fill(R::new(w - 8.0, y, 3.0, th), 1.5, INK, 0.22);
                }
                round(Btn::Settings, glyph::GEAR, INK);
                round(Btn::Capture, glyph::ADD, INK);
                round(Btn::Close, glyph::UP, INK);
                round(Btn::Search, if self.search.is_some() { glyph::CLOSE } else { 0xE721 }, INK);
                if live {
                    let pinned = self.sel.iter().all(|i| app.store.get(*i).is_some_and(|i| i.pinned));
                    round(Btn::Copy, glyph::COPY, INK);
                    round(Btn::Pin, if pinned { glyph::UNPIN } else { glyph::PIN }, INK);
                    pill(Btn::HideShot, if app.store.filter == Filter::Hidden { "Show" } else { "Hide" }, INK);
                    round(Btn::Delete, glyph::TRASH, if hover(Btn::Delete) { RED } else { INK });
                    round(Btn::More, if self.more { glyph::BACK } else { glyph::NEXT }, INK);
                    for (b, t, _) in self.actions(&app.g, &app.store) {
                        pill(b, t, INK);
                    }
                }
                if let (Filter::App(name), true) = (&app.store.filter, self.sel.is_empty()) {
                    round(Btn::BackToApps, glyph::BACK, INK);
                    if let Some(r) = at(Btn::BackToApps) {
                        let name = fitted(&app.g, folder_name(name), 13.0, 260.0);
                        c.text(&name, R::new(r.x + 46.0, r.y, 260.0, r.h), 13.0, INK, 1.0, Align::Left);
                    }
                } else {
                    let now_on = match app.store.filter {
                        Filter::All => 0,
                        Filter::Clips => 1,
                        Filter::Hidden => 3,
                        _ => 2,
                    };
                    for (k, t) in filters(&app.store) {
                        if let Some(r) = at(Btn::Filter(k)) {
                            let b = Btn::Filter(k);
                            let r2 = if down(b) { r.scale(0.97) } else { r };
                            let bg = if k == now_on { INK } else if hover(b) { PILL_HOVER } else { PILL };
                            c.fill(r2, r2.h / 2.0, bg, 1.0);
                            c.text(t, r2, 13.0, if k == now_on { BLACK } else { INK }, 1.0, Align::Center);
                        }
                    }
                }
                self.drag_layer(c, app, v, now, extra, live);
            }
            View::Menu => {
                for (b, t) in Self::menu(app.interval.is_some(), app.rec.is_some()) {
                    if let Some(r) = at(b) {
                        if hover(b) {
                            c.fill(r, 12.0, TAB, 1.0);
                        }
                        let hex = if matches!(b, Btn::Settings | Btn::Quit) { DIM } else { INK };
                        c.text(t, R::new(r.x + 14.0, r.y, r.w, r.h), 14.0, if matches!(b, Btn::Stop | Btn::StopRec) { RED } else { hex }, 1.0, Align::Left);
                        let key = match b {
                            Btn::Go(Mode::Region) => app.store.settings.region,
                            Btn::Go(Mode::Screen) => app.store.settings.screen,
                            Btn::Go(Mode::Window) => app.store.settings.window,
                            Btn::Go(Mode::Clip) => app.store.settings.clip,
                            _ => continue,
                        };
                        if key.1 != 0 {
                            c.text(&key_name(key), R::new(r.x, r.y, r.w - 14.0, r.h), 12.0, DIM, 1.0, Align::Right);
                        }
                    }
                }
            }
            View::Settings => {
                let s = &app.store.settings;
                let rows = [
                    "Region",
                    "Screen",
                    "Window",
                    "Clip",
                    "Folder",
                    "Keep",
                    "Delay",
                    "Interval",
                    "Copied images",
                    "Launch at login",
                    "Save screenshots without preview",
                    "PDF page order",
                ];
                for (n, t) in rows.iter().enumerate() {
                    let y = PAD + n as f32 * SETTINGS_ROW;
                    c.text(t, R::new(PAD + 6.0, y, 240.0, SETTINGS_ROW), 14.0, INK, 1.0, Align::Left);
                }
                for (n, k) in s.keys().into_iter().enumerate() {
                    let name = if self.recording == Some(n) { "Press keys".into() } else { key_name(k) };
                    let hex = if self.recording == Some(n) {
                        BLUE
                    } else if app.hot[n] || k.1 == 0 {
                        INK
                    } else {
                        RED
                    };
                    pill(Btn::Key(n), &name, hex);
                }
                let folder = s.folder.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                let folder: String = if folder.chars().count() > 18 {
                    folder.chars().take(17).chain(['…']).collect()
                } else {
                    folder
                };
                pill(Btn::Folder, &folder, INK);
                let vals = [plural(s.keep_days, "day"), format!("{} s", s.delay), span(s.interval)];
                for (n, t) in vals.iter().enumerate() {
                    if let (Some(a), Some(b)) = (at(Btn::Step(n, -1)), at(Btn::Step(n, 1))) {
                        c.text(t, R::new(a.x + a.w, a.y, b.x - a.x - a.w, a.h), 13.0, INK, 1.0, Align::Center);
                    }
                    for d in [-1, 1] {
                        if let Some(r) = at(Btn::Step(n, d)) {
                            c.fill(r, 15.0, if hover(Btn::Step(n, d)) { PILL_HOVER } else { PILL }, 1.0);
                            c.icon(if d < 0 { 0xE738 } else { glyph::ADD }, r, 12.0, INK, 1.0);
                        }
                    }
                }
                if let Some(r) = at(Btn::IndexToggle) {
                    let x = PAD + 6.0;
                    let label = "Offline OCR index";
                    c.text(label, R::new(x, r.y - 2.0, 155.0, 18.0), 13.0, INK, 1.0, Align::Left);
                    let status = app.store.preset_error.clone().unwrap_or_else(|| app.ocr_status());
                    if !status.is_empty() || app.store.search_enabled {
                        let status = if status.is_empty() { "Switch off to clear".into() } else { status };
                        let limit = if app.store.search_enabled { 150.0 } else { 250.0 };
                        let ink = if app.store.preset_error.is_some() { RED } else { DIM };
                        c.text(&fitted(&app.g, &status, 10.0, limit), R::new(x, r.y + 15.0, limit, 14.0), 10.0, ink, 1.0, Align::Left);
                    }
                }
                pill(Btn::IndexExisting, if app.ocr_backfilling() { "Indexing…" } else { "Index existing shots" }, INK);
                for (b, on) in [(Btn::History, s.history), (Btn::Login, app.login), (Btn::SaveOnly, s.save_only),
                    (Btn::IndexToggle, app.store.search_enabled)] {
                    let Some(r) = at(b) else { continue };
                    let t = R::new(r.x, r.y + 2.0, 46.0, 26.0);
                    c.fill(t, 13.0, if on { INK } else { PILL_HOVER }, 1.0);
                    c.circle(if on { t.x + 33.0 } else { t.x + 13.0 }, t.cy(), 9.5, if on { BLACK } else { DIM }, 1.0);
                }
                for (order, label) in [(PdfOrder::OldestFirst, "Oldest first"), (PdfOrder::NewestFirst, "Newest first")] {
                    let b = Btn::PdfOrder(order);
                    if order == s.pdf_order {
                        if let Some(r) = at(b) {
                            c.fill(r, r.h / 2.0, INK, 1.0);
                            c.text(label, r, 13.0, BLACK, 1.0, Align::Center);
                        }
                    } else {
                        pill(b, label, INK);
                    }
                }
                round(Btn::Close, glyph::BACK, INK);
                pill(Btn::PresetRules, "Redaction rules", INK);
                pill(Btn::ReloadRules, "Reload rules", if app.store.preset_error.is_some() { RED } else { INK });
                pill(Btn::Quit, "Quit", if hover(Btn::Quit) { RED } else { DIM });
            }
        }
    }

    fn drag_layer(&self, c: &Canvas, app: &App, v: View, now: Instant, extra: &[(i64, ID2D1Bitmap1)], live: bool) {
        let (Some(d), true) = (&self.drag, live) else { return };
        let rects = self.tile_rects(&app.store, v, now);
        match self.drop_at(&app.store) {
            Some(Drop::Onto(id)) => {
                if let Some((_, r)) = rects.iter().find(|r| r.0 == id) {
                    c.stroke(r.grow(3.0), 13.0, 2.0, BLUE, 1.0);
                }
            }
            Some(Drop::Before(b)) => {
                let r = match b {
                    Some(id) => rects.iter().find(|r| r.0 == id).map(|r| (r.1.x - GAP / 2.0, r.1)),
                    None => rects.last().map(|r| (r.1.x + r.1.w + GAP / 2.0, r.1)),
                };
                if let Some((x, r)) = r {
                    c.fill(R::new(x - 1.0, r.y + 4.0, 2.0, r.h - 8.0), 1.0, BLUE, 1.0);
                }
            }
            None => {}
        }
        let r = R::new(d.at.0 - d.grab.0, d.at.1 - d.grab.1, TILE.0, TILE.1).scale(0.92);
        if let Some(b) = self.bitmap(d.ids[0], extra) {
            c.image_round(b, r, 10.0, 0.92);
        }
    }

    fn app_folder(&self, c: &Canvas, app: &App, (id, count): (i64, usize), r: R, live: bool) {
        let Some(item) = app.store.get(id) else { return };
        let hit = Hit::AppFolder(id);
        let hover = live && self.hover == Some(hit);
        let pressed = live && self.press.is_some_and(|(h, ..)| h == hit);
        let r = if pressed { r.scale(0.97) } else { r };
        c.fill(r, 12.0, if hover { 0x25272b } else { 0x18191c }, 1.0);
        c.stroke(r.grow(-0.5), 11.5, 1.0, INK, if hover { 0.22 } else { 0.09 });
        draw_folder_icon(c, r.cx() - 26.5, r.y + 6.0);
        let name = fitted(&app.g, folder_name(&item.app), 13.0, r.w - 20.0);
        c.text(&name, R::new(r.x + 10.0, r.y + 48.0, r.w - 20.0, 18.0), 13.0, INK, 1.0, Align::Center);
        let label = plural(count as i64, "capture");
        c.text(&label, R::new(r.x + 10.0, r.y + 66.0, r.w - 20.0, 13.0), 10.5, DIM, 1.0, Align::Center);
    }

    fn bitmap<'a>(&'a self, id: i64, extra: &'a [(i64, ID2D1Bitmap1)]) -> Option<&'a ID2D1Bitmap1> {
        self.thumbs.get(&id).or_else(|| extra.iter().find(|e| e.0 == id).map(|e| &e.1))
    }

    #[allow(clippy::too_many_arguments)]
    fn tile(
        &self,
        c: &Canvas,
        app: &App,
        id: i64,
        r: R,
        now: Instant,
        extra: &[(i64, ID2D1Bitmap1)],
        checks: bool,
        alpha: f32,
    ) {
        let Some(item) = app.store.get(id) else { return };
        let group = group_of(&app.store, self.view, id);
        let lifted = self.lift.get(&id).map(|a| a.get(now)).unwrap_or(0.0);
        let pressed = matches!(self.press, Some((Hit::Tile(p), ..)) if p == id);
        let dragged = self.drag.as_ref().is_some_and(|d| d.ids.contains(&id));
        let cap_age = self.captured.and_then(|(cid, at)| (cid == id).then(|| (now - at).as_secs_f32()));
        let pop = cap_age.map_or(1.0, |ct| 0.86 + 0.14 * Curve::Spring.at((ct / 0.44).min(1.0)));
        let r = r.scale((1.0 + 0.025 * lifted - if pressed { 0.035 } else { 0.0 }) * pop);
        let a = alpha * if dragged { 0.3 } else { 1.0 };
        if group.len() > 1 {
            c.fill(R::new(r.x + 14.0, r.y - 7.0, r.w - 28.0, 30.0), 8.0, 0x2a2c31, a);
            c.fill(R::new(r.x + 7.0, r.y - 3.5, r.w - 14.0, 30.0), 9.0, 0x3a3d44, a);
        }
        c.fill(r, 10.0, CARD, a);
        if let Some(b) = self.bitmap(id, extra) {
            c.image_round(b, r, 10.0, a);
        }
        c.stroke(r.grow(-0.5), 9.5, 1.0, INK, 0.10 * a);
        if checks && self.search_cursor == Some(id) {
            c.stroke(r.grow(-1.5), 8.5, 2.0, BLUE, a);
        }
        if item.kind == Kind::Pdf {
            c.fill(r, 10.0, BLACK, 0.55 * a);
            c.text_w("PDF", r, 17.0, 600, INK, a, Align::Center);
        }
        if matches!(item.kind, Kind::Clip | Kind::Gif) {
            let t = if item.kind == Kind::Gif { "GIF".into() } else { clock(item.secs) };
            let p = R::new(r.x + 6.0, r.y + 6.0, app.g.measure(&t, 11.5, 600) + 14.0, 19.0);
            c.fill(p, 9.5, BLACK, 0.78 * a);
            c.text_w(&t, p, 11.5, 600, INK, a, Align::Center);
        }
        if group.iter().any(|g| app.clip.contains(g)) {
            // Outside the tile, so it shows on white shots too.
            c.stroke(r.grow(3.0), 13.0, 2.0, INK, a);
        }
        if item.hidden {
            let p = R::new(r.x + 6.0, r.y + 6.0, 18.0, 18.0);
            c.fill(p, 9.0, BLACK, 0.82 * a);
            c.icon(glyph::FOLDER, p, 10.0, INK, a);
        }
        if item.pinned {
            let p = R::new(r.x + 6.0, r.y + r.h - 26.0, 20.0, 20.0);
            c.circle(p.cx(), p.cy(), 10.0, BLACK, 0.72 * a);
            c.icon(glyph::PINNED, p, 10.0, INK, a);
        }
        if group.len() > 1 {
            let p = R::new(r.x + r.w - 28.0, r.y + r.h - 26.0, 22.0, 20.0);
            c.fill(p, 10.0, BLACK, 0.78 * a);
            c.text_w(&group.len().to_string(), p, 12.0, 600, INK, a, Align::Center);
        }
        if let Some((cid, at)) = self.copied {
            if cid == id {
                let t = (now - at).as_secs_f32();
                let k = Curve::Emphasized.at(t / 0.22) * (1.0 - Curve::Standard.at((t - 0.55) / 0.3));
                c.fill(r, 10.0, BLACK, 0.5 * k * a);
                c.icon(glyph::CHECK, r, 16.0 + 6.0 * k, INK, k * a);
            }
        }
        if let Some(ct) = cap_age {
            // Brief camera-shutter flash over the newly captured frame.
            if ct < 0.32 {
                let flash = (1.0 - ct / 0.32).powi(2);
                c.fill(r, 10.0, INK, 0.48 * flash * a);
            }
            // Emerald check pill springs in to confirm "captured & copied".
            if ct > 0.10 && ct < 1.38 {
                let enter = Curve::Spring.at(((ct - 0.10) / 0.30).min(1.0));
                let exit = if ct > 1.12 { 1.0 - Curve::Standard.at((ct - 1.12) / 0.26) } else { 1.0 };
                let k = (enter * exit).max(0.0);
                let rad = 10.5 * k;
                let (cx, cy) = (r.x + r.w - 15.0, r.y + r.h - 15.0);
                c.circle(cx, cy, rad + 1.5, BLACK, 0.88 * exit * a);
                c.ring(cx, cy, rad, 1.3, GREEN, 0.9 * exit * a);
                c.icon(glyph::CHECK, R::new(cx - rad, cy - rad, rad * 2.0, rad * 2.0), 10.0 * k.min(1.0), GREEN, exit * a);
            }
        }
        if checks {
            let on = group.iter().all(|g| self.sel.contains(g));
            let show = on || !self.sel.is_empty() || lifted > 0.01;
            if show {
                let k = if on || !self.sel.is_empty() { 1.0 } else { lifted };
                let (x, y) = (r.x + r.w - 16.0, r.y + 16.0);
                if on {
                    c.circle(x, y, 12.0, BLACK, 1.0);
                }
                c.circle(x, y, 10.0, if on { INK } else { BLACK }, if on { 1.0 } else { 0.6 * k });
                c.ring(x, y, 10.0, 1.2, INK, if on { 1.0 } else { 0.7 * k });
                if on {
                    let n = self.order(app, id);
                    c.text_w(&n.to_string(), R::new(x - 10.0, y - 10.0, 20.0, 20.0), 12.0, 600, BLACK, 1.0, Align::Center);
                }
            }
        }
    }

    /// 1-based place of a tile in the selection.
    fn order(&self, app: &App, id: i64) -> usize {
        let groups = groups(&app.store, self.view);
        let head = |i: i64| groups.iter().find(|g| g.contains(&i)).map(|g| g[0]).unwrap_or(i);
        let mut seen: Vec<i64> = Vec::new();
        for i in &self.sel {
            let h = head(*i);
            if !seen.contains(&h) {
                seen.push(h);
            }
        }
        seen.iter().position(|h| *h == id).map(|n| n + 1).unwrap_or(0)
    }

    // ── Mouse ──────────────────────────────────────────────────────────────

    fn local(&self, l: LPARAM) -> (f32, f32) {
        let x = (l.0 & 0xffff) as i16 as f32 / self.s;
        let y = ((l.0 >> 16) & 0xffff) as i16 as f32 / self.s;
        (x, y)
    }

    pub fn in_island(&self) -> bool {
        if testing() {
            let (x, y) = self.mouse;
            return x >= 0.0 && y >= 0.0 && x < self.w.to && y < self.h.to;
        }
        crate::capture::inside(&self.island_px(), cursor())
    }

    /// True when the notch should consume this keyboard shortcut instead of passing it behind.
    pub fn wants_key(&self, app: &App, mods: u32, vk: u32) -> bool {
        // While the native search edit exists, it owns search commands only
        // when focused. Hovering over the shelf must not steal another app's keys.
        if !self.expanded() || self.search.is_some() || mods & (MOD_ALT.0 | MOD_WIN.0) != 0 {
            return false;
        }
        let ctrl = mods & MOD_CONTROL.0 != 0;
        let shift = mods & MOD_SHIFT.0 != 0;
        let key = VIRTUAL_KEY(vk as u16);
        match (ctrl, shift, key) {
            (false, false, VK_ESCAPE) => true,
            (true, false, VK_F) => self.view == View::Shelf && app.store.search_enabled,
            (true, false, VK_A) => match self.view {
                View::Peek => app.store.has(|i| !i.hidden),
                View::Shelf => app.store.filter != Filter::Apps && !app.store.shelf().is_empty(),
                _ => false,
            },
            (true, false, VK_C) => {
                !self.sel.is_empty() || matches!(self.hover, Some(Hit::Tile(_) | Hit::Check(_)))
            }
            (true, false, VK_D) => !self.sel.is_empty(),
            (true, false, VK_OEM_COMMA | VK_O | VK_H | VK_1 | VK_2 | VK_3) => true,
            (true, true, VK_H) => true,
            (false, false, VK_H) if matches!(self.view, View::Peek | View::Shelf) => self
                .shot_targets(&app.store).into_iter().any(|id| app.store.get(id).is_some_and(|i| i.kind == Kind::Shot)),
            (false, false, VK_DELETE) => self.view == View::Shelf && !self.sel.is_empty(),
            (false, false, VK_BACK) => self.view == View::Shelf
                && (!self.sel.is_empty() || matches!(app.store.filter, Filter::App(_))),
            (false, false, VK_P) => self.view == View::Shelf && !self.sel.is_empty(),
            (false, false, VK_Q) => self.view == View::Shelf && self.actions(&app.g, &app.store).iter().any(|a| a.0 == Btn::Queue),
            _ => false,
        }
    }

    /// Handle a keyboard shortcut while the notch is expanded.
    pub fn key(&mut self, app: &mut App, mods: u32, vk: u32) {
        if !self.wants_key(app, mods, vk) {
            return;
        }
        let ctrl = mods & MOD_CONTROL.0 != 0;
        let key = VIRTUAL_KEY(vk as u16);
        if ctrl && key == VK_H && mods & MOD_SHIFT.0 != 0 {
            self.button(app, Btn::SaveOnly);
            return;
        }
        match (ctrl, key) {
            (true, VK_F) => self.open_search(app),
            (true, VK_1) => self.switch_shelf(app, Filter::All),
            (true, VK_2) => self.switch_shelf(app, Filter::Clips),
            (true, VK_3) => self.switch_shelf(app, Filter::Apps),
            (true, VK_H) => self.switch_shelf(app, Filter::Hidden),
            (true, VK_O) => self.button(app, Btn::OpenFolder),
            (false, VK_H) => self.button(app, Btn::HideShot),
            (true, VK_A) => {
                if self.view == View::Peek {
                    app.store.filter = Filter::All;
                    self.show(&app.g, &app.store, View::Shelf);
                }
                self.sel = groups(&app.store, View::Shelf).into_iter().flatten().collect();
                self.more = false;
                self.dirty = true;
            }
            (true, VK_C) => {
                if !self.sel.is_empty() {
                    self.button(app, Btn::Copy);
                } else if let Some(Hit::Tile(id) | Hit::Check(id)) = self.hover {
                    let ids = group_of(&app.store, self.view, id);
                    match app.copy(&ids) {
                        crate::clip::Set::Ok => self.mark_copied(id),
                        r => self.copy_failed(&app.g, &app.store, r),
                    }
                }
            }
            (true, VK_D) => {
                self.sel.clear();
                self.more = false;
                self.dirty = true;
            }
            (true, VK_OEM_COMMA) => {
                let next = if self.view == View::Settings { View::Peek } else { View::Settings };
                self.show(&app.g, &app.store, next);
            }
            (false, VK_BACK) if matches!(app.store.filter, Filter::App(_)) => {
                if self.sel.is_empty() {
                    self.back_to_apps(app);
                } else {
                    self.sel.clear();
                    self.more = false;
                    self.dirty = true;
                }
            }
            (false, VK_DELETE | VK_BACK) => self.button(app, Btn::Delete),
            (false, VK_P) => self.button(app, Btn::Pin),
            (false, VK_Q) => self.button(app, Btn::Queue),
            (false, VK_ESCAPE) => {
                if self.search.is_some() {
                    self.button(app, Btn::Search);
                } else if self.more {
                    self.more = false;
                } else if !self.sel.is_empty() {
                    self.sel.clear();
                } else if matches!(self.view, View::Settings | View::Menu) {
                    self.show(&app.g, &app.store, View::Peek);
                } else if self.view == View::Shelf && matches!(app.store.filter, Filter::App(_)) {
                    self.back_to_apps(app);
                } else if self.view == View::Shelf {
                    self.show(&app.g, &app.store, View::Peek);
                } else {
                    self.show(&app.g, &app.store, View::Rest);
                }
                self.dirty = true;
            }
            _ => {}
        }
    }

    fn set_hover(&mut self, h: Option<Hit>) {
        if self.hover == h {
            return;
        }
        let tile = |h: Option<Hit>| match h {
            Some(Hit::Tile(i) | Hit::Check(i)) => Some(i),
            _ => None,
        };
        let (a, b) = (tile(self.hover), tile(h));
        if a != b {
            if let Some(i) = a {
                self.lift.entry(i).or_insert(Anim::new(1.0)).go(0.0, 0.22, Curve::Standard);
            }
            if let Some(i) = b {
                self.lift.entry(i).or_insert(Anim::new(0.0)).go(1.0, 0.22, Curve::Emphasized);
            }
        }
        self.hover = h;
        self.dirty = true;
    }

    fn track_leave(&mut self) {
        if self.tracking || testing() {
            return;
        }
        let mut t = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: self.sensor,
            dwHoverTime: 0,
        };
        self.tracking = unsafe { TrackMouseEvent(&mut t) }.is_ok();
    }

    fn cancel_open(&mut self) {
        if self.open_dwell.cancel() {
            unsafe { let _ = KillTimer(Some(self.sensor), T_DWELL); }
        }
    }

    fn cancel_close(&mut self) {
        if self.close_grace.cancel() {
            unsafe { let _ = KillTimer(Some(self.sensor), T_LEAVE); }
        }
    }

    fn can_hover_open(&self) -> bool {
        !self.hidden && matches!(self.view, View::Rest | View::Flash(_))
    }

    fn pointer_in_open_zone(&self) -> bool {
        let (x, y) = if testing() {
            self.mouse
        } else {
            let p = cursor();
            let r = self.island_px();
            ((p.x - r.left) as f32 / self.s, (p.y - r.top) as f32 / self.s)
        };
        in_hover_zone(x, y, self.w.to)
    }

    fn pointer_button_held() -> bool {
        !testing() && [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0)
    }

    fn sync_hover_open(&mut self) {
        if !self.can_hover_open() || !self.pointer_in_open_zone() || Self::pointer_button_held() {
            self.cancel_open();
            return;
        }
        if self.open_dwell.begin(Instant::now(), OPEN_MS)
            && unsafe { SetTimer(Some(self.sensor), T_DWELL, OPEN_MS, None) } == 0
        {
            self.open_dwell.cancel();
        }
    }

    fn can_auto_close(&self) -> bool {
        !self.hidden
            && self.expanded()
            && !self.in_island()
            && !self.search_focused()
            && self.press.is_none()
            && self.drag.is_none()
            && !self.modal
            && self.recording.is_none()
    }

    /// Resume or pause the leave grace after capture, a modal, or hotkey editing.
    pub fn sync_auto_close(&mut self) {
        if !self.can_auto_close() {
            self.cancel_close();
            return;
        }
        let delay = if matches!(self.view, View::Menu | View::Settings) || self.more { PANEL_CLOSE_MS } else { CLOSE_MS };
        if self.close_grace.begin(Instant::now(), delay) &&
            unsafe { SetTimer(Some(self.sensor), T_LEAVE, delay, None) } == 0
        {
            self.close_grace.cancel();
        }
    }

    pub fn mouse_move(&mut self, app: &mut App, l: LPARAM) {
        self.mouse = self.local(l);
        self.track_leave();
        self.sync_auto_close();
        let (x, y) = self.mouse;
        match self.view {
            View::Rest | View::Flash(_) | View::Done => {
                self.sync_hover_open();
                return;
            }
            View::Count(_) => return,
            _ => {}
        }
        if matches!(self.view, View::Rec | View::PdfScroll | View::PdfSaved(..) | View::PdfError(..) | View::Queue) {
            let h = self.hit(app, x, y);
            self.set_hover(h);
            return;
        }
        if let Some(d) = &mut self.drag {
            d.at = (x, y);
            self.dirty = true;
            if !self.in_island() {
                let ids = self.drag.take().unwrap().ids;
                self.press = None;
                app.outgoing = ids;
                unsafe {
                    let _ = ReleaseCapture();
                    let _ = PostMessageW(Some(self.sensor), WM_DRAG_OUT, WPARAM(0), LPARAM(0));
                }
            }
            return;
        }
        if let Some((Hit::Tile(id), px, py)) = self.press {
            if (x - px).hypot(y - py) > 6.0 {
                let mut ids = group_of(&app.store, self.view, id);
                if ids.iter().all(|i| self.sel.contains(i)) {
                    ids = self.sel.clone();
                    // Keep the grabbed tile on top.
                    ids.sort_by_key(|i| *i != id);
                }
                let r = self.tile_rects(&app.store, self.view, Instant::now()).into_iter().find(|t| t.0 == id).map(|t| t.1);
                let r = r.unwrap_or_default();
                self.drag = Some(Drag { ids, grab: (px - r.x, py - r.y), at: (x, y) });
                self.dirty = true;
                return;
            }
        }
        let h = self.hit(app, x, y);
        self.set_hover(h);
    }

    pub fn mouse_leave(&mut self) {
        self.tracking = false;
        self.cancel_open();
        if testing() {
            // The posted message driver intentionally leaves the OS pointer alone.
            self.mouse = (-1.0, -1.0);
        } else if self.in_island() {
            // A queued leave can predate re-entry or the sensor's resize.
            self.track_leave();
            self.sync_hover_open();
            self.sync_auto_close();
            return;
        }
        self.set_hover(None);
        self.sync_auto_close();
    }

    /// Report a real automatic close so the app can schedule thumbnail trimming.
    pub fn timer(&mut self, app: &App, id: usize) -> bool {
        unsafe { let _ = KillTimer(Some(self.sensor), id); }
        let transition = match id {
            T_DWELL => self.open_dwell.poll(Instant::now()),
            T_LEAVE => self.close_grace.poll(Instant::now()),
            T_FLASH if matches!(self.view, View::Flash(_) | View::Done | View::PdfSaved(_, None)) => {
                self.show(&app.g, &app.store, View::Rest);
                return false;
            }
            _ => return false,
        };
        match transition {
            Wake::Early(wait) => {
                if unsafe { SetTimer(Some(self.sensor), id, wait, None) } == 0 {
                    if id == T_DWELL {
                        self.open_dwell.cancel();
                    } else {
                        self.close_grace.cancel();
                    }
                }
            }
            Wake::Ready if id == T_DWELL && self.can_hover_open() && self.pointer_in_open_zone() && !Self::pointer_button_held() => {
                self.show(&app.g, &app.store, View::Peek);
            }
            Wake::Ready if id == T_LEAVE && self.can_auto_close() => {
                self.show(&app.g, &app.store, View::Rest);
                return true;
            }
            _ => {}
        }
        false
    }

    /// A lost Win32 capture must not leave a phantom press blocking auto-close.
    fn capture_lost(&mut self) {
        let press = self.press.take().is_some();
        let drag = self.drag.take().is_some();
        if press || drag {
            self.dirty = true;
            self.sync_auto_close();
        }
    }

    pub fn down(&mut self, app: &App, l: LPARAM) {
        self.just_opened_app = false;
        self.mouse = self.local(l);
        self.cancel_open();
        if self.view == View::Queue && self.hit(app, self.mouse.0, self.mouse.1).is_none() {
            // Away from its buttons the queue ledge opens like the resting one.
            self.show(&app.g, &app.store, View::Peek);
            return;
        }
        if !self.expanded() && !matches!(self.view, View::Rec | View::PdfScroll | View::PdfSaved(..) | View::PdfError(..) | View::Queue) {
            if matches!(self.view, View::Rest | View::Flash(_)) {
                self.show(&app.g, &app.store, View::Peek);
            }
            return;
        }
        let (x, y) = self.mouse;
        if let Some(h) = self.hit(app, x, y) {
            self.press = Some((h, x, y));
            self.cancel_close();
            unsafe {
                SetCapture(self.sensor);
            }
        }
        self.dirty = true;
    }

    pub fn up(&mut self, app: &mut App, l: LPARAM) {
        self.mouse = self.local(l);
        let press = self.press.take();
        let drop = self.drop_at(&app.store);
        let drag = self.drag.take();
        unsafe { let _ = ReleaseCapture(); }
        self.dirty = true;
        self.sync_auto_close();
        if let Some(d) = drag {
            match drop {
                Some(Drop::Onto(id)) => {
                    let mut ids = group_of(&app.store, self.view, id);
                    let key = app.store.get(id).map(|i| i.stack).filter(|s| *s != 0).unwrap_or(id);
                    ids.extend(d.ids.iter().filter(|i| **i != id));
                    app.store.stack(&ids, key);
                }
                Some(Drop::Before(b)) => app.store.reorder(&d.ids, b),
                None => {}
            }
            self.refresh(&app.g, &app.store);
            return;
        }
        let (x, y) = self.mouse;
        let Some((h, ..)) = press else { return };
        if self.hit(app, x, y) != Some(h) {
            return;
        }
        match h {
            Hit::AppFolder(id) => {
                if let Some(a) = app.store.get(id).map(|i| i.app.trim().to_owned()) {
                    self.apps_scroll = self.scroll.to;
                    app.store.filter = Filter::App(a);
                    self.just_opened_app = true;
                    self.scroll.jump(0.0);
                    self.refresh(&app.g, &app.store);
                }
            }
            Hit::Tile(id) | Hit::Check(id) => {
                let ids = group_of(&app.store, self.view, id);
                let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
                if shift && self.view == View::Shelf && !self.sel.is_empty() {
                    let gs = groups(&app.store, View::Shelf);
                    let anchor = *self.sel.last().unwrap();
                    if let (Some(a), Some(b)) = (
                        gs.iter().position(|g| g.contains(&anchor)),
                        gs.iter().position(|g| g.contains(&id)),
                    ) {
                        let (lo, hi) = (a.min(b), a.max(b));
                        for g in &gs[lo..=hi] {
                            for &i in g {
                                if !self.sel.contains(&i) {
                                    self.sel.push(i);
                                }
                            }
                        }
                    }
                } else if matches!(h, Hit::Check(_)) || ctrl {
                    if ids.iter().all(|i| self.sel.contains(i)) {
                        self.sel.retain(|i| !ids.contains(i));
                    } else {
                        self.sel.retain(|i| !ids.contains(i));
                        self.sel.extend(ids);
                    }
                    if self.sel.is_empty() {
                        self.more = false;
                    }
                } else {
                    match app.copy(&ids) {
                        crate::clip::Set::Ok => self.mark_copied(id),
                        r => self.copy_failed(&app.g, &app.store, r),
                    }
                }
            }
            Hit::B(b) => self.button(app, b),
        }
    }

    pub fn double(&mut self, app: &App, l: LPARAM) {
        // Windows sends a double-click instead of the second down. The first
        // click opened the folder, so don't open the newly exposed shot too.
        if std::mem::take(&mut self.just_opened_app) {
            return;
        }
        let (x, y) = self.local(l);
        match self.hit(app, x, y) {
            Some(Hit::Tile(id)) => {
                if let Some(p) = app.file(id) {
                    crate::clip::open_file(&p);
                }
            }
            _ => self.down(app, l),
        }
    }

    pub fn right(&mut self, app: &App, l: LPARAM) {
        self.mouse = self.local(l);
        self.show(&app.g, &app.store, View::Menu);
    }

    pub fn wheel(&mut self, app: &mut App, delta: f32) {
        match self.view {
            View::Peek if delta < 0.0 && !app.store.items.is_empty() => {
                self.button(app, Btn::Open);
            }
            View::Shelf => {
                let to = (self.scroll.to - delta / 120.0 * (TILE.1 + GAP)).clamp(0.0, self.max_scroll(&app.store));
                self.scroll.go(to, 0.35, Curve::Emphasized);
                self.dirty = true;
            }
            _ => {}
        }
    }

    fn back_to_apps(&mut self, app: &mut App) {
        app.store.filter = Filter::Apps;
        self.scroll.jump(self.apps_scroll.min(self.max_scroll(&app.store)));
        self.refresh(&app.g, &app.store);
    }

    fn shot_targets(&self, store: &Store) -> Vec<i64> {
        if !self.sel.is_empty() {
            self.sel.clone()
        } else if let Some(Hit::Tile(id) | Hit::Check(id)) = self.hover {
            group_of(store, self.view, id)
        } else {
            Vec::new()
        }
    }

    fn switch_shelf(&mut self, app: &mut App, filter: Filter) {
        self.close_search(&app.store);
        app.store.filter = filter;
        self.sel.clear();
        self.more = false;
        self.scroll.jump(0.0);
        self.show(&app.g, &app.store, View::Shelf);
    }

    fn button(&mut self, app: &mut App, b: Btn) {
        match b {
            Btn::Capture => self.show(&app.g, &app.store, View::Menu),
            Btn::Open => self.switch_shelf(app, Filter::All),
            Btn::Search => {
                if self.search.is_some() {
                    self.close_search(&app.store);
                    self.sel.clear();
                    self.scroll.jump(0.0);
                    self.show(&app.g, &app.store, View::Shelf);
                } else {
                    self.open_search(app);
                }
            }
            Btn::IndexToggle => {
                app.configure_ocr_index(!app.store.search_enabled);
                self.repaint();
            }
            Btn::IndexExisting => {
                app.start_ocr_backfill();
                self.repaint();
            }
            Btn::ReloadRules => {
                app.reload_ocr_rules();
                self.repaint();
            }
            Btn::PresetRules => {
                let path = &app.store.presets_path;
                if crate::preset_config::edit_file(path).is_ok() {
                    crate::clip::open_file(path);
                } else {
                    self.notice(&app.g, &app.store, "Couldn't open redaction rules", "Check the app's local data folder.");
                }
            }
            Btn::OpenFolder => {
                let folder = &app.store.settings.folder;
                if std::fs::create_dir_all(folder).is_ok() {
                    crate::clip::open_file(folder);
                } else {
                    self.fail();
                }
            }
            Btn::HideShot => {
                let targets = self.shot_targets(&app.store);
                let hidden = app.store.filter != Filter::Hidden || self.view != View::Shelf;
                if app.store.set_hidden(&targets, hidden).is_ok() {
                    self.sel.clear();
                    self.more = false;
                    self.refresh(&app.g, &app.store);
                } else {
                    self.fail();
                }
            }
            Btn::SaveOnly => {
                app.store.settings.save_only = !app.store.settings.save_only;
                app.store.save_settings();
            }
            Btn::BackToApps => self.back_to_apps(app),
            Btn::Filter(n) => {
                self.switch_shelf(app, [Filter::All, Filter::Clips, Filter::Apps, Filter::Hidden][n].clone());
            }
            Btn::Close => self.show(&app.g, &app.store, View::Peek),
            Btn::Settings => self.show(&app.g, &app.store, View::Settings),
            Btn::More => self.more = !self.more,
            Btn::Copy => {
                // One image goes as a picture; several go as files (bulk Copy).
                match app.copy(&self.sel.clone()) {
                    crate::clip::Set::Ok => self.mark_copied(self.sel[0]),
                    r => self.copy_failed(&app.g, &app.store, r),
                }
            }
            Btn::Pin => {
                let on = !self.sel.iter().all(|i| app.store.get(*i).is_some_and(|i| i.pinned));
                app.store.pin(&self.sel, on);
                self.sel.clear();
                self.refresh(&app.g, &app.store);
            }
            Btn::Delete => {
                let files = app.store.remove(&std::mem::take(&mut self.sel));
                app.clip.retain(|i| app.store.get(*i).is_some());
                self.more = false;
                self.refresh(&app.g, &app.store);
                std::thread::spawn(move || crate::clip::recycle(&files));
            }
            Btn::Merge => {
                self.more = false;
                match app.merge(&self.sel) {
                    Ok(()) => {
                        self.sel.clear();
                        self.scroll.go(0.0, 0.35, Curve::Emphasized);
                        self.refresh(&app.g, &app.store);
                    }
                    Err(hint) => self.notice(&app.g, &app.store, "Could not start the PDF", hint),
                }
            }
            Btn::Backdrop => {
                let ids = std::mem::take(&mut self.sel);
                self.more = false;
                match app.backdrop(&ids) {
                    Some(id) => {
                        self.scroll.go(0.0, 0.35, Curve::Emphasized);
                        self.refresh(&app.g, &app.store);
                        self.mark_copied(id);
                    }
                    None => self.fail(),
                }
            }
            Btn::Float => {
                let ids = std::mem::take(&mut self.sel);
                let mon = self.mon;
                self.show(&app.g, &app.store, View::Rest);
                if !app.float(&ids, &mon) {
                    self.fail();
                }
            }
            Btn::Gif => {
                let ids = std::mem::take(&mut self.sel);
                self.more = false;
                app.gif(&ids);
            }
            Btn::Queue => {
                let sel = std::mem::take(&mut self.sel);
                // Shelf display order, not the order the tiles were ticked.
                let ids: Vec<i64> = groups(&app.store, View::Shelf).into_iter().flatten().filter(|i| sel.contains(i)).collect();
                self.more = false;
                match app.start_queue(&ids) {
                    Ok(()) => {
                        self.queue_ui = crate::queue_view();
                        self.show(&app.g, &app.store, View::Queue);
                    }
                    Err(crate::paste_queue::Placed::Missing) => {
                        self.notice(&app.g, &app.store, "Sequential Copy didn't start", "The first image's file is missing.")
                    }
                    Err(_) => self.notice(&app.g, &app.store, "Sequential Copy didn't start",
                        "The clipboard is busy. Nothing was changed; try again."),
                }
            }
            Btn::QueueNext => {
                let then = crate::with_queue(|q| match q.phase {
                    crate::paste_queue::Phase::Stalled(crate::paste_queue::Stall::Busy) => q.retry(),
                    _ => q.next(),
                });
                if let Some(then) = then {
                    app.queue_step(self, then);
                }
            }
            Btn::QueueStop => app.stop_queue(),
            Btn::Stack => {
                let ids = std::mem::take(&mut self.sel);
                app.store.stack(&ids, ids[0]);
                self.more = false;
                self.refresh(&app.g, &app.store);
            }
            Btn::Unstack => {
                let ids = std::mem::take(&mut self.sel);
                app.store.stack(&ids, 0);
                self.more = false;
                self.refresh(&app.g, &app.store);
            }
            Btn::Go(m) => {
                self.show(&app.g, &app.store, View::Rest);
                app.run(m);
            }
            Btn::Stop => {
                app.stop_interval();
                self.show(&app.g, &app.store, View::Rest);
            }
            Btn::StopRec => {
                app.stop_rec(self);
                self.show(&app.g, &app.store, View::Rest);
            }
            Btn::StopPdf => app.stop_scroll_pdf(self),
            Btn::DismissPdfError => self.show(&app.g, &app.store, View::Rest),
            Btn::OpenPdf(id) => {
                if let Some(path) = app.file(id).filter(|p| p.exists()) {
                    crate::clip::open_file(&path);
                    self.show(&app.g, &app.store, View::Rest);
                } else {
                    self.pdf_error(&app.g, &app.store, "PDF file not found", "Check the save folder; the file may have been moved.");
                }
            }
            Btn::Quit => app.quit(self),
            Btn::Key(n) => app.record_key(self, n),
            Btn::Folder => unsafe {
                let _ = PostMessageW(Some(self.sensor), crate::WM_PICK_FOLDER, WPARAM(0), LPARAM(0));
            },
            Btn::Step(n, d) => {
                let s = &mut app.store.settings;
                match n {
                    0 => s.keep_days = next(&[1, 3, 7, 14, 30, 90, 365], s.keep_days, d),
                    1 => s.delay = next(&[1, 2, 3, 5, 10], s.delay, d),
                    _ => s.interval = next(&[5, 10, 30, 60, 120, 300, 600, 1800, 3600], s.interval, d),
                }
                app.store.save_settings();
            }
            Btn::History => {
                app.store.settings.history = !app.store.settings.history;
                app.store.save_settings();
            }
            Btn::PdfOrder(order) => {
                app.store.settings.pdf_order = order;
                app.store.save_settings();
            }
            Btn::Login => {
                if crate::scroll_pdf_preview() {
                    self.notice(&app.g, &app.store, "Unavailable in preview", "Launch at login is disabled in Scroll to PDF preview.");
                    return;
                }
                app.login = !app.login;
                crate::set_login(app.login);
            }
        }
        self.dirty = true;
    }
}

/// How recent a shelf screenshot is, for the collapsed ledge's dots.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Age {
    /// Taken in the last 15 minutes.
    Fresh,
    /// In the last 24 hours.
    Today,
    Older,
}

/// Most dots the collapsed ledge shows before a "+".
pub const MAX_DOTS: usize = 5;

/// Ages of the newest visible screenshots, newest first, and whether more exist.
pub fn shelf_dots(st: &Store, now_ms: i64) -> (Vec<Age>, bool) {
    let mut created: Vec<i64> =
        st.items.iter().filter(|i| i.kind == Kind::Shot && !i.hidden).map(|i| i.created).collect();
    created.sort_unstable_by(|a, b| b.cmp(a));
    let ages = created.iter().take(MAX_DOTS).map(|&t| age(now_ms - t)).collect();
    (ages, created.len() > MAX_DOTS)
}

fn age(ms: i64) -> Age {
    if ms < 15 * 60_000 {
        Age::Fresh
    } else if ms < 24 * 3_600_000 {
        Age::Today
    } else {
        Age::Older
    }
}

fn queue_text(q: &crate::QueueView) -> (String, &'static str) {
    use crate::paste_queue::Stall;
    match q.stall {
        None => (format!("Next {} of {}", q.pos, q.len), "Ctrl+V pastes it"),
        Some(Stall::NotRead) => ("Paste not detected".into(), "Paste again, or Next"),
        Some(Stall::ReadElsewhere) => ("Pasted another way?".into(), "Next, or paste again"),
        Some(Stall::Busy) => ("Clipboard busy".into(), "Retry to swap"),
        Some(Stall::Missing) => (format!("Image {} of {} missing", q.pos, q.len), "Skip it, or stop"),
    }
}

fn next(steps: &[i64], v: i64, d: i64) -> i64 {
    let at = steps.iter().position(|s| *s >= v).unwrap_or(steps.len() - 1) as i64;
    steps[(at + d).clamp(0, steps.len() as i64 - 1) as usize]
}

fn plural(n: i64, unit: &str) -> String {
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

fn span(s: i64) -> String {
    match s {
        s if s >= 3600 => format!("{} h", s / 3600),
        s if s >= 60 => format!("{} min", s / 60),
        s => format!("{s} s"),
    }
}

/// Route a window message. True when handled.
pub fn message(n: &mut Notch, app: &mut App, msg: u32, w: WPARAM, l: LPARAM) -> bool {
    match msg {
        WM_MOUSEMOVE => n.mouse_move(app, l),
        WM_MOUSELEAVE => n.mouse_leave(),
        WM_LBUTTONDOWN => n.down(app, l),
        WM_LBUTTONUP => n.up(app, l),
        WM_LBUTTONDBLCLK => n.double(app, l),
        WM_RBUTTONUP => n.right(app, l),
        WM_CAPTURECHANGED => n.capture_lost(),
        WM_MOUSEWHEEL => n.wheel(app, ((w.0 >> 16) & 0xffff) as i16 as f32),
        WM_KEYDOWN => {
            let mut mods = 0u32;
            unsafe {
                if GetKeyState(VK_CONTROL.0 as i32) < 0 {
                    mods |= MOD_CONTROL.0;
                }
                if GetKeyState(VK_SHIFT.0 as i32) < 0 {
                    mods |= MOD_SHIFT.0;
                }
                if GetKeyState(VK_MENU.0 as i32) < 0 {
                    mods |= MOD_ALT.0;
                }
            }
            n.key(app, mods, w.0 as u32);
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod dot_tests {
    use super::{Age, RECT, SETTINGS_H, age, canvas_height, settings_fit};

    #[test]
    fn settings_panel_and_footer_fit_short_work_areas() {
        for (dpi, work_h) in [(96, 1040), (144, 680), (192, 680), (192, 450)] {
            let work = RECT { left: -1280, right: 0, top: 40, bottom: 40 + work_h };
            let dpi = dpi as f32 / 96.0;
            let scale = settings_fit(work, dpi);
            let panel = SETTINGS_H * scale * dpi;
            let footer_bottom = (SETTINGS_H - super::PAD) * scale * dpi;
            assert!(panel <= work_h as f32 + 0.001);
            assert!(footer_bottom < work_h as f32);
            assert!(panel <= canvas_height(work, dpi) * dpi);
            assert_eq!(scale == 1.0, dpi == 1.0);
        }
        assert_eq!(SETTINGS_H, 501.0);
    }

    #[test]
    fn settings_outline_includes_scaled_ears_inside_narrow_work_area() {
        use super::{EAR, SETTINGS_W, island_ear};
        let work = RECT { left: -500, right: 0, top: 0, bottom: 1080 };
        let dpi_scale = 2.0;
        let k = settings_fit(work, dpi_scale);
        let available = (work.right - work.left) as f32;
        let panel = SETTINGS_W * k * dpi_scale;
        let outline = panel + 2.0 * island_ear(k) * dpi_scale;
        assert!(k < 1.0);
        assert!((outline - available).abs() < 0.001);
        assert!(panel + 2.0 * EAR * dpi_scale > available);
        assert_eq!(island_ear(1.0), EAR);
    }

    #[test]
    fn search_cursor_uses_current_result_order_and_scrolls_after_three_rows() {
        use super::{search_index, search_scroll, step_search};
        let mut hits: Vec<_> = (100..117).map(|id| vec![id]).collect();
        assert_eq!(step_search(&hits, None, true), Some(100));
        assert_eq!(step_search(&hits, None, false), Some(116));
        assert_eq!(step_search(&hits, Some(100), false), Some(100));
        assert_eq!(step_search(&hits, Some(116), true), Some(116));
        assert_eq!(step_search(&hits, Some(111), true), Some(112));
        assert_eq!(search_scroll(search_index(&hits, 112).unwrap(), 0.0), 94.0);
        assert_eq!(search_scroll(search_index(&hits, 116).unwrap(), 0.0), 188.0);
        assert_eq!(search_scroll(search_index(&hits, 100).unwrap(), 188.0), 0.0);
        hits.reverse();
        assert_eq!(step_search(&hits, Some(111), true), Some(110));
        hits.retain(|hit| hit[0] != 111);
        assert_eq!(search_index(&hits, 111), None); // Enter has no replacement.
        assert_eq!(step_search(&hits, Some(111), true), Some(116));
        assert_eq!(step_search(&[], Some(111), true), None);
    }

    #[test]
    fn dots_fade_with_age() {
        assert_eq!(age(0), Age::Fresh);
        assert_eq!(age(15 * 60_000 - 1), Age::Fresh);
        assert_eq!(age(15 * 60_000), Age::Today);
        assert_eq!(age(24 * 3_600_000 - 1), Age::Today);
        assert_eq!(age(24 * 3_600_000), Age::Older);
    }
}

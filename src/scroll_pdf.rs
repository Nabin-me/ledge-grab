//! User-initiated Windows capture of one foreground scroll pane. No upload or background capture.
use crate::capture::{Frame, grab, intersect, monitors};
use crate::scroll_pdf_core::{
    self, MonitorRect, PaneBoundsError, PushOutcome, ScrollHint, Stability, StallEnd, Stitcher,
};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, GetLastError, HWND, POINT, RECT};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationScrollPattern, IUIAutomationTreeWalker, UIA_ScrollPatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetCursorPos, GetForegroundWindow, GetScrollInfo, GetWindowRect,
    GetWindowThreadProcessId, IsWindow, SB_VERT, SCROLLINFO, SIF_PAGE, SIF_POS, SIF_RANGE,
    SetCursorPos, WindowFromPoint,
};

const MIN_WIDTH: i32 = 120;
const MIN_HEIGHT: i32 = 200;
const MAX_FRAME_PIXELS: i64 = 6_500_000;
const MAX_OUTPUT_PIXELS: usize = 72_000_000;
const MAX_OUTPUT_ROWS: usize = 48_000;
const MAX_STEPS: usize = 300;
const DEADLINE: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    NoMoreMovement,
    AlreadyAtBottom,
    UserStopped,
    TargetChanged,
    NotForeground,
    PaneCovered,
    MouseMoved,
    UnstableFrame,
    StillLoading,
    ScrollBlocked,
    NoSafeOverlap,
    CaptureFailed,
    ElevatedTarget,
    Timeout,
    Limit,
    NoMovementFromStart,
}

pub struct Captured {
    pub frame: Frame,
    pub end: End,
}

#[derive(Clone, Copy, Debug)]
pub enum PaneError {
    TooSmall,
    TooLarge,
    OverLedge,
    NotOnOneDisplay,
}

impl PaneError {
    pub fn details(self) -> (&'static str, &'static str) {
        match self {
            Self::TooSmall => ("Selection is too small", "Select a wider pane at least 120 × 200 pixels."),
            Self::TooLarge => ("Selection is too large", "Select just the scrollable pane, not the whole display."),
            Self::OverLedge => ("Selection covers the ledge", "Start the selection below the top-edge controls."),
            Self::NotOnOneDisplay => ("Selection crosses displays", "Keep the whole pane on one monitor."),
        }
    }
}

impl End {
    /// Wheel input settling is not proof of the top or bottom of the document.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn evidence_coverage(self) -> crate::evidence_pack::Coverage {
        use crate::evidence_pack::Coverage;
        match self {
            Self::NoMoreMovement | Self::AlreadyAtBottom | Self::NoMovementFromStart => Coverage::ScrollUncertain,
            Self::UserStopped | Self::TargetChanged | Self::NotForeground | Self::PaneCovered
            | Self::MouseMoved | Self::UnstableFrame | Self::StillLoading | Self::ScrollBlocked
            | Self::NoSafeOverlap | Self::CaptureFailed | Self::ElevatedTarget | Self::Timeout
            | Self::Limit => Coverage::ScrollPartial,
        }
    }

    pub fn is_complete(self) -> bool {
        matches!(self, Self::NoMoreMovement | Self::AlreadyAtBottom)
    }

    pub fn start_details(self) -> (&'static str, &'static str) {
        match self {
            Self::NotForeground => (
                "Target window not active",
                "Click the window you want to capture, then try Scroll to PDF again.",
            ),
            Self::ElevatedTarget => (
                "Administrator window is protected",
                "Windows blocks scroll input to elevated apps. Run that app normally or run Ledge Grab as admin.",
            ),
            Self::PaneCovered | Self::TargetChanged => (
                "Pane covered or moved",
                "Keep the selected pane uncovered and stationary inside one foreground window.",
            ),
            Self::MouseMoved => (
                "Mouse moved before capture",
                "Leave the mouse still after releasing the selection.",
            ),
            Self::UnstableFrame | Self::StillLoading => (
                "Content did not settle",
                "Too much of the pane kept changing before scrolling. Wait for loading or animation to pause.",
            ),
            Self::UserStopped => (
                "Capture stopped",
                "Scroll to PDF was canceled before the first page finished.",
            ),
            Self::NoMovementFromStart => (
                "Pane did not scroll",
                "Select inside a scrollable area that still has content below.",
            ),
            _ => (
                "Could not capture the pane",
                "Use a regular visible window on the desktop and try again.",
            ),
        }
    }

    pub fn partial_details(self) -> (&'static str, &'static str) {
        match self {
            Self::UserStopped => (
                "Partial PDF saved (stopped)",
                "Captured up to where you stopped. Click Open to review or delete.",
            ),
            Self::NotForeground => (
                "Partial PDF saved (focus lost)",
                "Another window took focus mid-scroll. Keep the target window active.",
            ),
            Self::PaneCovered | Self::TargetChanged => (
                "Partial PDF saved (pane moved or covered)",
                "Keep the target pane uncovered and stationary while scrolling.",
            ),
            Self::MouseMoved => (
                "Partial PDF saved (mouse moved)",
                "Leave the pointer still until Scroll to PDF reaches the bottom.",
            ),
            Self::StillLoading | Self::UnstableFrame => (
                "Partial PDF saved (still loading)",
                "Content kept loading or animating past the retry window. Wait for it to load and retry.",
            ),
            Self::ScrollBlocked => (
                "Partial PDF saved (scroll stopped)",
                "The pane stopped scrolling before the bottom. Click inside the pane and retry.",
            ),
            Self::NoSafeOverlap => (
                "Partial PDF saved (seam uncertain)",
                "Rows repeated or jumped without a safe match. Capture a region with distinct rows.",
            ),
            Self::Timeout => (
                "Partial PDF saved (timed out)",
                "Reached the 90-second capture limit. Start lower in the thread for the rest.",
            ),
            Self::Limit => (
                "Partial PDF saved (size limit)",
                "Reached the maximum PDF length. Start lower in the thread for the rest.",
            ),
            Self::CaptureFailed => (
                "Partial PDF saved (capture interrupted)",
                "A screen read failed mid-run. Keep the window visible and try again.",
            ),
            _ => (
                "Partial PDF saved",
                "Scroll to PDF stopped before reaching the bottom.",
            ),
        }
    }
}

pub fn valid_pane(r: RECT, controls: RECT) -> Result<(), PaneError> {
    let _ = (MIN_WIDTH, MIN_HEIGHT);
    let mons: Vec<MonitorRect> = monitors()
        .into_iter()
        .map(|m| MonitorRect {
            left: m.rect.left,
            top: m.rect.top,
            right: m.rect.right,
            bottom: m.rect.bottom,
            dpi: m.dpi,
        })
        .collect();
    scroll_pdf_core::valid_pane_in_monitors(
        r.left,
        r.top,
        r.right,
        r.bottom,
        (controls.left, controls.top, controls.right, controls.bottom),
        &mons,
        MAX_FRAME_PIXELS,
    )
    .map_err(|e| match e {
        PaneBoundsError::TooSmall => PaneError::TooSmall,
        PaneBoundsError::TooLarge => PaneError::TooLarge,
        PaneBoundsError::OverControls => PaneError::OverLedge,
        PaneBoundsError::NotOnOneDisplay => PaneError::NotOnOneDisplay,
    })
}

fn mouse() -> Option<POINT> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point).ok()? };
    Some(point)
}

fn same_point(a: POINT, b: POINT) -> bool {
    (a.x - b.x).abs() <= 1 && (a.y - b.y).abs() <= 1
}

fn inside_rect(r: RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

fn root(h: HWND) -> HWND {
    unsafe { GetAncestor(h, GA_ROOT) }
}

fn window_pid(h: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

fn process_elevated(proc_handle: windows::Win32::Foundation::HANDLE) -> Option<bool> {
    unsafe {
        let mut token = windows::Win32::Foundation::HANDLE::default();
        OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token).ok()?;
        let mut elev = TOKEN_ELEVATION::default();
        let mut out_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut _ as *mut _),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut out_len,
        );
        let _ = CloseHandle(token);
        ok.ok()?;
        Some(elev.TokenIsElevated != 0)
    }
}

fn is_target_elevated_mismatch(target: HWND) -> bool {
    let pid = window_pid(target);
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    let self_elevated = unsafe { process_elevated(GetCurrentProcess()) }.unwrap_or(false);
    if self_elevated {
        return false;
    }
    unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => {
                let target_elev = process_elevated(h).unwrap_or(false);
                let _ = CloseHandle(h);
                target_elev
            }
            Err(_) => GetLastError() == ERROR_ACCESS_DENIED,
        }
    }
}

fn check_pane(target: HWND, r: RECT, win: Option<RECT>) -> Result<(), End> {
    unsafe {
        if !IsWindow(Some(target)).as_bool() || root(GetForegroundWindow()) != target {
            return Err(End::NotForeground);
        }
        // The pane rectangle is fixed at the start; a moved or resized window
        // would put other content under it.
        if let Some(win) = win {
            let mut now = RECT::default();
            if GetWindowRect(target, &mut now).is_err() || now != win {
                return Err(End::TargetChanged);
            }
        }
        // A 5 x 5 grid, edges included, so a small window over the middle of the
        // pane is caught here instead of surfacing later as a failed seam.
        let (w, h) = (r.right - r.left - 5, r.bottom - r.top - 5);
        for i in 0..5 {
            for j in 0..5 {
                let p = POINT { x: r.left + 2 + w * i / 4, y: r.top + 2 + h * j / 4 };
                if root(WindowFromPoint(p)) != target {
                    return Err(End::PaneCovered);
                }
            }
        }
        Ok(())
    }
}

fn window_rect(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(h, &mut r) }.ok().map(|_| r)
}

fn modifier_held() -> bool {
    [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN]
        .iter()
        .any(|k| unsafe { GetAsyncKeyState(k.0 as i32) } < 0)
}

fn stopped(stop: &AtomicBool) -> bool {
    stop.load(Relaxed) || (unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } < 0)
}

fn check_live(
    stop: &AtomicBool,
    target: HWND,
    r: RECT,
    win: Option<RECT>,
    parked: POINT,
) -> Result<(), End> {
    if stopped(stop) {
        return Err(End::UserStopped);
    }
    check_pane(target, r, win)?;
    let now_mouse = mouse().ok_or(End::CaptureFailed)?;
    if !same_point(now_mouse, parked) {
        return Err(End::MouseMoved);
    }
    if root(unsafe { WindowFromPoint(parked) }) != target {
        return Err(End::PaneCovered);
    }
    if modifier_held() {
        return Err(End::UserStopped);
    }
    Ok(())
}

fn sleep_checked(
    dur: Duration,
    stop: &AtomicBool,
    target: HWND,
    r: RECT,
    win: Option<RECT>,
    parked: POINT,
) -> Result<(), End> {
    let start = Instant::now();
    loop {
        check_live(stop, target, r, win, parked)?;
        let elapsed = start.elapsed();
        if elapsed >= dur {
            return Ok(());
        }
        std::thread::sleep((dur - elapsed).min(Duration::from_millis(40)));
    }
}

fn grab_with_retry(r: RECT) -> Result<Frame, End> {
    grab(r).or_else(|_| {
        std::thread::sleep(Duration::from_millis(30));
        grab(r).map_err(|_| End::CaptureFailed)
    })
}

fn settle(
    r: RECT,
    win: Option<RECT>,
    stop: &AtomicBool,
    target: HWND,
    parked: POINT,
    wheel: usize,
    timeout: Duration,
) -> Result<Frame, End> {
    let start = Instant::now();
    let (mut samples, mut broad, mut local) = (0, 0, 0);
    let mut anchor: Option<Frame> = None;
    let mut consecutive = 0;
    while start.elapsed() < timeout {
        check_live(stop, target, r, win, parked)?;
        let frame = grab_with_retry(r)?;
        check_live(stop, target, r, win, parked)?;
        samples += 1;
        if let Some(old) = &anchor {
            match scroll_pdf_core::stability(&old.px, &frame.px, frame.w as usize) {
                Stability::BroadChange => broad += 1,
                kind => {
                    if kind == Stability::LocalChange {
                        local += 1;
                    }
                    consecutive += 1;
                    if consecutive >= 2 {
                        if broad > 0 || local > 0 {
                            crate::note(&format!(
                                "Scroll PDF stability: wheel={wheel} samples={samples} broad={broad} local={local} elapsed_ms={}",
                                start.elapsed().as_millis()
                            ));
                        }
                        return Ok(frame);
                    }
                    sleep_checked(Duration::from_millis(60), stop, target, r, win, parked)?;
                    continue;
                }
            }
        }
        anchor = Some(frame);
        consecutive = 0;
        sleep_checked(Duration::from_millis(60), stop, target, r, win, parked)?;
    }
    crate::note(&format!(
        "Scroll PDF settle timeout: wheel={wheel} samples={samples} broad={broad} local={local} elapsed_ms={}",
        start.elapsed().as_millis()
    ));
    Err(if wheel == 0 { End::UnstableFrame } else { End::StillLoading })
}

fn wheel_once() -> bool {
    let i = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { mouseData: (-120i32) as u32, dwFlags: MOUSEEVENTF_WHEEL, ..Default::default() },
        },
    };
    unsafe { SendInput(&[i], size_of::<INPUT>() as i32) == 1 }
}

/// Move pointer safely on single or mixed-DPI multi-monitor setups and verify where it landed.
fn move_cursor_verified(want: POINT, bounds: RECT, target: HWND) -> Result<POINT, End> {
    for _ in 0..3 {
        unsafe {
            SetCursorPos(want.x, want.y).map_err(|_| End::CaptureFailed)?;
        }
        std::thread::sleep(Duration::from_millis(15));
        let actual = mouse().ok_or(End::CaptureFailed)?;
        if same_point(actual, want) {
            return if root(unsafe { WindowFromPoint(actual) }) == target {
                Ok(actual)
            } else {
                Err(End::PaneCovered)
            };
        }
        if inside_rect(bounds, actual) && root(unsafe { WindowFromPoint(actual) }) == target {
            return Ok(actual);
        }
    }
    let actual = mouse().ok_or(End::CaptureFailed)?;
    if inside_rect(bounds, actual) && root(unsafe { WindowFromPoint(actual) }) == target {
        Ok(actual)
    } else if !inside_rect(bounds, actual) {
        Err(End::MouseMoved)
    } else {
        Err(End::PaneCovered)
    }
}

/// Cursor restoration must also run if initial capture fails.
struct Pointer {
    before: POINT,
    parked: POINT,
}

impl Drop for Pointer {
    fn drop(&mut self) {
        if mouse().is_some_and(|p| same_point(p, self.parked)) {
            for _ in 0..3 {
                unsafe {
                    let _ = SetCursorPos(self.before.x, self.before.y);
                }
                if mouse().is_some_and(|p| same_point(p, self.before)) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ScrollState {
    scrollable: bool,
    percent: f64,
    view_size: f64,
    rect: RECT,
}

impl ScrollState {
    fn as_hint(self) -> ScrollHint {
        ScrollHint {
            scrollable: self.scrollable,
            percent: Some(self.percent),
            view_size: Some(self.view_size),
        }
    }
}

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self(hr.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

struct ScrollProbe {
    _com: ComGuard,
    uia: Option<IUIAutomation>,
}

impl ScrollProbe {
    fn new() -> Self {
        let _com = ComGuard::init();
        let uia = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.ok();
        Self { _com, uia }
    }

    fn probe_point(&self, target: HWND, r: RECT, pt: POINT) -> Option<ScrollState> {
        if let Some(uia) = &self.uia {
            if let Some(st) = self.probe_uia(uia, target, r, pt) {
                return Some(st);
            }
        }
        probe_win32_scroll(pt, r)
    }

    /// Read ONLY native window handle, bounding rect, and scroll percentages — never names, titles, or text.
    fn probe_uia(&self, uia: &IUIAutomation, target: HWND, r: RECT, pt: POINT) -> Option<ScrollState> {
        unsafe {
            let mut cur = uia.ElementFromPoint(pt).ok()?;
            let walker: IUIAutomationTreeWalker = uia.RawViewWalker().ok()?;
            let mut non_scrollable: Option<ScrollState> = None;
            let pane_h = (r.bottom - r.top).max(1);
            let pane_w = (r.right - r.left).max(1);
            for _ in 0..24 {
                if let Ok(native) = cur.CurrentNativeWindowHandle() {
                    if !native.0.is_null() && root(native) != target {
                        break;
                    }
                }
                if let Ok(er) = cur.CurrentBoundingRectangle() {
                    if let Some(ov) = intersect(&er, &r) {
                        let ov_h = ov.bottom - ov.top;
                        let ov_w = ov.right - ov.left;
                        if ov_h * 100 >= pane_h * 40 && ov_w * 100 >= pane_w * 30 {
                            if let Ok(pat) = cur.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId) {
                                let scrollable = pat.CurrentVerticallyScrollable().ok()?.as_bool();
                                let percent = pat.CurrentVerticalScrollPercent().unwrap_or(-1.0);
                                let view_size = pat.CurrentVerticalViewSize().unwrap_or(100.0);
                                let st = ScrollState { scrollable, percent, view_size, rect: er };
                                if scrollable {
                                    return Some(st);
                                }
                                if non_scrollable.is_none() {
                                    non_scrollable = Some(st);
                                }
                            }
                        }
                    }
                }
                match walker.GetParentElement(&cur) {
                    Ok(parent) => cur = parent,
                    Err(_) => break,
                }
            }
            non_scrollable
        }
    }

    fn probe(&self, target: HWND, r: RECT, parked: POINT) -> Option<ScrollState> {
        let center = POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
        self.probe_point(target, r, center)
            .or_else(|| self.probe_point(target, r, parked))
    }
}

fn probe_win32_scroll(pt: POINT, r: RECT) -> Option<ScrollState> {
    unsafe {
        let h = WindowFromPoint(pt);
        if h.0.is_null() {
            return None;
        }
        let mut si = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            ..Default::default()
        };
        if GetScrollInfo(h, SB_VERT, &mut si).is_err() {
            return None;
        }
        let max_pos = si.nMax - (si.nPage as i32).saturating_sub(1);
        let span = max_pos - si.nMin;
        if span <= 0 {
            return None;
        }
        let mut wr = RECT::default();
        let _ = GetWindowRect(h, &mut wr);
        let percent = ((si.nPos - si.nMin) as f64 * 100.0 / span as f64).clamp(0.0, 100.0);
        let view_size = ((si.nPage as f64) * 100.0 / (si.nMax - si.nMin + 1).max(1) as f64).clamp(1.0, 100.0);
        let rect = intersect(&wr, &r).unwrap_or(r);
        Some(ScrollState { scrollable: true, percent, view_size, rect })
    }
}

fn choose_park_point(r: RECT, scroll_rect: Option<RECT>) -> POINT {
    let active = scroll_rect.and_then(|sr| intersect(&sr, &r)).unwrap_or(r);
    let w = (active.right - active.left).max(1);
    let h = (active.bottom - active.top).max(1);
    let inset_x = if w < 140 { w / 2 } else { (w / 8).clamp(24, 64) };
    POINT {
        x: (active.left + inset_x).clamp(r.left + 4, r.right - 4),
        y: (active.top + h / 2).clamp(r.top + 4, r.bottom - 4),
    }
}

fn center_park_point(r: RECT, scroll_rect: Option<RECT>) -> POINT {
    let active = scroll_rect.and_then(|sr| intersect(&sr, &r)).unwrap_or(r);
    POINT {
        x: ((active.left + active.right) / 2).clamp(r.left + 4, r.right - 4),
        y: ((active.top + active.bottom) / 2).clamp(r.top + 4, r.bottom - 4),
    }
}

fn map_stall_end(s: StallEnd) -> End {
    match s {
        StallEnd::NoMoreMovement => End::NoMoreMovement,
        StallEnd::AlreadyAtBottom => End::AlreadyAtBottom,
        StallEnd::NoMovementFromStart => End::NoMovementFromStart,
        StallEnd::StillLoading => End::StillLoading,
        StallEnd::ScrollBlocked => End::ScrollBlocked,
    }
}

pub fn run(r: RECT, hwnd: isize, stop: &AtomicBool) -> Result<Captured, End> {
    let target = root(HWND(hwnd as *mut _));
    if target.0.is_null() || !unsafe { IsWindow(Some(target)) }.as_bool() {
        return Err(End::TargetChanged);
    }
    if is_target_elevated_mismatch(target) {
        return Err(End::ElevatedTarget);
    }

    // Overlay destruction and Windows foreground restoration are asynchronous.
    // Give the selected window a short chance to return, without sending input
    // or redirecting the mouse until the whole pane passes the check.
    std::thread::sleep(Duration::from_millis(120));
    let mut target_check = check_pane(target, r, None);
    for _ in 0..16 {
        if stopped(stop) {
            return Err(End::UserStopped);
        }
        if target_check.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
        target_check = check_pane(target, r, None);
    }
    target_check?;
    let win = window_rect(target);
    if stopped(stop) {
        return Err(End::UserStopped);
    }
    if !mouse().is_some_and(|p| p.x >= r.left - 40 && p.x <= r.right + 40 && p.y >= r.top - 40 && p.y <= r.bottom + 40) {
        return Err(End::MouseMoved);
    }
    let before = mouse().ok_or(End::CaptureFailed)?;

    let probe = ScrollProbe::new();
    let initial_state = probe.probe(target, r, center_park_point(r, None));
    let want_parked = choose_park_point(r, initial_state.filter(|s| s.scrollable).map(|s| s.rect));
    let mut parked = move_cursor_verified(want_parked, r, target)?;
    let mut pointer = Pointer { before, parked };

    let initial = settle(r, win, stop, target, parked, 0, Duration::from_millis(3000))?;
    let mut scroll_state = probe.probe(target, r, parked);
    if let Some(st) = scroll_state.filter(|s| s.scrollable) {
        if !inside_rect(st.rect, parked) {
            let better = choose_park_point(r, Some(st.rect));
            parked = move_cursor_verified(better, r, target)?;
            pointer.parked = parked;
        }
    }

    let width = initial.w as usize;
    let height = initial.h as usize;
    let mut stitcher = Stitcher::new(initial.px, width, height, MAX_OUTPUT_ROWS, MAX_OUTPUT_PIXELS);
    let deadline = Instant::now() + DEADLINE;
    let mut moved = false;
    let mut tried_center = false;
    let mut end = End::Limit;
    let mut steps = 0usize;

    for wheel in 1..=MAX_STEPS {
        steps = wheel;
        if Instant::now() >= deadline {
            end = End::Timeout;
            break;
        }
        if let Err(reason) = check_live(stop, target, r, win, parked) {
            end = reason;
            break;
        }
        let before_scroll = probe.probe(target, r, parked).or(scroll_state);
        if !wheel_once() {
            end = End::CaptureFailed;
            break;
        }
        if let Err(reason) = sleep_checked(Duration::from_millis(110), stop, target, r, win, parked) {
            end = reason;
            break;
        }
        let current = match settle(r, win, stop, target, parked, wheel, Duration::from_millis(2550)) {
            Ok(f) => f,
            Err(reason) => {
                end = reason;
                break;
            }
        };
        let after_scroll = probe.probe(target, r, parked);

        // Guard against scroll-chaining into an outer scroll container once the inner pane hit bottom.
        if let (Some(sb), Some(sa)) = (before_scroll, after_scroll) {
            if sb.scrollable && sb.percent >= 99.0 && (sa.rect.top - sb.rect.top).abs() >= 4 && sa.percent >= 99.0 {
                end = if moved { End::NoMoreMovement } else { End::AlreadyAtBottom };
                break;
            }
        }
        if after_scroll.is_some() {
            scroll_state = after_scroll;
        }

        match stitcher.push(current.px.clone()) {
            PushOutcome::Advanced => {
                moved = true;
            }
            PushOutcome::Limit => {
                end = End::Limit;
                break;
            }
            PushOutcome::Uncertain => {
                // One bounded re-settle before refusing an uncertain seam.
                if let Err(reason) = sleep_checked(Duration::from_millis(300), stop, target, r, win, parked) {
                    end = reason;
                    break;
                }
                match settle(r, win, stop, target, parked, wheel, Duration::from_millis(1500)) {
                    Ok(retry_frame) => match stitcher.push(retry_frame.px) {
                        PushOutcome::Advanced => moved = true,
                        PushOutcome::Limit => {
                            end = End::Limit;
                            break;
                        }
                        PushOutcome::Still => {}
                        PushOutcome::Uncertain => {
                            end = End::NoSafeOverlap;
                            break;
                        }
                    },
                    Err(reason) => {
                        end = reason;
                        break;
                    }
                }
            }
            PushOutcome::Still => {
                let confirmed_bottom = scroll_state.is_some_and(|s| s.scrollable && s.percent >= 99.0);
                if !moved && !tried_center && !confirmed_bottom {
                    tried_center = true;
                    let center = center_park_point(r, scroll_state.filter(|s| s.scrollable).map(|s| s.rect));
                    if !same_point(center, parked) {
                        match move_cursor_verified(center, r, target) {
                            Ok(new_p) => {
                                parked = new_p;
                                pointer.parked = parked;
                                continue;
                            }
                            Err(reason) => {
                                end = reason;
                                break;
                            }
                        }
                    }
                }

                // Bounded delayed-loading / lazy-fetch retries (~2.3 s, extended up to ~3.5 s if active loading observed).
                let stages = [250u64, 450, 700, 900];
                let mut resumed = false;
                let mut saw_loading = false;
                let was_at_bottom = scroll_state.is_some_and(|s| s.scrollable && s.percent >= 99.0);
                let base_view_size = scroll_state.filter(|s| s.scrollable).map(|s| s.view_size);

                for (idx, wait_ms) in stages.iter().enumerate() {
                    if Instant::now() >= deadline {
                        end = End::Timeout;
                        break;
                    }
                    if let Err(reason) = sleep_checked(Duration::from_millis(*wait_ms), stop, target, r, win, parked) {
                        end = reason;
                        break;
                    }
                    let probe_now = probe.probe(target, r, parked);
                    if let Some(sn) = probe_now {
                        scroll_state = Some(sn);
                        if sn.scrollable {
                            let view_grew_content = base_view_size.is_some_and(|vs| sn.view_size + 0.5 < vs);
                            if view_grew_content || (was_at_bottom && sn.percent < 98.5) {
                                resumed = true;
                                break;
                            }
                            if sn.percent < 98.5 {
                                saw_loading = true;
                            }
                        }
                    }
                    // Send a gentle probe wheel when not pinned at 100%, or when UIA is unavailable,
                    // so below-the-fold lazy content or non-UIA scroll containers can advance.
                    if (idx == 1 && !scroll_state.is_some_and(|s| s.scrollable && s.percent >= 99.0))
                        || (idx == 3 && scroll_state.is_none())
                    {
                        if !wheel_once() {
                            end = End::CaptureFailed;
                            break;
                        }
                        if let Err(reason) = sleep_checked(Duration::from_millis(120), stop, target, r, win, parked) {
                            end = reason;
                            break;
                        }
                    }
                    match settle(r, win, stop, target, parked, wheel, Duration::from_millis(1200)) {
                        Ok(retry_frame) => {
                            let after_retry = probe.probe(target, r, parked);
                            if let (Some(sb), Some(sa)) = (scroll_state, after_retry) {
                                if sb.scrollable && sb.percent >= 99.0 && (sa.rect.top - sb.rect.top).abs() >= 4 && sa.percent >= 99.0 {
                                    break;
                                }
                            }
                            if after_retry.is_some() {
                                scroll_state = after_retry;
                            }
                            match stitcher.push(retry_frame.px) {
                                PushOutcome::Advanced => {
                                    moved = true;
                                    resumed = true;
                                    break;
                                }
                                PushOutcome::Limit => {
                                    end = End::Limit;
                                    resumed = false;
                                    break;
                                }
                                PushOutcome::Uncertain => {
                                    saw_loading = true;
                                }
                                PushOutcome::Still => {}
                            }
                        }
                        Err(End::StillLoading) => {
                            saw_loading = true;
                        }
                        Err(reason) => {
                            end = reason;
                            break;
                        }
                    }
                }

                // If active loading/view_size shrinkage was seen, allow two more bounded 600 ms waits.
                if !resumed && saw_loading && !matches!(end, End::UserStopped | End::NotForeground | End::PaneCovered | End::TargetChanged | End::MouseMoved | End::CaptureFailed | End::Limit | End::Timeout) {
                    for _ in 0..2 {
                        if Instant::now() >= deadline {
                            end = End::Timeout;
                            break;
                        }
                        if let Err(reason) = sleep_checked(Duration::from_millis(600), stop, target, r, win, parked) {
                            end = reason;
                            break;
                        }
                        if let Some(sn) = probe.probe(target, r, parked) {
                            scroll_state = Some(sn);
                            if sn.scrollable
                                && (base_view_size.is_some_and(|vs| sn.view_size + 0.5 < vs)
                                    || (was_at_bottom && sn.percent < 98.5))
                            {
                                resumed = true;
                                break;
                            }
                        }
                        match settle(r, win, stop, target, parked, wheel, Duration::from_millis(1200)) {
                            Ok(retry_frame) => match stitcher.push(retry_frame.px) {
                                PushOutcome::Advanced => {
                                    moved = true;
                                    resumed = true;
                                    saw_loading = false;
                                    break;
                                }
                                PushOutcome::Limit => {
                                    end = End::Limit;
                                    break;
                                }
                                PushOutcome::Uncertain => saw_loading = true,
                                PushOutcome::Still => saw_loading = false,
                            },
                            Err(End::StillLoading) => saw_loading = true,
                            Err(reason) => {
                                end = reason;
                                break;
                            }
                        }
                    }
                }

                if resumed {
                    continue;
                }
                if !matches!(end, End::UserStopped | End::NotForeground | End::PaneCovered | End::TargetChanged | End::MouseMoved | End::CaptureFailed | End::Limit | End::Timeout) {
                    let final_probe = probe.probe(target, r, parked).or(scroll_state);
                    end = map_stall_end(scroll_pdf_core::classify_stall_end(
                        moved,
                        final_probe.map(ScrollState::as_hint),
                        saw_loading,
                    ));
                }
                break;
            }
        }
    }

    let (head, foot) = stitcher.sticky_bars();
    let pct_log = scroll_state.map_or(-1, |s| s.percent.round() as i32);
    crate::note(&format!(
        "Scroll PDF ended: wheel={steps} reason={end:?} rows={} head={head} foot={foot} scroll_pct={pct_log}",
        stitcher.total_h
    ));
    if matches!(end, End::NoMovementFromStart | End::ElevatedTarget) {
        return Err(end);
    }
    Ok(Captured {
        frame: Frame {
            w: stitcher.width as i32,
            h: stitcher.total_h as i32,
            px: stitcher.stitched,
        },
        end,
    })
}

#[cfg(test)]
mod evidence_tests {
    use super::End;
    use crate::evidence_pack::Coverage;

    #[test]
    fn wheel_stop_is_uncertain_and_interrupted_capture_is_partial() {
        for end in [End::NoMoreMovement, End::NoMovementFromStart] {
            assert_eq!(end.evidence_coverage(), Coverage::ScrollUncertain);
        }
        for end in [End::UserStopped, End::TargetChanged, End::NotForeground, End::PaneCovered,
            End::MouseMoved, End::UnstableFrame, End::NoSafeOverlap, End::CaptureFailed, End::Limit] {
            assert_eq!(end.evidence_coverage(), Coverage::ScrollPartial);
        }
    }
}

//! Native, focusable search input. The rest of the ledge stays non-activating.
use std::cell::Cell;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::{EM_GETSEL, EM_LIMITTEXT, EM_REPLACESEL, EM_SETCUEBANNER, EM_SETSEL};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Result, w};

/// A native EDIT has its own real focus, IME and selection. The shelf and
/// other Ledge Grab windows stay non-activating unless search is requested.
pub(crate) struct SearchEdit {
    pub(crate) host: HWND,
    pub(crate) edit: HWND,
    previous: HWND,
    font: HFONT,
    font_dpi: u32,
    ime: Box<Cell<ImeState>>,
}

impl SearchEdit {
    pub(crate) fn new(owner: HWND, hidden: bool, dpi: u32) -> Result<Self> {
        unsafe {
            let inst: HINSTANCE = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?.into();
            let class = w!("LedgeGrabSearch");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(search_host_proc),
                hInstance: inst,
                ..Default::default()
            });
            let previous = GetForegroundWindow();
            let host = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class, w!("Ledge Grab shelf search"), WS_POPUP,
                0, 0, 200, 30, Some(owner), None, Some(inst), None,
            )?;
            let edit = match CreateWindowExW(
                WINDOW_EX_STYLE(0), w!("EDIT"), w!(""), WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                0, 0, 200, 30, Some(host), None, Some(inst), None,
            ) {
                Ok(edit) => edit,
                Err(err) => {
                    let _ = DestroyWindow(host);
                    return Err(err);
                }
            };
            // Keep the stock EDIT's text input and candidate UI in charge.
            // The cell is heap-stable until this subclass is removed in Drop.
            let ime = Box::new(Cell::new(ImeState::default()));
            if !SetWindowSubclass(edit, Some(search_edit_proc), 1, (&*ime as *const Cell<ImeState>) as usize).as_bool() {
                let _ = DestroyWindow(host);
                return Err(windows::core::Error::from(E_FAIL));
            }
            let font = GetStockObject(DEFAULT_GUI_FONT);
            SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(0)));
            SendMessageW(edit, EM_LIMITTEXT, Some(WPARAM(256)), None);
            SendMessageW(edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(if hidden { w!("Search hidden screenshots") } else { w!("Search screenshot text") }.as_ptr() as isize)));
            let _ = SetWindowDisplayAffinity(host, WDA_EXCLUDEFROMCAPTURE);
            let mut this = Self { host, edit, previous, font: HFONT::default(), font_dpi: 0, ime };
            this.sync_font(dpi);
            Ok(this)
        }
    }

    pub(crate) fn focus(&self) {
        unsafe {
            let _ = SetForegroundWindow(self.host);
            if GetForegroundWindow() == self.host {
                let _ = SetFocus(Some(self.edit));
            }
        }
    }

    pub(crate) fn close(self) {
        unsafe {
            let in_search = GetForegroundWindow() == self.host;
            if in_search && IsWindow(Some(self.previous)).as_bool() {
                let _ = SetForegroundWindow(self.previous);
            }
            // Drop destroys our host and its EDIT before freeing the font.
        }
    }

    fn sync_font(&mut self, dpi: u32) {
        let dpi = dpi.max(1);
        if dpi == self.font_dpi {
            return;
        }
        self.font_dpi = dpi;
        unsafe {
            let font = CreateFontW(
                search_font_height(dpi), 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0,
                DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
                u32::from(DEFAULT_PITCH.0 | FF_DONTCARE.0), w!("Segoe UI"),
            );
            if font.is_invalid() {
                return; // Keep the last assigned (or stock) font if creation fails.
            }
            SendMessageW(self.edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            let old = std::mem::replace(&mut self.font, font);
            if !old.is_invalid() {
                let _ = DeleteObject(old.into());
            }
        }
    }

    pub(crate) fn place(&mut self, shelf: RECT, dpi: u32, pad: f32, visible: bool) {
        let scale = dpi as f32 / 96.0;
        self.sync_font(dpi);
        let px = |d: f32| (d * scale).round() as i32;
        let width = (shelf.right - shelf.left - px(pad * 2.0)).max(1);
        let h = px(25.0).max(1);
        unsafe {
            let _ = SetWindowPos(
                self.host, Some(HWND_TOPMOST), shelf.left + px(pad),
                shelf.top + px(13.0), width, h,
                SWP_NOACTIVATE | if visible { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW },
            );
            let _ = SetWindowPos(self.edit, None, 0, 0, width, h, SWP_NOACTIVATE | SWP_NOZORDER);
        }
    }

    pub(crate) fn ime_active(&self) -> bool {
        let state = self.ime.get();
        state.composing || state.candidates != 0
    }

    pub(crate) fn clear(&self) {
        self.select_all();
        unsafe {
            SendMessageW(self.edit, EM_REPLACESEL, Some(WPARAM(1)), Some(LPARAM(w!("").as_ptr() as isize)));
        }
    }

    pub(crate) fn select_all(&self) {
        unsafe {
            SendMessageW(self.edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    }

    pub(crate) fn delete_previous_word(&self) {
        unsafe {
            let mut start = 0u32;
            let mut end = 0u32;
            SendMessageW(
                self.edit, EM_GETSEL, Some(WPARAM((&mut start as *mut u32) as usize)),
                Some(LPARAM((&mut end as *mut u32) as isize)),
            );
            let (text, len) = self.text();
            if let Some((from, to)) = previous_word_range(&text[..len], start as usize, end as usize) {
                SendMessageW(self.edit, EM_SETSEL, Some(WPARAM(from)), Some(LPARAM(to as isize)));
                // Keep the native EDIT undo buffer, caret, and EN_CHANGE notification.
                SendMessageW(self.edit, EM_REPLACESEL, Some(WPARAM(1)), Some(LPARAM(w!("").as_ptr() as isize)));
            }
        }
    }

    fn text(&self) -> ([u16; 257], usize) {
        let mut text = [0u16; 257];
        let len = unsafe { GetWindowTextW(self.edit, &mut text) };
        (text, len.max(0) as usize)
    }

    pub(crate) fn query(&self) -> String {
        let (text, len) = self.text();
        String::from_utf16_lossy(&text[..len])
    }
}

impl Drop for SearchEdit {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(Some(self.edit)).as_bool() {
                let _ = RemoveWindowSubclass(self.edit, Some(search_edit_proc), 1);
            }
            if IsWindow(Some(self.host)).as_bool() {
                let _ = DestroyWindow(self.host);
            }
            if !self.font.is_invalid() && !IsWindow(Some(self.edit)).as_bool() {
                let _ = DeleteObject(self.font.into());
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct ImeState {
    composing: bool,
    candidates: u32,
}

impl ImeState {
    fn update(&mut self, msg: u32, wp: usize, lp: u32) {
        // IMM notification values. No IME dependency or keyboard hook needed.
        const IMN_CLOSECANDIDATE: usize = 4;
        const IMN_OPENCANDIDATE: usize = 5;
        const GCS_COMPSTR: u32 = 8;
        match msg {
            WM_IME_STARTCOMPOSITION => self.composing = true,
            WM_IME_COMPOSITION if lp & GCS_COMPSTR != 0 => self.composing = true,
            WM_IME_ENDCOMPOSITION => self.composing = false,
            WM_IME_NOTIFY if wp == IMN_OPENCANDIDATE => self.candidates |= lp.max(1),
            WM_IME_NOTIFY if wp == IMN_CLOSECANDIDATE => {
                // Some IMEs omit the candidate-list mask when all lists close.
                self.candidates = if lp == 0 { 0 } else { self.candidates & !lp };
            }
            WM_IME_SETCONTEXT if wp == 0 => *self = Self::default(),
            WM_KILLFOCUS | WM_INPUTLANGCHANGE => *self = Self::default(),
            _ => {}
        }
    }
}

unsafe extern "system" fn search_edit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, data: usize) -> LRESULT {
    unsafe {
        let state = &*(data as *const Cell<ImeState>);
        let mut next = state.get();
        next.update(msg, wp.0, lp.0 as u32);
        state.set(next);
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

fn search_font_height(dpi: u32) -> i32 {
    // Negative LOGFONT height selects glyph height, rather than the cell height.
    -(((13 * i64::from(dpi) + 48) / 96).max(1) as i32)
}

fn previous_word_range(text: &[u16], start: usize, end: usize) -> Option<(usize, usize)> {
    let (mut start, mut end) = (start.min(end).min(text.len()), start.max(end).min(text.len()));
    let splits_pair = |i: usize| {
        i > 0 && i < text.len() && (0xd800..=0xdbff).contains(&text[i - 1])
            && (0xdc00..=0xdfff).contains(&text[i])
    };
    if splits_pair(start) {
        start -= 1;
    }
    if splits_pair(end) {
        end += 1;
    }
    if start != end {
        return Some((start, end));
    }
    let prefix = String::from_utf16_lossy(&text[..start]);
    let mut chars = prefix.chars().rev().peekable();
    while chars.peek().is_some_and(|c| c.is_whitespace()) {
        start -= chars.next().unwrap().len_utf16();
    }
    // Treat punctuation as its own run while keeping contractions, combining
    // accents and astral text intact. Offsets stay in native UTF-16 code units.
    let punctuation = |c: char| {
        (c.is_ascii_punctuation() && c != '_' && c != '\'')
            || matches!(c, '–' | '—' | '…' | '“' | '”' | '。' | '、' | '，' | '！' | '？')
    };
    if let Some(&tail) = chars.peek() {
        let kind = punctuation(tail);
        for c in chars.take_while(|&c| !c.is_whitespace() && punctuation(c) == kind) {
            start -= c.len_utf16();
        }
    }
    (start != end).then_some((start, end))
}

unsafe extern "system" fn search_host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_CTLCOLOREDIT {
            let dc = HDC(wp.0 as *mut _);
            SetTextColor(dc, COLORREF(0x00efefef));
            SetBkColor(dc, COLORREF(0x00303030));
            SetDCBrushColor(dc, COLORREF(0x00303030));
            return LRESULT(GetStockObject(DC_BRUSH).0 as isize);
        }
        if msg == WM_ACTIVATE && (wp.0 & 0xffff) != WA_INACTIVE as usize
            && let Ok(edit) = GetWindow(hwnd, GW_CHILD)
        {
            let _ = SetFocus(Some(edit));
        }
        let action = if msg == WM_COMMAND && (wp.0 >> 16) == EN_CHANGE as usize {
            Some(0)
        } else if msg == WM_ACTIVATE {
            Some(2)
        } else if msg == WM_CLOSE {
            Some(1)
        } else {
            None
        };
        if let Some(action) = action {
            if let Ok(owner) = GetWindow(hwnd, GW_OWNER) {
                let _ = PostMessageW(Some(owner), crate::WM_SEARCH_EDIT, WPARAM(action), LPARAM(hwnd.0 as isize));
            }
            if msg != WM_ACTIVATE {
                return LRESULT(0);
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    use super::{previous_word_range, search_font_height};

    #[test]
    fn composition_and_candidate_activity_are_independent() {
        use super::{ImeState, WM_IME_STARTCOMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_NOTIFY, WM_KILLFOCUS};
        let mut state = ImeState::default();
        state.update(WM_IME_STARTCOMPOSITION, 0, 0);
        state.update(WM_IME_NOTIFY, 5, 0b10);
        state.update(WM_IME_ENDCOMPOSITION, 0, 0);
        assert!(!state.composing);
        assert_eq!(state.candidates, 0b10);
        state.update(WM_IME_NOTIFY, 4, 0b10);
        assert_eq!(state.candidates, 0);
        state.update(WM_IME_STARTCOMPOSITION, 0, 0);
        state.update(WM_KILLFOCUS, 0, 0);
        assert!(!state.composing && state.candidates == 0);
    }

    #[test]
    fn zero_candidate_close_mask_clears_every_list() {
        use super::{ImeState, WM_IME_NOTIFY, WM_IME_SETCONTEXT, WM_IME_STARTCOMPOSITION};
        let mut state = ImeState::default();
        state.update(WM_IME_NOTIFY, 5, 0b110);
        state.update(WM_IME_NOTIFY, 4, 0b100);
        assert_eq!(state.candidates, 0b10);
        state.update(WM_IME_NOTIFY, 4, 0);
        assert_eq!(state.candidates, 0);

        state.update(WM_IME_STARTCOMPOSITION, 0, 0);
        state.update(WM_IME_NOTIFY, 5, 0b10);
        state.update(WM_IME_SETCONTEXT, 1, 0);
        assert!(state.composing && state.candidates == 0b10);
        state.update(WM_IME_SETCONTEXT, 0, 0);
        assert!(!state.composing && state.candidates == 0);
    }

    #[test]
    fn segoe_height_tracks_monitor_scale() {
        assert_eq!([96, 120, 144, 192].map(search_font_height), [-13, -16, -20, -26]);
    }

    #[test]
    fn ctrl_backspace_uses_utf16_caret_and_preserves_suffix() {
        let text: Vec<u16> = "élan,世界\u{2003}cafe\u{301}🙂 tail".encode_utf16().collect();
        let from = "élan,世界\u{2003}".encode_utf16().count();
        let to = "élan,世界\u{2003}cafe\u{301}🙂".encode_utf16().count();
        assert_eq!(previous_word_range(&text, to, to), Some((from, to)));
        assert_eq!(String::from_utf16(&[&text[..from], &text[to..]].concat()).unwrap(),
                   "élan,世界\u{2003} tail");
    }

    #[test]
    fn ctrl_backspace_skips_spaces_and_keeps_selected_surrogates_whole() {
        let text: Vec<u16> = "one 🙂 \u{2003}".encode_utf16().collect();
        assert_eq!(previous_word_range(&text, text.len(), text.len()), Some((4, text.len())));
        assert_eq!(previous_word_range(&text, 5, 6), Some((4, 6)));
        assert_eq!(previous_word_range(&text, 6, 5), Some((4, 6)));
        assert_eq!(previous_word_range(&text, 5, 5), Some((4, 6)));
        assert_eq!(previous_word_range(&text, 0, 0), None);
    }

    #[test]
    fn ctrl_backspace_treats_punctuation_as_a_boundary() {
        let text: Vec<u16> = "alpha,βeta".encode_utf16().collect();
        assert_eq!(previous_word_range(&text, text.len(), text.len()), Some((6, text.len())));
    }
}

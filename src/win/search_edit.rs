//! Native, focusable search input. The rest of the ledge stays non-activating.
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::{EM_LIMITTEXT, EM_SETCUEBANNER};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Result, w};

/// A native EDIT has its own real focus, IME and selection. The shelf and
/// other Ledge Grab windows stay non-activating unless search is requested.
pub(crate) struct SearchEdit {
    pub(crate) host: HWND,
    pub(crate) edit: HWND,
    previous: HWND,
}

impl SearchEdit {
    pub(crate) fn new(owner: HWND, hidden: bool) -> Result<Self> {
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
            let font = GetStockObject(DEFAULT_GUI_FONT);
            SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(0)));
            SendMessageW(edit, EM_LIMITTEXT, Some(WPARAM(256)), None);
            SendMessageW(edit, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(if hidden { w!("Search hidden screenshots") } else { w!("Search screenshot text") }.as_ptr() as isize)));
            let _ = SetWindowDisplayAffinity(host, WDA_EXCLUDEFROMCAPTURE);
            Ok(Self { host, edit, previous })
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
            let _ = DestroyWindow(self.host);
        }
    }

    pub(crate) fn place(&self, shelf: RECT, scale: f32, pad: f32, visible: bool) {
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

    pub(crate) fn query(&self) -> String {
        let mut text = [0u16; 257];
        let len = unsafe { GetWindowTextW(self.edit, &mut text) };
        String::from_utf16_lossy(&text[..len.max(0) as usize])
    }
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

//! Native edit controls for search, opacity and name mappings: IME, selection
//! and clipboard stay native.

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontIndirectW, CreateSolidBrush, DEFAULT_CHARSET, DeleteObject, HBRUSH, HDC, HFONT,
    HGDIOBJ, LOGFONTW, SetBkColor, SetTextColor,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, VK_A, VK_DOWN, VK_ESCAPE, VK_F, VK_RETURN, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::theme;

pub const ID: usize = 2100;
/// The opacity box. A control id of its own keeps its notifications from
/// being read as search input.
pub const OPACITY_ID: usize = 2102;
/// The model-alias form: the prefix to match, then its short form. Both are
/// free text, so they must not be read as the numeric box above.
pub const ALIAS_FROM_ID: usize = 2103;
pub const ALIAS_TO_ID: usize = 2104;
/// The model-alias icon: the image path and the colour behind it.
pub const ALIAS_LOGO_ID: usize = 2106;
pub const ALIAS_BG_ID: usize = 2107;
/// The channel-key form: the credential index, then its display alias. The
/// index is an integer, so a pasted `2.5` is still rejected when it is applied.
pub const KEY_INDEX_ID: usize = 2105;
pub const WM_SEARCH_FOCUS: u32 = WM_APP + 42;
const EM_LIMITTEXT: u32 = 0x00C5;
const EM_SETSEL: u32 = 0x00B1;
const EM_SETCUEBANNER: u32 = 0x1501;

/// Only opacity restricts typing to digits and a decimal point.
fn numeric_id(id: usize) -> bool {
    id == OPACITY_ID
}

/// Unlike the decimal box above, a key index has no fractional part.
fn integer_id(id: usize) -> bool {
    id == KEY_INDEX_ID
}

fn font_navigation_key(id: usize, key: u16) -> bool {
    id == ID && [VK_DOWN.0, VK_UP.0].contains(&key)
}

pub struct SearchBox {
    pub hwnd: HWND,
    pub brush: HBRUSH,
    pub font: HFONT,
    pub scale: f32,
}

pub fn color(argb: u32) -> COLORREF {
    COLORREF(((argb >> 16) & 0xFF) | (argb & 0xFF00) | ((argb & 0xFF) << 16))
}

pub fn font(scale: f32) -> HFONT {
    let mut logical = LOGFONTW {
        lfHeight: -(13.0 * scale).round() as i32,
        lfCharSet: DEFAULT_CHARSET,
        ..Default::default()
    };
    for (to, from) in logical
        .lfFaceName
        .iter_mut()
        .zip("Microsoft YaHei UI".encode_utf16())
    {
        *to = from;
    }
    unsafe { CreateFontIndirectW(&logical) }
}

impl SearchBox {
    /// `id` selects the control: `OPACITY_ID` restricts typed characters to
    /// digits and a decimal point, the others keep their existing input rules.
    /// Text set programmatically (or pasted) is taken as-is.
    pub fn new(parent: HWND, scale: f32, text: &str, id: usize) -> Option<Self> {
        let numeric = numeric_id(id);
        let text: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("EDIT"),
                PCWSTR(text.as_ptr()),
                // No native border: the parent draws a rounded frame around
                // this cell and the box sits inside it.
                WS_CHILD | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                0,
                0,
                1,
                1,
                Some(parent),
                Some(HMENU(id as *mut _)),
                None,
                None,
            )
        }
        .ok()?;
        let field = Self {
            hwnd,
            brush: unsafe { CreateSolidBrush(color(theme::INPUT_BG)) },
            font: font(scale),
            scale,
        };
        let limit = if integer_id(id) {
            9
        } else if numeric {
            6
        } else {
            128
        };
        unsafe {
            let _ = SetWindowSubclass(hwnd, Some(edit_proc), id, parent.0 as usize);
            SendMessageW(hwnd, EM_LIMITTEXT, Some(WPARAM(limit)), None);
            SendMessageW(
                hwnd,
                WM_SETFONT,
                Some(WPARAM(field.font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
        if id == ID {
            set_cue(hwnd, "输入字体名称");
        }
        Some(field)
    }

    pub fn color_dc(&self, dc: HDC) -> LRESULT {
        unsafe {
            SetBkColor(dc, color(theme::INPUT_BG));
            SetTextColor(dc, color(theme::TEXT));
        }
        LRESULT(self.brush.0 as isize)
    }
}

impl Drop for SearchBox {
    fn drop(&mut self) {
        // The parent destroys the child HWND before dropping this at NCDESTROY.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.font.0));
            let _ = DeleteObject(HGDIOBJ(self.brush.0));
        }
    }
}

pub fn query(hwnd: HWND) -> String {
    let mut text = [0u16; 129];
    let count = unsafe { GetWindowTextW(hwnd, &mut text) }.max(0) as usize;
    String::from_utf16_lossy(&text[..count])
}

pub fn set_text(hwnd: HWND, text: &str) {
    let text: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(text.as_ptr()));
    }
}

/// Placeholder shown while the box is empty. Requires comctl32 v6, which the
/// build script's manifest pulls in; without it the message is a no-op.
pub fn set_cue(hwnd: HWND, text: &str) {
    let text: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let _ = SendMessageW(
            hwnd,
            EM_SETCUEBANNER,
            Some(WPARAM(1)),
            Some(LPARAM(text.as_ptr() as isize)),
        );
    }
}

pub fn focus(hwnd: HWND, select_all: bool) {
    unsafe {
        let _ = SetFocus(Some(hwnd));
        if select_all {
            SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    }
}

/// Digits and one decimal point pass; control characters (backspace, delete,
/// arrows) pass too so the edit control keeps its normal editing keys.
fn numeric_char(ch: usize) -> bool {
    ch < 0x20 || (0x30..=0x39).contains(&ch) || ch == 0x2E
}

/// The key index never needs a decimal point. Paste is not filtered here, so
/// `AddKeyAlias` parses the whole text again before applying it.
fn integer_char(ch: usize) -> bool {
    ch < 0x20 || (0x30..=0x39).contains(&ch)
}

unsafe extern "system" fn edit_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    parent: usize,
) -> LRESULT {
    let parent = HWND(parent as *mut _);
    match msg {
        WM_SETFOCUS => unsafe {
            let _ = PostMessageW(Some(parent), WM_SEARCH_FOCUS, WPARAM(0), LPARAM(0));
        },
        WM_KEYDOWN => {
            let key = wp.0 as u16;
            if key == VK_A.0 && crate::ctrl_down() {
                unsafe {
                    SendMessageW(hwnd, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
                }
                return LRESULT(0);
            }
            if [VK_TAB.0, VK_ESCAPE.0, VK_RETURN.0].contains(&key)
                || font_navigation_key(id, key)
                || (key == VK_F.0 && crate::ctrl_down())
            {
                unsafe {
                    let _ = SetFocus(Some(parent));
                    SendMessageW(parent, WM_KEYDOWN, Some(wp), Some(lp));
                }
                return LRESULT(0);
            }
        }
        WM_CHAR if [9, 13, 27].contains(&wp.0) => return LRESULT(0),
        WM_CHAR if numeric_id(id) && !numeric_char(wp.0) => return LRESULT(0),
        WM_CHAR if integer_id(id) && !integer_char(wp.0) => return LRESULT(0),
        WM_MOUSEWHEEL => return unsafe { SendMessageW(parent, msg, Some(wp), Some(lp)) },
        WM_NCDESTROY => unsafe {
            let _ = RemoveWindowSubclass(hwnd, Some(edit_proc), id);
        },
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

#[cfg(test)]
#[path = "../tests/ui/font_search.rs"]
mod tests;
